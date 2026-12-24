//! ADR0400: visible context carried between pi and Codex/Claude.
//!
//! Into pi: the existing Codex/Claude selections (ADR0312/0316) become a private pi session
//! snapshot that stock `pi --fork` copies into a new session. Out of pi: the current pi branch
//! becomes a private Claude-shaped snapshot used by the existing Claude and Codex imports.
//! Historical tools are reference text only; thinking never moves, images leave a note, and a
//! compacted history moves as its summary plus what pi kept (ADR0563).
use crate::codex_claude::{MAX_SOURCE_BYTES, SnapshotWriter, attachment_note};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use uuid::Uuid;
use vibe_protocol::ContinuationFailure as ImportFailure;

const MAX_BYTES: usize = 16 * 1024 * 1024;
/// Marks imported assistant turns and hidden background in the pi snapshot.
const IMPORT_MARK: &str = "vibe-keeper-import";

const fn unavailable() -> ImportFailure {
    ImportFailure::HistoryIncomplete
}

pub(crate) fn rows(bytes: &[u8]) -> Result<Vec<Value>, ImportFailure> {
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(ImportFailure::HistoryTooLarge);
    }
    if bytes.is_empty() || !bytes.ends_with(b"\n") {
        return Err(unavailable());
    }
    bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).map_err(|_| unavailable()))
        .collect()
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted - era * 400;
    let from_march = (month + 9) % 12;
    let day_of_year = (153 * from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Milliseconds of an RFC 3339 timestamp such as `2026-11-20T00:00:01.123Z` or `+08:00`.
pub(crate) fn epoch_millis(stamp: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| stamp.get(range)?.parse::<i64>().ok();
    let bytes = stamp.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &stamp[19..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let padded = format!("{:0<3}", &fraction[..digits.min(3)]);
        millis = padded.parse::<i64>().ok()?;
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ if rest.len() == 6 && matches!(&rest[3..4], ":") => {
            let sign = match &rest[..1] {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            sign * (rest[1..3].parse::<i64>().ok()? * 60 + rest[4..6].parse::<i64>().ok()?)
        }
        _ => return None,
    };
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
        - offset * 60;
    Some(seconds * 1000 + millis)
}

/// One selected message of a Claude-shaped import snapshot.
pub(crate) struct Selected {
    pub(crate) role: &'static str,
    pub(crate) text: String,
    pub(crate) timestamp: String,
    pub(crate) background: bool,
}

/// Reads the rows written by `codex_claude_snapshot` (text blocks, `isMeta` background) or
/// `claude_codex_snapshot` (string content). Anything else is rejected.
fn selected_rows(snapshot: &[u8]) -> Result<Vec<Selected>, ImportFailure> {
    rows(snapshot)?
        .into_iter()
        .map(|row| {
            let role = match row["type"].as_str() {
                Some("user") => "user",
                Some("assistant") => "assistant",
                _ => return Err(unavailable()),
            };
            let text = match &row["message"]["content"] {
                Value::String(text) => text.clone(),
                Value::Array(blocks) => blocks
                    .iter()
                    .map(|block| {
                        (block["type"] == "text")
                            .then(|| block["text"].as_str())
                            .flatten()
                            .ok_or_else(unavailable)
                    })
                    .collect::<Result<Vec<_>, _>>()?
                    .join("\n"),
                _ => return Err(unavailable()),
            };
            let timestamp = row["timestamp"]
                .as_str()
                .filter(|t| epoch_millis(t).is_some())
                .ok_or_else(unavailable)?
                .to_owned();
            Ok(Selected {
                role,
                text,
                timestamp,
                background: row["isMeta"] == true,
            })
        })
        .collect()
}

/// A fresh 8-hex entry ID like pi's own, unique within the snapshot.
fn entry_id(used: &mut HashSet<String>) -> String {
    loop {
        let id = Uuid::new_v4().simple().to_string()[..8].to_owned();
        if used.insert(id.clone()) {
            return id;
        }
    }
}

/// The private pi session snapshot for `pi --fork`; its header ID is `snapshot`.
pub(crate) fn pi_snapshot(
    selected: &[Selected],
    snapshot: Uuid,
    directory: &Path,
    tool: &str,
) -> Result<Vec<u8>, ImportFailure> {
    if snapshot.is_nil() || !selected.iter().any(|m| !m.background) {
        return Err(unavailable());
    }
    let first = selected.first().ok_or_else(unavailable)?;
    let mut output = Vec::new();
    let push = |record: &Value, output: &mut Vec<u8>| -> Result<(), ImportFailure> {
        serde_json::to_writer(&mut *output, record).map_err(|_| unavailable())?;
        output.push(b'\n');
        if output.len() > MAX_BYTES {
            return Err(ImportFailure::HistoryTooLarge);
        }
        Ok(())
    };
    push(
        &json!({"type":"session","version":3,"id":snapshot,"timestamp":first.timestamp,
            "cwd":directory}),
        &mut output,
    )?;
    let mut used = HashSet::new();
    let mut parent = Value::Null;
    for message in selected.iter().filter(|m| !m.text.trim().is_empty()) {
        let id = entry_id(&mut used);
        let millis = epoch_millis(&message.timestamp).ok_or_else(unavailable)?;
        let record = if message.background {
            // Hidden background (project rules, old environment) still reaches the model.
            json!({"type":"custom_message","id":id,"parentId":parent,
                "timestamp":message.timestamp,"customType":IMPORT_MARK,
                "content":message.text,"display":false})
        } else if message.role == "user" {
            json!({"type":"message","id":id,"parentId":parent,"timestamp":message.timestamp,
                "message":{"role":"user","content":[{"type":"text","text":message.text}],
                "timestamp":millis}})
        } else {
            json!({"type":"message","id":id,"parentId":parent,"timestamp":message.timestamp,
                "message":{"role":"assistant","content":[{"type":"text","text":message.text}],
                "api":IMPORT_MARK,"provider":IMPORT_MARK,
                "model":format!("imported-{tool}-context"),
                "usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,
                    "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},
                "stopReason":"stop","timestamp":millis}})
        };
        push(&record, &mut output)?;
        parent = json!(id);
    }
    Ok(output)
}

/// Codex → pi: the ADR0312 selection as a private pi session snapshot with header `snapshot`.
///
/// # Errors
/// Every rejection of `codex_claude_snapshot`, and records without a usable timestamp.
pub fn codex_pi_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
    snapshot: Uuid,
) -> Result<Vec<u8>, ImportFailure> {
    let selected = crate::codex_claude_snapshot(raw, source, directory, "")?;
    pi_snapshot(&selected_rows(&selected)?, snapshot, directory, "codex")
}

/// Claude → pi: the ADR0316 selection as a private pi session snapshot with header `snapshot`.
///
/// # Errors
/// Every rejection of `claude_codex_snapshot`, and records without a usable timestamp.
pub fn claude_pi_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
    snapshot: Uuid,
) -> Result<Vec<u8>, ImportFailure> {
    let selected = crate::claude_codex_snapshot(raw, source, directory, "")?;
    pi_snapshot(&selected_rows(&selected)?, snapshot, directory, "claude")
}

