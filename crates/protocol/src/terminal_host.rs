use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use std::{fmt, path::PathBuf};

use crate::{HostGeneration, OperationId, ProtocolRange, RequestId, TerminalId};

/// Private startup framing only. An older Host rejects 2 before launching any process.
pub const OWNED_CODEX_STARTUP_VERSION: u16 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostCodexRuntimeLaunch {
    pub runtime_generation: uuid::Uuid,
    pub home: PathBuf,
}

/// Private authenticated Host RPC data. Never project endpoint/process identity remotely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostCodexRuntimeIdentity {
    pub runtime_generation: uuid::Uuid,
    pub process_id: u32,
    /// Native kernel start time in Unix epoch microseconds; distinct from legacy `ProcessIdentity`.
    pub started_at: u64,
    pub endpoint: String,
    /// Host-attested socket/alias filesystem identity; never accepted from an observer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_identity: Option<String>,
}

/// Minimal native Hook metadata on the private authenticated Host channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum CodexHookEvent {
    SessionStart,
    UserPromptSubmit,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostCodexObservation {
    pub runtime_generation: uuid::Uuid,
    pub native_session_id: uuid::Uuid,
    pub native_turn_id: Option<String>,
    pub event: CodexHookEvent,
    /// Kernel monotonic capture timestamp, also the strictly increasing observation sequence.
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostCodexObservationBatch {
    pub runtime_generation: uuid::Uuid,
    pub initial_tool_live: bool,
    pub observations: Vec<HostCodexObservation>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HostStartupConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_runtime: Option<HostCodexRuntimeLaunch>,
    pub protocol: u16,
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub endpoint: String,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
    pub initial_size: HostResizeRequest,
    pub output_capacity: usize,
    /// When true the PTY root is a user shell and `executable`/`arguments` describe the
    /// foreground AI tool launched by the bootstrap helper.
    #[serde(default)]
    pub shell_first: bool,
    /// User shell executable for a shell-first launch. Ignored when `shell_first` is false.
    #[serde(default)]
    pub shell: Option<PathBuf>,
    /// When true the shell-first helper authenticates and exits without starting any AI tool.
    #[serde(default)]
    pub shell_only: bool,
    /// When true and `shell_first && !shell_only`, run the foreground AI helper before loading
    /// interactive shell profiles so AI startup does not wait on user rc files (ADR0416).
    #[serde(default)]
    pub defer_shell_profile: bool,
    /// Private endpoint the bootstrap helper uses to report foreground tool events.
    #[serde(default)]
    pub bootstrap_endpoint: Option<String>,
    pub authentication: Vec<u8>,
}

impl Drop for HostStartupConfig {
    fn drop(&mut self) {
        self.authentication.fill(0);
    }
}

impl fmt::Debug for HostStartupConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostStartupConfig")
            .field(
                "codex_runtime",
                &self
                    .codex_runtime
                    .as_ref()
                    .map(|runtime| runtime.runtime_generation),
            )
            .field("protocol", &self.protocol)
            .field("terminal_id", &self.terminal_id)
            .field("host_generation", &self.host_generation)
            .field("endpoint", &self.endpoint)
            .field("executable", &self.executable)
            .field("arguments", &self.arguments)
            .field("working_directory", &self.working_directory)
            .field("initial_size", &self.initial_size)
            .field("output_capacity", &self.output_capacity)
            .field("shell_first", &self.shell_first)
            .field("shell", &self.shell)
            .field("shell_only", &self.shell_only)
            .field("defer_shell_profile", &self.defer_shell_profile)
            .field("bootstrap_endpoint", &self.bootstrap_endpoint)
            .field("authentication", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostReady {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_runtime: Option<HostCodexRuntimeIdentity>,
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub host_process_id: u32,
    pub child_process_id: u32,
    pub endpoint: String,
    pub component_version: String,
    pub protocols: ProtocolRange,
    #[serde(default)]
    pub shell_first: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HostAttachHandshake {
    pub protocol: u16,
    pub request_id: RequestId,
    pub attach: HostAttachRequest,
    pub authentication: Vec<u8>,
}

impl Drop for HostAttachHandshake {
    fn drop(&mut self) {
        self.authentication.fill(0);
    }
}

impl fmt::Debug for HostAttachHandshake {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostAttachHandshake")
            .field("protocol", &self.protocol)
            .field("request_id", &self.request_id)
            .field("attach", &self.attach)
            .field("authentication", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostAttachResult {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub host_process_id: u32,
    pub child_process_id: u32,
    pub next_output_sequence: u64,
    pub component_version: String,
    pub protocols: ProtocolRange,
    #[serde(default)]
    pub status: HostStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostAttachRequest {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub resume_from: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostHistoryRequest {
    pub from_sequence: u64,
    pub max_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostReadRequest {
    pub max_bytes: u32,
    pub timeout_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostAcknowledgeRequest {
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostAcknowledgeResult {
    pub sequence: u64,
}

/// Host-authoritative foreground state for a terminal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostForeground {
    /// Identity or liveness could not be confirmed; never present this as an input-ready shell.
    #[default]
    Unknown,
    /// A verified AI tool is the foreground process.
    Tool,
    /// The shell is alive and returned to its interactive prompt.
    Shell,
}

/// Verified process identity reported by an authenticated Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostProcessIdentity {
    pub process_id: u32,
    pub started_at: u64,
}

/// Snapshot of the Host-authoritative foreground state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostStatus {
    pub foreground: HostForeground,
    #[serde(default)]
    pub input_ready: bool,
    /// Monotonic count of verified foreground tool exits during this shell lifetime.
    pub tool_exit_count: u64,
    /// Monotonic sequence bumped on every foreground transition.
    pub foreground_sequence: u64,
    /// ADR0544: bootstrap-verified initial tool process identity while it remains the live
    /// foreground tool before any exit; older Hosts omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_process: Option<HostProcessIdentity>,
}

/// Terminal-title thread-id prefix observed by the Host (ADR0358). Only the UUID prefix is
/// kept; it is a context-source hint, never proof of a current session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostTitleHint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Monotonic count of prefix changes in this Host generation.
    pub sequence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostObserveToolRequest {
    pub process_id: u32,
    pub started_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostObserveToolResult {
    pub verified: bool,
    pub status: HostStatus,
    /// ADR0410: the next sequenced user-input number of this Host. It changes whenever the
    /// attached terminal sends keyboard input; older Hosts omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_sequence: Option<u64>,
}

/// Asks the Host to interrupt the exact verified foreground tool with one Escape (ADR0376).
///
/// The Host re-verifies the identity against its own PTY foreground before writing. This is
/// not a general input channel and does not consume the terminal input sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostInterruptToolRequest {
    pub process_id: u32,
    pub started_at: u64,
}

/// Outcome of a write to the exact verified foreground tool (interrupt or tool input).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostToolWriteOutcome {
    /// The requested bytes were written to this Host's PTY.
    Written,
    /// The identity was not the verified foreground tool; nothing was written.
    NotForeground,
    /// The write may or may not have reached the PTY and must never be replayed.
    OutcomeUnknown,
    /// ADR0410: user input reached the terminal since the expected sequence; nothing was written.
    InputChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostInterruptToolResult {
    pub outcome: HostToolWriteOutcome,
}

/// One keyboard stage for the exact verified foreground tool (ADR0377).
///
/// Text is a single line without control characters; submission is a separate `enter` stage
/// so the caller can re-verify native state between the two. Neither consumes the terminal
/// input sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostToolInput {
    Text {
        text: String,
    },
    Enter,
    /// ADR0408: one bracketed paste (newlines become `\r`) for tools that keep it as a draft.
    Paste {
        text: String,
    },
    /// ADR0410: one navigation key of a native choice dialog.
    Key {
        key: HostToolKey,
    },
}

/// ADR0410: the only keys a verified tool input stage may press besides `enter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostToolKey {
    Up,
    Down,
    Left,
    Right,
    Space,
}

impl HostToolKey {
    /// The bytes a terminal sends for this key (normal cursor-key mode).
    #[must_use]
    pub const fn bytes(self) -> &'static [u8] {
        match self {
            Self::Up => b"\x1b[A",
            Self::Down => b"\x1b[B",
            Self::Right => b"\x1b[C",
            Self::Left => b"\x1b[D",
            Self::Space => b" ",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostToolInputRequest {
    pub process_id: u32,
    pub started_at: u64,
    pub input: HostToolInput,
    /// ADR0410: write only while the Host's next user-input sequence still equals this value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_sequence: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostToolInputResult {
    pub outcome: HostToolWriteOutcome,
}

/// Result of a requested whole-tree terminal termination.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostTerminateOutcome {
    /// The complete terminal tree is confirmed gone.
    #[default]
    Confirmed,
    /// The exact tree boundary or its final state could not be confirmed.
    OutcomeUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostTerminateResult {
    /// Compatibility field: true only when termination is confirmed.
    pub accepted: bool,
    /// Explicit termination outcome; legacy payloads default to `confirmed`.
    #[serde(default)]
    pub outcome: HostTerminateOutcome,
}

/// Character grid of a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostGrid {
    pub rows: u16,
    pub columns: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostOutputChunk {
    pub from_sequence: u64,
    pub to_sequence: u64,
    pub text: String,
    pub gap_before: bool,
    /// ADR0565: with `gap_before`, control sequences restoring the terminal modes in effect at
    /// `from_sequence`. Not part of the byte sequence; empty from older Hosts.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub restore: String,
    /// ADR0590: the grid the whole `text` was produced for; a chunk never spans a resize.
    /// Absent from older Hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid: Option<HostGrid>,
    pub ended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostInputKind {
    Text { text: String },
    Enter,
    Control { byte: u8 },
}

impl HostInputKind {
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Self::Text { text } => text.as_bytes().to_vec(),
            Self::Enter => vec![b'\r'],
            Self::Control { byte } => vec![*byte],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostInputRequest {
    pub operation_id: OperationId,
    pub sequence: u64,
    pub input: HostInputKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputDisposition {
    Confirmed,
    OutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostInputAck {
    pub operation_id: OperationId,
    pub sequence: u64,
    pub disposition: InputDisposition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostResizeRequest {
    pub rows: u16,
    pub columns: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostResizeResult {
    pub applied: HostResizeRequest,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_text_and_enter_are_distinct_round_trip_stages() {
        let operation = OperationId::new();
        let text = HostInputRequest {
            operation_id: operation,
            sequence: 4,
            input: HostInputKind::Text {
                text: "hello".to_owned(),
            },
        };
        let enter = HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 5,
            input: HostInputKind::Enter,
        };
        assert_eq!(text.input.to_bytes(), b"hello");
        assert_eq!(enter.input.to_bytes(), b"\r");
        for request in [text, enter] {
            let encoded = serde_json::to_string(&request).expect("serialize");
            let decoded: HostInputRequest = serde_json::from_str(&encoded).expect("deserialize");
            assert_eq!(decoded, request);
        }
    }

    #[test]
    fn host_status_round_trips_and_defaults_to_unknown() {
        assert_eq!(HostStatus::default().foreground, HostForeground::Unknown);
        assert_eq!(HostStatus::default().tool_exit_count, 0);
        assert!(!HostStatus::default().input_ready);
        let legacy: HostStatus = serde_json::from_value(serde_json::json!({
            "foreground": "shell", "tool_exit_count": 0, "foreground_sequence": 1
        }))
        .unwrap();
        assert!(!legacy.input_ready);
        assert!(legacy.tool_process.is_none());
        let status = HostStatus {
            foreground: HostForeground::Shell,
            input_ready: true,
            tool_exit_count: 3,
            foreground_sequence: 7,
            tool_process: Some(HostProcessIdentity {
                process_id: 42,
                started_at: 99,
            }),
        };
        let encoded = serde_json::to_string(&status).expect("serialize status");
        assert!(encoded.contains("\"foreground\":\"shell\""));
        let decoded: HostStatus = serde_json::from_str(&encoded).expect("deserialize status");
        assert_eq!(decoded, status);
    }

    #[test]
    fn legacy_startup_and_ready_payloads_default_to_non_shell_first() {
        let startup: HostStartupConfig = serde_json::from_value(serde_json::json!({
            "protocol": crate::PROTOCOL_VERSION,
            "terminal_id": TerminalId::new(),
            "host_generation": HostGeneration::new(),
            "endpoint": "private-endpoint",
            "executable": "tool",
            "arguments": [],
            "working_directory": "workspace",
            "initial_size": {"rows": 24, "columns": 80, "pixel_width": 0, "pixel_height": 0},
            "output_capacity": 1024,
            "authentication": [1, 2, 3]
        }))
        .expect("legacy startup");
        assert!(!startup.shell_first);
        assert!(startup.shell.is_none());
        assert!(!startup.shell_only);
        assert!(startup.bootstrap_endpoint.is_none());

        let ready: HostReady = serde_json::from_value(serde_json::json!({
            "terminal_id": TerminalId::new(),
            "host_generation": HostGeneration::new(),
            "host_process_id": 1,
            "child_process_id": 2,
            "endpoint": "private-endpoint",
            "component_version": "0.0.0",
            "protocols": {"min": 1, "max": 1}
        }))
        .expect("legacy ready");
        assert!(!ready.shell_first);
    }

    #[test]
    fn legacy_terminate_payload_defaults_to_confirmed_outcome() {
        let legacy: HostTerminateResult = serde_json::from_value(serde_json::json!({
            "accepted": true
        }))
        .expect("legacy terminate result");
        assert_eq!(legacy.outcome, HostTerminateOutcome::Confirmed);
        let unknown: HostTerminateResult = serde_json::from_value(serde_json::json!({
            "accepted": false,
            "outcome": "outcome_unknown"
        }))
        .expect("unknown terminate result");
        assert_eq!(unknown.outcome, HostTerminateOutcome::OutcomeUnknown);
    }

    #[test]
    fn startup_and_attach_debug_output_cannot_expose_authentication() {
        let authentication = b"sensitive-host-token".to_vec();
        let startup = HostStartupConfig {
            codex_runtime: None,
            protocol: crate::PROTOCOL_VERSION,
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
            endpoint: "private-endpoint".to_owned(),
            executable: PathBuf::from("shell"),
            arguments: Vec::new(),
            working_directory: PathBuf::from("workspace"),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
            output_capacity: 1024,
            shell_first: false,
            shell: None,
            shell_only: false,
            defer_shell_profile: false,
            bootstrap_endpoint: None,
            authentication: authentication.clone(),
        };
        let handshake = HostAttachHandshake {
            protocol: crate::PROTOCOL_VERSION,
            request_id: RequestId::new(),
            attach: HostAttachRequest {
                terminal_id: startup.terminal_id,
                host_generation: startup.host_generation,
                resume_from: 0,
            },
            authentication,
        };
        for debug in [format!("{startup:?}"), format!("{handshake:?}")] {
            assert!(debug.contains("[REDACTED]"));
            assert!(!debug.contains("sensitive-host-token"));
        }
    }
}
