//! Keyless, version-scoped native transport settings. This does not attest model capabilities.
use crate::CodexRoutingCatalog;
use serde_json::{Value, json};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
};
use toml_edit::{InlineTable, Value as Toml};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("managed native routing configuration is incompatible")]
pub struct CodexRoutingConfigError;

#[derive(Clone)]
pub struct CodexRoutingConfig {
    provider: String,
    model: String,
    settings: Value,
    catalog: Option<CodexRoutingCatalog>,
}
impl std::fmt::Debug for CodexRoutingConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexRoutingConfig([REDACTED])")
    }
}

impl CodexRoutingConfig {
    /// # Errors
    /// Only the measured native version and an exact nonzero IPv4 loopback gateway are accepted.
    pub fn new(
        version: &str,
        model: &str,
        gateway: SocketAddr,
        operation: Uuid,
    ) -> Result<Self, CodexRoutingConfigError> {
        if version != crate::CODEX_ROUTING_VERSION
            || operation.is_nil()
            || gateway.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST)
            || gateway.port() == 0
            || model.trim().is_empty()
            || model.len() > 160
            || model.chars().any(char::is_control)
        {
            return Err(CodexRoutingConfigError);
        }
        let provider = format!("vk_routing_{}", operation.simple());
        let settings = json!({
            "model":model,"model_provider":provider,
            "model_providers":{&provider:{"name":"Vibe Keeper local routing","base_url":format!("http://{gateway}/v1"),
                "wire_api":"responses","env_key":"VK_ROUTING_LOCAL_TOKEN","requires_openai_auth":false,
                "request_max_retries":0,"stream_max_retries":0,"supports_websockets":false}},
            "web_search":"disabled","check_for_update_on_startup":false,
            "features":{"plugins":false,"recommended_plugins":false,"hooks":false,"apps":false,"multi_agent":false},
            "analytics":{"enabled":false},"otel":{"exporter":"none","trace_exporter":"none","metrics_exporter":"none"}
        });
        Ok(Self {
            provider,
            model: model.to_owned(),
            settings,
            catalog: None,
        })
    }
    /// Attaches an already compiled, version-matched private catalog to this native transport.
    /// # Errors
    /// The alias must match, and the path must be absolute UTF-8 without control characters.
    pub fn with_catalog(
        mut self,
        catalog: CodexRoutingCatalog,
        path: &Path,
    ) -> Result<Self, CodexRoutingConfigError> {
        let path_text = path.to_str().ok_or(CodexRoutingConfigError)?;
        if catalog.model() != self.model
            || !path.is_absolute()
            || path_text.chars().any(char::is_control)
        {
            return Err(CodexRoutingConfigError);
        }
        self.settings["model_catalog_json"] = json!(path_text);
        self.settings["model_context_window"] = json!(catalog.context_window());
        self.settings["model_auto_compact_token_limit"] = json!(catalog.compact_limit());
        self.settings["model_auto_compact_token_limit_scope"] = json!("total");
        self.settings["model_reasoning_effort"] = json!(catalog.default_effort());
        self.settings["plan_mode_reasoning_effort"] = json!(catalog.default_effort());
        self.settings["model_reasoning_summary"] = json!("none");
        self.catalog = Some(catalog);
        Ok(self)
    }
    #[must_use]
    pub fn catalog(&self) -> Option<&CodexRoutingCatalog> {
        self.catalog.as_ref()
    }
    #[must_use]
    pub fn provider(&self) -> &str {
        &self.provider
    }
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }
    /// Records an explicit user's directory trust in the immutable, private launch configuration.
    /// # Errors
    /// Rejects unbounded/non-absolute directory values; the caller must first canonicalize it.
    pub fn with_trusted_directory(
        mut self,
        directory: &std::path::Path,
    ) -> Result<Self, CodexRoutingConfigError> {
        let path = directory.to_str().ok_or(CodexRoutingConfigError)?;
        if !directory.is_absolute() || path.len() > 8192 || path.chars().any(char::is_control) {
            return Err(CodexRoutingConfigError);
        }
        self.settings["projects"] = json!({ path: {"trust_level":"trusted"} });
        Ok(self)
    }

    /// # Panics
    /// Panics if the internally constructed settings cease to be a JSON object.
    #[must_use]
    pub fn cli_overrides(&self) -> Vec<String> {
        self.settings
            .as_object()
            .expect("constructed settings")
            .iter()
            .map(|(key, value)| format!("{key}={}", toml(value)))
            .collect()
    }
    #[must_use]
    pub fn render(&self) -> String {
        self.cli_overrides().join("\n") + "\n"
    }

    /// Validates native config/read output, not a caller's declaration of effective settings.
    /// # Errors
    /// Any transport/authentication mismatch or unknown nonempty provider behavior fails closed.
    pub fn validate_effective(&self, config: &Value) -> Result<(), CodexRoutingConfigError> {
        if let Some(expected) = self.settings.get("projects")
            && config.get("projects") != Some(expected)
        {
            return Err(CodexRoutingConfigError);
        }
        if self.catalog.is_some() {
            for key in [
                "model_catalog_json",
                "model_context_window",
                "model_auto_compact_token_limit",
                "model_auto_compact_token_limit_scope",
                "model_reasoning_effort",
                "plan_mode_reasoning_effort",
                "model_reasoning_summary",
            ] {
                if config.get(key) != self.settings.get(key) {
                    return Err(CodexRoutingConfigError);
                }
            }
            for key in ["service_tier", "model_verbosity", "model_instructions_file"] {
                if config.get(key).is_some_and(|value| !value.is_null()) {
                    return Err(CodexRoutingConfigError);
                }
            }
        }
        for key in [
            "model",
            "model_provider",
            "web_search",
            "check_for_update_on_startup",
        ] {
            if config.get(key) != self.settings.get(key) {
                return Err(CodexRoutingConfigError);
            }
        }
        if config["analytics"]["enabled"] != false {
            return Err(CodexRoutingConfigError);
        }
        for key in ["exporter", "trace_exporter", "metrics_exporter"] {
            if config["otel"][key] != "none" {
                return Err(CodexRoutingConfigError);
            }
        }
        for key in [
            "plugins",
            "recommended_plugins",
            "hooks",
            "apps",
            "multi_agent",
        ] {
            if config["features"][key] != false {
                return Err(CodexRoutingConfigError);
            }
        }
        let selected = config["model_providers"][&self.provider]
            .as_object()
            .ok_or(CodexRoutingConfigError)?;
        let expected = self.settings["model_providers"][&self.provider]
            .as_object()
            .ok_or(CodexRoutingConfigError)?;
        if expected
            .iter()
            .any(|(key, value)| selected.get(key) != Some(value))
        {
            return Err(CodexRoutingConfigError);
        }
        for (key, value) in selected {
            if expected.contains_key(key)
                || value.is_null()
                || (key == "supports_standalone_web_search" && value == false)
                || (["query_params", "http_headers", "env_http_headers"].contains(&key.as_str())
                    && value.as_object().is_some_and(serde_json::Map::is_empty))
            {
                continue;
            }
            return Err(CodexRoutingConfigError);
        }
        Ok(())
    }

    /// # Errors
    /// Managed calls cannot replace their transport source or introduce unchecked native history.
    pub fn validate_params(
        &self,
        params: &Value,
        cwd: &str,
        resume: bool,
    ) -> Result<(), CodexRoutingConfigError> {
        let object = params.as_object().ok_or(CodexRoutingConfigError)?;
        if let Some(catalog) = &self.catalog {
            catalog
                .validate_params(params)
                .map_err(|_| CodexRoutingConfigError)?;
        }
        for (key, expected) in [
            ("model", self.model.as_str()),
            ("modelProvider", self.provider.as_str()),
            ("cwd", cwd),
        ] {
            if object
                .get(key)
                .is_some_and(|value| !value.is_null() && value.as_str() != Some(expected))
            {
                return Err(CodexRoutingConfigError);
            }
        }
        for key in ["config", "profile", "model_provider", "model_providers"] {
            if object.get(key).is_some_and(|value| {
                !(value.is_null()
                    || key == "config" && value.as_object().is_some_and(serde_json::Map::is_empty))
            }) {
                return Err(CodexRoutingConfigError);
            }
        }
        if let Some(mode) = object
            .get("collaborationMode")
            .filter(|value| !value.is_null())
        {
            let mode = mode.as_object().ok_or(CodexRoutingConfigError)?;
            let settings = mode
                .get("settings")
                .and_then(Value::as_object)
                .ok_or(CodexRoutingConfigError)?;
            if mode.len() != 2
                || mode.get("mode") != Some(&json!("default"))
                || settings.len() != 3
                || settings.get("model") != Some(&json!(self.model))
                || settings.get("developer_instructions").is_none_or(|value| {
                    !value.is_null()
                        && value
                            .as_str()
                            .is_none_or(|text| text.len() > 64 * 1024 || text.contains('\0'))
                })
                || !settings.contains_key("reasoning_effort")
            {
                return Err(CodexRoutingConfigError);
            }
            let effort = &settings["reasoning_effort"];
            if object
                .get("effort")
                .is_some_and(|outer| !outer.is_null() && outer != effort)
            {
                return Err(CodexRoutingConfigError);
            }
            self.catalog
                .as_ref()
                .ok_or(CodexRoutingConfigError)?
                .validate_params(&json!({"effort":effort}))
                .map_err(|_| CodexRoutingConfigError)?;
        }
        if resume
            && ["path", "history"]
                .iter()
                .any(|key| object.get(*key).is_some_and(|value| !value.is_null()))
        {
            return Err(CodexRoutingConfigError);
        }
        Ok(())
    }
}

