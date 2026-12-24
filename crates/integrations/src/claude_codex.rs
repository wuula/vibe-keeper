//! Selected visible Claude history, imported by Codex's own migration implementation.
use crate::{
    CodexAdapter,
    codex_claude::{MAX_SOURCE_BYTES, attachment_note},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use uuid::Uuid;
use vibe_protocol::ContinuationFailure as ImportFailure;

mod native;
#[cfg(test)]
mod tests;

pub use native::ClaudeCodexImportError;
const MAX_BYTES: usize = 16 * 1024 * 1024;
fn unavailable() -> ImportFailure {
    ImportFailure::HistoryIncomplete
}
fn identity(value: &Value) -> Result<Uuid, ImportFailure> {
    value
        .as_str()
        .and_then(|s| s.parse().ok())
        .filter(|u: &Uuid| !u.is_nil())
        .ok_or_else(unavailable)
}
fn records(raw: &[u8]) -> Result<Vec<Value>, ImportFailure> {
    if raw.len() > MAX_SOURCE_BYTES {
        return Err(ImportFailure::HistoryTooLarge);
    }
    if raw.is_empty() || !raw.ends_with(b"\n") {
        return Err(unavailable());
    }
    raw.split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).map_err(|_| unavailable()))
        .collect()
}

/// Builds a complete selected-session snapshot with historical tools represented as text.
/// # Errors
/// Rejects incomplete chains, foreign or duplicate records and unknown blocks.
pub fn claude_codex_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
    _version: &str,
) -> Result<Vec<u8>, ImportFailure> {
    labelled_snapshot(raw, source, directory, "claude")
}

/// The same selection for any Claude-shaped record; `tool` names the original source.
pub(crate) fn labelled_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
    tool: &str,
) -> Result<Vec<u8>, ImportFailure> {
    if source.is_nil() {
        return Err(unavailable());
    }
    let records = records(raw)?;
    let mut calls = HashMap::<String, String>::new();
    let mut output_parent = None;
    let mut output = Vec::new();
    let mut visible = 0;
    for index in active_records(&records, source)? {
        let record = &records[index];
        let id = identity(&record["uuid"])?;
        if record["isMeta"] == true || record["isApiErrorMessage"] == true {
            continue;
        }
        let role = record["type"].as_str().ok_or_else(unavailable)?;
        let message = &record["message"];
        if message.get("role").is_some_and(|r| r != role) {
            return Err(unavailable());
        }
        let text = visible_content(message, role, &mut calls, &mut visible)?;
        if text.trim().is_empty() {
            continue;
        }
        let timestamp = record["timestamp"]
            .as_str()
            .filter(|t| !t.is_empty())
            .ok_or_else(unavailable)?;
        serde_json::to_writer(
            &mut output,
            &json!({"type":role,"uuid":id,"parentUuid":output_parent,
            "sessionId":source,"cwd":directory,"timestamp":timestamp,"isSidechain":false,
            "message":{"role":role,"content":text},"vibeContextImport":{"sourceTool":tool}}),
        )
        .map_err(|_| unavailable())?;
        output.push(b'\n');
        output_parent = Some(id);
        if output.len() > MAX_BYTES {
            return Err(ImportFailure::HistoryTooLarge);
        }
    }
    if visible == 0 || output.is_empty() {
        return Err(unavailable());
    }
    Ok(output)
}

fn is_chat(record: &Value) -> bool {
    matches!(record["type"].as_str(), Some("user" | "assistant"))
}

