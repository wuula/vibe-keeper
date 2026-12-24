//! Local model configuration editing and credential-free launch selections.
use crate::{Revision, ToolKind};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

pub const MAX_MODEL_CONFIG_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelConfigMode {
    Simple,
    Advanced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelConfigSummary {
    pub config_id: Uuid,
    pub revision: Revision,
    pub name: String,
    pub tool: ToolKind,
    pub model: Option<String>,
    pub mode: ModelConfigMode,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelConfigList {
    pub configs: Vec<ModelConfigSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelConfigSelection {
    pub config_id: Uuid,
    pub revision: Revision,
}

/// Configuration used to open this native home, independent of later source edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum ConversationLaunchConfig {
    LocalDefault,
    Saved {
        config_id: Uuid,
        revision: Revision,
        name: String,
    },
}

/// Difference in the associated main file; never proof of the running tool's effective config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationConfigFileState {
    Unchanged,
    Changed,
    Unavailable,
}

/// Configuration generation permanently associated with one native session identity.
/// This is display provenance, not proof that the running tool reloaded the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum ConversationSessionConfig {
    Launch,
    External { switched_after_creation: bool },
    Unavailable,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SimpleModelConfig {
    pub url: String,
    pub api_key: String,
    pub model: String,
}

impl fmt::Debug for SimpleModelConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SimpleModelConfig([REDACTED])")
    }
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelConfigPreviewRequest {
    pub tool: ToolKind,
    pub config: String,
    #[serde(default)]
    pub simple: Option<SimpleModelConfig>,
}

impl fmt::Debug for ModelConfigPreviewRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelConfigPreviewRequest")
            .field("tool", &self.tool)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelConfigContent {
    pub config: String,
    pub simple: Option<SimpleModelConfig>,
}

impl fmt::Debug for ModelConfigContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ModelConfigContent([REDACTED])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelConfigDetail {
    pub summary: ModelConfigSummary,
    pub content: ModelConfigContent,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelConfigReadRequest {
    pub config_id: Uuid,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelConfigSaveRequest {
    pub config_id: Uuid,
    pub expected_revision: Option<Revision>,
    pub name: String,
    pub mode: ModelConfigMode,
    pub content: ModelConfigPreviewRequest,
}

impl fmt::Debug for ModelConfigSaveRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelConfigSaveRequest")
            .field("config_id", &self.config_id)
            .field("expected_revision", &self.expected_revision)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelConfigRemoveRequest {
    pub config_id: Uuid,
    pub expected_revision: Revision,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiagnosticNetwork {
    Direct {},
    Proxy { url: String },
}

impl fmt::Debug for DiagnosticNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Direct {} => "Direct",
            Self::Proxy { .. } => "Proxy([REDACTED])",
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelConfigDiagnosticRequest {
    pub config_id: Uuid,
    pub expected_revision: Revision,
    pub network: DiagnosticNetwork,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionDiagnosticState {
    Reachable,
    Timeout,
    ConnectionFailed,
    TlsFailed,
    RequestFailed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelConfigDiagnosticResult {
    pub config_id: Uuid,
    pub revision: Revision,
    pub proxy_used: bool,
    pub state: ConnectionDiagnosticState,
    pub http_status: Option<u16>,
    pub elapsed_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_reject_arbitrary_targets_and_redact_proxy_debug() {
        let network = DiagnosticNetwork::Proxy {
            url: "http://private-proxy.test:8080".into(),
        };
        assert!(!format!("{network:?}").contains("private-proxy"));
        assert!(serde_json::from_value::<ModelConfigDiagnosticRequest>(serde_json::json!({"config_id":Uuid::new_v4(),"expected_revision":1,"network":{"mode":"direct"},"url":"http://arbitrary.test"})).is_err());
        assert!(
            serde_json::from_value::<DiagnosticNetwork>(
                serde_json::json!({"mode":"direct","url":"http://arbitrary.test"})
            )
            .is_err()
        );
    }

    #[test]
    fn optional_launch_selection_preserves_legacy_requests_and_missing_catalog_fields() {
        let value = serde_json::json!({ "operation_id": crate::OperationId::new(), "project_id": Uuid::new_v4(), "tool": "codex" });
        let request: crate::ConversationLaunchRequest =
            serde_json::from_value(value.clone()).unwrap();
        assert!(request.model_config.is_none());
        assert_eq!(serde_json::to_value(request).unwrap(), value);
        let catalog: crate::ProjectListResult =
            serde_json::from_value(serde_json::json!({ "revision":0, "projects":[], "tools":[] }))
                .unwrap();
        assert!(catalog.model_configs.is_empty());
        let list: ModelConfigList =
            serde_json::from_value(serde_json::json!({"configs":[]})).unwrap();
        assert!(list.configs.is_empty());
        let mut summary = serde_json::json!({
            "session_id": "codex:012345abcdef:00000000-0000-4000-8000-000000000001",
            "tool": "codex", "working_directory": "/project", "preview": "", "status": "unknown",
            "actions": {"send": false, "stop": false, "fork": false, "guard": false}
        });
        let old: crate::ConversationSummary = serde_json::from_value(summary.clone()).unwrap();
        assert!(old.launch_config.is_none());
        assert!(old.config_file_state.is_none());
        assert!(old.session_config.is_none());
        assert!(
            serde_json::to_value(&old)
                .unwrap()
                .get("config_file_state")
                .is_none()
        );
        assert!(
            serde_json::to_value(old)
                .unwrap()
                .get("launch_config")
                .is_none()
        );
        assert!(
            serde_json::to_value(&summary)
                .unwrap()
                .get("session_config")
                .is_none()
        );
        summary["launch_config"] = serde_json::json!({"source":"saved", "config_id":Uuid::new_v4(), "revision":3, "name":"启动时名称"});
        let current: crate::ConversationSummary = serde_json::from_value(summary.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(current).unwrap()["launch_config"],
            summary["launch_config"]
        );
        for state in ["unchanged", "changed", "unavailable"] {
            summary["config_file_state"] = serde_json::json!(state);
            let current: crate::ConversationSummary =
                serde_json::from_value(summary.clone()).unwrap();
            assert_eq!(
                serde_json::to_value(current).unwrap()["config_file_state"],
                state
            );
        }
        summary["session_config"] =
            serde_json::json!({"source":"external", "switched_after_creation":true});
        let current: crate::ConversationSummary = serde_json::from_value(summary.clone()).unwrap();
        assert_eq!(
            current.session_config,
            Some(ConversationSessionConfig::External {
                switched_after_creation: true
            })
        );
    }

    #[test]
    fn private_edit_dtos_never_debug_configuration_or_credentials() {
        let request = ModelConfigSaveRequest {
            config_id: Uuid::new_v4(),
            expected_revision: None,
            name: "local".into(),
            mode: ModelConfigMode::Simple,
            content: ModelConfigPreviewRequest {
                tool: ToolKind::Codex,
                config: "private raw file".into(),
                simple: Some(SimpleModelConfig {
                    url: "https://private.example".into(),
                    api_key: "private credential".into(),
                    model: "private model".into(),
                }),
            },
        };
        let debug = format!(
            "{request:?} {:?} {:?}",
            request.content, request.content.simple
        );
        assert!(!debug.contains("private"));
        assert!(
            serde_json::to_string(&request)
                .unwrap()
                .contains("private credential")
        );
    }
}
