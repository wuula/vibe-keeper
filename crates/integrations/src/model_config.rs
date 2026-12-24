//! Native configuration syntax and lossless advanced editing; no filesystem or network access.
use serde_json::{Map, Value};
use toml_edit::{DocumentMut, Item, Table, value};
use vibe_protocol::{
    MAX_MODEL_CONFIG_BYTES, ModelConfigContent, ModelConfigPreviewRequest, SimpleModelConfig,
    ToolKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ModelConfigError {
    #[error("configuration is too large or contains invalid text")]
    InvalidText,
    #[error("invalid Codex TOML configuration")]
    InvalidToml,
    #[error("Claude configuration must be a JSON object with a valid env object")]
    InvalidJson,
    #[error("URL, API Key or model is invalid")]
    InvalidSimple,
    #[error("custom authentication must be edited in advanced configuration")]
    AdvancedRequired,
    #[error("saved model configurations are not supported for this tool yet")]
    UnsupportedTool,
}

/// Validates native syntax, optionally patches simple fields, and projects editable fields.
/// # Errors
/// Returns a safe error without exposing any part of the supplied configuration.
pub fn preview_model_config(
    request: &ModelConfigPreviewRequest,
) -> Result<ModelConfigContent, ModelConfigError> {
    validate_text(&request.config)?;
    if let Some(simple) = &request.simple {
        validate_simple(simple)?;
    }
    let result = match request.tool {
        ToolKind::Codex => codex_config(request),
        ToolKind::Claude => claude_config(request),
        ToolKind::Pi => crate::pi_model_config::pi_config(request),
        ToolKind::Antigravity => crate::antigravity::agy_config(request),
    }?;
    validate_text(&result.config)?;
    Ok(result)
}

/// Returns only a bounded model label, never authentication or arbitrary configuration text.
#[must_use]
pub fn model_config_model(tool: ToolKind, config: &str) -> Option<String> {
    let model = match tool {
        ToolKind::Codex => config
            .parse::<DocumentMut>()
            .ok()?
            .get("model")?
            .as_str()?
            .to_owned(),
        ToolKind::Claude => serde_json::from_str::<Value>(config)
            .ok()?
            .get("model")?
            .as_str()?
            .to_owned(),
        ToolKind::Pi => return crate::pi_model_config::pi_model(config),
        ToolKind::Antigravity => return crate::antigravity::agy_model(config),
    };
    (!model.is_empty() && model.len() <= 160 && !model.chars().any(char::is_control))
        .then_some(model)
}

/// Extracts the explicitly configured endpoint only, without inferring official defaults.
/// The caller must validate this private value before any network use; never log it.
#[must_use]
pub fn model_config_endpoint(tool: ToolKind, config: &str) -> Option<String> {
    match tool {
        ToolKind::Codex => {
            let doc = config.parse::<DocumentMut>().ok()?;
            let provider = doc.get("model_provider")?.as_str()?;
            doc.get("model_providers")?
                .get(provider)?
                .get("base_url")?
                .as_str()
                .map(str::to_owned)
        }
        ToolKind::Claude => {
            let doc = serde_json::from_str::<Value>(config).ok()?;
            let env = doc.get("env")?;
            if [
                "CLAUDE_CODE_USE_BEDROCK",
                "CLAUDE_CODE_USE_VERTEX",
                "CLAUDE_CODE_USE_FOUNDRY",
            ]
            .iter()
            .any(|key| {
                env.get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty() && value != "0")
            }) {
                return None;
            }
            env.get("ANTHROPIC_BASE_URL")?.as_str().map(str::to_owned)
        }
        ToolKind::Pi => crate::pi_model_config::pi_endpoint(config),
        ToolKind::Antigravity => crate::antigravity::agy_endpoint(config),
    }
}

fn validate_text(config: &str) -> Result<(), ModelConfigError> {
    if config.len() > MAX_MODEL_CONFIG_BYTES || config.contains('\0') {
        return Err(ModelConfigError::InvalidText);
    }
    Ok(())
}

