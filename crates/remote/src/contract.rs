use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use vibe_protocol::{HostGeneration, HostInputAck, HostInputKind, OperationId, Revision};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteStatusResponse {
    pub enabled: bool,
    pub scope: RemoteBindScope,
    pub pairing_available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteBindScope {
    Loopback,
    LocalNetwork,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PairDeviceRequest {
    pub code: String,
    pub display_name: String,
}

impl std::fmt::Debug for PairDeviceRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PairDeviceRequest")
            .field("code", &"[REDACTED]")
            .field("display_name", &self.display_name)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PairDeviceResponse {
    pub device_id: Uuid,
    pub display_name: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteDeviceResponse {
    pub device_id: Uuid,
    pub display_name: String,
    pub paired_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
    pub revision: u64,
    pub state: RemoteDeviceState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteDeviceState {
    Active,
    Expired,
    Revoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevokeDeviceRequest {
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteErrorResponse {
    pub error: RemoteErrorBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteErrorBody {
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteSocketReady {
    #[serde(rename = "type")]
    pub message_type: RemoteReadyKind,
    pub terminal_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<HostGeneration>,
    pub max_unacknowledged_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteReadyKind {
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RemoteClientMessage {
    Ack {
        generation: HostGeneration,
        sequence: u64,
    },
    Input {
        generation: HostGeneration,
        operation_id: OperationId,
        input: HostInputKind,
    },
    Ping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteInputAcknowledgement {
    #[serde(rename = "type")]
    pub message_type: RemoteInputAcknowledgementKind,
    pub operation_id: OperationId,
    pub acknowledgement: HostInputAck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteInputAcknowledgementKind {
    InputAck,
}

/// Body of `POST /v1/sessions/{session_id}/messages`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteSessionMessageRequest {
    pub operation_id: OperationId,
    pub text: String,
}

impl std::fmt::Debug for RemoteSessionMessageRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteSessionMessageRequest")
            .field("operation_id", &self.operation_id)
            .field("text", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_request_debug_redacts_text_and_image_data() {
        let request = RemoteImageMessageRequest {
            operation_id: OperationId::new(),
            text: "PRIVATE MESSAGE".into(),
            images: vec!["data:image/png;base64,PRIVATE IMAGE".into()],
        };
        let debug = format!("{request:?}");
        assert!(!debug.contains("PRIVATE"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn pairing_request_debug_redacts_the_code() {
        let request = PairDeviceRequest {
            code: "SECRET-CODE".to_owned(),
            display_name: "phone".to_owned(),
        };
        let debug = format!("{request:?}");
        assert!(!debug.contains("SECRET-CODE"));
        assert!(debug.contains("[REDACTED]"));
        assert!(debug.contains("phone"));
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteTerminalSummary {
    pub terminal_id: vibe_protocol::TerminalId,
    pub generation: HostGeneration,
    pub name: String,
    pub command: String,
    pub running: bool,
}

/// Body of `POST /v1/sessions/{session_id}/stop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteSessionStopRequest {
    pub operation_id: OperationId,
    pub native_turn_id: String,
}

/// What `GET /v1/files?path=` found (ADR0491). Content is read only when the user opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteFileKind {
    Image,
    /// ADR0504: a video the phone plays from `/v1/files/stream` or `/v1/files/chunk`.
    Video,
    Text,
    Binary,
    TooLarge,
    /// Missing, a directory, unreadable or not a regular file.
    Unavailable,
}

/// Response of `GET /v1/files?path=` (ADR0491).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteFileView {
    pub name: String,
    pub size: u64,
    pub kind: RemoteFileKind,
    /// Image or video MIME type, chosen from the extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Image bytes, base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// UTF-8 text without BOM, at most the first 512 KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The text stops before the end of the file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// Body of `POST /v1/files/locate` (ADR0504): absolute or `~` candidates, tried in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteFileLocateRequest {
    pub candidates: Vec<String>,
}

/// Response of `POST /v1/files/locate`: the first candidate that is a readable regular file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteFileLocation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Response of `GET /v1/files/chunk?path=&offset=` (ADR0504): part of a video for the relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteFileChunk {
    pub size: u64,
    pub offset: u64,
    /// At most 2 MiB, base64; empty at or past the end.
    pub data: String,
}

/// Body of `POST /v1/sessions/{session_id}/switch-to-built-in` (ADR0488).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionSwitchRequest {
    pub operation_id: OperationId,
    /// The newest message the phone showed when the user confirmed; any change refuses.
    #[serde(default)]
    pub expected_latest_message_id: Option<String>,
}

/// Body of `POST /v1/sessions/{session_id}/guard` (ADR0554).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionGuardRequest {
    pub operation_id: OperationId,
    pub enabled: bool,
}

/// Response of `POST /v1/sessions/{session_id}/guard` (ADR0554).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteSessionGuardResult {
    pub enabled: bool,
}

/// Body of `POST /v1/model-configs/{config_id}/remove` and `/diagnose` (ADR0578).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteModelConfigTarget {
    pub expected_revision: Revision,
}

/// One finished conversation in a tool's own records on the computer (ADR0581).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemotePastSession {
    pub session_id: vibe_protocol::ToolSessionId,
    pub tool: vibe_protocol::ToolKind,
    pub title: String,
    pub working_directory: std::path::PathBuf,
    pub updated_at_ms: u64,
    /// Which configuration continuing it uses; absent when its origin is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_config: Option<vibe_protocol::ConversationLaunchConfig>,
}

/// `GET /v1/past-sessions`, newest first (ADR0581).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemotePastSessionList {
    pub sessions: Vec<RemotePastSession>,
    /// Pass as `before` to read older conversations; null when there are none.
    pub next_cursor: Option<String>,
}

/// Query of `GET /v1/past-sessions`; `q` covers all history, not only the last days.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemotePastSessionQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

/// Why a readable past conversation cannot be continued now (ADR0581).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteResumeUnavailableReason {
    DirectoryMissing,
    ToolUnavailable,
    WorkspaceUntrusted,
    AlreadyOpen,
    /// Whether it is open elsewhere could not be determined.
    Unconfirmed,
}

/// `GET /v1/past-sessions/{session_id}`: its newest messages. Older ones use the ordinary
/// session history route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemotePastSessionRead {
    pub session: RemotePastSession,
    #[serde(flatten)]
    pub page: vibe_protocol::ConversationHistoryPage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_unavailable_reason: Option<RemoteResumeUnavailableReason>,
}

/// Body of `POST /v1/past-sessions/{session_id}/resume` (ADR0581).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemotePastSessionResumeRequest {
    pub operation_id: OperationId,
}

/// Body of `POST /v1/sessions/{session_id}/branch` (ADR0582).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionBranchRequest {
    pub operation_id: OperationId,
    /// An assistant message from the history of this session.
    pub message_id: String,
}

/// Body of `POST /v1/sessions/{session_id}/compact` (ADR0577).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionCompactRequest {
    pub operation_id: OperationId,
}

/// Progress of one requested context compaction (ADR0577).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteCompactState {
    Running,
    Completed,
    /// The tool confirmed that nothing was compacted.
    Failed,
    /// The result cannot be confirmed; never requested again automatically.
    Unknown,
}

