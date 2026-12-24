//! ADR0395: saved pi model configurations. The stored text is one pi provider object; a launch
//! registers it through a private extension, so the user's pi directory is never changed.
use super::model_config::ModelConfigError;
use serde_json::{Map, Value, json};
use vibe_protocol::{ModelConfigContent, ModelConfigPreviewRequest, SimpleModelConfig};

/// Provider name a saved configuration registers for its launch.
pub const PI_MODEL_PROVIDER: &str = "vibe-keeper";
/// The API used by the simple form (most third-party gateways speak it).
const SIMPLE_API: &str = "openai-completions";
const KNOWN_KEYS: [&str; 7] = [
    "api",
    "baseUrl",
    "apiKey",
    "model",
    "models",
    "headers",
    "authHeader",
];

fn api_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn model_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 160 && !value.chars().any(char::is_control)
}

/// Checks the provider object; unknown keys are rejected so nothing is silently dropped.
fn validate(object: &Map<String, Value>) -> Result<(), ModelConfigError> {
    let invalid = ModelConfigError::InvalidJson;
    if object.keys().any(|key| !KNOWN_KEYS.contains(&key.as_str())) {
        return Err(invalid);
    }
    let text = |key: &str| {
        object
            .get(key)
            .map(|v| v.as_str().ok_or(invalid))
            .transpose()
    };
    if text("api")?.is_some_and(|api| !api_name(api))
        || text("apiKey")?.is_some_and(|key| key.len() > 8192 || key.chars().any(char::is_control))
        || text("model")?.is_some_and(|model| !model_id(model))
    {
        return Err(invalid);
    }
    if let Some(url) = text("baseUrl")? {
        let parsed = url::Url::parse(url).map_err(|_| invalid)?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(invalid);
        }
    }
    if object
        .get("authHeader")
        .is_some_and(|value| !value.is_boolean())
        || object.get("headers").is_some_and(|headers| {
            headers
                .as_object()
                .is_none_or(|map| map.values().any(|v| !v.is_string()))
        })
    {
        return Err(invalid);
    }
    if let Some(models) = object.get("models") {
        let models = models.as_array().ok_or(invalid)?;
        if models.len() > 64
            || models.iter().any(|model| {
                model
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| !model_id(id))
            })
        {
            return Err(invalid);
        }
    }
    Ok(())
}

/// The simple form can represent only `{api: openai-completions, baseUrl, apiKey, model}`.
fn simple(object: &Map<String, Value>) -> Option<SimpleModelConfig> {
    if object.is_empty() {
        return Some(SimpleModelConfig::default());
    }
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    let model = text("model").unwrap_or_default();
    let single_model = object.get("models").is_none_or(|models| {
        models.as_array().is_some_and(|models| {
            models.len() == 1
                && models[0].as_object().is_some_and(|entry| {
                    entry.len() == 1 && entry.get("id").and_then(Value::as_str) == Some(model)
                })
        })
    });
    (text("api").is_none_or(|api| api == SIMPLE_API)
        && !object.contains_key("headers")
        && !object.contains_key("authHeader")
        && single_model)
        .then(|| SimpleModelConfig {
            url: text("baseUrl").unwrap_or_default().to_owned(),
            api_key: text("apiKey").unwrap_or_default().to_owned(),
            model: model.to_owned(),
        })
}

pub(crate) fn pi_config(
    request: &ModelConfigPreviewRequest,
) -> Result<ModelConfigContent, ModelConfigError> {
    let raw = if request.config.trim().is_empty() {
        "{}"
    } else {
        &request.config
    };
    let mut doc: Value = serde_json::from_str(raw).map_err(|_| ModelConfigError::InvalidJson)?;
    let object = doc.as_object_mut().ok_or(ModelConfigError::InvalidJson)?;
    validate(object)?;
    if let Some(form) = &request.simple {
        if simple(object).is_none() {
            return Err(ModelConfigError::AdvancedRequired);
        }
        // pi has no default model for a custom provider, so the simple form needs one.
        if !model_id(&form.model) {
            return Err(ModelConfigError::InvalidSimple);
        }
        object.insert("api".into(), SIMPLE_API.into());
        object.insert("baseUrl".into(), form.url.clone().into());
        object.insert("apiKey".into(), form.api_key.clone().into());
        object.insert("model".into(), form.model.clone().into());
        object.insert("models".into(), json!([{ "id": form.model }]));
        validate(object)?;
    }
    let projected = simple(object);
    Ok(ModelConfigContent {
        config: if request.simple.is_some() {
            format!(
                "{}\n",
                serde_json::to_string_pretty(&doc).map_err(|_| ModelConfigError::InvalidJson)?
            )
        } else {
            raw.to_owned()
        },
        simple: projected,
    })
}

pub(crate) fn pi_model(config: &str) -> Option<String> {
    let doc: Value = serde_json::from_str(config).ok()?;
    doc.get("model")
        .and_then(Value::as_str)
        .or_else(|| doc.get("models")?.get(0)?.get("id")?.as_str())
        .map(str::to_owned)
}

