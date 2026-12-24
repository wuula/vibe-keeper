//! ADR0413: one-way visible context export from Antigravity CLI (`agy`) into Claude Code,
//! Codex and pi. agy itself has no native fork, so reverse directions and agy → agy remain
//! text handoff only. Thinking, diagnostics and system reminders never move; historical tool
//! calls and results are carried as reference text only; unknown, incomplete or compacted
//! records fail closed so the user can safely fall back to text handoff.
//! ADR0560: settled tool steps of any outcome are history, local media is named but not copied,
//! and a repeated step index (the user rewound or resent) replaces everything from that index.
use super::user_request_text;
use crate::{
    codex_claude::SnapshotWriter,
    pi_import::{Selected, epoch_millis, pi_snapshot, rows},
};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;
use vibe_protocol::ContinuationFailure as ImportFailure;

const SOURCE_TOOL: &str = "antigravity";

const fn unavailable() -> ImportFailure {
    ImportFailure::HistoryIncomplete
}

fn has_inline_attachments(step: &Value) -> bool {
    ["images", "attachments"]
        .iter()
        .any(|key| step[key].as_array().is_some_and(|items| !items.is_empty()))
}

/// One reference line per local media file of a step. Inline or remote media cannot be named
/// safely, so it stays unsupported.
fn media_references(step: &Value) -> Result<Vec<String>, ImportFailure> {
    let items = match step.get("media") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(ImportFailure::HistoryAttachmentsUnsupported),
    };
    items
        .iter()
        .map(|item| {
            let field = |key: &str| {
                item[key]
                    .as_str()
                    .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
            };
            let kind = field("mime_type");
            let uri = field("uri")
                .filter(|uri| uri.starts_with("file:///") || Path::new(uri).is_absolute());
            match (kind, uri) {
                (Some(kind), Some(uri)) => Ok(format!(
                    "Historical agy attachment (reference only, not imported): {kind} {uri}"
                )),
                _ => Err(ImportFailure::HistoryAttachmentsUnsupported),
            }
        })
        .collect()
}

/// Whether a step of this type and status is settled history. A background tool stays `RUNNING`
/// in the transcript forever, and failed or cancelled tools and replies are never rewritten.
fn settled(kind: &str, status: Option<&str>) -> bool {
    match status {
        Some("DONE") => true,
        Some("ERROR" | "CANCELED") => matches!(kind, "GENERIC" | "PLANNER_RESPONSE"),
        Some("RUNNING" | "INVALID") => kind == "GENERIC",
        _ => false,
    }
}

