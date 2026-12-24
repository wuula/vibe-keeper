use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    ConversationProcessIdentity, HostGeneration, OperationId, Revision, TerminalId, ToolSessionId,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationSchedule {
    Once {
        at_ms: u64,
    },
    Interval {
        start_at_ms: u64,
        every_ms: u64,
    },
    Daily {
        hour: u8,
        minute: u8,
        time_zone: String,
    },
}

/// A Vibe built-in terminal whose Host verified this exact Claude/agy as its foreground tool.
/// Delivery needs no window permission (ADR0377); it is the only terminal route (ADR0508).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationBuiltinTarget {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub process: ConversationProcessIdentity,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationConfig {
    pub id: Uuid,
    pub session_id: ToolSessionId,
    pub schedule: AutomationSchedule,
    pub text: String,
    pub max_sends: Option<u32>,
    /// Required for Claude and agy; Codex and pi use native input and leave it empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_target: Option<AutomationBuiltinTarget>,
}

impl fmt::Debug for AutomationConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutomationConfig")
            .field("id", &self.id)
            .field("session_id", &self.session_id)
            .field("schedule", &self.schedule)
            .field("text", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutomationState {
    Disabled,
    Scheduled,
    Observing,
    AwaitingResult,
    Paused,
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutomationOutcome {
    Sent,
    SkippedBusy,
    Missed,
    Failed,
    OutcomeUnknown,
    LimitReached,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationExecution {
    pub operation_id: OperationId,
    pub due_at_ms: u64,
    pub at_ms: u64,
    pub outcome: AutomationOutcome,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationSummary {
    pub id: Uuid,
    pub session_id: ToolSessionId,
    pub schedule: AutomationSchedule,
    pub revision: Revision,
    pub enabled: bool,
    pub state: AutomationState,
    pub next_due_at_ms: Option<u64>,
    pub sent_count: u32,
    pub max_sends: Option<u32>,
    pub pause_reason: Option<String>,
    pub last_execution: Option<AutomationExecution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationDetail {
    pub summary: AutomationSummary,
    pub config: AutomationConfig,
    pub history: Vec<AutomationExecution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationListResult {
    pub tasks: Vec<AutomationSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationGetRequest {
    pub id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSaveRequest {
    pub operation_id: OperationId,
    pub expected_revision: Option<Revision>,
    pub config: AutomationConfig,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationControlRequest {
    pub operation_id: OperationId,
    pub id: Uuid,
    pub expected_revision: Revision,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationTargetsResult {
    pub unavailable_reason: Option<String>,
    /// The verified built-in terminal route; external terminal panes are not offered (ADR0508).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin: Option<AutomationBuiltinTarget>,
}