pub(crate) fn pi_endpoint(config: &str) -> Option<String> {
    let doc: Value = serde_json::from_str(config).ok()?;
    doc.get("baseUrl")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// The private extension and the model to select for one launch of a saved configuration.
///
/// # Errors
/// Returns the validation error of an invalid stored configuration, or `InvalidSimple` when no
/// model can be selected.
pub fn pi_model_config_launch(config: &str) -> Result<(String, String), ModelConfigError> {
    let doc: Value = serde_json::from_str(config).map_err(|_| ModelConfigError::InvalidJson)?;
    let object = doc.as_object().ok_or(ModelConfigError::InvalidJson)?;
    validate(object)?;
    let model = pi_model(config).ok_or(ModelConfigError::InvalidSimple)?;
    let ids: Vec<Value> = match object.get("models").and_then(Value::as_array) {
        Some(models) => models.clone(),
        None => vec![json!({ "id": model })],
    };
    // pi requires these model fields; user-supplied values take precedence.
    let models: Vec<Value> = ids
        .into_iter()
        .map(|entry| {
            let id = entry["id"].as_str().unwrap_or_default().to_owned();
            let mut full = json!({
                "id": id, "name": id, "reasoning": false, "input": ["text"],
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                "contextWindow": 128_000, "maxTokens": 16_384,
            });
            if let (Some(full), Some(entry)) = (full.as_object_mut(), entry.as_object()) {
                full.extend(entry.clone());
            }
            full
        })
        .collect();
    let mut provider = Map::new();
    provider.insert(
        "api".into(),
        object
            .get("api")
            .cloned()
            .unwrap_or_else(|| SIMPLE_API.into()),
    );
    for key in ["baseUrl", "apiKey", "headers", "authHeader"] {
        if let Some(value) = object.get(key) {
            provider.insert(key.into(), value.clone());
        }
    }
    provider.insert("models".into(), Value::Array(models));
    let source = format!(
        "// Generated by Vibe Keeper (ADR0395). Registers one saved model configuration for this pi launch only.\n\
         export default function vibeKeeperModel(pi: any) {{\n  pi.registerProvider({}, {});\n}}\n",
        serde_json::to_string(PI_MODEL_PROVIDER).map_err(|_| ModelConfigError::InvalidJson)?,
        serde_json::to_string(&provider).map_err(|_| ModelConfigError::InvalidJson)?,
    );
    Ok((source, model))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_protocol::ToolKind;

    fn request(config: &str, simple: Option<(&str, &str, &str)>) -> ModelConfigPreviewRequest {
        ModelConfigPreviewRequest {
            tool: ToolKind::Pi,
            config: config.to_owned(),
            simple: simple.map(|(url, api_key, model)| SimpleModelConfig {
                url: url.into(),
                api_key: api_key.into(),
                model: model.into(),
            }),
        }
    }

    #[test]
    fn simple_form_writes_one_openai_compatible_provider_and_needs_a_model() {
        let content =
            pi_config(&request("", Some(("https://gw.example/v1", "sk-1", "m-1")))).unwrap();
        let doc: Value = serde_json::from_str(&content.config).unwrap();
        assert_eq!(doc["api"], "openai-completions");
        assert_eq!(doc["baseUrl"], "https://gw.example/v1");
        assert_eq!(doc["models"], json!([{"id": "m-1"}]));
        assert_eq!(content.simple.unwrap().model, "m-1");
        assert_eq!(
            pi_config(&request("", Some(("https://gw.example/v1", "sk-1", " ")))).unwrap_err(),
            ModelConfigError::InvalidSimple
        );
        assert_eq!(pi_model(&content.config).as_deref(), Some("m-1"));
        assert_eq!(
            pi_endpoint(&content.config).as_deref(),
            Some("https://gw.example/v1")
        );
    }

    #[test]
    fn advanced_configs_are_validated_and_only_simple_shapes_project_to_the_form() {
        let advanced = r#"{"api":"anthropic-messages","baseUrl":"https://a.example","apiKey":"k","models":[{"id":"x","reasoning":true},{"id":"y"}]}"#;
        let content = pi_config(&request(advanced, None)).unwrap();
        assert_eq!(content.config, advanced, "advanced text is kept verbatim");
        assert!(content.simple.is_none());
        assert_eq!(
            pi_config(&request(advanced, Some(("https://a.example", "k", "x")))).unwrap_err(),
            ModelConfigError::AdvancedRequired
        );
        for invalid in [
            "[]",
            r#"{"unknown":1}"#,
            r#"{"api":"Bad API"}"#,
            r#"{"baseUrl":"ftp://x"}"#,
            r#"{"models":[{"name":"no id"}]}"#,
            r#"{"headers":{"a":1}}"#,
        ] {
            assert_eq!(
                pi_config(&request(invalid, None)).unwrap_err(),
                ModelConfigError::InvalidJson,
                "{invalid}"
            );
        }
    }

    #[test]
    fn launch_extension_registers_the_provider_with_full_model_entries() {
        let (source, model) = pi_model_config_launch(
            r#"{"api":"anthropic-messages","baseUrl":"https://a.example","apiKey":"k","models":[{"id":"x","reasoning":true},{"id":"y"}]}"#,
        )
        .unwrap();
        assert_eq!(model, "x");
        assert!(source.starts_with("// Generated by Vibe Keeper"));
        let json = source
            .split_once(r#"pi.registerProvider("vibe-keeper", "#)
            .unwrap()
            .1
            .trim_end()
            .trim_end_matches('}')
            .trim_end()
            .trim_end_matches(");");
        let provider: Value = serde_json::from_str(json).unwrap();
        assert_eq!(provider["api"], "anthropic-messages");
        assert_eq!(provider["models"][0]["reasoning"], true);
        assert_eq!(provider["models"][1]["name"], "y");
        assert_eq!(provider["models"][1]["contextWindow"], 128_000);
        assert_eq!(
            pi_model_config_launch("{}").unwrap_err(),
            ModelConfigError::InvalidSimple
        );
    }
}
