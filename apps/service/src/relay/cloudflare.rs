//! Deploys the relay Worker into the user's own Cloudflare account (ADR0385).
//!
//! Only the documented v4 REST API is used: list accounts, read the `workers.dev` subdomain,
//! upload the module Worker with a `SQLite` Durable Object binding and the desktop token secret,
//! then enable either the `workers.dev` route or a custom domain on a zone in the same account.
//! The API token is never logged; errors carry only a classified kind.

use std::time::Duration;

use serde_json::{Value, json};
use zeroize::Zeroizing;

pub(crate) const WORKER_NAME: &str = "vibe-keeper-relay";
/// Bump when `apps/relay-worker/worker.js` changes so the Service redeploys it.
pub(crate) const WORKER_VERSION: u32 = 3;
const WORKER_SOURCE: &str = include_str!("../../../relay-worker/worker.js");
const COMPATIBILITY_DATE: &str = "2025-01-01";
const API: &str = "https://api.cloudflare.com/client/v4";
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeployError {
    InvalidToken,
    NoAccount,
    NoSubdomain,
    ZoneNotFound,
    Rejected,
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Deployed {
    pub account_id: String,
    pub host: String,
}

pub(crate) struct Cloudflare {
    base: String,
    token: Zeroizing<String>,
    client: reqwest::Client,
}

impl Cloudflare {
    pub(crate) fn new(token: Zeroizing<String>) -> Result<Self, DeployError> {
        Self::with_base(API.to_owned(), token, true)
    }

    fn with_base(
        base: String,
        token: Zeroizing<String>,
        https_only: bool,
    ) -> Result<Self, DeployError> {
        let client = reqwest::Client::builder()
            .https_only(https_only)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .build()
            .map_err(|_| DeployError::Unreachable)?;
        Ok(Self {
            base,
            token,
            client,
        })
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Value, DeployError> {
        let mut response = request
            .bearer_auth(self.token.as_str())
            .send()
            .await
            .map_err(|_| DeployError::Unreachable)?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| DeployError::Unreachable)?
        {
            if body.len() + chunk.len() > MAX_RESPONSE {
                return Err(DeployError::Rejected);
            }
            body.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if matches!(status, 401 | 403)
            || error_codes(&value).any(|code| matches!(code, 9106 | 9109 | 10000 | 6003))
        {
            return Err(DeployError::InvalidToken);
        }
        if value.get("success").and_then(Value::as_bool) == Some(true)
            && (200..300).contains(&status)
        {
            Ok(value.get("result").cloned().unwrap_or(Value::Null))
        } else {
            Err(DeployError::Rejected)
        }
    }

    async fn get(&self, path: &str) -> Result<Value, DeployError> {
        self.send(self.client.get(format!("{}{path}", self.base)))
            .await
    }

    /// Uploads (or replaces) the Worker and returns the relay host.
    pub(crate) async fn deploy(
        &self,
        desktop_token: &str,
        custom_domain: Option<&str>,
    ) -> Result<Deployed, DeployError> {
        let accounts = self.get("/accounts?per_page=5").await?;
        let account_id = accounts
            .as_array()
            .and_then(|accounts| accounts.first())
            .and_then(|account| account.get("id"))
            .and_then(Value::as_str)
            .filter(|id| {
                !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .ok_or(DeployError::NoAccount)?
            .to_owned();
        let subdomain = if custom_domain.is_none() {
            let value = self
                .get(&format!("/accounts/{account_id}/workers/subdomain"))
                .await
                .map_err(|error| {
                    if error == DeployError::Rejected {
                        DeployError::NoSubdomain
                    } else {
                        error
                    }
                })?;
            Some(
                value
                    .get("subdomain")
                    .and_then(Value::as_str)
                    .filter(|name| {
                        !name.is_empty()
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })
                    .ok_or(DeployError::NoSubdomain)?
                    .to_owned(),
            )
        } else {
            None
        };
        self.upload(&account_id, desktop_token).await?;
        let host = if let Some(domain) = custom_domain {
            let zone = self.zone(&account_id, domain).await?;
            self.send(
                self.client
                    .put(format!(
                        "{}/accounts/{account_id}/workers/domains",
                        self.base
                    ))
                    .json(&json!({
                        "hostname": domain,
                        "service": WORKER_NAME,
                        "environment": "production",
                        "zone_id": zone,
                    })),
            )
            .await?;
            domain.to_owned()
        } else {
            self.send(
                self.client
                    .post(format!(
                        "{}/accounts/{account_id}/workers/scripts/{WORKER_NAME}/subdomain",
                        self.base
                    ))
                    .json(&json!({ "enabled": true, "previews_enabled": false })),
            )
            .await?;
            format!(
                "{WORKER_NAME}.{}.workers.dev",
                subdomain.unwrap_or_default()
            )
        };
        Ok(Deployed { account_id, host })
    }

    /// Uploads the module Worker. The first deployment creates the `SQLite` Durable Object class;
    /// later uploads omit the migration once the script reports migration tag `v1`.
    async fn upload(&self, account_id: &str, desktop_token: &str) -> Result<(), DeployError> {
        let scripts = self
            .get(&format!("/accounts/{account_id}/workers/scripts"))
            .await?;
        let migrated = scripts.as_array().into_iter().flatten().any(|script| {
            script.get("id").and_then(Value::as_str) == Some(WORKER_NAME)
                && script.get("migration_tag").and_then(Value::as_str) == Some("v1")
        });
        let upload = |migrations: bool| {
            let mut metadata = json!({
                "main_module": "worker.js",
                "compatibility_date": COMPATIBILITY_DATE,
                "bindings": [
                    { "type": "durable_object_namespace", "name": "RELAY", "class_name": "Relay" },
                    { "type": "secret_text", "name": "DESKTOP_TOKEN", "text": desktop_token },
                ],
            });
            if migrations {
                metadata["migrations"] =
                    json!({ "new_tag": "v1", "new_sqlite_classes": ["Relay"] });
            }
            let form = reqwest::multipart::Form::new()
                .part(
                    "metadata",
                    reqwest::multipart::Part::text(metadata.to_string())
                        .mime_str("application/json")
                        .expect("static mime"),
                )
                .part(
                    "worker.js",
                    reqwest::multipart::Part::text(WORKER_SOURCE)
                        .file_name("worker.js")
                        .mime_str("application/javascript+module")
                        .expect("static mime"),
                );
            self.send(
                self.client
                    .put(format!(
                        "{}/accounts/{account_id}/workers/scripts/{WORKER_NAME}",
                        self.base
                    ))
                    .multipart(form),
            )
        };
        upload(!migrated).await.map(|_| ())
    }

    /// Finds the zone that owns `domain` by trying each parent suffix with at least two labels.
    async fn zone(&self, account_id: &str, domain: &str) -> Result<String, DeployError> {
        let labels: Vec<&str> = domain.split('.').collect();
        for start in 0..labels.len().saturating_sub(1) {
            let candidate = labels[start..].join(".");
            let zones = self
                .get(&format!("/zones?name={candidate}&account.id={account_id}"))
                .await?;
            if let Some(id) = zones
                .as_array()
                .and_then(|zones| zones.first())
                .and_then(|zone| zone.get("id"))
                .and_then(Value::as_str)
            {
                return Ok(id.to_owned());
            }
        }
        Err(DeployError::ZoneNotFound)
    }
}

fn error_codes(value: &Value) -> impl Iterator<Item = i64> + '_ {
    value
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|error| error.get("code").and_then(Value::as_i64))
}

/// Accepts a full DNS name such as `relay.example.com` (lowercased by the caller).
pub(crate) fn valid_custom_domain(value: &str) -> bool {
    let labels: Vec<&str> = value.split('.').collect();
    value.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
        && !value.ends_with(".workers.dev")
}

#[cfg(test)]
mod tests;
