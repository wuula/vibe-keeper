//! Tailscale node observation, foreground Serve ownership, and verified TLS readiness.
mod process;
#[cfg(test)]
mod tests;

use crate::remote_assistance::{cli_path, tailscale_ipv4};
use async_trait::async_trait;
pub use process::run_tailscale_serve_worker;
use serde_json::Value;
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleHttpNode {
    pub id: String,
    pub ipv4: Ipv4Addr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleHttpsNode {
    pub id: String,
    pub dns_name: String,
    pub ipv4: Ipv4Addr,
}

impl TailscaleHttpsNode {
    #[must_use]
    pub fn origin(&self) -> String {
        format!("https://{}", self.dns_name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TailscaleHttpsError {
    #[error("Tailscale CLI unavailable or not connected")]
    Unavailable,
    #[error("Tailscale connection is stopped")]
    Disconnected,
    #[error("Tailscale login is required")]
    LoginRequired,
    #[error("Tailscale device approval is required")]
    DeviceApprovalRequired,
    #[error("Tailscale HTTPS port is already configured")]
    Conflict,
    #[error("Tailscale returned invalid or oversized state")]
    InvalidState,
    #[error("Tailscale HTTPS certificate or upstream verification failed")]
    TlsVerification,
    #[error("Tailscale node or DNS identity changed")]
    IdentityChanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailscaleServeProgress {
    Starting,
    AuthorizationRequired(String),
    Configured,
}

#[async_trait]
pub trait TailscaleServeLease: Send {
    /// Revalidates the running child, node identity, and exact foreground route.
    async fn check(&mut self) -> Result<TailscaleServeProgress, TailscaleHttpsError>;
}

#[async_trait]
pub trait TailscaleHttps: Send + Sync {
    /// Confirms the connected node and Tailscale IPv4 without requiring `MagicDNS` or HTTPS.
    async fn http_node(&self) -> Result<TailscaleHttpNode, TailscaleHttpsError> {
        let node = self.node().await?;
        Ok(TailscaleHttpNode {
            id: node.id,
            ipv4: node.ipv4,
        })
    }
    async fn node(&self) -> Result<TailscaleHttpsNode, TailscaleHttpsError>;
    async fn start(
        &self,
        node: &TailscaleHttpsNode,
        upstream_port: u16,
    ) -> Result<Box<dyn TailscaleServeLease>, TailscaleHttpsError>;
    async fn probe(
        &self,
        node: &TailscaleHttpsNode,
        path: &str,
        expected: &str,
    ) -> Result<(), TailscaleHttpsError>;
}

#[derive(Clone)]
pub struct SystemTailscaleHttps {
    worker: PathBuf,
    resolve_cli: Arc<dyn Fn() -> PathBuf + Send + Sync>,
}

impl SystemTailscaleHttps {
    #[must_use]
    pub fn new(worker: PathBuf) -> Self {
        Self::with_cli_resolver(worker, cli_path)
    }

    fn with_cli_resolver(
        worker: PathBuf,
        resolve: impl Fn() -> PathBuf + Send + Sync + 'static,
    ) -> Self {
        Self {
            worker,
            resolve_cli: Arc::new(resolve),
        }
    }

    fn cli(&self) -> PathBuf {
        // Installation may happen after Service starts, with its inherited PATH unchanged.
        // Retry discovery in the platform layer instead of retaining the missing CLI fallback.
        (self.resolve_cli)()
    }

    async fn config(&self) -> Result<Value, TailscaleHttpsError> {
        process::json_command(&self.cli(), &["serve", "status", "--json"]).await
    }
}

#[async_trait]
impl TailscaleHttps for SystemTailscaleHttps {
    async fn http_node(&self) -> Result<TailscaleHttpNode, TailscaleHttpsError> {
        parse_http_node(
            &process::json_command(&self.cli(), &["status", "--json", "--peers=false"]).await?,
        )
    }

    async fn node(&self) -> Result<TailscaleHttpsNode, TailscaleHttpsError> {
        parse_node(
            &process::json_command(&self.cli(), &["status", "--json", "--peers=false"]).await?,
        )
    }

    async fn start(
        &self,
        node: &TailscaleHttpsNode,
        upstream_port: u16,
    ) -> Result<Box<dyn TailscaleServeLease>, TailscaleHttpsError> {
        if upstream_port == 0 || &self.node().await? != node {
            return Err(TailscaleHttpsError::InvalidState);
        }
        if port_claimed(&self.config().await?)? {
            return Err(TailscaleHttpsError::Conflict);
        }
        Ok(Box::new(process::ServeProcess::spawn(
            self.clone(),
            node.clone(),
            upstream_port,
        )?))
    }

    async fn probe(
        &self,
        node: &TailscaleHttpsNode,
        path: &str,
        expected: &str,
    ) -> Result<(), TailscaleHttpsError> {
        if !path.starts_with("/vibe-https-check-") || path.len() > 100 {
            return Err(TailscaleHttpsError::InvalidState);
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .resolve(&node.dns_name, SocketAddr::from((node.ipv4, 443)))
            .build()
            .map_err(|_| TailscaleHttpsError::TlsVerification)?;
        verify_response(client, &format!("{}{path}", node.origin()), expected).await
    }
}

async fn verify_response(
    client: reqwest::Client,
    url: &str,
    expected: &str,
) -> Result<(), TailscaleHttpsError> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|_| TailscaleHttpsError::TlsVerification)?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(TailscaleHttpsError::TlsVerification);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| TailscaleHttpsError::TlsVerification)?
    {
        if body.len() + chunk.len() > 128 {
            return Err(TailscaleHttpsError::TlsVerification);
        }
        body.extend_from_slice(&chunk);
    }
    if body != expected.as_bytes() {
        return Err(TailscaleHttpsError::TlsVerification);
    }
    Ok(())
}

fn parse_http_node(value: &Value) -> Result<TailscaleHttpNode, TailscaleHttpsError> {
    match value["BackendState"].as_str() {
        Some("Running") => {}
        Some("Stopped") => return Err(TailscaleHttpsError::Disconnected),
        Some("NeedsLogin") => return Err(TailscaleHttpsError::LoginRequired),
        Some("NeedsMachineAuth") => return Err(TailscaleHttpsError::DeviceApprovalRequired),
        Some("Starting" | "NoState") => return Err(TailscaleHttpsError::Unavailable),
        _ => return Err(TailscaleHttpsError::InvalidState),
    }
    let ipv4 = tailscale_ipv4(value).ok_or(TailscaleHttpsError::Unavailable)?;
    let id = value["Self"]["ID"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or(TailscaleHttpsError::InvalidState)?
        .to_owned();
    Ok(TailscaleHttpNode { id, ipv4 })
}

fn parse_node(value: &Value) -> Result<TailscaleHttpsNode, TailscaleHttpsError> {
    let node = parse_http_node(value)?;
    let dns = value["Self"]["DNSName"]
        .as_str()
        .ok_or(TailscaleHttpsError::InvalidState)?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if dns.len() > 253
        || !dns.ends_with(".ts.net")
        || dns.split('.').count() < 4
        || !dns.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(TailscaleHttpsError::InvalidState);
    }
    Ok(TailscaleHttpsNode {
        id: node.id,
        dns_name: dns,
        ipv4: node.ipv4,
    })
}

/// Accepts only HTTPS links emitted by Tailscale's official feature authorization flow.
#[must_use]
pub fn valid_tailscale_authorization_url(value: &str) -> bool {
    if value.len() > 2048 {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    url.scheme() == "https"
        && url.host_str() == Some("login.tailscale.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.path().starts_with("/f/")
}

fn authorization_url(output: &[u8]) -> Option<String> {
    std::str::from_utf8(output)
        .ok()?
        .split_whitespace()
        .find(|value| valid_tailscale_authorization_url(value))
        .map(str::to_owned)
}

fn configs(value: &Value) -> Result<Vec<&Value>, TailscaleHttpsError> {
    if !value.is_object() {
        return Err(TailscaleHttpsError::InvalidState);
    }
    let mut result = vec![value];
    if let Some(foreground) = value.get("Foreground").filter(|v| !v.is_null()) {
        let foreground = foreground
            .as_object()
            .ok_or(TailscaleHttpsError::InvalidState)?;
        if foreground.len() > 64 {
            return Err(TailscaleHttpsError::InvalidState);
        }
        result.extend(foreground.values());
    }
    for config in &result {
        if !config.is_object() {
            return Err(TailscaleHttpsError::InvalidState);
        }
        for key in ["TCP", "Web", "AllowFunnel"] {
            if config
                .get(key)
                .is_some_and(|v| !v.is_null() && !v.is_object())
            {
                return Err(TailscaleHttpsError::InvalidState);
            }
        }
    }
    Ok(result)
}

fn claims_port(config: &Value) -> bool {
    config["TCP"].get("443").is_some()
        || ["Web", "AllowFunnel"].iter().any(|key| {
            config[*key]
                .as_object()
                .is_some_and(|entries| entries.keys().any(|key| key.ends_with(":443")))
        })
}

fn port_claimed(value: &Value) -> Result<bool, TailscaleHttpsError> {
    Ok(configs(value)?.into_iter().any(claims_port))
}

fn exact_foreground(
    value: &Value,
    node: &TailscaleHttpsNode,
    port: u16,
) -> Result<bool, TailscaleHttpsError> {
    let configs = configs(value)?;
    if claims_port(value) {
        return Err(TailscaleHttpsError::Conflict);
    }
    let claims: Vec<_> = configs
        .into_iter()
        .skip(1)
        .filter(|v| claims_port(v))
        .collect();
    if claims.is_empty() {
        return Ok(false);
    }
    let host = format!("{}:443", node.dns_name);
    let expected = serde_json::json!({
        "TCP": { "443": { "HTTPS": true } },
        "Web": { host: { "Handlers": { "/": { "Proxy": format!("http://127.0.0.1:{port}") } } } }
    });
    if claims.len() != 1 {
        return Err(TailscaleHttpsError::Conflict);
    }
    let claim = claims[0];
    if claim["TCP"] != expected["TCP"]
        || claim["Web"] != expected["Web"]
        || claim["AllowFunnel"]
            .as_object()
            .is_some_and(|v| v.values().any(|v| v != &Value::Bool(false)))
    {
        return Err(TailscaleHttpsError::Conflict);
    }
    Ok(true)
}
