//! Conservative connection extraction. Unsupported native behavior is never discarded.
use std::fmt;

use serde_json::Value;
use toml_edit::DocumentMut;
use url::Url;
use vibe_protocol::{MAX_MODEL_CONFIG_BYTES, ToolKind};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayApi {
    Responses,
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayAuth {
    Bearer,
    ApiKey,
}

pub struct GatewayConnection {
    base_url: Url,
    api_key: Zeroizing<String>,
    model: String,
    api: GatewayApi,
    auth: GatewayAuth,
}

impl fmt::Debug for GatewayConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GatewayConnection([REDACTED])")
    }
}

impl GatewayConnection {
    #[must_use]
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }
    #[must_use]
    pub fn api_key(&self) -> &str {
        &self.api_key
    }
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }
    #[must_use]
    pub const fn api(&self) -> GatewayApi {
        self.api
    }
    #[must_use]
    pub const fn auth(&self) -> GatewayAuth {
        self.auth
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GatewayConfigError {
    #[error("invalid gateway connection configuration")]
    Invalid,
    #[error("native configuration contains unsupported behavior or authentication")]
    Unsupported,
}

/// Extracts an explicitly configured native API connection without executing helpers or reading
/// environment credentials. The original saved configuration is never modified.
///
/// # Errors
/// Rejects malformed, oversized, ambiguous or unsupported native settings with fixed errors.
pub fn gateway_connection(
    tool: ToolKind,
    raw: &str,
) -> Result<GatewayConnection, GatewayConfigError> {
    use GatewayConfigError::Invalid;
    if raw.len() > MAX_MODEL_CONFIG_BYTES || raw.contains('\0') {
        return Err(Invalid);
    }
    let (base, key, model, api, auth) = match tool {
        ToolKind::Codex => codex_parts(raw)?,
        ToolKind::Claude => claude_parts(raw)?,
        ToolKind::Antigravity | ToolKind::Pi => return Err(GatewayConfigError::Unsupported),
    };
    let base_url = Url::parse(&base).map_err(|_| Invalid)?;
    if base.len() > 4096
        || base.chars().any(char::is_whitespace)
        || !matches!(base_url.scheme(), "http" | "https")
        || base_url.host_str().is_none()
        || !base_url.username().is_empty()
        || base_url.password().is_some()
        || base_url.query().is_some()
        || base_url.fragment().is_some()
        || model.trim().is_empty()
        || model.len() > 160
        || model.chars().any(char::is_control)
        || key.is_empty()
        || key.len() > 8192
        || !key.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(Invalid);
    }
    Ok(GatewayConnection {
        base_url,
        api_key: key,
        model,
        api,
        auth,
    })
}

type ConnectionParts = (String, Zeroizing<String>, String, GatewayApi, GatewayAuth);

fn codex_parts(raw: &str) -> Result<ConnectionParts, GatewayConfigError> {
    use GatewayConfigError::{Invalid, Unsupported};
    let doc = raw.parse::<DocumentMut>().map_err(|_| Invalid)?;
    if doc
        .iter()
        .any(|(key, _)| !["model", "model_provider", "model_providers"].contains(&key))
    {
        return Err(Unsupported);
    }
    let model = doc
        .get("model")
        .and_then(toml_edit::Item::as_str)
        .ok_or(Invalid)?;
    let name = doc
        .get("model_provider")
        .and_then(toml_edit::Item::as_str)
        .ok_or(Invalid)?;
    if name.trim().is_empty() || name.len() > 160 || name.chars().any(char::is_control) {
        return Err(Invalid);
    }
    let providers = doc
        .get("model_providers")
        .and_then(toml_edit::Item::as_table_like)
        .ok_or(Invalid)?;
    if providers.len() != 1 {
        return Err(Unsupported);
    }
    let provider = providers
        .get(name)
        .and_then(toml_edit::Item::as_table_like)
        .ok_or(Invalid)?;
    if provider
        .get("name")
        .is_some_and(|name| name.as_str().is_none())
    {
        return Err(Invalid);
    }
    if provider.iter().any(|(key, _)| {
        !["name", "base_url", "wire_api", "experimental_bearer_token"].contains(&key)
    }) {
        return Err(Unsupported);
    }
    if provider.get("wire_api").and_then(toml_edit::Item::as_str) != Some("responses") {
        return Err(Unsupported);
    }
    let base = provider
        .get("base_url")
        .and_then(toml_edit::Item::as_str)
        .ok_or(Invalid)?;
    let key = provider
        .get("experimental_bearer_token")
        .and_then(toml_edit::Item::as_str)
        .ok_or(Unsupported)?;
    Ok((
        base.to_owned(),
        Zeroizing::new(key.to_owned()),
        model.to_owned(),
        GatewayApi::Responses,
        GatewayAuth::Bearer,
    ))
}