fn push_planner_response(
    step: &Value,
    timestamp: &str,
    selected: &mut Vec<Selected>,
) -> Result<(), ImportFailure> {
    // Thinking is never exported.
    if let Some(content) = step.get("content")
        && !content.is_null()
    {
        let text = content.as_str().ok_or_else(unavailable)?.trim();
        if !text.is_empty() {
            selected.push(Selected {
                role: "assistant",
                text: text.to_owned(),
                timestamp: timestamp.to_owned(),
                background: false,
            });
        }
    }
    if let Some(calls) = step.get("tool_calls")
        && !calls.is_null()
    {
        for call in calls.as_array().ok_or_else(unavailable)? {
            let name = call["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .ok_or_else(unavailable)?;
            let args = call.get("args").unwrap_or(&Value::Null);
            selected.push(Selected {
                role: "assistant",
                text: format!("Historical agy tool call (reference only): {name}\n{args}"),
                timestamp: timestamp.to_owned(),
                background: false,
            });
        }
    }
    Ok(())
}

fn agy_selected(raw: &[u8]) -> Result<Vec<Selected>, ImportFailure> {
    let mut selected = Vec::new();
    // (step index, messages selected before that step), in ascending index order.
    let mut steps: Vec<(u64, usize)> = Vec::new();
    for step in rows(raw)? {
        let index = step["step_index"].as_u64().ok_or_else(unavailable)?;
        while let Some(&(_, before)) = steps.last().filter(|(earlier, _)| *earlier >= index) {
            selected.truncate(before);
            steps.pop();
        }
        steps.push((index, selected.len()));
        let status = step["status"].as_str();
        if has_inline_attachments(&step) {
            return Err(ImportFailure::HistoryAttachmentsUnsupported);
        }
        let timestamp = step["created_at"]
            .as_str()
            .filter(|stamp| epoch_millis(stamp).is_some())
            .ok_or_else(unavailable)?
            .to_owned();
        let kind = step["type"].as_str().ok_or_else(unavailable)?;
        let upper = kind.to_ascii_uppercase();
        if upper.contains("COMPACT") || upper.contains("SUMMARY") {
            return Err(ImportFailure::HistoryCompacted);
        }
        if !settled(kind, status) {
            return Err(unavailable());
        }
        let media = media_references(&step)?;
        match kind {
            "USER_INPUT" => {
                if step["source"].as_str() != Some("USER_EXPLICIT") {
                    return Err(unavailable());
                }
                let content = match &step["content"] {
                    Value::String(text) => text.as_str(),
                    Value::Array(_) | Value::Object(_) => {
                        return Err(ImportFailure::HistoryAttachmentsUnsupported);
                    }
                    _ => return Err(unavailable()),
                };
                let mut parts = vec![user_request_text(content)];
                parts.retain(|text| !text.trim().is_empty());
                parts.extend(media);
                let text = parts.join("\n");
                if !text.trim().is_empty() {
                    selected.push(Selected {
                        role: "user",
                        text,
                        timestamp,
                        background: false,
                    });
                }
            }
            "PLANNER_RESPONSE" => push_planner_response(&step, &timestamp, &mut selected)?,
            "GENERIC" => {
                let text = match &step["content"] {
                    Value::Null => "",
                    Value::String(text) => text.trim(),
                    Value::Array(_) | Value::Object(_) => {
                        return Err(ImportFailure::HistoryAttachmentsUnsupported);
                    }
                    _ => return Err(unavailable()),
                };
                if !text.is_empty() || !media.is_empty() {
                    let outcome = match status {
                        Some("DONE") | None => String::new(),
                        Some(status) => format!(", {status}"),
                    };
                    let mut parts = vec![format!(
                        "Historical agy tool result (reference only{outcome}):"
                    )];
                    parts.extend((!text.is_empty()).then(|| text.to_owned()));
                    parts.extend(media);
                    selected.push(Selected {
                        role: "user",
                        text: parts.join("\n"),
                        timestamp,
                        background: false,
                    });
                }
            }
            "ERROR_MESSAGE" | "SYSTEM_MESSAGE" | "EPHEMERAL_MESSAGE" | "CHECKPOINT" => {}
            _ => return Err(unavailable()),
        }
    }
    if !selected
        .iter()
        .any(|message| !message.background && !message.text.trim().is_empty())
    {
        return Err(unavailable());
    }
    Ok(selected)
}

/// agy → Claude: a private Claude resume snapshot of one agy transcript (marker `antigravity`).
///
/// # Errors
/// Rejects incomplete, unknown, compacted, inline-attachment or oversize (> 16 MiB) transcripts.
pub fn agy_claude_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
    version: &str,
) -> Result<Vec<u8>, ImportFailure> {
    if source.is_nil() {
        return Err(unavailable());
    }
    let mut writer = SnapshotWriter::new(source, directory, version, SOURCE_TOOL);
    for message in agy_selected(raw)? {
        writer.write(
            message.role,
            &message.text,
            &json!(message.timestamp),
            message.background,
        )?;
    }
    Ok(writer.output)
}

/// agy → Codex: a Claude-shaped selected session for Codex's native importer (marker `antigravity`).
///
/// # Errors
/// Every rejection of [`agy_claude_snapshot`].
pub fn agy_codex_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
) -> Result<Vec<u8>, ImportFailure> {
    let claude = agy_claude_snapshot(raw, source, directory, "")?;
    crate::claude_codex::labelled_snapshot(&claude, source, directory, SOURCE_TOOL)
}

/// agy → pi: a private pi session snapshot for `pi --fork` with header ID `snapshot`.
///
/// # Errors
/// Every rejection of [`agy_claude_snapshot`].
pub fn agy_pi_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
    snapshot: Uuid,
) -> Result<Vec<u8>, ImportFailure> {
    if source.is_nil() {
        return Err(unavailable());
    }
    pi_snapshot(&agy_selected(raw)?, snapshot, directory, SOURCE_TOOL)
}

/// Claude target: every snapshot message, with its UUID, in the new session.
#[must_use]
pub fn agy_claude_import_evidence(
    source: Uuid,
    target: Uuid,
    snapshot: &[u8],
    fork: &[u8],
) -> bool {
    crate::codex_claude::claude_import_evidence(SOURCE_TOOL, source, target, snapshot, fork)
}

/// Codex target: every snapshot message, in order, in the natively imported session.
#[must_use]
pub fn agy_codex_import_evidence(
    source: Uuid,
    target: Uuid,
    snapshot: &[u8],
    imported: &[u8],
) -> bool {
    crate::claude_codex::labelled_import_evidence(SOURCE_TOOL, source, target, snapshot, imported)
}
