//! Bounded native history windows with stable, exclusive message cursors.
use std::path::PathBuf;
use vibe_protocol::{ConversationHistory, ConversationHistoryPage, ToolKind};

pub(crate) const PAGE_SIZE: usize = 50;
#[derive(Debug, thiserror::Error)]
pub enum HistoryPageError {
    #[error("history unavailable")]
    Unavailable,
    #[error("history cursor expired")]
    StaleCursor,
}

pub(crate) struct HistoryFile {
    pub path: PathBuf,
    pub record_namespace: String,
    pub budget: u64,
}

#[cfg(test)]
pub(crate) fn page(
    files: Vec<HistoryFile>,
    tool: ToolKind,
    native: uuid::Uuid,
    before: Option<&str>,
) -> Result<ConversationHistoryPage, HistoryPageError> {
    page_limit(files, tool, native, before, PAGE_SIZE)
}

pub(crate) fn page_limit(
    files: Vec<HistoryFile>,
    tool: ToolKind,
    native: uuid::Uuid,
    before: Option<&str>,
    limit: usize,
) -> Result<ConversationHistoryPage, HistoryPageError> {
    let mut history = ConversationHistory::default();
    let mut found = before.is_none();
    let mut source_truncated = false;
    for file in files {
        let metadata =
            std::fs::symlink_metadata(&file.path).map_err(|_| HistoryPageError::Unavailable)?;
        if crate::is_unsafe_link(&metadata) || !metadata.is_file() {
            return Err(HistoryPageError::Unavailable);
        }
        let window = crate::jsonl::window(&file.path, file.budget)
            .map_err(|_| HistoryPageError::Unavailable)?;
        let header: serde_json::Value = serde_json::from_slice(
            window
                .bytes
                .split_inclusive(|b| *b == b'\n')
                .next()
                .ok_or(HistoryPageError::Unavailable)?,
        )
        .map_err(|_| HistoryPageError::Unavailable)?;
        let actual = if tool == ToolKind::Codex {
            header["payload"]["id"].as_str()
        } else {
            header["sessionId"].as_str()
        };
        if actual != Some(native.to_string().as_str()) {
            return Err(HistoryPageError::Unavailable);
        }
        source_truncated |= window.truncated;
        let mut collector = crate::history::HistoryCollector::default();
        let mut offset = 0;
        let mut reached = false;
        for line in window.bytes.split_inclusive(|b| *b == b'\n') {
            collector.set_record_identity(
                &file.record_namespace,
                window.original_offset(offset),
                line,
            );
            offset += line.len() as u64;
            if before.is_some() && collector.record_id() == before {
                found = true;
                reached = true;
            }
            // An incomplete final line is an in-flight native append, never a complete message.
            if !line.ends_with(b"\n") {
                break;
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let record: serde_json::Value =
                serde_json::from_slice(line).map_err(|_| HistoryPageError::Unavailable)?;
            // Match the normal reader's canonical-vs-event selection for the entire segment,
            // even when the first canonical message is the excluded cursor itself.
            if reached {
                if tool == ToolKind::Codex
                    && record["type"] == "response_item"
                    && record["payload"]["type"] == "message"
                {
                    collector.prefer_canonical();
                }
                continue;
            }
            if tool == ToolKind::Codex {
                collector.codex(&record);
            } else {
                collector.claude(&record);
            }
        }
        crate::history::append_bounded(&mut history, collector.finish());
        if reached {
            break;
        }
    }
    if !found {
        return Err(HistoryPageError::StaleCursor);
    }
    Ok(slice_limit(history, source_truncated, limit))
}

/// ADR0582: the finished Codex turn that contains the assistant message `message`.
pub(crate) fn codex_turn(
    files: Vec<HistoryFile>,
    message: &str,
) -> Result<crate::BranchPoint, crate::BranchError> {
    use crate::BranchError as E;
    let mut chosen: Option<String> = None;
    let mut finished = false;
    let mut latest_turn = true;
    for file in files {
        let window = crate::jsonl::window(&file.path, file.budget).map_err(|_| E::Unavailable)?;
        let mut collector = crate::history::HistoryCollector::default();
        let mut offset = 0;
        for line in window.bytes.split_inclusive(|b| *b == b'\n') {
            collector.set_record_identity(
                &file.record_namespace,
                window.original_offset(offset),
                line,
            );
            offset += line.len() as u64;
            if !line.ends_with(b"\n") || line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let record: serde_json::Value =
                serde_json::from_slice(line).map_err(|_| E::Unavailable)?;
            let payload = &record["payload"];
            let ends = record["type"] == "event_msg"
                && matches!(
                    payload["type"].as_str(),
                    Some("task_complete" | "turn_aborted")
                );
            finished |= ends && chosen.is_some() && chosen.as_deref() == collector.turn();
            collector.codex(&record);
            if collector.record_id() == Some(message) {
                if payload["role"] != "assistant" && payload["type"] != "agent_message" {
                    return Err(E::ReplyMissing);
                }
                chosen = Some(collector.turn().ok_or(E::Unavailable)?.to_owned());
            } else if let (Some(chosen), Some(turn)) = (&chosen, collector.turn())
                && chosen != turn
            {
                latest_turn = false;
            }
        }
    }
    let id = chosen.ok_or(E::ReplyMissing)?;
    if latest_turn && !finished {
        return Err(E::Unfinished);
    }
    Ok(crate::BranchPoint { id, latest_turn })
}

fn slice_limit(
    mut history: ConversationHistory,
    source_truncated: bool,
    limit: usize,
) -> ConversationHistoryPage {
    let more = history.messages.len() > limit || history.truncated;
    let from = history.messages.len().saturating_sub(limit);
    history.messages.drain(..from);
    let next_cursor = if more {
        history.messages.first().map(|m| m.id.clone())
    } else {
        None
    };
    history.truncated = next_cursor.is_some() || source_truncated;
    ConversationHistoryPage {
        history,
        next_cursor,
        source_truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;
    #[test]
    fn pages_past_the_old_512_message_window_with_identical_text_and_native_append() {
        for tool in [ToolKind::Codex, ToolKind::Claude] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("history.jsonl");
            let native = uuid::Uuid::new_v4();
            let header = if tool == ToolKind::Codex {
                serde_json::json!({"type":"session_meta","payload":{"id":native}})
            } else {
                serde_json::json!({"sessionId":native})
            };
            let mut data = format!("{header}\n");
            for i in 0..620 {
                let record = if tool == ToolKind::Codex {
                    serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"same","turn_id":format!("t{i}")}})
                } else {
                    serde_json::json!({"type":"user","sessionId":native,"message":{"role":"user","content":"same"},"uuid":format!("u{i}")})
                };
                writeln!(&mut data, "{record}").unwrap();
            }
            std::fs::write(&path, &data).unwrap();
            let read = |before: Option<&str>| {
                page(
                    vec![HistoryFile {
                        path: path.clone(),
                        record_namespace: "test:namespace".into(),
                        budget: 16 * 1024 * 1024,
                    }],
                    tool,
                    native,
                    before,
                )
            };
            let mut cursor = None;
            let mut ids = std::collections::HashSet::new();
            loop {
                let result = read(cursor.as_deref()).unwrap();
                assert!(result.history.messages.len() <= 50);
                for m in result.history.messages {
                    assert!(ids.insert(m.id));
                }
                cursor = result.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            assert_eq!(ids.len(), 620);
            assert!(matches!(
                read(Some("other-session-cursor")),
                Err(HistoryPageError::StaleCursor)
            ));
            let first = read(None).unwrap();
            data.push('\n');
            std::fs::write(&path, &data).unwrap();
            // The unchanged native message cursor remains valid across appends.
            assert!(read(first.next_cursor.as_deref()).is_ok());
        }
    }
    #[test]
    fn oldest_canonical_cursor_never_returns_its_earlier_event_mirror() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("history.jsonl");
        let native = uuid::Uuid::new_v4();
        let records = [
            serde_json::json!({"type":"session_meta","payload":{"id":native}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"same"}}),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"same"}]}}),
        ];
        let mut data = String::new();
        for record in records {
            writeln!(&mut data, "{record}").unwrap();
        }
        std::fs::write(&path, data).unwrap();
        let read = |cursor: Option<&str>| {
            page(
                vec![HistoryFile {
                    path: path.clone(),
                    record_namespace: "test".into(),
                    budget: 1024 * 1024,
                }],
                ToolKind::Codex,
                native,
                cursor,
            )
            .unwrap()
        };
        let latest = read(None);
        assert_eq!(latest.history.messages.len(), 1);
        assert!(
            read(Some(&latest.history.messages[0].id))
                .history
                .messages
                .is_empty()
        );
    }
}
