//! Native interaction data is transient and must never appear in logs or persistent receipts.
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::OperationId;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractionOption {
    pub id: String,
    pub label: String,
    pub description: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractionQuestion {
    pub id: String,
    pub title: String,
    pub text: String,
    pub options: Vec<InteractionOption>,
    pub multiple: bool,
    pub allow_text: bool,
    pub secret: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InteractionKind {
    Question,
    Approval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InteractionPhase {
    Waiting,
    Submitted,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InteractionDelivery {
    #[default]
    Synchronous,
    Asynchronous,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractionRequest {
    pub id: Uuid,
    pub revision: u64,
    pub kind: InteractionKind,
    pub phase: InteractionPhase,
    #[serde(default)]
    pub delivery: InteractionDelivery,
    pub title: String,
    pub detail: String,
    pub questions: Vec<InteractionQuestion>,
    pub decisions: Vec<InteractionOption>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InteractionUnavailableReason {
    NativeDisconnected,
    HookNotReady,
    HookNotInstalled,
    HookOutdated,
    HookDisabled,
    HookConfigurationUnavailable,
    UnsupportedRequest,
    /// ADR0410: the request is shown, but no verified native input channel can answer it.
    NativeInputUnavailable,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InteractionSnapshot {
    pub available: bool,
    pub unavailable_reason: Option<InteractionUnavailableReason>,
    pub requests: Vec<InteractionRequest>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractionAnswer {
    pub question_id: String,
    pub option_ids: Vec<String>,
    pub text: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractionRespondRequest {
    pub operation_id: OperationId,
    pub request_id: Uuid,
    pub expected_revision: u64,
    pub decision_id: Option<String>,
    pub answers: Vec<InteractionAnswer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InteractionOutcome {
    Submitted,
    Resolved,
    OutcomeUnknown,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InteractionRespondResult {
    pub operation_id: OperationId,
    pub state: InteractionOutcome,
}

macro_rules! redact {
    ($($ty:ty),+ $(,)?) => {$(impl fmt::Debug for $ty {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(concat!(stringify!($ty), " { [REDACTED] }"))
        }
    })+};
}
redact!(
    InteractionOption,
    InteractionQuestion,
    InteractionRequest,
    InteractionSnapshot,
    InteractionAnswer,
    InteractionRespondRequest
);