fn validate_simple(simple: &SimpleModelConfig) -> Result<(), ModelConfigError> {
    let url = url::Url::parse(&simple.url).map_err(|_| ModelConfigError::InvalidSimple)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || simple.url.len() > 4096
        || simple.url.chars().any(char::is_whitespace)
        || simple.model.len() > 160
        || simple.model.chars().any(char::is_control)
        || simple.api_key.len() > 8192
        || simple.api_key.chars().any(char::is_control)
    {
        return Err(ModelConfigError::InvalidSimple);
    }
    Ok(())
}

/// A blank simple model is "unset": the native file keeps no model and the tool uses its default.
fn has_simple_model(simple: &SimpleModelConfig) -> bool {
    !simple.model.trim().is_empty()
}

fn codex_config(
    request: &ModelConfigPreviewRequest,
) -> Result<ModelConfigContent, ModelConfigError> {
    let mut doc = request
        .config
        .parse::<DocumentMut>()
        .map_err(|_| ModelConfigError::InvalidToml)?;
    if let Some(simple) = &request.simple {
        if !request.config.trim().is_empty() && codex_simple(&doc).is_none() {
            return Err(ModelConfigError::AdvancedRequired);
        }
        // An empty simple model leaves model selection to the native tool default (ADR-0371).
        if has_simple_model(simple) {
            doc["model"] = value(&simple.model);
        } else {
            doc.remove("model");
        }
        doc["model_provider"] = value("vibe_keeper");
        if !doc.contains_key("model_providers") {
            doc["model_providers"] = Item::Table(Table::new());
        }
        let providers = doc["model_providers"]
            .as_table_like_mut()
            .ok_or(ModelConfigError::InvalidToml)?;
        if !providers.contains_key("vibe_keeper") {
            providers.insert("vibe_keeper", Item::Table(Table::new()));
        }
        let provider = providers
            .get_mut("vibe_keeper")
            .and_then(Item::as_table_like_mut)
            .ok_or(ModelConfigError::InvalidToml)?;
        provider.insert("name", value("Vibe Keeper"));
        provider.insert("base_url", value(&simple.url));
        provider.insert("wire_api", value("responses"));
        if simple.api_key.is_empty() {
            provider.remove("experimental_bearer_token");
        } else {
            provider.insert("experimental_bearer_token", value(&simple.api_key));
        }
    }
    Ok(ModelConfigContent {
        config: if request.simple.is_some() {
            doc.to_string()
        } else {
            request.config.clone()
        },
        simple: codex_simple(&doc),
    })
}