/// The user/assistant records Claude itself would resume (ADR0563), in conversation order: the
/// branch of the newest message, back to the latest compaction on it. A compacted branch is its
/// summary, the messages the compaction kept, and everything after.
fn active_records(records: &[Value], source: Uuid) -> Result<Vec<usize>, ImportFailure> {
    let mut positions = HashMap::<Uuid, usize>::new();
    let mut parents = vec![None; records.len()];
    let mut leaf = None;
    for (index, record) in records.iter().enumerate() {
        if let Some(session) = record.get("sessionId")
            && identity(session)? != source
        {
            return Err(unavailable());
        }
        let chat = is_chat(record);
        if chat && (record.get("parentUuid").is_none() || record.get("sessionId").is_none()) {
            return Err(unavailable());
        }
        let Some(id) = record.get("uuid").map(identity).transpose()? else {
            if chat {
                return Err(unavailable());
            }
            continue;
        };
        parents[index] = match record.get("parentUuid") {
            None | Some(Value::Null) => None,
            Some(value) => Some(*positions.get(&identity(value)?).ok_or_else(unavailable)?),
        };
        if positions.insert(id, index).is_some() {
            return Err(unavailable());
        }
        if chat && record["isSidechain"] != true {
            leaf = Some(index);
        }
    }
    let leaf = leaf.ok_or_else(unavailable)?;
    let kept = |boundary: usize| -> Vec<usize> {
        records[boundary]["compactMetadata"]["preservedMessages"]["uuids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| positions.get(&identity(id).ok()?).copied())
            .filter(|index| *index < boundary)
            .collect()
    };
    let boundaries: Vec<_> = (0..records.len())
        .filter(|index| records[*index]["subtype"] == "compact_boundary")
        .collect();
    let mut chain = HashSet::new();
    let mut cursor = Some(leaf);
    let mut boundary = None;
    // Parents always precede their children, so this walk ends.
    while let Some(index) = cursor {
        if boundaries.contains(&index) {
            boundary = Some(index);
            break;
        }
        chain.insert(index);
        cursor = parents[index];
        if records[index]["isCompactSummary"] == true {
            boundary = cursor.filter(|parent| boundaries.contains(parent));
            break;
        }
        // A message after a compaction may continue from one the compaction kept.
        if let Some(parent) = cursor
            && let Some(between) = boundaries
                .iter()
                .rev()
                .find(|b| parent < **b && **b < index && kept(**b).contains(&parent))
        {
            boundary = Some(*between);
            break;
        }
    }
    if let Some(boundary) = boundary {
        let summary = (boundary..records.len())
            .find(|i| records[*i]["isCompactSummary"] == true && parents[*i] == Some(boundary))
            .ok_or(ImportFailure::HistoryCompacted)?;
        chain.insert(summary);
    }
    if chain.iter().any(|i| records[*i]["isSidechain"] == true) {
        return Err(unavailable());
    }
    let summary = chain
        .iter()
        .copied()
        .find(|i| records[*i]["isCompactSummary"] == true);
    add_parallel_tools(records, summary.unwrap_or(0)..leaf, &mut chain);
    let mut rest: Vec<_> = chain
        .iter()
        .copied()
        .filter(|i| Some(*i) != summary)
        .collect();
    rest.sort_unstable();
    let mut ordered: Vec<_> = summary.into_iter().collect();
    ordered.extend(boundary.map(kept).unwrap_or_default());
    ordered.extend(rest);
    ordered.retain(|i| is_chat(&records[*i]));
    Ok(ordered)
}

/// Claude writes one record per tool call of a parallel reply and hangs each result off its own
/// call, so the parent chain alone sees a single one of them.
fn add_parallel_tools(
    records: &[Value],
    range: std::ops::Range<usize>,
    chain: &mut HashSet<usize>,
) {
    let blocks = |index: usize, kind: &'static str, key: &'static str| {
        records[index]["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(move |block| block["type"] == kind)
            .filter_map(move |block| block[key].as_str())
    };
    let replies: HashSet<_> = chain
        .iter()
        .filter(|i| records[**i]["type"] == "assistant")
        .filter_map(|i| records[*i]["message"]["id"].as_str())
        .collect();
    for index in range.clone() {
        if records[index]["type"] == "assistant"
            && records[index]["isSidechain"] != true
            && records[index]["message"]["id"]
                .as_str()
                .is_some_and(|id| replies.contains(id))
        {
            chain.insert(index);
        }
    }
    let calls: HashSet<_> = chain
        .iter()
        .flat_map(|i| blocks(*i, "tool_use", "id"))
        .collect();
    let mut answered: HashSet<_> = chain
        .iter()
        .flat_map(|i| blocks(*i, "tool_result", "tool_use_id"))
        .collect();
    for index in range {
        if records[index]["type"] == "user"
            && records[index]["isSidechain"] != true
            && !chain.contains(&index)
        {
            let results: Vec<_> = blocks(index, "tool_result", "tool_use_id").collect();
            if !results.is_empty()
                && results
                    .iter()
                    .all(|id| calls.contains(id) && !answered.contains(id))
            {
                answered.extend(results);
                chain.insert(index);
            }
        }
    }
}

fn visible_content(
    message: &Value,
    role: &str,
    calls: &mut HashMap<String, String>,
    visible: &mut usize,
) -> Result<String, ImportFailure> {
    let mut text = Vec::new();
    match &message["content"] {
        Value::String(value) => {
            *visible += usize::from(!value.trim().is_empty());
            text.push(value.clone());
        }
        Value::Array(blocks) => {
            for block in blocks {
                match block["type"].as_str() {
                    Some("text") => {
                        let value = block["text"].as_str().ok_or_else(unavailable)?;
                        *visible += usize::from(!value.trim().is_empty());
                        text.push(value.to_owned());
                    }
                    Some("thinking" | "redacted_thinking") => {}
                    Some(kind @ ("image" | "document")) => text.push(attachment_note(kind)),
                    Some("tool_use") if role == "assistant" => {
                        let call = block["id"].as_str().ok_or_else(unavailable)?;
                        let name = block["name"].as_str().ok_or_else(unavailable)?;
                        let input = block.get("input").ok_or_else(unavailable)?;
                        calls.insert(call.to_owned(), name.to_owned());
                        text.push(format!(
                            "Historical Claude tool call (reference only): {name}\n{input}"
                        ));
                    }
                    Some("tool_result") if role == "user" => {
                        let call = block["tool_use_id"].as_str().ok_or_else(unavailable)?;
                        // The call itself may be older than the compaction.
                        let name = calls.remove(call).unwrap_or_else(|| "unknown".into());
                        let value = plain_result(&block["content"])?;
                        text.push(format!(
                            "Historical Claude tool result (reference only): {name}\n{value}"
                        ));
                    }
                    _ => return Err(unavailable()),
                }
            }
        }
        _ => return Err(unavailable()),
    }
    Ok(text.join("\n"))
}
fn plain_result(value: &Value) -> Result<String, ImportFailure> {
    match value {
        Value::Null => return Ok(String::new()),
        Value::String(text) => return Ok(text.clone()),
        _ => {}
    }
    value
        .as_array()
        .ok_or_else(unavailable)?
        .iter()
        .map(|block| match block["type"].as_str() {
            Some("text") => block["text"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(unavailable),
            Some(kind @ ("image" | "document")) => Ok(attachment_note(kind)),
            Some("tool_reference") => Ok(format!(
                "Tool found: {}",
                block["tool_name"].as_str().ok_or_else(unavailable)?
            )),
            _ => Err(unavailable()),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|text| text.join("\n"))
}

/// Verifies all selected messages in order in an independently authenticated native target.
#[must_use]
pub fn claude_codex_import_evidence(
    source: Uuid,
    target: Uuid,
    snapshot: &[u8],
    imported: &[u8],
) -> bool {
    labelled_import_evidence("claude", source, target, snapshot, imported)
}

pub(crate) fn labelled_import_evidence(
    tool: &str,
    source: Uuid,
    target: Uuid,
    snapshot: &[u8],
    imported: &[u8],
) -> bool {
    if source.is_nil() || target.is_nil() || source == target {
        return false;
    }
    let (Ok(expected), Ok(actual)) = (records(snapshot), records(imported)) else {
        return false;
    };
    if actual
        .first()
        .is_none_or(|r| r["type"] != "session_meta" || r["payload"]["id"] != target.to_string())
    {
        return false;
    }
    let mut messages = actual
        .iter()
        .filter(|r| r["type"] == "response_item" && r["payload"]["type"] == "message");
    !expected.is_empty()
        && expected.iter().all(|record| {
            let Some(actual) = messages.next() else {
                return false;
            };
            let payload = &actual["payload"];
            record["sessionId"] == source.to_string()
                && record["vibeContextImport"]["sourceTool"] == tool
                && payload["role"] == record["type"]
                && payload["content"].as_array().is_some_and(|blocks| {
                    blocks.len() == 1
                        && matches!(
                            blocks[0]["type"].as_str(),
                            Some("input_text" | "output_text")
                        )
                        && blocks[0]["text"] == record["message"]["content"]
                })
        })
}
