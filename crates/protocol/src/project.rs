//! Project allowlist and native window launch contracts.
use crate::{OperationId, Revision, TerminalId, ToolKind, ToolSessionId, WorkspaceRootId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectDirectory {
    pub project_id: Uuid,
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectCatalog {
    pub revision: Revision,
    pub projects: Vec<ProjectDirectory>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectAvailability {
    pub project: ProjectDirectory,
    pub available: bool,
}

/// ADR0550: user-added workspace root directory projected for mobile session launches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchWorkspaceRoot {
    pub root_id: WorkspaceRootId,
    pub name: String,
    pub path: PathBuf,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchToolAvailability {
    pub tool: ToolKind,
    pub available: bool,
    /// ADR0567: how to install a missing tool on this computer; only sent to local clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectListResult {
    #[serde(default)]
    pub recent_only: bool,
    pub revision: Revision,
    pub projects: Vec<ProjectAvailability>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_roots: Vec<LaunchWorkspaceRoot>,
    pub tools: Vec<LaunchToolAvailability>,
    #[serde(default)]
    pub model_configs: Vec<crate::ModelConfigSummary>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecentDirectoryForgetRequest {
    pub directory: PathBuf,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShellLaunchRequest {
    pub operation_id: OperationId,
    pub directory: PathBuf,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationLaunchRequest {
    pub operation_id: OperationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root_id: Option<WorkspaceRootId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<PathBuf>,
    pub tool: ToolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_config: Option<crate::ModelConfigSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_source: Option<crate::WorkspaceTarget>,
}

/// Open a plain terminal for an active session's exact displayed directory.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationOpenTerminalRequest {
    pub operation_id: OperationId,
    pub session_id: crate::ToolSessionId,
    pub expected_directory: PathBuf,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationLaunchStatusRequest {
    pub operation_id: OperationId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationLaunchState {
    Pending,
    Opened,
    Failed,
    OutcomeUnknown,
    NotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationLaunchError {
    ProjectUnavailable,
    ToolUnavailable,
    ModelConfigUnavailable,
    ModelConfigChanged,
    TerminalUnavailable,
    PermissionDenied,
    LaunchFailed,
    OutcomeUnknown,
    // ADR0530: a phone launch found the built-in terminal limit before any side effect.
    CapacityExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct ConversationLaunchStatus {
    pub operation_id: OperationId,
    pub state: ConversationLaunchState,
    pub error: Option<ConversationLaunchError>,
    /// ADR0555: created built-in terminal identity when `state == Opened`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<TerminalId>,
    /// ADR0555: immediate session ID when already known at launch time (e.g. unstarted built-in agy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<ToolSessionId>,
}