fn claude_parts(raw: &str) -> Result<ConnectionParts, GatewayConfigError> {
    use GatewayConfigError::{Invalid, Unsupported};
    let doc: Value = serde_json::from_str(raw).map_err(|_| Invalid)?;
    let object = doc.as_object().ok_or(Invalid)?;
    if object
        .keys()
        .any(|key| !["model", "env"].contains(&key.as_str()))
    {
        return Err(Unsupported);
    }
    let model = object.get("model").and_then(Value::as_str).ok_or(Invalid)?;
    let env = object
        .get("env")
        .and_then(Value::as_object)
        .ok_or(Invalid)?;
    if env.iter().any(|(key, value)| {
        !value.is_string()
            || ![
                "ANTHROPIC_BASE_URL",
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_API_KEY",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "ANTHROPIC_MODEL",
            ]
            .contains(&key.as_str())
    }) {
        return Err(Unsupported);
    }
    let text = |name| env.get(name).and_then(Value::as_str).unwrap_or_default();
    if !text("CLAUDE_CODE_OAUTH_TOKEN").is_empty()
        || (!text("ANTHROPIC_MODEL").is_empty() && text("ANTHROPIC_MODEL") != model)
    {
        return Err(Unsupported);
    }
    let token = text("ANTHROPIC_AUTH_TOKEN");
    let api_key = text("ANTHROPIC_API_KEY");
    let (key, auth) = match (token.is_empty(), api_key.is_empty()) {
        (false, true) => (token, GatewayAuth::Bearer),
        (true, false) => (api_key, GatewayAuth::ApiKey),
        _ => return Err(Unsupported),
    };
    Ok((
        text("ANTHROPIC_BASE_URL").to_owned(),
        Zeroizing::new(key.to_owned()),
        model.to_owned(),
        GatewayApi::Messages,
        auth,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview_model_config;
    use vibe_protocol::{ModelConfigPreviewRequest, SimpleModelConfig};

    fn config(tool: ToolKind) -> String {
        preview_model_config(&ModelConfigPreviewRequest {
            tool,
            config: String::new(),
            simple: Some(SimpleModelConfig {
                url: "http://127.0.0.1:54321/v1".into(),
                api_key: "fake-'\"$`-key".into(),
                model: "test-model".into(),
            }),
        })
        .unwrap()
        .config
    }

    #[test]
    fn both_saved_simple_formats_resolve_without_losing_source_or_exposing_keys() {
        for (tool, api) in [
            (ToolKind::Codex, GatewayApi::Responses),
            (ToolKind::Claude, GatewayApi::Messages),
        ] {
            let raw = config(tool);
            let original = raw.clone();
            let parsed = gateway_connection(tool, &raw).unwrap();
            assert_eq!(parsed.api(), api);
            assert_eq!(parsed.model(), "test-model");
            assert_eq!(parsed.api_key(), "fake-'\"$`-key");
            assert_eq!(raw, original);
            assert!(!format!("{parsed:?}").contains("fake"));
            assert!(!format!("{parsed:?}").contains("127.0.0.1"));
        }
    }

    #[test]
    fn extra_native_settings_auth_and_conflicting_env_fail_closed() {
        let codex = config(ToolKind::Codex);
        for extra in [
            "\n[features]\nx = true\n",
            "\nenv_key = 'PRIVATE'\n",
            "\nhttp_headers = { secret = 'fake-key' }\n",
        ] {
            assert!(gateway_connection(ToolKind::Codex, &(codex.clone() + extra)).is_err());
        }
        let claude: Value = serde_json::from_str(&config(ToolKind::Claude)).unwrap();
        for path in ["apiKeyHelper", "hooks", "permissions"] {
            let mut value = claude.clone();
            value[path] = Value::String("private-value".into());
            assert_eq!(
                gateway_connection(ToolKind::Claude, &value.to_string()).unwrap_err(),
                GatewayConfigError::Unsupported
            );
        }
        for key in [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "ANTHROPIC_MODEL",
            "HTTPS_PROXY",
        ] {
            let mut value = claude.clone();
            value["env"][key] = Value::String("conflicting".into());
            assert!(gateway_connection(ToolKind::Claude, &value.to_string()).is_err());
        }
    }

    #[test]
    fn explicit_claude_api_key_is_supported_without_oauth_or_helpers() {
        let raw = r#"{"model":"test-model","env":{"ANTHROPIC_BASE_URL":"https://example.invalid","ANTHROPIC_API_KEY":"fake-key"}}"#;
        let result = gateway_connection(ToolKind::Claude, raw).unwrap();
        assert_eq!(result.auth(), GatewayAuth::ApiKey);
    }

    #[test]
    fn malformed_oversized_and_unsafe_connection_values_have_fixed_errors() {
        let raw = config(ToolKind::Codex);
        for url in [
            "file:///private",
            "https://user:fake-key@example.invalid",
            "https://example.invalid?fake-key",
            "https://example.invalid#fake-key",
        ] {
            let changed = raw.replace("http://127.0.0.1:54321/v1", url);
            let error = gateway_connection(ToolKind::Codex, &changed).unwrap_err();
            assert!(!format!("{error:?} {error}").contains("fake-key"));
        }
        assert!(
            gateway_connection(ToolKind::Codex, &"x".repeat(MAX_MODEL_CONFIG_BYTES + 1)).is_err()
        );
        assert!(gateway_connection(ToolKind::Claude, "{}").is_err());
    }
}
