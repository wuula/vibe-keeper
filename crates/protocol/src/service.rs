use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use std::{fmt, path::PathBuf};

use uuid::Uuid;

use crate::{
    ApiError, Hello, HostGeneration, HostInputAck, HostInputKind, HostOutputChunk,
    HostResizeRequest, HostResizeResult, NegotiatedProtocol, OperationId, ProfileId, Revision,
    TerminalId, ToolSessionId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServiceRuntimeStatus {
    Ready,
    Stopping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SystemHelloResult {
    pub service: Hello,
    pub negotiated: NegotiatedProtocol,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SystemStateResult {
    pub status: ServiceRuntimeStatus,
    pub component_version: String,
    pub protocol: u16,
    pub schema_version: u32,
    pub started_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SystemShutdownResult {
    pub accepted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalRuntimeState {
    Creating,
    Running,
    Ended,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalSummary {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub state: TerminalRuntimeState,
    pub revision: Revision,
    pub display_name: String,
    pub working_directory: PathBuf,
    pub command: String,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_id: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalCreateRequest {
    pub operation_id: OperationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<PathBuf>,
    pub initial_size: HostResizeRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalCreateResult {
    pub terminal: TerminalSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalLaunchRequest {
    pub create: TerminalCreateRequest,
    pub tool: ToolKind,
    pub profile_id: Option<ProfileId>,
    pub expected_revision: Option<Revision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalListResult {
    pub terminals: Vec<TerminalSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalOutputRequest {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    /// Read cursor; `terminal.output_consumed` treats this as renderer-consumed progress.
    pub from_sequence: u64,
    pub max_bytes: u32,
    pub timeout_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalOutputResult {
    pub terminal: TerminalSummary,
    pub output: HostOutputChunk,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalInputRequest {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub operation_id: OperationId,
    pub input: HostInputKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalInputResult {
    pub acknowledgement: HostInputAck,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalResizeRequest {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub operation_id: OperationId,
    pub size: HostResizeRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalResizeResult {
    pub resize: HostResizeResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalEndRequest {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub operation_id: OperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalEndResult {
    pub accepted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Codex,
    Claude,
    // Google Antigravity CLI (`agy`), which replaced Gemini CLI for individual users (ADR0388).
    Antigravity,
    Pi,
}

impl ToolKind {
    /// Every supported tool, in stable display order.
    pub const ALL: [Self; 4] = [Self::Codex, Self::Claude, Self::Antigravity, Self::Pi];

    /// Product label used in terminal names and notifications.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Antigravity => "Antigravity CLI",
            Self::Pi => "pi",
        }
    }

    /// Stable snake-case identifier, identical to the serialized form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Pi => "pi",
        }
    }

    /// Parses the stable identifier produced by [`Self::as_str`].
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.as_str() == value)
    }

    /// Executable name searched on `PATH`.
    #[must_use]
    pub const fn executable_name(self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            _ => self.as_str(),
        }
    }

    /// Environment variable that selects the configuration home, and the value for `home`.
    ///
    /// Codex/Claude/pi take the home itself. Antigravity CLI has no configuration-directory
    /// variable (ADR0388), so nothing is exported and it always uses its native home.
    #[must_use]
    pub fn home_environment(
        self,
        home: &std::path::Path,
    ) -> Option<(&'static str, std::path::PathBuf)> {
        match self {
            Self::Codex => Some(("CODEX_HOME", home.to_path_buf())),
            Self::Claude => Some(("CLAUDE_CONFIG_DIR", home.to_path_buf())),
            Self::Antigravity => None,
            Self::Pi => Some(("PI_CODING_AGENT_DIR", home.to_path_buf())),
        }
    }

    /// Deep native integration (discovery, Hooks, guards, model configs, continuation).
    /// Antigravity CLI and pi only launch with their native configuration until their adapters
    /// land (ADR0387/ADR0388).
    #[must_use]
    pub const fn native_integration(self) -> bool {
        matches!(self, Self::Codex | Self::Claude)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationRuntimeStatus {
    Idle,
    InProgress,
    Failed,
    Completed,
    Closed,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[allow(clippy::struct_excessive_bools)]
pub struct ConversationActions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_unavailable_reason: Option<ConversationSendUnavailableReason>,
    pub send: bool,
    pub stop: bool,
    pub fork: bool,
    pub guard: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationSendUnavailableReason {
    HookNotReady,
    IdentityUnverified,
    ToolUnavailable,
    NativeInputUnavailable,
    SessionBusy,
    // A live Claude started outside Vibe in the default Home while external terminal
    // integration is off; enabling it and reopening the session makes it usable (ADR0381).
    ExternalIntegrationDisabled,
    // ADR0488: an idle agy running outside every built-in terminal; the phone may switch it into
    // a built-in terminal, after which it can be sent to.
    ExternalTerminal,
    // ADR0544: an unstarted built-in agy whose working directory is not in agy's trustedWorkspaces;
    // the user must accept the trust prompt on the computer before phone messages can be typed.
    WorkspaceUntrusted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationSourceStatus {
    pub tool: ToolKind,
    /// Opaque tool/home namespace, matching the first two components of a session ID.
    pub source_id: String,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<crate::ErrorCode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[allow(clippy::struct_excessive_bools)]
pub struct ConversationSummary {
    /// Service-owned completion dot, projected only after fresh list verification.
    /// Missing on older Services and non-authoritative detail reads defaults to false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub completion_pending: bool,
    /// Verified session without persisted conversation. Explicit send may be available;
    /// Codex supports guard intent without automatic first input. Native closure requires live
    /// native verification; owned in-process Codex may expose guard intent only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_started: bool,
    /// Native session launched by a Vibe Keeper embedded terminal. Clients hide it from the
    /// external conversation directory but may still use it for guard association.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub embedded_terminal: bool,
    /// ADR0554: whether auto-continue guard is currently enabled for this session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guard_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_message_id: Option<String>,
    pub session_id: ToolSessionId,
    pub tool: ToolKind,
    /// Display-only launch provenance; absent means the source could not be verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_config: Option<crate::ConversationLaunchConfig>,
    /// Missing on older services; unavailable must not be interpreted as unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_file_state: Option<crate::ConversationConfigFileState>,
    /// Immutable per-native-session configuration generation provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_config: Option<crate::ConversationSessionConfig>,
    pub working_directory: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub preview: String,
    pub status: ConversationRuntimeStatus,
    pub actions: ConversationActions,
    /// The native turn identity is only present when the Service confirmed it from the tool.
    /// Clients must never synthesize this value for stop/fork mutations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_turn_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationListResult {
    /// Sessions retained by native background state but superseded in a verified terminal view.
    /// Catalog clients omit these; history and per-session operations remain available.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_session_ids: Vec<ToolSessionId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ConversationSourceStatus>,
    pub conversations: Vec<ConversationSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationReadRequest {
    pub session_id: ToolSessionId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationReadResult {
    /// Bounded native error for the current failed turn, never an inferred transcript error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<String>,
    /// True when one native record exceeded the hard per-record cap and could not be verified.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub record_too_large: bool,
    pub conversation: ConversationSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<ConversationHistory>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ConversationRole {
    User,
    Assistant,
}

/// The terminal state a caller observed for one native turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationTerminalStatus {
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationTerminalReplyRequest {
    pub session_id: ToolSessionId,
    /// Native turn identity (Codex) or authenticated hook turn identity (Claude).
    pub terminal_turn_id: String,
    pub terminal_status: ConversationTerminalStatus,
}

/// Non-sensitive reason a terminal reply could not be confirmed.
///
/// The code never carries a session identity, path, or body, so it is safe to count or log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalReplyReason {
    TranscriptPending,
    Deadline,
    ReaderUnavailable,
    BaselineMissing,
    TurnEvidenceMissing,
    IdentityMismatch,
    RecordTooLarge,
    SourceUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConversationTerminalReplyResult {
    /// A bounded, filtered final assistant snippet with its native message identity.
    Confirmed { message: ConversationMessage },
    /// Evidence is continuous but the transcript may still be flushing; retry within budget.
    Pending,
    /// Evidence is permanently insufficient or conflicting; do not retry.
    Rejected { reason: TerminalReplyReason },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationMessage {
    pub id: String,
    pub role: ConversationRole,
    pub text: String,
    /// Timestamp of this native message record, not a read time or proof of turn completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,
    /// Service-confirmed native turn this message belongs to, when the native record proves it.
    ///
    /// Clients may use it as a fork boundary; they must never synthesize it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_turn_id: Option<String>,
}

impl fmt::Debug for ConversationMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConversationMessage")
            .field("role", &self.role)
            .field("text", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationDiagnosticKind {
    Error,
}

/// A bounded, structured native diagnostic. It is not an assistant message.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationDiagnostic {
    pub id: String,
    pub kind: ConversationDiagnosticKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_turn_id: Option<String>,
    /// Stable preceding visible message in native record order; display placement only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_message_id: Option<String>,
}

impl fmt::Debug for ConversationDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConversationDiagnostic")
            .field("kind", &self.kind)
            .field("text", &"[REDACTED]")
            .field("recorded_at", &self.recorded_at)
            .field("native_turn_id", &self.native_turn_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationHistory {
    pub messages: Vec<ConversationMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<ConversationDiagnostic>,
    pub truncated: bool,
}

/// A read-only page. Cursors are stable native message identities, never file paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationHistoryPage {
    pub history: ConversationHistory,
    pub next_cursor: Option<String>,
    pub source_truncated: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationSendRequest {
    pub session_id: ToolSessionId,
    pub operation_id: OperationId,
    pub text: String,
}

impl fmt::Debug for ConversationSendRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConversationSendRequest")
            .field("session_id", &self.session_id)
            .field("operation_id", &self.operation_id)
            .field("text", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationSendResult {
    pub accepted: bool,
    pub native_action_id: String,
    /// ADR0544: present when sending the first message to an unstarted built-in agy promotes it
    /// to its real native conversation ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<ToolSessionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationStopRequest {
    pub session_id: ToolSessionId,
    pub operation_id: OperationId,
    pub native_turn_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationStopResult {
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationCloseRequest {
    pub session_id: ToolSessionId,
    pub operation_id: OperationId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationCloseResult {
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationTerminateRequest {
    pub session_id: ToolSessionId,
    pub operation_id: OperationId,
    pub expected_process: ConversationProcessIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationProcessIdentity {
    pub process_id: u32,
    pub started_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationTerminatePreviewRequest {
    pub session_id: ToolSessionId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationTerminatePreviewResult {
    pub process: ConversationProcessIdentity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationTerminateResult {
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationForkRequest {
    pub session_id: ToolSessionId,
    pub operation_id: OperationId,
    pub native_turn_id: String,
    pub before: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationForkResult {
    pub native_session_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardRule {
    pub id: String,
    pub pattern: String,
    #[serde(default)]
    pub excluded: bool,
    #[serde(default)]
    pub retry_delay_ms: Option<u64>,
    #[serde(default)]
    pub max_attempts: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExitStrategy {
    KeepRunning,
    StopGuards,
    StopAll,
}

impl Default for ExitStrategy {
    fn default() -> Self {
        Self::KeepRunning
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileSummary {
    pub profile_id: ProfileId,
    pub tool: ToolKind,
    pub name: String,
    pub model: String,
    pub active: bool,
    pub revision: Revision,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileListResult {
    pub profiles: Vec<ProfileSummary>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileSaveRequest {
    pub operation_id: OperationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<ProfileId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<Revision>,
    pub tool: ToolKind,
    pub name: String,
    pub model: String,
    pub private_config: Option<String>,
}

impl fmt::Debug for ProfileSaveRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProfileSaveRequest")
            .field("operation_id", &self.operation_id)
            .field("profile_id", &self.profile_id)
            .field("expected_revision", &self.expected_revision)
            .field("tool", &self.tool)
            .field("name", &self.name)
            .field("model", &self.model)
            .field("private_config", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileSaveResult {
    pub profile: ProfileSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileDuplicateRequest {
    pub operation_id: OperationId,
    pub source_profile_id: ProfileId,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileDeleteRequest {
    pub operation_id: OperationId,
    pub profile_id: ProfileId,
    pub expected_revision: Revision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileActivateRequest {
    pub operation_id: OperationId,
    pub profile_id: ProfileId,
    pub expected_revision: Revision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileActivateResult {
    pub profile: ProfileSummary,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileImportRequest {
    pub operation_id: OperationId,
    pub tool: ToolKind,
    pub name: String,
    pub model: String,
    pub private_config: String,
}

impl fmt::Debug for ProfileImportRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProfileImportRequest")
            .field("operation_id", &self.operation_id)
            .field("tool", &self.tool)
            .field("name", &self.name)
            .field("model", &self.model)
            .field("private_config", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessBindScope {
    Loopback,
    LocalNetwork,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessStatusResult {
    pub revision: Revision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_url: Option<String>,
    #[serde(default)]
    pub tailscale_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_mode: Option<AccessTailscaleMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_status: Option<AccessTailscaleStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_https: Option<AccessTailscaleHttpsStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_upstream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<AccessCertificate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
    pub enabled: bool,
    pub scope: AccessBindScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub pairing_available: bool,
    /// ADR0385 user-owned Cloudflare relay; absent from older Services.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<AccessRelayStatus>,
}

/// Live state of the Service's outbound relay connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessRelayState {
    Off,
    Connecting,
    Connected,
    /// The Worker rejected the desktop token; redeploy to rotate it.
    Unauthorized,
    /// The relay could not be reached (network environment, DNS, proxy); retried automatically.
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessRelayStatus {
    pub enabled: bool,
    pub state: AccessRelayState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Phone address `https://host/remote#vk1.<desktop public key>`; the fragment pins the
    /// desktop identity and is never sent to any server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_domain: Option<String>,
    /// A Cloudflare API token is stored locally, so redeploys need no new token.
    #[serde(default)]
    pub has_api_token: bool,
}

/// Deploys (or redeploys) the relay Worker into the user's Cloudflare account and enables it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessRelayDeployRequest {
    pub operation_id: OperationId,
    /// New Cloudflare API token; `None` reuses the stored token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_token: Option<String>,
    /// Optional custom domain on a zone in the same account (needed where workers.dev is blocked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_domain: Option<String>,
    /// Generates a new desktop identity; phones must open the newly copied address again.
    #[serde(default)]
    pub reset_identity: bool,
}

impl std::fmt::Debug for AccessRelayDeployRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AccessRelayDeployRequest")
            .field("operation_id", &self.operation_id)
            .field("api_token", &self.api_token.as_ref().map(|_| "<redacted>"))
            .field("custom_domain", &self.custom_domain)
            .field("reset_identity", &self.reset_identity)
            .finish()
    }
}

/// Desktop → Service: deliver one notification to every subscribed phone (M10-T114).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessPushNotifyRequest {
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessPushNotifyResult {
    pub subscriptions: u32,
    pub delivered: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessRelayConfigureRequest {
    pub operation_id: OperationId,
    pub expected_revision: Revision,
    pub enabled: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessExternalConfigureRequest {
    pub operation_id: OperationId,
    pub expected_revision: Revision,
    pub origin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessTailscaleConfigureRequest {
    pub operation_id: OperationId,
    pub expected_revision: Revision,
    pub enabled: bool,
    /// Legacy enable requests retain HTTPS semantics; disable requests retain the saved mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<AccessTailscaleMode>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessTailscaleMode {
    #[default]
    Https,
    Http,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessTailscaleState {
    Disabled,
    MigrationRequired,
    Starting,
    AuthorizationRequired,
    Ready,
    Conflict,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessTailscaleStatus {
    pub state: AccessTailscaleState,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_url: Option<String>,
}

/// Legacy Rust names; the legacy JSON field remains HTTPS-only.
pub type AccessTailscaleHttpsState = AccessTailscaleState;
pub type AccessTailscaleHttpsStatus = AccessTailscaleStatus;

impl fmt::Debug for AccessExternalConfigureRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AccessExternalConfigureRequest")
            .field("operation_id", &self.operation_id)
            .field("expected_revision", &self.expected_revision)
            .field("origin", &self.origin)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessConfigureRequest {
    pub operation_id: OperationId,
    pub enabled: bool,
    pub scope: AccessBindScope,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessConfigureResult {
    pub status: AccessStatusResult,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessPairResult {
    pub code: String,
    pub expires_in_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_id: Option<Uuid>,
}

impl fmt::Debug for AccessPairResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AccessPairResult")
            .field("code", &"[REDACTED]")
            .field("expires_in_seconds", &self.expires_in_seconds)
            .field("pairing_id", &self.pairing_id)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessPairStatusRequest {
    pub pairing_id: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessPairState {
    Waiting,
    Paired,
    Expired,
    Exhausted,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessPairStatusResult {
    pub pairing_id: Uuid,
    pub state: AccessPairState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
}

impl AccessPairStatusResult {
    #[must_use]
    pub fn unavailable(pairing_id: Uuid) -> Self {
        Self {
            pairing_id,
            state: AccessPairState::Unavailable,
            device_id: None,
            device_name: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessDeviceState {
    Active,
    Expired,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessDeviceSummary {
    pub device_id: Uuid,
    pub display_name: String,
    pub paired_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<i64>,
    pub revision: Revision,
    pub state: AccessDeviceState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessDevicesResult {
    pub devices: Vec<AccessDeviceSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessRevokeRequest {
    pub operation_id: OperationId,
    pub device_id: Uuid,
    pub expected_revision: Revision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessRevokeResult {
    pub device: AccessDeviceSummary,
}

/// A managed terminal target is addressed by both its stable terminal id and
/// the Host generation that currently owns the PTY/ConPTY. Clients must not
/// synthesize either value; both come from `terminal.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardManagedTerminalTarget {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardConfigureRequest {
    pub operation_id: OperationId,
    pub session_id: ToolSessionId,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_terminal: Option<GuardManagedTerminalTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation: Option<String>,
    pub retry_delay_ms: u64,
    pub max_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<GuardRetryPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardRetryPolicy {
    pub enter: Vec<GuardEnterRule>,
    pub stop: Vec<GuardStopRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardEnterRule {
    pub id: String,
    pub pattern: String,
    pub schedule: GuardRetrySchedule,
    /// None means unlimited retries in this failure chain.
    pub max_attempts: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardStopRule {
    pub id: String,
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuardRetrySchedule {
    Interval { min_ms: u64, max_ms: u64 },
    At { at_ms: u64 },
}

impl Default for GuardRetryPolicy {
    fn default() -> Self {
        Self {
            enter: vec![GuardEnterRule {
                id: "default".to_owned(),
                pattern: "*".to_owned(),
                schedule: GuardRetrySchedule::Interval {
                    min_ms: 1000,
                    max_ms: 1000,
                },
                max_attempts: None,
            }],
            stop: Vec::new(),
        }
    }
}

impl fmt::Debug for GuardConfigureRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GuardConfigureRequest")
            .field("operation_id", &self.operation_id)
            .field("session_id", &self.session_id)
            .field("enabled", &self.enabled)
            .field("managed_terminal", &self.managed_terminal)
            .field(
                "continuation",
                &self.continuation.as_ref().map(|_| "[REDACTED]"),
            )
            .field("retry_delay_ms", &self.retry_delay_ms)
            .field("max_attempts", &self.max_attempts)
            .field("retry_policy", &self.retry_policy)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardRuntimeState {
    Armed,
    Waiting,
    AwaitingResult,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardRuntimePauseReason {
    TargetMissing,
    PlatformUnavailable,
    OutcomeUnknown,
    AttemptsExhausted,
    StopRuleMatched,
    NoRetryRule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardSummary {
    pub session_id: ToolSessionId,
    pub enabled: bool,
    pub state: GuardRuntimeState,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<GuardRuntimePauseReason>,
    pub revision: Revision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<GuardRetryPolicy>,
    #[serde(default)]
    pub trigger_log: Vec<GuardRuleTrigger>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardRuleTriggerOutcome {
    Scheduled,
    Stopped,
    NoMatch,
    AttemptsExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardRuleTriggerKind {
    Enter,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardRuleTrigger {
    pub at_ms: u64,
    pub outcome: GuardRuleTriggerOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_kind: Option<GuardRuleTriggerKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_pattern: Option<String>,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardConfigureResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<GuardSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardListResult {
    pub guards: Vec<GuardSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardFailureRequest {
    pub operation_id: OperationId,
    pub session_id: ToolSessionId,
    pub failure_id: OperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardReviewRequest {
    pub operation_id: OperationId,
    pub session_id: ToolSessionId,
}

#[cfg(test)]
mod tests {
    use crate::{CapabilitySet, ComponentKind, ProtocolRange};

    use super::*;

    #[test]
    fn tool_kinds_round_trip_and_select_native_home_variables() {
        for tool in ToolKind::ALL {
            assert_eq!(ToolKind::parse(tool.as_str()), Some(tool));
            assert_eq!(
                serde_json::to_value(tool).unwrap(),
                serde_json::json!(tool.as_str())
            );
        }
        assert_eq!(ToolKind::parse("cursor"), None);
        assert_eq!(
            ToolKind::Antigravity.home_environment(std::path::Path::new("/Users/u/.x")),
            None
        );
        assert_eq!(ToolKind::Antigravity.executable_name(), "agy");
        assert_eq!(ToolKind::Pi.executable_name(), "pi");
        let pi = std::path::Path::new("/Users/u/.pi/agent");
        assert_eq!(
            ToolKind::Pi.home_environment(pi),
            Some(("PI_CODING_AGENT_DIR", pi.to_path_buf()))
        );
        assert!(ToolKind::Codex.native_integration() && ToolKind::Claude.native_integration());
        assert!(!ToolKind::Antigravity.native_integration() && !ToolKind::Pi.native_integration());
    }

    #[test]
    fn tailscale_modes_preserve_legacy_requests_and_reject_unknown_modes() {
        let legacy = serde_json::json!({
            "operation_id": OperationId::new(), "expected_revision": 0, "enabled": true
        });
        let request: AccessTailscaleConfigureRequest =
            serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(request.mode, None);
        assert_eq!(serde_json::to_value(&request).unwrap(), legacy);
        for (name, expected) in [
            ("https", AccessTailscaleMode::Https),
            ("http", AccessTailscaleMode::Http),
        ] {
            let mut value = legacy.clone();
            value["mode"] = serde_json::json!(name);
            let request: AccessTailscaleConfigureRequest = serde_json::from_value(value).unwrap();
            assert_eq!(request.mode, Some(expected));
        }
        let mut invalid = legacy;
        invalid["mode"] = serde_json::json!("auto");
        assert!(serde_json::from_value::<AccessTailscaleConfigureRequest>(invalid).is_err());
        let status: AccessStatusResult = serde_json::from_value(serde_json::json!({
            "revision": 0, "enabled": false, "scope": "loopback", "pairing_available": false
        }))
        .unwrap();
        assert!(status.tailscale_mode.is_none() && status.tailscale_status.is_none());
    }

    #[test]
    fn pairing_result_is_backward_compatible_and_redacts_the_code() {
        let legacy: AccessPairResult = serde_json::from_value(serde_json::json!({
            "code": "ABCD-1234-5678", "expires_in_seconds": 300
        }))
        .expect("legacy result");
        assert!(legacy.pairing_id.is_none());
        let result = AccessPairResult {
            pairing_id: Some(Uuid::new_v4()),
            ..legacy
        };
        assert!(!format!("{result:?}").contains(&result.code));
        let json = serde_json::to_value(&result).expect("serialize");
        assert_eq!(
            serde_json::from_value::<AccessPairResult>(json).expect("round trip"),
            result
        );
    }

    #[test]
    fn system_results_round_trip_without_sensitive_state() {
        let result = SystemHelloResult {
            service: Hello {
                component: ComponentKind::Service,
                component_version: "1.0.0".to_owned(),
                protocols: ProtocolRange::CURRENT,
                capabilities: CapabilitySet::new(Vec::new()).expect("empty capability set"),
            },
            negotiated: ProtocolRange::CURRENT
                .negotiate(ProtocolRange::CURRENT)
                .expect("protocol negotiation"),
        };
        let encoded = serde_json::to_string(&result).expect("serialize hello result");
        assert_eq!(
            serde_json::from_str::<SystemHelloResult>(&encoded).expect("deserialize hello result"),
            result
        );

        let state = SystemStateResult {
            status: ServiceRuntimeStatus::Ready,
            component_version: "1.0.0".to_owned(),
            protocol: 1,
            schema_version: 4,
            started_at_ms: 42,
        };
        let value = serde_json::to_value(state).expect("serialize state result");
        assert!(value.get("database_path").is_none());
        assert!(value.get("endpoint").is_none());
    }

    #[test]
    fn terminal_requests_keep_generation_and_operation_identity_explicit() {
        let request = TerminalInputRequest {
            terminal_id: crate::TerminalId::new(),
            host_generation: crate::HostGeneration::new(),
            operation_id: crate::OperationId::new(),
            input: crate::HostInputKind::Enter,
        };
        let value = serde_json::to_value(&request).expect("serialize terminal input");
        assert!(value.get("terminal_id").is_some());
        assert!(value.get("host_generation").is_some());
        assert!(value.get("operation_id").is_some());
        assert_eq!(
            serde_json::from_value::<TerminalInputRequest>(value).expect("deserialize input"),
            request
        );
    }

    #[test]
    fn guard_configuration_has_no_external_window_target() {
        let request = GuardConfigureRequest {
            operation_id: OperationId::new(),
            session_id: ToolSessionId::parse(
                "codex:012345abcdef:00000000-0000-4000-8000-000000000001",
            )
            .expect("valid session id"),
            enabled: true,
            managed_terminal: None,
            continuation: Some("continue".to_owned()),
            retry_delay_ms: 1000,
            max_attempts: 3,
            retry_policy: Some(GuardRetryPolicy::default()),
        };
        let value = serde_json::to_value(request).expect("serialize guard configuration");
        assert!(value.get("target").is_none());
        assert!(value.get("managed_terminal").is_none());
    }

    #[test]
    fn workspace_preferences_keep_enhanced_guard_off_for_legacy_payloads() {
        let legacy = serde_json::json!({
            "revision": 0,
            "retry_delay_ms": 1000,
            "max_attempts": 3,
            "session_names": {},
            "terminal_names": {},
            "favorite_terminals": []
        });
        let preferences: WorkspacePreferences =
            serde_json::from_value(legacy).expect("legacy preferences");
        assert!(!preferences.enhanced_guard_enabled);
        assert!(!preferences.system_notifications_enabled);
        assert!(preferences.error_notifications_enabled);
        assert!(preferences.system_error_notifications_enabled());
        assert!(preferences.guard_continuations.is_empty());
        assert_eq!(
            preferences.notification_channels,
            NotificationChannels::default()
        );
        assert!(!preferences.notification_channels.dingtalk.enabled);
        assert!(!preferences.notification_channels.wecom.enabled);
        assert_eq!(preferences.locale, LocalePreference::Auto);
        assert_eq!(preferences.appearance, AppearancePreference::Auto);
    }

    #[test]
    fn appearance_preference_defaults_to_auto_and_round_trips_snake_case() {
        let mut preferences = WorkspacePreferences::default();
        assert_eq!(preferences.appearance, AppearancePreference::Auto);
        preferences.appearance = AppearancePreference::Light;
        let value = serde_json::to_value(&preferences).expect("serialize");
        assert_eq!(value["appearance"], serde_json::json!("light"));
        let decoded: WorkspacePreferences = serde_json::from_value(value).expect("round trip");
        assert_eq!(decoded.appearance, AppearancePreference::Light);
        assert!(serde_json::from_str::<AppearancePreference>("\"system\"").is_err());
    }

    #[test]
    fn locale_preference_defaults_to_auto_and_resolves_by_system_language() {
        let mut preferences = WorkspacePreferences::default();
        assert_eq!(preferences.locale, LocalePreference::Auto);
        preferences.locale = LocalePreference::EnUs;
        let value = serde_json::to_value(&preferences).expect("serialize");
        assert_eq!(value["locale"], serde_json::json!("en_us"));
        let decoded: WorkspacePreferences = serde_json::from_value(value).expect("round trip");
        assert_eq!(decoded.locale, LocalePreference::EnUs);
        // Clients must send the snake_case wire value: a BCP-47 tag is not a valid payload and
        // makes the Desktop command reject the save as unconfirmed.
        assert_eq!(
            serde_json::from_str::<LocalePreference>("\"en_us\"").expect("wire value"),
            LocalePreference::EnUs
        );
        assert!(serde_json::from_str::<LocalePreference>("\"en-US\"").is_err());
        assert!(serde_json::from_str::<LocalePreference>("\"zh-CN\"").is_err());

        assert_eq!(Locale::from_tag("en-GB"), Locale::EnUs);
        assert_eq!(Locale::from_tag("zh-Hans-CN"), Locale::ZhCn);
        assert_eq!(Locale::from_tag("fr-FR"), Locale::ZhCn);
        assert_eq!(Locale::from_tag("  EN_us "), Locale::EnUs);
        assert_eq!(
            Locale::resolve(LocalePreference::Auto, Some("en-US")),
            Locale::EnUs
        );
        assert_eq!(Locale::resolve(LocalePreference::Auto, None), Locale::ZhCn);
        assert_eq!(
            Locale::resolve(LocalePreference::ZhCn, Some("en-US")),
            Locale::ZhCn
        );
        assert_eq!(
            Locale::resolve(LocalePreference::EnUs, Some("zh-CN")),
            Locale::EnUs
        );
        assert_eq!(Locale::ZhCn.code(), "zh-CN");
        assert_eq!(Locale::EnUs.code(), "en-US");
        assert_eq!(LocalePreference::Auto.resolve(), Locale::ZhCn);
    }

    #[test]
    fn notification_channels_round_trip_and_default_disabled() {
        let mut preferences = WorkspacePreferences {
            error_notifications_enabled: false,
            ..WorkspacePreferences::default()
        };
        preferences.system_error_notifications_enabled = Some(false);
        preferences.notification_channels.dingtalk.enabled = true;
        preferences
            .notification_channels
            .dingtalk
            .error_notifications_enabled = Some(false);
        preferences.notification_channels.dingtalk.webhook_url =
            "https://oapi.dingtalk.com/robot/send?access_token=abc".into();
        preferences.notification_channels.dingtalk.secret = "SEC0123456789".into();
        let value = serde_json::to_value(&preferences).expect("serialize");
        let decoded: WorkspacePreferences = serde_json::from_value(value).expect("round trip");
        assert_eq!(decoded, preferences);
        let partial: WorkspacePreferences = serde_json::from_value(serde_json::json!({
            "revision": 0,
            "retry_delay_ms": 1000,
            "max_attempts": 3,
            "session_names": {},
            "terminal_names": {},
            "favorite_terminals": [],
            "notification_channels": { "dingtalk": { "enabled": true } }
        }))
        .expect("partial channels");
        // ADR0506: a stored idle heartbeat from an older version is ignored, not rejected.
        let legacy_heartbeat: WorkspacePreferences = serde_json::from_value(serde_json::json!({
            "revision": 0,
            "retry_delay_ms": 1000,
            "max_attempts": 3,
            "session_names": {},
            "terminal_names": {},
            "favorite_terminals": [],
            "claude_heartbeat": { "enabled": true, "idle_ms": 180_000, "text": "·", "max_sends": null }
        }))
        .expect("legacy heartbeat preference");
        assert!(
            !serde_json::to_string(&legacy_heartbeat)
                .expect("serialize")
                .contains("heartbeat")
        );
        assert!(partial.notification_channels.dingtalk.enabled);
        assert!(
            partial
                .notification_channels
                .dingtalk
                .webhook_url
                .is_empty()
        );
        assert!(!partial.notification_channels.wecom.enabled);
        assert!(partial.error_notifications_enabled);
        assert!(partial.system_error_notifications_enabled());
        assert!(
            partial
                .notification_channels
                .dingtalk
                .error_notifications_enabled(partial.error_notifications_enabled)
        );

        let mut legacy_disabled: WorkspacePreferences = serde_json::from_value(serde_json::json!({
            "revision": 0,
            "retry_delay_ms": 1000,
            "max_attempts": 3,
            "session_names": {},
            "terminal_names": {},
            "favorite_terminals": [],
            "error_notifications_enabled": false,
            "notification_channels": { "dingtalk": { "enabled": true } }
        }))
        .expect("legacy error preference");
        assert!(!legacy_disabled.system_error_notifications_enabled());
        assert!(
            !legacy_disabled
                .notification_channels
                .dingtalk
                .error_notifications_enabled(legacy_disabled.error_notifications_enabled)
        );
        legacy_disabled.normalize_notification_preferences();
        assert_eq!(
            legacy_disabled.system_error_notifications_enabled,
            Some(false)
        );
        assert_eq!(
            legacy_disabled
                .notification_channels
                .dingtalk
                .error_notifications_enabled,
            Some(false)
        );
    }

    #[test]
    fn webhook_targets_are_restricted_to_official_https_endpoints() {
        let dingtalk = "https://oapi.dingtalk.com/robot/send?access_token=abc123";
        let wecom = "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc123";
        assert!(NotificationChannelKind::DingTalk.valid_webhook_url(dingtalk));
        assert!(NotificationChannelKind::WeCom.valid_webhook_url(wecom));
        for invalid in [
            "",
            "http://oapi.dingtalk.com/robot/send?access_token=abc",
            "https://oapi.dingtalk.com/robot/send",
            "https://oapi.dingtalk.com/robot/send?access_token=",
            "https://oapi.dingtalk.com/robot/send?access_token=abc&x=1",
            "https://oapi.dingtalk.com/robot/send?key=abc",
            "https://evil.example.com/robot/send?access_token=abc",
            "https://oapi.dingtalk.com/robot/send?access_token=abc#frag",
            "https://user:pass@oapi.dingtalk.com/robot/send?access_token=abc",
            " https://oapi.dingtalk.com/robot/send?access_token=abc",
            "https://oapi.dingtalk.com/robot/send?access_token=a b",
        ] {
            assert!(
                !NotificationChannelKind::DingTalk.valid_webhook_url(invalid),
                "{invalid}"
            );
        }
        assert!(!NotificationChannelKind::WeCom.valid_webhook_url(dingtalk));
        assert!(!NotificationChannelKind::WeCom.valid_webhook_url(
            "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc&access_token=abc"
        ));
        let long = format!(
            "https://oapi.dingtalk.com/robot/send?access_token={}",
            "a".repeat(MAX_WEBHOOK_URL_LEN)
        );
        assert!(!NotificationChannelKind::DingTalk.valid_webhook_url(&long));
        assert!(NotificationChannelKind::DingTalk.valid_webhook_secret(""));
        assert!(NotificationChannelKind::DingTalk.valid_webhook_secret("SEC0123456789"));
        assert!(!NotificationChannelKind::DingTalk.valid_webhook_secret("bad\nsecret"));
        let mut channel = WebhookChannel {
            enabled: true,
            error_notifications_enabled: Some(true),
            webhook_url: dingtalk.into(),
            secret: String::new(),
            target: String::new(),
        };
        assert!(channel.is_configured(NotificationChannelKind::DingTalk));
        channel.enabled = false;
        assert!(!channel.is_configured(NotificationChannelKind::DingTalk));
        channel.enabled = true;
        channel.webhook_url = "https://evil.example.com/robot/send?access_token=abc".into();
        assert!(!channel.is_configured(NotificationChannelKind::DingTalk));
    }

    /// ADR0385: Discord/Slack accept only their official webhook paths; Telegram needs a bot
    /// token and chat id with no URL; ntfy needs an HTTPS server origin and a topic.
    #[test]
    fn new_channels_validate_their_official_endpoints_tokens_and_targets() {
        use NotificationChannelKind::{Discord, Ntfy, Slack, Telegram};
        assert!(Discord.valid_webhook_url("https://discord.com/api/webhooks/123456/abc-DEF_789"));
        assert!(Discord.valid_webhook_url("https://discordapp.com/api/webhooks/1/x"));
        for invalid in [
            "http://discord.com/api/webhooks/1/x",
            "https://discord.com/api/webhooks/1",
            "https://discord.com/api/webhooks/1/x/extra",
            "https://discord.com/api/webhooks/1/x?wait=true",
            "https://evil.com/api/webhooks/1/x",
            "https://discord.com.evil.com/api/webhooks/1/x",
            "https://discord.com/api/other/1/x",
        ] {
            assert!(!Discord.valid_webhook_url(invalid), "{invalid}");
        }
        assert!(Slack.valid_webhook_url("https://hooks.slack.com/services/T000/B000/XXXX"));
        assert!(!Slack.valid_webhook_url("https://hooks.slack.com/services/T000/B000"));
        assert!(!Slack.valid_webhook_url("https://hooks.slack.com/triggers/T0/B0/X"));
        assert!(Telegram.valid_webhook_url(""));
        assert!(!Telegram.valid_webhook_url("https://api.telegram.org/bot1:x/sendMessage"));
        let token = format!("123456789:{}", "A".repeat(35));
        assert!(Telegram.valid_webhook_secret(&token));
        assert!(!Telegram.valid_webhook_secret(""));
        assert!(!Telegram.valid_webhook_secret("123:short"));
        for target in ["123456789", "-1001234567890", "@vibe_alerts"] {
            assert!(Telegram.valid_target(target), "{target}");
        }
        for target in ["", "@ab", "12a", "@1abcd", "@has space"] {
            assert!(!Telegram.valid_target(target), "{target}");
        }
        assert!(Ntfy.valid_webhook_url("https://ntfy.sh"));
        assert!(Ntfy.valid_webhook_url("https://ntfy.example.com:8443"));
        for invalid in [
            "http://ntfy.sh",
            "https://ntfy.sh/",
            "https://ntfy.sh/topic",
            "https://user@ntfy.sh",
            "https://ntfy",
            "https://ntfy.sh:0",
        ] {
            assert!(!Ntfy.valid_webhook_url(invalid), "{invalid}");
        }
        assert!(Ntfy.valid_target("vibe-keeper_alerts"));
        assert!(!Ntfy.valid_target("has/slash"));
        assert!(Ntfy.valid_webhook_secret(""));
        assert!(Ntfy.valid_webhook_secret("tk_abc123"));
        assert!(!Ntfy.valid_webhook_secret("tk abc"));
        assert!(!Discord.valid_target("x"));
        let channel = WebhookChannel {
            enabled: true,
            error_notifications_enabled: Some(true),
            webhook_url: String::new(),
            secret: token,
            target: "@vibe_alerts".into(),
        };
        assert!(channel.is_configured(Telegram));
        assert!(!channel.is_configured(Ntfy));
        for kind in NotificationChannelKind::ALL {
            assert_eq!(NotificationChannelKind::parse(kind.as_str()), Some(kind));
        }
        assert!(Telegram.uses_system_proxy());
        assert!(!NotificationChannelKind::DingTalk.uses_system_proxy());
        let legacy: NotificationChannels =
            serde_json::from_str(r#"{"dingtalk":{"enabled":true,"webhook_url":"x","secret":""}}"#)
                .expect("legacy channels");
        assert!(legacy.dingtalk.target.is_empty());
        assert!(!legacy.ntfy.enabled);
    }
}

/// Persisted interface-language intent; `auto` follows the client's system or browser language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LocalePreference {
    #[default]
    Auto,
    ZhCn,
    EnUs,
}

/// Persisted interface-appearance intent; `auto` follows each client's system color scheme.
/// The embedded terminal keeps its dark palette under every value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AppearancePreference {
    #[default]
    Auto,
    Dark,
    Light,
}

impl LocalePreference {
    /// Resolve the concrete language for a client whose system language is unknown.
    #[must_use]
    pub const fn resolve(self) -> Locale {
        match self {
            Self::EnUs => Locale::EnUs,
            Self::Auto | Self::ZhCn => Locale::ZhCn,
        }
    }
}

/// Concrete interface language used to render user-visible text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Locale {
    ZhCn,
    EnUs,
}

impl Locale {
    /// Canonical BCP-47 code shared with the Web layer and `Intl`.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
        }
    }

    /// Resolve a client or system language tag, falling back to Simplified Chinese.
    #[must_use]
    pub fn from_tag(tag: &str) -> Self {
        let lowered = tag.trim().to_ascii_lowercase();
        if lowered.starts_with("en") {
            Self::EnUs
        } else {
            Self::ZhCn
        }
    }

    /// Resolve a persisted preference, using the supplied system language for `auto`.
    #[must_use]
    pub fn resolve(preference: LocalePreference, system: Option<&str>) -> Self {
        match preference {
            LocalePreference::ZhCn => Self::ZhCn,
            LocalePreference::EnUs => Self::EnUs,
            LocalePreference::Auto => system.map_or(Self::ZhCn, Self::from_tag),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspacePreferences {
    pub revision: Revision,
    pub retry_delay_ms: u64,
    pub max_attempts: u32,
    #[serde(default)]
    pub guard_continuations: std::collections::BTreeMap<String, String>,
    /// Enables window discovery and Claude exact-pane automation, which may require OS permission.
    #[serde(default)]
    pub enhanced_guard_enabled: bool,
    /// Opt-in desktop system notifications; in-app attention remains available when disabled.
    #[serde(default)]
    pub system_notifications_enabled: bool,
    /// Compatibility fallback for clients saved before per-channel failure filters existed.
    #[serde(default = "default_error_notifications_enabled")]
    pub error_notifications_enabled: bool,
    /// Deliver failed-reply notifications through the desktop system channel.
    /// `None` inherits the legacy global preference during migration.
    #[serde(default)]
    pub system_error_notifications_enabled: Option<bool>,
    /// Opt-in outbound notification channels (`DingTalk` / `WeCom` webhooks).
    #[serde(default)]
    pub notification_channels: NotificationChannels,
    pub session_names: std::collections::BTreeMap<String, String>,
    pub terminal_names: std::collections::BTreeMap<String, String>,
    pub favorite_terminals: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub guard_rules: Vec<GuardRule>,
    #[serde(default)]
    pub guard_exclusions: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub exit_strategy: ExitStrategy,
    /// Interface language; missing legacy payloads follow the system language.
    #[serde(default)]
    pub locale: LocalePreference,
    /// Interface appearance; missing legacy payloads follow the client's system color scheme.
    #[serde(default)]
    pub appearance: AppearancePreference,
    // ADR0506: the former `claude_heartbeat` (ADR0409) is gone; a stored value is ignored on read.
}

impl Default for WorkspacePreferences {
    fn default() -> Self {
        Self {
            revision: Revision::INITIAL,
            retry_delay_ms: 1000,
            max_attempts: 3,
            guard_continuations: std::collections::BTreeMap::new(),
            enhanced_guard_enabled: false,
            system_notifications_enabled: false,
            error_notifications_enabled: true,
            system_error_notifications_enabled: Some(true),
            notification_channels: NotificationChannels::default(),
            session_names: std::collections::BTreeMap::new(),
            terminal_names: std::collections::BTreeMap::new(),
            favorite_terminals: std::collections::BTreeSet::new(),
            guard_rules: Vec::new(),
            guard_exclusions: std::collections::BTreeSet::new(),
            exit_strategy: ExitStrategy::KeepRunning,
            locale: LocalePreference::Auto,
            appearance: AppearancePreference::Auto,
        }
    }
}

const fn default_error_notifications_enabled() -> bool {
    true
}

impl WorkspacePreferences {
    /// Resolve the per-system-channel filter, falling back only for legacy payloads.
    #[must_use]
    pub fn system_error_notifications_enabled(&self) -> bool {
        self.system_error_notifications_enabled
            .unwrap_or(self.error_notifications_enabled)
    }

    /// Materialize per-channel values when a legacy payload only has the global fallback.
    pub fn normalize_notification_preferences(&mut self) {
        let fallback = self.error_notifications_enabled;
        self.system_error_notifications_enabled
            .get_or_insert(fallback);
        for channel in self.notification_channels.channels_mut() {
            channel.error_notifications_enabled.get_or_insert(fallback);
        }
    }
}

/// Upper bound for a stored webhook URL, matching other bounded settings.
pub const MAX_WEBHOOK_URL_LEN: usize = 2048;
/// Upper bound for the optional `DingTalk` signing secret.
pub const MAX_WEBHOOK_SECRET_LEN: usize = 256;

/// Upper bound for a Telegram chat id or ntfy topic.
pub const MAX_CHANNEL_TARGET_LEN: usize = 64;

/// Supported outbound notification providers. ADR0385 added Discord, Slack, Telegram and ntfy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationChannelKind {
    DingTalk,
    WeCom,
    Discord,
    Slack,
    Telegram,
    Ntfy,
    /// M10-T114: Web Push to phone pages installed from HTTPS entries; sent by the Service.
    WebPush,
}

impl NotificationChannelKind {
    pub const ALL: [Self; 7] = [
        Self::DingTalk,
        Self::WeCom,
        Self::Discord,
        Self::Slack,
        Self::Telegram,
        Self::Ntfy,
        Self::WebPush,
    ];

    /// Stable wire name, also used by the Desktop test command.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DingTalk => "dingtalk",
            Self::WeCom => "wecom",
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Telegram => "telegram",
            Self::Ntfy => "ntfy",
            Self::WebPush => "web_push",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// Whether the provider is commonly reached only through a proxy in restricted networks.
    /// `DingTalk`/`WeCom` keep their original direct connection.
    #[must_use]
    pub const fn uses_system_proxy(self) -> bool {
        !matches!(self, Self::DingTalk | Self::WeCom)
    }

    #[must_use]
    pub const fn official_host(self) -> &'static str {
        match self {
            Self::DingTalk => "oapi.dingtalk.com",
            Self::WeCom => "qyapi.weixin.qq.com",
            Self::Discord => "discord.com",
            Self::Slack => "hooks.slack.com",
            Self::Telegram => "api.telegram.org",
            Self::Ntfy => "ntfy.sh",
            Self::WebPush => "",
        }
    }

    #[must_use]
    pub const fn official_path(self) -> &'static str {
        match self {
            Self::DingTalk => "/robot/send",
            Self::WeCom => "/cgi-bin/webhook/send",
            Self::Discord => "/api/webhooks/",
            Self::Slack => "/services/",
            Self::Telegram | Self::Ntfy => "/",
            Self::WebPush => "",
        }
    }

    #[must_use]
    pub const fn credential_param(self) -> &'static str {
        match self {
            Self::DingTalk => "access_token",
            Self::WeCom => "key",
            Self::Discord | Self::Slack | Self::Telegram | Self::Ntfy | Self::WebPush => "",
        }
    }

    /// Validates the stored endpoint: the official HTTPS webhook for `DingTalk`/`WeCom`/Discord/
    /// Slack, empty for Telegram (fixed API), or an HTTPS server origin for ntfy.
    #[must_use]
    pub fn valid_webhook_url(self, value: &str) -> bool {
        match self {
            Self::DingTalk | Self::WeCom => self.valid_query_webhook(value),
            Self::Discord => valid_path_webhook(
                value,
                &["discord.com", "discordapp.com"],
                "/api/webhooks/",
                2,
            ),
            Self::Slack => valid_path_webhook(value, &["hooks.slack.com"], "/services/", 3),
            Self::Telegram | Self::WebPush => value.is_empty(),
            Self::Ntfy => valid_https_origin(value),
        }
    }

    /// Validates the per-provider target: Telegram chat id, ntfy topic, empty otherwise.
    #[must_use]
    pub fn valid_target(self, value: &str) -> bool {
        match self {
            Self::Telegram => {
                let digits = value.strip_prefix('-').unwrap_or(value);
                (!digits.is_empty()
                    && digits.len() <= 20
                    && digits.bytes().all(|b| b.is_ascii_digit()))
                    || value.strip_prefix('@').is_some_and(|name| {
                        (5..=32).contains(&name.len())
                            && name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
            }
            Self::Ntfy => {
                !value.is_empty()
                    && value.len() <= MAX_CHANNEL_TARGET_LEN
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            }
            _ => value.is_empty(),
        }
    }

    fn valid_query_webhook(self, value: &str) -> bool {
        if value.is_empty() || value.len() > MAX_WEBHOOK_URL_LEN || value.trim() != value {
            return false;
        }
        let Some(rest) = value.strip_prefix("https://") else {
            return false;
        };
        let Some((authority, query)) = rest.split_once('?') else {
            return false;
        };
        if authority != format!("{}{}", self.official_host(), self.official_path()) {
            return false;
        }
        let Some((name, token)) = query.split_once('=') else {
            return false;
        };
        name == self.credential_param()
            && !token.is_empty()
            && !token
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
            && !token.contains(['&', '#', '?', '='])
    }

    /// Validates a stored secret: optional `DingTalk` signing key or ntfy access token, the
    /// required Telegram bot token (`<digits>:<token>`), and bounded text otherwise.
    #[must_use]
    pub fn valid_webhook_secret(self, value: &str) -> bool {
        if value.len() > MAX_WEBHOOK_SECRET_LEN || value.chars().any(char::is_control) {
            return false;
        }
        match self {
            Self::Telegram => value.split_once(':').is_some_and(|(id, token)| {
                (5..=16).contains(&id.len())
                    && id.bytes().all(|b| b.is_ascii_digit())
                    && (30..=64).contains(&token.len())
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            }),
            Self::Ntfy => !value.chars().any(char::is_whitespace),
            Self::WebPush => value.is_empty(),
            _ => true,
        }
    }
}

/// An HTTPS webhook on one of `hosts` whose path is `prefix` plus `segments` URL-safe parts.
fn valid_path_webhook(value: &str, hosts: &[&str], prefix: &str, segments: usize) -> bool {
    if value.is_empty() || value.len() > MAX_WEBHOOK_URL_LEN || value.trim() != value {
        return false;
    }
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let Some((host, path)) = rest.split_once('/') else {
        return false;
    };
    let Some(tail) = format!("/{path}").strip_prefix(prefix).map(str::to_owned) else {
        return false;
    };
    hosts.contains(&host)
        && tail.split('/').count() == segments
        && tail.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

/// An `https://host[:port]` origin without credentials, path, query or fragment.
fn valid_https_origin(value: &str) -> bool {
    if value.is_empty() || value.len() > 512 || value.trim() != value {
        return false;
    }
    let Some(authority) = value.strip_prefix("https://") else {
        return false;
    };
    let (host, port) = authority
        .split_once(':')
        .map_or((authority, None), |(host, port)| (host, Some(port)));
    let valid_host = !host.is_empty()
        && host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        });
    valid_host && port.is_none_or(|port| port.parse::<u16>().is_ok_and(|port| port > 0))
}

/// Opt-in outbound notification channels. Missing fields keep every channel disabled.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationChannels {
    #[serde(default)]
    pub dingtalk: WebhookChannel,
    #[serde(default)]
    pub wecom: WebhookChannel,
    #[serde(default)]
    pub discord: WebhookChannel,
    #[serde(default)]
    pub slack: WebhookChannel,
    #[serde(default)]
    pub telegram: WebhookChannel,
    #[serde(default)]
    pub ntfy: WebhookChannel,
    #[serde(default)]
    pub web_push: WebhookChannel,
}

impl NotificationChannels {
    #[must_use]
    pub const fn entries(&self) -> [(NotificationChannelKind, &WebhookChannel); 7] {
        [
            (NotificationChannelKind::DingTalk, &self.dingtalk),
            (NotificationChannelKind::WeCom, &self.wecom),
            (NotificationChannelKind::Discord, &self.discord),
            (NotificationChannelKind::Slack, &self.slack),
            (NotificationChannelKind::Telegram, &self.telegram),
            (NotificationChannelKind::Ntfy, &self.ntfy),
            (NotificationChannelKind::WebPush, &self.web_push),
        ]
    }

    pub fn channels_mut(&mut self) -> [&mut WebhookChannel; 7] {
        [
            &mut self.dingtalk,
            &mut self.wecom,
            &mut self.discord,
            &mut self.slack,
            &mut self.telegram,
            &mut self.ntfy,
            &mut self.web_push,
        ]
    }
}

/// A single outbound channel. `secret` is the optional `DingTalk` signing secret, the Telegram bot
/// token or the optional ntfy access token; `target` is the Telegram chat id or ntfy topic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WebhookChannel {
    #[serde(default)]
    pub enabled: bool,
    /// Deliver failed-reply notifications through this webhook.
    /// `None` inherits the legacy global preference during migration.
    #[serde(default)]
    pub error_notifications_enabled: Option<bool>,
    #[serde(default)]
    pub webhook_url: String,
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub target: String,
}

impl WebhookChannel {
    #[must_use]
    pub fn error_notifications_enabled(&self, legacy_fallback: bool) -> bool {
        self.error_notifications_enabled.unwrap_or(legacy_fallback)
    }

    /// A channel is deliverable only when enabled with an official endpoint and a valid secret.
    #[must_use]
    pub fn is_configured(&self, kind: NotificationChannelKind) -> bool {
        self.enabled
            && kind.valid_webhook_url(&self.webhook_url)
            && kind.valid_webhook_secret(&self.secret)
            && kind.valid_target(&self.target)
    }
}

impl Default for WebhookChannel {
    fn default() -> Self {
        Self {
            enabled: false,
            error_notifications_enabled: Some(true),
            webhook_url: String::new(),
            secret: String::new(),
            target: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspacePreferencesSaveRequest {
    pub operation_id: OperationId,
    pub expected_revision: Revision,
    pub preferences: WorkspacePreferences,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessCertificate {
    pub sha256: String,
    pub not_after_ms: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessNetworkResult {
    pub addresses: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccessLanConfigureRequest {
    pub operation_id: OperationId,
    pub address: String,
    pub port: u16,
}

/// Read-only projection of a device-owned send receipt. No message text is returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationSendStatus {
    pub operation_id: OperationId,
    pub state: ConversationSendState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_action_id: Option<String>,
    /// ADR0544: promoted native conversation ID when this send started a built-in agy session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<ToolSessionId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationSendState {
    Pending,
    Succeeded,
    Failed,
    OutcomeUnknown,
    NotFound,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardPreviewRequest {
    pub policy: GuardRetryPolicy,
    pub error_detail: Option<String>,
    pub now_ms: u64,
    #[serde(default)]
    pub rule_attempts: Vec<u32>,
}
impl std::fmt::Debug for GuardPreviewRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuardPreviewRequest")
            .field("policy", &self.policy)
            .field("error_detail", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardPreviewResult {
    pub outcome: GuardRuleTriggerOutcome,
    pub rule_kind: Option<GuardRuleTriggerKind>,
    pub rule_index: Option<usize>,
    pub rule_id: Option<String>,
    pub attempt: u32,
    pub earliest_at_ms: Option<u64>,
    pub latest_at_ms: Option<u64>,
}
