//! ADR0582: a new conversation that ends with one chosen reply. The original record is only read.
//!
//! A branch always keeps the complete turn of the chosen reply, so tool calls are never separated
//! from their results.
use crate::{HistoryPageError, history::HistoryCollector, history_text::claude_text};
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BranchError {
    #[error("the reply is no longer part of this conversation")]
    ReplyMissing,
    #[error("the reply is not finished")]
    Unfinished,
    #[error("the conversation cannot be branched")]
    Unavailable,
    #[error("branching may have created a conversation")]
    OutcomeUnknown,
}

impl From<HistoryPageError> for BranchError {
    fn from(_: HistoryPageError) -> Self {
        Self::Unavailable
    }
}

/// A private record holding only the kept turns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRecord {
    pub bytes: Vec<u8>,
    /// Nothing follows the kept turn, so the caller must know that it is not still running.
    pub latest_turn: bool,
}

/// Where the tool itself is asked to branch: a Codex turn or an agy step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchPoint {
    pub id: String,
    pub latest_turn: bool,
}

fn line(record: &Value) -> Vec<u8> {
    let mut line = record.to_string().into_bytes();
    line.push(b'\n');
    line
}

/// The start of a Claude record up to the end of the chosen reply's turn. Every record names
/// `snapshot` as its session, so the copy is never mistaken for the original.
///
/// # Errors
/// `ReplyMissing` when `message` is not an assistant message of this record, `Unfinished` when its
/// turn ends in a tool call.
pub(crate) fn claude_branch(
    bytes: &[u8],
    namespace: &str,
    message: &str,
    snapshot: Uuid,
) -> Result<BranchRecord, BranchError> {
    let mut identity = HistoryCollector::default();
    let mut kept: Vec<Value> = Vec::new();
    let mut end = 0;
    let mut offset = 0;
    let mut found = false;
    let mut latest_turn = true;
    let mut calls_tool = false;
    for raw in bytes.split_inclusive(|byte| *byte == b'\n') {
        identity.set_record_identity(namespace, offset, raw);
        offset += raw.len() as u64;
        if raw.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let mut record: Value =
            serde_json::from_slice(raw).map_err(|_| BranchError::Unavailable)?;
        let chain = record["isSidechain"] != true;
        let assistant = chain && record["type"] == "assistant";
        let prompt = chain && record["type"] == "user" && claude_text(&record).is_some();
        if found && prompt {
            latest_turn = false;
            break;
        }
        if identity.record_id() == Some(message) {
            if !assistant {
                return Err(BranchError::ReplyMissing);
            }
            found = true;
        }
        if assistant {
            calls_tool = record["message"]["stop_reason"] == "tool_use";
        }
        let conversation = assistant || (chain && record["type"] == "user" && !is_summary(&record));
        if record["sessionId"].is_string() {
            record["sessionId"] = snapshot.to_string().into();
        }
        kept.push(record);
        if conversation {
            end = kept.len();
        }
    }
    if !found {
        return Err(BranchError::ReplyMissing);
    }
    if latest_turn && calls_tool {
        return Err(BranchError::Unfinished);
    }
    // Whatever follows the last message, such as a later compaction, is not part of the turn.
    kept.truncate(end);
    Ok(BranchRecord {
        bytes: kept.iter().flat_map(line).collect(),
        latest_turn,
    })
}

fn is_summary(record: &Value) -> bool {
    record["isCompactSummary"] == true
}

/// Visible messages of a private Claude copy, shown until Claude has written its own record.
#[must_use]
pub fn claude_branch_history(bytes: &[u8]) -> vibe_protocol::ConversationHistory {
    let mut collector = HistoryCollector::default();
    for raw in bytes.split_inclusive(|byte| *byte == b'\n') {
        if let Ok(record) = serde_json::from_slice::<Value>(raw) {
            collector.claude(&record);
        }
    }
    collector.finish()
}

/// The current branch of a pi record up to the end of the chosen reply's turn.
///
/// # Errors
/// Same as [`claude_branch`].
pub(crate) fn pi_branch(
    header: &Value,
    path: &[&Value],
    message: &str,
    snapshot: Uuid,
) -> Result<BranchRecord, BranchError> {
    let role = |entry: &Value| {
        (entry["type"] == "message")
            .then(|| entry["message"]["role"].as_str().map(str::to_owned))
            .flatten()
    };
    let chosen = path
        .iter()
        .position(|entry| {
            entry["id"]
                .as_str()
                .is_some_and(|id| message.strip_prefix("pi-") == Some(id))
        })
        .filter(|index| role(path[*index]).as_deref() == Some("assistant"))
        .ok_or(BranchError::ReplyMissing)?;
    let next = path[chosen..]
        .iter()
        .position(|entry| role(entry).as_deref() == Some("user"))
        .map(|index| chosen + index);
    let end = path[..next.unwrap_or(path.len())]
        .iter()
        .rposition(|entry| role(entry).is_some())
        .ok_or(BranchError::ReplyMissing)?;
    let calls_tool = path[..=end]
        .iter()
        .rfind(|entry| role(entry).as_deref() == Some("assistant"))
        .is_some_and(|entry| entry["message"]["stopReason"] == "toolUse");
    if next.is_none() && calls_tool {
        return Err(BranchError::Unfinished);
    }
    let mut header = header.clone();
    header["id"] = snapshot.to_string().into();
    let mut bytes = line(&header);
    bytes.extend(path[..=end].iter().flat_map(|entry| line(entry)));
    Ok(BranchRecord {
        bytes,
        latest_turn: next.is_none(),
    })
}

#[cfg(test)]
mod tests;