fn toml(value: &Value) -> Toml {
    match value {
        Value::String(value) => Toml::from(value.as_str()),
        Value::Bool(value) => Toml::from(*value),
        Value::Number(value) => {
            Toml::from(value.as_i64().expect("fixed integer transport setting"))
        }
        Value::Object(object) => {
            let mut table = InlineTable::new();
            for (key, value) in object {
                table.insert(key, toml(value));
            }
            Toml::InlineTable(table)
        }
        _ => unreachable!("only fixed native transport settings are rendered"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config() -> CodexRoutingConfig {
        CodexRoutingConfig::new(
            crate::CODEX_ROUTING_VERSION,
            "synthetic\"model",
            "127.0.0.1:2345".parse().unwrap(),
            Uuid::new_v4(),
        )
        .unwrap()
    }
    #[test]
    fn explicit_directory_trust_is_keyless_exact_and_checked_in_effective_config() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().canonicalize().unwrap();
        let c = config().with_trusted_directory(&directory).unwrap();
        let file = c.render().parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(
            file["projects"][directory.to_str().unwrap()]["trust_level"].as_str(),
            Some("trusted")
        );
        c.validate_effective(&c.settings).unwrap();
        let mut changed = c.settings.clone();
        changed["projects"] = json!({});
        assert!(c.validate_effective(&changed).is_err());
        assert!(
            config()
                .with_trusted_directory(std::path::Path::new("relative"))
                .is_err()
        );
    }

    #[test]
    fn keyless_file_and_cli_settings_are_identical_and_escaped() {
        let config = config();
        let raw = config.render();
        let file = raw.parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(file["model"].as_str(), Some(config.model()));
        assert_eq!(
            file["model_providers"][config.provider()]["env_key"].as_str(),
            Some("VK_ROUTING_LOCAL_TOKEN")
        );
        assert!(!raw.contains("experimental_bearer_token"));
        assert!(!format!("{config:?}").contains(config.provider()));
        config.validate_effective(&config.settings).unwrap();
    }
    #[test]
    fn wrong_version_endpoint_and_model_are_rejected() {
        for endpoint in ["0.0.0.0:1", "127.0.0.2:1", "[::1]:1", "127.0.0.1:0"] {
            assert!(
                CodexRoutingConfig::new(
                    crate::CODEX_ROUTING_VERSION,
                    "model",
                    endpoint.parse().unwrap(),
                    Uuid::new_v4()
                )
                .is_err()
            );
        }
        assert!(
            CodexRoutingConfig::new(
                "0.165.1",
                "model",
                "127.0.0.1:1".parse().unwrap(),
                Uuid::new_v4()
            )
            .is_err()
        );
    }
    #[test]
    fn effective_credentials_headers_extra_behavior_and_disabled_features_are_checked() {
        let config = config();
        for (key, value) in [
            ("base_url", json!("http://127.0.0.1:1")),
            ("auth", json!({"command":"synthetic"})),
            ("env_http_headers", json!({"synthetic":"SYNTHETIC_SECRET"})),
            ("experimental_bearer_token", json!("synthetic-key")),
            ("model_catalog_url", json!("http://127.0.0.1:1/models")),
            ("supports_websockets", json!(true)),
            ("request_max_retries", json!(1)),
        ] {
            let mut changed = config.settings.clone();
            changed["model_providers"][config.provider()][key] = value;
            assert!(config.validate_effective(&changed).is_err());
        }
        let mut changed = config.settings.clone();
        changed["features"]["hooks"] = json!(true);
        assert!(config.validate_effective(&changed).is_err());
    }
    #[test]
    fn managed_native_parameters_cannot_escape_provider_model_or_history() {
        let config = config();
        let cwd = "/synthetic";
        config
            .validate_params(
                &json!({"cwd":cwd,"model":config.model(),"modelProvider":config.provider()}),
                cwd,
                false,
            )
            .unwrap();
        for (key, value) in [
            ("model", json!("other")),
            ("modelProvider", json!("other")),
            ("cwd", json!("/other")),
            ("config", json!({"model":"other"})),
            ("collaborationMode", json!({})),
            ("path", json!("/synthetic")),
            ("history", json!([])),
        ] {
            assert!(
                config
                    .validate_params(&json!({key:value}), cwd, true)
                    .is_err()
            );
        }
    }

    #[test]
    fn catalog_settings_must_survive_effective_configuration_without_project_overrides() {
        let model = "vk-routing-synthetic";
        let catalog = CodexRoutingCatalog::compile(
            crate::CODEX_ROUTING_VERSION,
            model,
            vec![crate::CodexModelProfile {
                source: crate::CodexCatalogSource {
                    route: 1,
                    config: 1,
                    revision: 1,
                    model: "synthetic".to_owned(),
                },
                client_version: crate::CODEX_ROUTING_VERSION.to_owned(),
                instructions: "Synthetic shared agent contract".to_owned(),
                context_window: 64_000,
                output_truncation_bytes: 4096,
                images: false,
                parallel_tools: false,
                function_tools: true,
                reasoning_efforts: None,
            }],
        )
        .unwrap();
        let mut config = config();
        config.model = model.to_owned();
        config.settings["model"] = json!(model);
        let config = config
            .with_catalog(
                catalog,
                &std::env::temp_dir().join("synthetic-catalog.json"),
            )
            .unwrap();
        let defaults = json!({"config":{},"serviceTier":"default","effort":"none","collaborationMode":{"mode":"default","settings":{"model":model,"reasoning_effort":"none","developer_instructions":null}}});
        config
            .validate_params(&defaults, "/synthetic", false)
            .unwrap();
        for patch in [
            json!({"mode":"plan","settings":{"model":model,"reasoning_effort":"none","developer_instructions":null}}),
            json!({"mode":"default","settings":{"model":"other","reasoning_effort":"none","developer_instructions":null}}),
            json!({"mode":"default","settings":{"model":model,"reasoning_effort":"high","developer_instructions":null}}),
            json!({"mode":"default","settings":{"model":model,"reasoning_effort":"none","developer_instructions":true}}),
            json!({"mode":"default","settings":{"model":model,"reasoning_effort":"none","developer_instructions":"x".repeat(65537)}}),
            json!({"mode":"default","settings":{"model":model,"reasoning_effort":"none","developer_instructions":null,"extension":true}}),
        ] {
            let mut changed = defaults.clone();
            changed["collaborationMode"] = patch;
            assert!(
                config
                    .validate_params(&changed, "/synthetic", false)
                    .is_err()
            );
        }
        let mut explicit = defaults.clone();
        explicit["collaborationMode"]["settings"]["developer_instructions"] =
            json!("Synthetic explicit turn instructions");
        config
            .validate_params(&explicit, "/synthetic", false)
            .unwrap();
        config.validate_effective(&config.settings).unwrap();
        for (key, value) in [
            ("model_catalog_json", json!("/other/catalog.json")),
            ("model_context_window", json!(128_000)),
            ("model_auto_compact_token_limit", json!(100_000)),
            ("model_auto_compact_token_limit_scope", json!("input")),
            ("model_reasoning_effort", json!("high")),
            ("plan_mode_reasoning_effort", json!("high")),
            ("model_reasoning_summary", json!("auto")),
            ("service_tier", json!("fast")),
            ("model_verbosity", json!("high")),
            ("model_instructions_file", json!("/other/instructions.md")),
        ] {
            let mut changed = config.settings.clone();
            changed[key] = value;
            assert!(config.validate_effective(&changed).is_err(), "{key}");
        }
        assert!(
            config
                .validate_params(&json!({"effort":"high"}), "/synthetic", false)
                .is_err()
        );
        assert!(
            config
                .clone()
                .with_catalog(
                    config.catalog().unwrap().clone(),
                    Path::new("relative.json")
                )
                .is_err()
        );
    }
}