/// Text of user content or a tool result: a string or text blocks, with a note for each image.
fn plain_text(content: &Value) -> Result<String, ImportFailure> {
    match content {
        Value::String(text) => Ok(text.clone()),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| match block["type"].as_str() {
                Some("text") => block["text"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(unavailable),
                Some("image") => Ok(attachment_note("image")),
                _ => Err(unavailable()),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(|parts| parts.join("\n")),
        _ => Err(unavailable()),
    }
}

/// The current branch of a complete pi session, from the newest entry back along `parentId`.
fn pi_branch(raw: &[u8], source: Uuid) -> Result<Vec<Value>, ImportFailure> {
    let mut records = rows(raw)?.into_iter();
    let header = records.next().ok_or_else(unavailable)?;
    if header["type"] != "session" || header["id"].as_str() != Some(&source.to_string()) {
        return Err(unavailable());
    }
    let mut entries = HashMap::new();
    let mut leaf = None;
    for record in records {
        let id = record["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(unavailable)?
            .to_owned();
        if let Some(parent) = record["parentId"].as_str()
            && !entries.contains_key(parent)
        {
            return Err(unavailable());
        }
        if entries.insert(id.clone(), record).is_some() {
            return Err(unavailable());
        }
        leaf = Some(id);
    }
    let mut branch = Vec::new();
    let mut cursor = leaf;
    while let Some(id) = cursor {
        let entry = entries.remove(&id).ok_or_else(unavailable)?;
        cursor = entry["parentId"].as_str().map(str::to_owned);
        branch.push(entry);
    }
    branch.reverse();
    Ok(branch)
}

/// The text parts of one pi message as (role, text); `calls` remembers tool names.
fn pi_message_parts(
    message: &Value,
    calls: &mut HashMap<String, String>,
) -> Result<Vec<(&'static str, String)>, ImportFailure> {
    let mut parts = Vec::new();
    match message["role"].as_str() {
        Some("user") => parts.push(("user", plain_text(&message["content"])?)),
        Some("assistant") => {
            for block in message["content"].as_array().ok_or_else(unavailable)? {
                match block["type"].as_str() {
                    Some("text") => parts.push((
                        "assistant",
                        block["text"].as_str().ok_or_else(unavailable)?.to_owned(),
                    )),
                    Some("thinking") => {}
                    Some("toolCall") => {
                        let id = block["id"].as_str().ok_or_else(unavailable)?;
                        let name = block["name"].as_str().ok_or_else(unavailable)?;
                        calls.insert(id.to_owned(), name.to_owned());
                        let arguments = block.get("arguments").unwrap_or(&Value::Null);
                        parts.push((
                            "assistant",
                            format!(
                                "Historical pi tool call (reference only): {name}\n{arguments}"
                            ),
                        ));
                    }
                    Some("image") => parts.push(("assistant", attachment_note("image"))),
                    _ => return Err(unavailable()),
                }
            }
        }
        Some("toolResult") => {
            let call = message["toolCallId"].as_str().ok_or_else(unavailable)?;
            // The call itself may be older than the compaction.
            let name = calls.remove(call).unwrap_or_else(|| "unknown".into());
            let failed = if message["isError"] == true {
                " (failed)"
            } else {
                ""
            };
            let result = plain_text(&message["content"])?;
            parts.push((
                "user",
                format!("Historical pi tool result{failed} (reference only): {name}\n{result}"),
            ));
        }
        Some("bashExecution") => {
            if message["excludeFromContext"] != true {
                let command = message["command"].as_str().ok_or_else(unavailable)?;
                let output = message["output"].as_str().unwrap_or_default();
                parts.push((
                    "user",
                    format!("Historical pi shell command (reference only): {command}\n{output}"),
                ));
            }
        }
        // pi's own system prompt; the target tool has its own.
        Some("system") => {}
        _ => return Err(unavailable()),
    }
    Ok(parts)
}

/// Applies pi's `context_edit` entries: the latest edit of an entry omits it (`null`) or replaces
/// its content.
fn apply_context_edits(branch: &mut Vec<Value>) -> Result<(), ImportFailure> {
    let mut edits = HashMap::new();
    for entry in branch.iter().filter(|e| e["type"] == "context_edit") {
        let target = entry["targetId"].as_str().ok_or_else(unavailable)?;
        let replacement = entry.get("replacement").ok_or_else(unavailable)?;
        edits.insert(target.to_owned(), replacement.clone());
    }
    branch.retain_mut(|entry| {
        let Some(edit) = entry["id"].as_str().and_then(|id| edits.get(id)) else {
            return entry["type"] != "context_edit";
        };
        let content = edit.get("content").unwrap_or(edit).clone();
        if entry["type"] == "message" {
            entry["message"]["content"] = content;
        } else {
            entry["content"] = content;
        }
        !edit.is_null()
    });
    Ok(())
}

/// The entries pi itself would send (ADR0563): from the latest compaction of the branch, its
/// summary, the entries it kept and everything after.
fn pi_context(mut branch: Vec<Value>) -> Vec<Value> {
    let Some(at) = branch.iter().rposition(|e| e["type"] == "compaction") else {
        return branch;
    };
    let first = branch[at]["firstKeptEntryId"]
        .as_str()
        .and_then(|id| branch[..at].iter().position(|e| e["id"] == id))
        .unwrap_or(at);
    let after = branch.split_off(at + 1);
    let summary = branch.pop();
    let kept = branch.split_off(first);
    summary
        .into_iter()
        // An older summary inside the kept range is already covered by the latest one.
        .chain(kept.into_iter().filter(|e| e["type"] != "compaction"))
        .chain(after)
        .collect()
}

/// The visible messages of the current pi branch, in order.
fn pi_selected(raw: &[u8], source: Uuid) -> Result<Vec<Selected>, ImportFailure> {
    let mut selected = Vec::new();
    let mut calls = HashMap::<String, String>::new();
    let mut context = pi_context(pi_branch(raw, source)?);
    apply_context_edits(&mut context)?;
    for entry in context {
        let timestamp = entry["timestamp"]
            .as_str()
            .filter(|t| epoch_millis(t).is_some())
            .ok_or_else(unavailable)?;
        let (parts, background) = match entry["type"].as_str() {
            Some("message") => (pi_message_parts(&entry["message"], &mut calls)?, false),
            Some(kind @ ("compaction" | "branch_summary")) => {
                let summary = entry["summary"]
                    .as_str()
                    .filter(|summary| !summary.trim().is_empty())
                    .ok_or(ImportFailure::HistoryCompacted)?;
                let label = if kind == "compaction" {
                    "context"
                } else {
                    "abandoned branch"
                };
                let text = format!("Historical pi {label} summary (reference only):\n{summary}");
                (vec![("user", text)], false)
            }
            // Extension context reaches the model but is not part of the visible conversation.
            Some("custom_message") => (vec![("user", plain_text(&entry["content"])?)], true),
            Some(
                "model_change"
                | "thinking_level_change"
                | "label"
                | "session_info"
                | "usage"
                | "custom",
            ) => continue,
            _ => return Err(unavailable()),
        };
        selected.extend(parts.into_iter().map(|(role, text)| Selected {
            role,
            text,
            timestamp: timestamp.to_owned(),
            background,
        }));
    }
    if !selected
        .iter()
        .any(|m| !m.background && !m.text.trim().is_empty())
    {
        return Err(unavailable());
    }
    Ok(selected)
}

/// pi → Claude: a private Claude resume snapshot of the current pi branch (marker `pi`).
///
/// # Errors
/// Rejects incomplete, unknown or foreign records, unreadable summaries and oversize histories.
pub fn pi_claude_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
    version: &str,
) -> Result<Vec<u8>, ImportFailure> {
    if source.is_nil() {
        return Err(unavailable());
    }
    let mut writer = SnapshotWriter::new(source, directory, version, "pi");
    for message in pi_selected(raw, source)? {
        writer.write(
            message.role,
            &message.text,
            &json!(message.timestamp),
            message.background,
        )?;
    }
    Ok(writer.output)
}

/// pi → Codex: a Claude-shaped selected session for Codex's own importer (marker `pi`).
///
/// # Errors
/// The rejections of `pi_claude_snapshot`.
pub fn pi_codex_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
) -> Result<Vec<u8>, ImportFailure> {
    let claude = pi_claude_snapshot(raw, source, directory, "")?;
    crate::claude_codex::labelled_snapshot(&claude, source, directory, "pi")
}

/// Claude target: every snapshot message, with its UUID, in the new session.
#[must_use]
pub fn pi_claude_import_evidence(source: Uuid, target: Uuid, snapshot: &[u8], fork: &[u8]) -> bool {
    crate::codex_claude::claude_import_evidence("pi", source, target, snapshot, fork)
}

/// Codex target: every snapshot message, in order, in the natively imported session.
#[must_use]
pub fn pi_codex_import_evidence(
    source: Uuid,
    target: Uuid,
    snapshot: &[u8],
    imported: &[u8],
) -> bool {
    crate::claude_codex::labelled_import_evidence("pi", source, target, snapshot, imported)
}

#[cfg(test)]
mod tests;
