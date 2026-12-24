//! ADR0404: saved agy model configurations. The stored text is `{"settings", "env"}`; a launch
//! passes `settings` through `--settings` and `env` through a private launcher script.
use crate::model_config::ModelConfigError;
use serde_json::{Map, Value};
use vibe_protocol::{ModelConfigContent, ModelConfigPreviewRequest, SimpleModelConfig};

const API_KEY: &str = "GEMINI_API_KEY";
const BASE_URL: &str = "GOOGLE_GEMINI_BASE_URL";
const PROVIDER: &str = "gemini";
const MAX_SETTINGS: usize = 64;

fn invalid() -> ModelConfigError {
    ModelConfigError::InvalidJson
}

fn plain_text(value: &str, limit: usize) -> bool {
    value.len() <= limit && !value.chars().any(char::is_control)
}

/// Checks the document; unknown top-level keys and environment names are rejected.
fn validate(object: &Map<String, Value>) -> Result<(), ModelConfigError> {
    if object.keys().any(|key| key != "settings" && key != "env") {
        return Err(invalid());
    }
    let settings = match object.get("settings") {
        Some(value) => value.as_object().ok_or_else(invalid)?,
        None => &Map::new(),
    };
    if settings.len() > MAX_SETTINGS
        || settings.contains_key("hooks")
        || settings
            .keys()
            .any(|key| key.is_empty() || !plain_text(key, 128))
    {
        return Err(invalid());
    }
    if settings.get("model").is_some_and(|model| {
        model
            .as_str()
            .is_none_or(|m| m.trim().is_empty() || !plain_text(m, 160))
    }) {
        return Err(invalid());
    }
    let env = match object.get("env") {
        Some(value) => value.as_object().ok_or_else(invalid)?,
        None => &Map::new(),
    };
    for (key, value) in env {
        let text = value.as_str().ok_or_else(invalid)?;
        match key.as_str() {
            API_KEY if plain_text(text, 8192) => {}
            BASE_URL if plain_text(text, 4096) => {
                let url = url::Url::parse(text).map_err(|_| invalid())?;
                if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
    }
    if env.contains_key(API_KEY) && settings.get("modelProvider") != Some(&Value::from(PROVIDER)) {
        return Err(invalid());
    }
    Ok(())
}

/// The simple form covers `settings` with only `modelProvider: gemini` and `model`.
fn simple(object: &Map<String, Value>) -> Option<SimpleModelConfig> {
    let empty = Map::new();
    let settings = object
        .get("settings")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let env = object
        .get("env")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let text = |map: &Map<String, Value>, key: &str| {
        map.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    settings
        .iter()
        .all(|(key, value)| key == "model" || (key == "modelProvider" && value == PROVIDER))
        .then(|| SimpleModelConfig {
            url: text(env, BASE_URL),
            api_key: text(env, API_KEY),
            model: text(settings, "model"),
        })
}

pub(crate) fn agy_config(
    request: &ModelConfigPreviewRequest,
) -> Result<ModelConfigContent, ModelConfigError> {
    let raw = if request.config.trim().is_empty() {
        "{}"
    } else {
        &request.config
    };
    let mut doc: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
    let object = doc.as_object_mut().ok_or_else(invalid)?;
    validate(object)?;
    if let Some(form) = &request.simple {
        if simple(object).is_none() {
            return Err(ModelConfigError::AdvancedRequired);
        }
        if form.api_key.trim().is_empty() {
            return Err(ModelConfigError::InvalidSimple);
        }
        let settings = object
            .entry("settings")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(invalid)?;
        settings.insert("modelProvider".into(), PROVIDER.into());
        if form.model.trim().is_empty() {
            settings.remove("model");
        } else {
            settings.insert("model".into(), form.model.clone().into());
        }
        let env = object
            .entry("env")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(invalid)?;
        env.insert(API_KEY.into(), form.api_key.clone().into());
        env.insert(BASE_URL.into(), form.url.clone().into());
        validate(object)?;
    }
    let projected = simple(object);
    Ok(ModelConfigContent {
        config: if request.simple.is_some() {
            format!(
                "{}\n",
                serde_json::to_string_pretty(&doc).map_err(|_| invalid())?
            )
        } else {
            raw.to_owned()
        },
        simple: projected,
    })
}

pub(crate) fn agy_model(config: &str) -> Option<String> {
    let doc: Value = serde_json::from_str(config).ok()?;
    doc.get("settings")?
        .get("model")?
        .as_str()
        .map(str::to_owned)
}

pub(crate) fn agy_endpoint(config: &str) -> Option<String> {
    let doc: Value = serde_json::from_str(config).ok()?;
    doc.get("env")?.get(BASE_URL)?.as_str().map(str::to_owned)
}

/// The `--settings` object and the environment for one launch of a saved configuration.
///
/// # Errors
/// The validation error of an invalid stored configuration, or `InvalidSimple` without a key.
pub fn agy_model_config_launch(
    config: &str,
) -> Result<(Value, Vec<(String, String)>), ModelConfigError> {
    let doc: Value = serde_json::from_str(config).map_err(|_| invalid())?;
    let object = doc.as_object().ok_or_else(invalid)?;
    validate(object)?;
    let env: Vec<(String, String)> = object
        .get("env")
        .and_then(Value::as_object)
        .map(|env| {
            env.iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    if !env
        .iter()
        .any(|(key, value)| key == API_KEY && !value.trim().is_empty())
    {
        return Err(ModelConfigError::InvalidSimple);
    }
    let settings = object
        .get("settings")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    Ok((settings, env))
}
