use super::{ApiError, ErrorCode, ServiceState, invalid_request, unavailable};
use std::{
    error::Error,
    time::{Duration, Instant},
};
use vibe_protocol::{
    ConnectionDiagnosticState, DiagnosticNetwork, ModelConfigDiagnosticRequest,
    ModelConfigDiagnosticResult,
};

static CHECKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
const LOCAL_EXCEPTIONS: &str = "localhost,.localhost,.local,127.0.0.0/8,::1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,169.254.0.0/16,fc00::/7,fe80::/10";

fn safe_url(raw: &str, proxy: bool) -> Result<url::Url, ApiError> {
    if raw.len() > 4096
        || raw
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\')
    {
        return Err(invalid_request("diagnostic URL is invalid"));
    }
    let parsed = url::Url::parse(raw).map_err(|_| invalid_request("diagnostic URL is invalid"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (proxy && parsed.path() != "/")
    {
        return Err(invalid_request("diagnostic URL is invalid"));
    }
    Ok(parsed)
}

fn classify(error: &reqwest::Error) -> ConnectionDiagnosticState {
    if error.is_timeout() {
        return ConnectionDiagnosticState::Timeout;
    }
    let mut source: Option<&(dyn Error + 'static)> = error.source();
    while let Some(cause) = source {
        // Error strings are inspected only in memory; never returned or logged.
        let text = cause.to_string().to_ascii_lowercase();
        if [
            "certificate verify failed",
            "invalid peer certificate",
            "certificate has expired",
            "tls handshake",
            "ssl error",
        ]
        .iter()
        .any(|needle| text.contains(needle))
        {
            return ConnectionDiagnosticState::TlsFailed;
        }
        source = cause.source();
    }
    if error.is_connect() {
        ConnectionDiagnosticState::ConnectionFailed
    } else {
        ConnectionDiagnosticState::RequestFailed
    }
}

fn bypasses(endpoint: &url::Url, proxy: &url::Url, bypass: &str) -> bool {
    let matcher = hyper_util::client::proxy::matcher::Matcher::builder()
        .all(proxy.as_str())
        .no(bypass)
        .build();
    endpoint
        .as_str()
        .parse::<axum::http::Uri>()
        .ok()
        .is_none_or(|uri| matcher.intercept(&uri).is_none())
}

async fn probe(
    endpoint: url::Url,
    network: &DiagnosticNetwork,
    bypass: &str,
    timeout: Duration,
) -> Result<(ConnectionDiagnosticState, Option<u16>, u64, bool), ApiError> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .connect_timeout(timeout);
    let mut proxy_used = false;
    if let DiagnosticNetwork::Proxy { url } = network {
        let proxy = safe_url(url, true)?;
        proxy_used = !bypasses(&endpoint, &proxy, bypass);
        builder = builder.proxy(
            reqwest::Proxy::all(proxy.as_str())
                .map_err(|_| invalid_request("diagnostic proxy is invalid"))?
                .no_proxy(reqwest::NoProxy::from_string(bypass)),
        );
    }
    let client = builder.build().map_err(|_| unavailable())?;
    let started = Instant::now();
    let response = client.get(endpoint).header("accept", "*/*").send().await;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (state, status) = match response {
        Ok(response) => (
            ConnectionDiagnosticState::Reachable,
            Some(response.status().as_u16()),
        ),
        Err(error) => (classify(&error), None),
    };
    Ok((state, status, elapsed_ms, proxy_used))
}

impl ServiceState {
    pub(super) async fn diagnose_model_config(
        &self,
        request: ModelConfigDiagnosticRequest,
    ) -> Result<ModelConfigDiagnosticResult, ApiError> {
        let _permit = CHECKS.try_acquire().map_err(|_| {
            ApiError::new(
                ErrorCode::CapacityExceeded,
                "connection diagnostics are busy",
                true,
            )
        })?;
        let record;
        let endpoint;
        {
            let _gate = self.project_operations.lock().await;
            record = self.model_config_record(request.config_id)?;
            if record.summary.revision != request.expected_revision {
                return Err(stale());
            }
            let config = self
                .model_config_files
                .read(record.content_id)
                .map_err(|_| unavailable())?;
            let raw = vibe_integrations::model_config_endpoint(record.summary.tool, &config)
                .ok_or_else(|| {
                    ApiError::new(
                        ErrorCode::CapabilityUnavailable,
                        "configuration has no explicit diagnostic endpoint",
                        false,
                    )
                })?;
            endpoint = safe_url(&raw, false)?;
        }
        let bypass = format!(
            "{LOCAL_EXCEPTIONS},{},{}",
            std::env::var("NO_PROXY").unwrap_or_default(),
            std::env::var("no_proxy").unwrap_or_default()
        );
        let (state, http_status, elapsed_ms, proxy_used) =
            probe(endpoint, &request.network, &bypass, Duration::from_secs(8)).await?;
        let _gate = self.project_operations.lock().await;
        let current = self.model_config_record(request.config_id)?;
        if current.summary.revision != request.expected_revision
            || current.content_id != record.content_id
        {
            return Err(stale());
        }
        Ok(ModelConfigDiagnosticResult {
            config_id: request.config_id,
            revision: request.expected_revision,
            proxy_used,
            state,
            http_status,
            elapsed_ms,
        })
    }
}

fn stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "diagnostic configuration changed; refresh first",
        false,
    )
}

#[cfg(test)]
mod tests;
