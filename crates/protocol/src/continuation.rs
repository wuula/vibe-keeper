//! Explicit, local-only continuation plans. Launch requests never contain conversation text.
use crate::{
    ConversationLaunchState, HostGeneration, ModelConfigSelection, OperationId, Revision,
    TerminalId, ToolKind, ToolSessionId, WorkspaceTarget,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContinuationSource {
    pub runtime_generation: Option<Uuid>,
    pub session_id: ToolSessionId,
    pub terminal: Option<ContinuationTerminal>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContinuationTerminal {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationMode {
    NativeFork,
    TextHandoff,
    Blank,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationFailure {
    HistoryIncompatible,
    HistoryAttachmentsUnsupported,
    HistoryCompacted,
    HistoryIncomplete,
    HistoryTooLarge,
    TargetConfigUnsupported,
    NativeImportUnavailable,
    NativeContinuationUnavailable,
    ModelSelectorUnavailable,
    ConfigUnavailable,
    ConfigChanged,
    AuthOrModelDenied,
    RateOrCapacityLimited,
    NetworkFailed,
    NativeVersionUnavailable,
    SourceBusy,
    SourceUnverified,
    SourceChanged,
    LaunchPreflightFailed,
    OutcomeUnknown,
    Pending,
    Unclassified,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContinuationPrepare {
    pub source: ContinuationSource,
    pub failure_operation_id: Option<OperationId>,
    pub tool: ToolKind,
    pub directory: PathBuf,
    pub model_config: Option<ModelConfigSelection>,
    pub config_source: Option<WorkspaceTarget>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContinuationModeCapability {
    pub mode: ContinuationMode,
    pub available: bool,
    pub reason: Option<ContinuationFailure>,
}
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContinuationPreview {
    pub text: String,
    pub message_count: u32,
    pub bytes: u32,
    pub truncated: bool,
    pub first_message_id: Option<String>,
    pub last_message_id: Option<String>,
}
impl std::fmt::Debug for ContinuationPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContinuationPreview")
            .field("text", &"[REDACTED]")
            .field("message_count", &self.message_count)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContinuationPlan {
    pub plan_id: Uuid,
    pub revision: Revision,
    pub expires_at_ms: u64,
    pub prepared_at_ms: u64,
    pub source: ContinuationSource,
    pub modes: Vec<ContinuationModeCapability>,
    pub preview: ContinuationPreview,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContinuationLaunch {
    pub operation_id: OperationId,
    pub plan_id: Uuid,
    pub expected_revision: Revision,
    pub mode: ContinuationMode,
    pub context_share_confirmed: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContinuationOperationQuery {
    pub operation_id: OperationId,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContinuationDiscard {
    pub plan_id: Uuid,
    pub expected_revision: Revision,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ContinuationConfirmation {
    Pending,
    Verified { session_id: ToolSessionId },
    Unavailable,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContinuationOperation {
    pub operation_id: OperationId,
    pub state: ConversationLaunchState,
    pub mode: Option<ContinuationMode>,
    pub error: Option<ContinuationFailure>,
    pub terminal: Option<ContinuationTerminal>,
    pub session_confirmation: ContinuationConfirmation,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launch_rejects_text_paths_and_unknown_fields() {
        let request = ContinuationLaunch {
            operation_id: OperationId::new(),
            plan_id: Uuid::new_v4(),
            expected_revision: Revision::INITIAL,
            mode: ContinuationMode::TextHandoff,
            context_share_confirmed: true,
        };
        let mut value = serde_json::to_value(request).unwrap();
        for key in ["text", "path", "prompt", "source"] {
            value[key] = serde_json::json!("private");
            assert!(serde_json::from_value::<ContinuationLaunch>(value.clone()).is_err());
            value.as_object_mut().unwrap().remove(key);
        }
    }
}