fn codex_simple(doc: &DocumentMut) -> Option<SimpleModelConfig> {
    if doc.is_empty() {
        return Some(SimpleModelConfig::default());
    }
    if doc.get("model_provider")?.as_str()? != "vibe_keeper" {
        return None;
    }
    let provider = doc
        .get("model_providers")?
        .get("vibe_keeper")?
        .as_table_like()?;
    if ["env_key", "auth", "http_headers", "env_http_headers"]
        .iter()
        .any(|key| provider.contains_key(key))
        || provider.get("requires_openai_auth").and_then(Item::as_bool) == Some(true)
        || provider
            .get("wire_api")
            .and_then(Item::as_str)
            .is_some_and(|api| api != "responses")
    {
        return None;
    }
    Some(SimpleModelConfig {
        model: match doc.get("model") {
            Some(model) => model.as_str()?.to_owned(),
            None => String::new(),
        },
        url: provider.get("base_url")?.as_str()?.to_owned(),
        api_key: provider
            .get("experimental_bearer_token")
            .and_then(Item::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

fn claude_config(
    request: &ModelConfigPreviewRequest,
) -> Result<ModelConfigContent, ModelConfigError> {
    let raw = if request.simple.is_some() && request.config.trim().is_empty() {
        "{}"
    } else {
        &request.config
    };
    let mut doc: Value = serde_json::from_str(raw).map_err(|_| ModelConfigError::InvalidJson)?;
    let object = doc.as_object_mut().ok_or(ModelConfigError::InvalidJson)?;
    if object.get("env").is_some_and(|env| {
        !env.is_object()
            || env
                .as_object()
                .is_some_and(|values| values.values().any(|v| !v.is_string()))
    }) {
        return Err(ModelConfigError::InvalidJson);
    }
    if let Some(simple) = &request.simple {
        if claude_simple(object).is_none() {
            return Err(ModelConfigError::AdvancedRequired);
        }
        let has_model = has_simple_model(simple);
        if has_model {
            object.insert("model".into(), Value::String(simple.model.clone()));
        } else {
            object.remove("model");
        }
        let env = object
            .entry("env")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or(ModelConfigError::InvalidJson)?;
        env.insert(
            "ANTHROPIC_BASE_URL".into(),
            Value::String(simple.url.clone()),
        );
        env.insert(
            "ANTHROPIC_AUTH_TOKEN".into(),
            Value::String(simple.api_key.clone()),
        );
        // Native env settings override inherited alternative credentials/model for this home only.
        env.insert("ANTHROPIC_API_KEY".into(), Value::String(String::new()));
        env.insert(
            "CLAUDE_CODE_OAUTH_TOKEN".into(),
            Value::String(String::new()),
        );
        if has_model {
            env.insert(
                "ANTHROPIC_MODEL".into(),
                Value::String(simple.model.clone()),
            );
        } else {
            env.remove("ANTHROPIC_MODEL");
        }
    }
    let simple = claude_simple(doc.as_object().ok_or(ModelConfigError::InvalidJson)?);
    Ok(ModelConfigContent {
        config: if request.simple.is_some() {
            format!(
                "{}\n",
                serde_json::to_string_pretty(&doc).map_err(|_| ModelConfigError::InvalidJson)?
            )
        } else {
            raw.to_owned()
        },
        simple,
    })
}

fn claude_simple(object: &Map<String, Value>) -> Option<SimpleModelConfig> {
    let env = object.get("env").and_then(Value::as_object);
    let text = |key: &str| {
        env.and_then(|e| e.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    if object.contains_key("apiKeyHelper")
        || !text("ANTHROPIC_API_KEY").is_empty()
        || !text("CLAUDE_CODE_OAUTH_TOKEN").is_empty()
        || [
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ]
        .iter()
        .any(|key| !text(key).is_empty() && text(key) != "0")
    {
        return None;
    }
    let model = object
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !text("ANTHROPIC_MODEL").is_empty() && text("ANTHROPIC_MODEL") != model {
        return None;
    }
    Some(SimpleModelConfig {
        url: text("ANTHROPIC_BASE_URL"),
        api_key: text("ANTHROPIC_AUTH_TOKEN"),
        model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_endpoint_uses_the_selected_provider_without_official_fallback() {
        assert_eq!(
            model_config_endpoint(
                ToolKind::Codex,
                "model_provider='custom'\n[model_providers.custom]\nbase_url='https://example.test/v1'\n[model_providers.other]\nbase_url='https://wrong.test'"
            ),
            Some("https://example.test/v1".into())
        );
        assert_eq!(
            model_config_endpoint(ToolKind::Codex, "model='default'"),
            None
        );
        assert_eq!(
            model_config_endpoint(
                ToolKind::Claude,
                r#"{"env":{"ANTHROPIC_BASE_URL":"https://example.test"}}"#
            ),
            Some("https://example.test".into())
        );
        assert_eq!(
            model_config_endpoint(
                ToolKind::Claude,
                r#"{"env":{"ANTHROPIC_BASE_URL":"https://example.test","CLAUDE_CODE_USE_BEDROCK":"1"}}"#
            ),
            None
        );
    }

    fn input(tool: ToolKind) -> ModelConfigPreviewRequest {
        ModelConfigPreviewRequest {
            tool,
            config: String::new(),
            simple: Some(SimpleModelConfig {
                url: "http://127.0.0.1:54321/v1".into(),
                api_key: "test-'\"$`-credential".into(),
                model: "test-model".into(),
            }),
        }
    }

    #[test]
    fn native_documents_round_trip_credentials_and_preserve_advanced_settings() {
        for tool in [ToolKind::Codex, ToolKind::Claude] {
            let mut request = input(tool);
            let mut first = preview_model_config(&request).unwrap();
            assert_eq!(first.simple, request.simple);
            match tool {
                ToolKind::Codex => first
                    .config
                    .push_str("\n# preserve me\n[features]\ncustom_feature = false\n"),
                ToolKind::Claude => {
                    let mut value: Value = serde_json::from_str(&first.config).unwrap();
                    value["permissions"] = serde_json::json!({"deny":["Read(.env)"]});
                    first.config = serde_json::to_string_pretty(&value).unwrap();
                }
                ToolKind::Antigravity | ToolKind::Pi => unreachable!(),
            }
            request.config = first.config.clone();
            request.simple = None;
            assert_eq!(preview_model_config(&request).unwrap().config, first.config);
            request.simple = first.simple;
            request.simple.as_mut().unwrap().model = "changed-model".into();
            let changed = preview_model_config(&request).unwrap();
            assert!(changed.config.contains(if tool == ToolKind::Codex {
                "# preserve me"
            } else {
                "Read(.env)"
            }));
            assert_eq!(changed.simple.unwrap().model, "changed-model");
        }
    }

    #[test]
    fn empty_simple_model_leaves_the_native_tool_default() {
        for tool in [ToolKind::Codex, ToolKind::Claude] {
            let mut request = input(tool);
            let with_model = preview_model_config(&request).unwrap();
            request.config = with_model.config;
            for blank in ["", "  "] {
                request.simple.as_mut().unwrap().model = blank.into();
                let cleared = preview_model_config(&request).unwrap();
                assert!(!cleared.config.contains("test-model"));
                assert_eq!(model_config_model(tool, &cleared.config), None);
                let simple = cleared.simple.unwrap();
                assert_eq!(simple.model, "");
                assert_eq!(simple.url, "http://127.0.0.1:54321/v1");
                assert_eq!(simple.api_key, "test-'\"$`-credential");
            }
            if tool == ToolKind::Claude {
                let cleared: Value =
                    serde_json::from_str(&preview_model_config(&request).unwrap().config).unwrap();
                assert!(cleared.get("model").is_none());
                assert!(cleared["env"].get("ANTHROPIC_MODEL").is_none());
            }
        }
        let mut request = input(ToolKind::Codex);
        request.config = "model = 1\n".into();
        request.simple.as_mut().unwrap().model = String::new();
        assert_eq!(
            preview_model_config(&request).unwrap_err(),
            ModelConfigError::AdvancedRequired
        );
    }

    #[test]
    fn inline_native_tables_are_editable_and_empty_advanced_json_is_rejected() {
        let mut request = input(ToolKind::Codex);
        request.config = "model = 'old'\nmodel_provider = 'vibe_keeper'\nmodel_providers = { vibe_keeper = { base_url = 'http://localhost', name = 'old', wire_api = 'responses', request_max_retries = 2 } }\n".into();
        let converted = preview_model_config(&request).unwrap();
        assert_eq!(converted.simple, request.simple);
        assert!(converted.config.contains("request_max_retries = 2"));
        assert_eq!(
            preview_model_config(&ModelConfigPreviewRequest {
                tool: ToolKind::Claude,
                config: String::new(),
                simple: None
            })
            .unwrap_err(),
            ModelConfigError::InvalidJson
        );
    }

    #[test]
    fn invalid_private_content_and_custom_auth_fail_without_echoing_secrets() {
        for (tool, config) in [
            (ToolKind::Codex, "key = secret invalid"),
            (ToolKind::Claude, "{secret invalid}"),
            (ToolKind::Claude, "[]"),
        ] {
            let request = ModelConfigPreviewRequest {
                tool,
                config: config.into(),
                simple: None,
            };
            let error = preview_model_config(&request).unwrap_err();
            assert!(!format!("{error:?} {error}").contains("secret"));
        }
        let mut request = input(ToolKind::Claude);
        request.config = r#"{"apiKeyHelper":"private-command","model":"model"}"#.into();
        assert_eq!(
            preview_model_config(&request).unwrap_err(),
            ModelConfigError::AdvancedRequired
        );
        request.simple = None;
        assert!(preview_model_config(&request).unwrap().simple.is_none());
        for url in [
            "file:///tmp/model",
            "https://user:key@example.com",
            "https://example.com/#key",
            "https://exa mple.com",
        ] {
            let mut request = input(ToolKind::Codex);
            request.simple.as_mut().unwrap().url = url.into();
            assert!(preview_model_config(&request).is_err());
        }
        let mut request = input(ToolKind::Codex);
        request.config = "x".repeat(MAX_MODEL_CONFIG_BYTES + 1);
        assert_eq!(
            preview_model_config(&request).unwrap_err(),
            ModelConfigError::InvalidText
        );
    }
}