/// Response of `POST /v1/sessions/{session_id}/compact` and of
/// `GET /v1/sessions/{session_id}/compact/{operation_id}` (ADR0577).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteSessionCompactResult {
    pub state: RemoteCompactState,
}

/// Body of `POST /v1/sessions/{session_id}/close` (ADR0554).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionCloseRequest {
    pub operation_id: OperationId,
}

/// Response of `POST /v1/sessions/{session_id}/close` (ADR0554).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteSessionCloseResult {
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteConversationRead {
    #[serde(flatten)]
    pub result: vibe_protocol::ConversationReadResult,
    pub next_cursor: Option<String>,
    pub source_truncated: bool,
    pub image_send: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteImageMessageRequest {
    pub operation_id: OperationId,
    pub text: String,
    pub images: Vec<String>,
}
impl std::fmt::Debug for RemoteImageMessageRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteImageMessageRequest")
            .field("operation_id", &self.operation_id)
            .field("text", &"[REDACTED]")
            .field("images", &"[REDACTED]")
            .finish()
    }
}

/// Query for the authenticated metadata-only invalidation feed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteEventsCursor {
    pub generation: Option<Uuid>,
    pub after: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteEvents {
    pub generation: Uuid,
    pub from_sequence: u64,
    pub to_sequence: u64,
    pub gap: bool,
    pub events: Vec<RemoteEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteEvent {
    pub sequence: u64,
    pub kind: RemoteEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteEventKind {
    SessionsChanged,
}
