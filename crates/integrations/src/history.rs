use crate::history_text::{claude_text, input_text, internal_message, text_content};
use serde_json::Value;
use sha2::{Digest, Sha256};
use vibe_protocol::{
    ConversationDiagnostic, ConversationDiagnosticKind, ConversationHistory, ConversationMessage,
    ConversationRole,
};

const MAX_MESSAGES: usize = 512;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_DIAGNOSTICS: usize = 64;
const MAX_DIAGNOSTIC_BYTES: usize = 64 * 1024;
const MAX_DIAGNOSTIC_TEXT: usize = 8192;
/// Native turn identities stay within the bound the native fork call accepts.
const MAX_TURN_ID: usize = 128;

#[derive(Default)]
pub(crate) struct HistoryCollector {
    canonical: ConversationHistory,
    fallback: ConversationHistory,
    ordinal: u64,
    record_id: Option<String>,
    has_canonical: bool,
    /// Native task established by a start/context boundary in this continuous record window.
    /// Internal message metadata identifies a different scope and must never replace it.
    turn: Option<String>,
}

impl HistoryCollector {
    pub(crate) fn prefer_canonical(&mut self) {
        self.has_canonical = true;
    }
    /// The native task the last record belongs to, if a boundary proved it.
    pub(crate) fn turn(&self) -> Option<&str> {
        self.turn.as_deref()
    }
    pub(crate) fn record_id(&self) -> Option<&str> {
        self.record_id.as_deref()
    }
    pub(crate) fn set_record_identity(&mut self, session: &str, offset: u64, record: &[u8]) {
        let mut hash = Sha256::new();
        hash.update(b"vibe-message-v1\0");
        hash.update(session.as_bytes());
        hash.update(offset.to_le_bytes());
        hash.update(record);
        self.record_id = Some(format!("message-{:x}", hash.finalize()));
    }

    /// Summary discovery keeps only the newest visible identity, never message text.
    pub(crate) fn retain_latest_identity(&mut self) {
        for history in [&mut self.canonical, &mut self.fallback] {
            let keep_from = history.messages.len().saturating_sub(1);
            history.messages.drain(..keep_from);
            if let Some(message) = history.messages.last_mut() {
                message.text.clear();
            }
            history.diagnostics.clear();
        }
    }

    pub(crate) fn mark_truncated(&mut self) {
        self.canonical.truncated = true;
        self.fallback.truncated = true;
        // A skipped record may have changed the native task. Require a fresh boundary.
        self.turn = None;
    }
    pub(crate) fn codex(&mut self, record: &Value) {
        self.ordinal += 1;
        let payload = &record["payload"];
        let kind = record.get("type").and_then(Value::as_str);
        if kind == Some("turn_context")
            || (kind == Some("event_msg") && payload["type"] == "task_started")
        {
            // Missing or invalid boundary IDs invalidate the previous task as well.
            self.turn = turn_id(payload.get("turn_id"));
        }
        if let Some(text) = codex_error_text(record) {
            let id = self.record_id.as_deref().map_or_else(
                || format!("diagnostic-{}", self.ordinal),
                |id| format!("diagnostic-{id}"),
            );
            let turn = turn_id(payload.get("turn_id")).or_else(|| self.turn.clone());
            for history in [&mut self.canonical, &mut self.fallback] {
                push_diagnostic(
                    history,
                    id.clone(),
                    text,
                    turn.as_deref(),
                    recorded_at(record),
                    None,
                );
            }
        }
        if kind == Some("event_msg")
            && matches!(
                payload["type"].as_str(),
                Some("task_complete" | "turn_aborted")
            )
        {
            // Preserve the terminal error's identity above, but never attribute later orphan
            // messages to this task (or seed a task from a completion without a start).
            self.turn = None;
            return;
        }
        if kind == Some("response_item") && payload["type"] == "message" {
            let Some(role) = role(payload["role"].as_str()) else {
                return;
            };
            // Even a filtered canonical message rules out displaying its event mirror.
            self.has_canonical = true;
            if internal_message(payload) {
                return;
            }
            let mut text = text_content(
                &payload["content"],
                &["input_text", "output_text"],
                role == ConversationRole::User,
            );
            if text.is_empty()
                && role == ConversationRole::User
                && payload["content"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["type"] == "input_image"))
            {
                // Never expose data URLs or local paths from native records.
                "[图片]".clone_into(&mut text);
            }
            if !text.is_empty() {
                self.has_canonical = true;
                push(
                    &mut self.canonical,
                    self.record_id
                        .clone()
                        .unwrap_or_else(|| format!("message-{}", self.ordinal)),
                    role,
                    &text,
                    self.turn.as_deref(),
                    recorded_at(record),
                );
            }
        } else if kind == Some("event_msg") {
            if internal_message(payload) {
                return;
            }
            let role = match payload["type"].as_str() {
                Some("user_message") => ConversationRole::User,
                Some("agent_message") => ConversationRole::Assistant,
                _ => return,
            };
            if let Some(text) = payload["message"].as_str() {
                let text = if role == ConversationRole::User {
                    input_text(text)
                } else {
                    text
                };
                let turn = turn_id(payload.get("turn_id")).or_else(|| self.turn.clone());
                push(
                    &mut self.fallback,
                    self.record_id
                        .clone()
                        .unwrap_or_else(|| format!("message-{}", self.ordinal)),
                    role,
                    text,
                    turn.as_deref(),
                    recorded_at(record),
                );
            }
        }
    }

    pub(crate) fn claude(&mut self, record: &Value) {
        self.ordinal += 1;
        if let Some(text) = crate::claude_native::native_error_detail(record) {
            let id = self.record_id.as_deref().map_or_else(
                || format!("diagnostic-{}", self.ordinal),
                |id| format!("diagnostic-{id}"),
            );
            let after_message_id = self
                .canonical
                .messages
                .last()
                .map(|message| message.id.clone());
            push_diagnostic(
                &mut self.canonical,
                id,
                &text,
                None,
                recorded_at(record),
                after_message_id,
            );
            // An error-only transcript is still canonical history, even with no messages.
            self.has_canonical = true;
            return;
        }
        let Some(role) = role(record["type"].as_str()) else {
            return;
        };
        let Some(text) = claude_text(record) else {
            return;
        };
        push(
            &mut self.canonical,
            self.record_id
                .clone()
                .unwrap_or_else(|| format!("message-{}", self.ordinal)),
            role,
            &text,
            None,
            recorded_at(record),
        );
        self.has_canonical = true;
    }

    pub(crate) fn finish(self) -> ConversationHistory {
        if self.has_canonical {
            self.canonical
        } else {
            self.fallback
        }
    }
}

pub(crate) fn append_bounded(
    history: &mut ConversationHistory,
    mut continuation: ConversationHistory,
) {
    history.truncated |= continuation.truncated;
    history.messages.append(&mut continuation.messages);
    history.diagnostics.append(&mut continuation.diagnostics);
    trim(history);
}

/// Accept only native records whose structure explicitly classifies the value as an error.
fn codex_error_text(record: &Value) -> Option<&str> {
    if record.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    let payload = record.get("payload")?;
    match payload.get("type").and_then(Value::as_str) {
        Some("task_complete") => payload.get("error")?.get("message")?.as_str(),
        Some("error") => payload
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .or_else(|| payload.get("message").and_then(Value::as_str)),
        _ => None,
    }
}

/// Accepts only native turn identities the native fork call would also accept.
fn turn_id(value: Option<&Value>) -> Option<String> {
    let value = value?.as_str()?;
    (!value.is_empty() && value.len() <= MAX_TURN_ID && !value.chars().any(char::is_control))
        .then(|| value.to_owned())
}

fn role(value: Option<&str>) -> Option<ConversationRole> {
    match value {
        Some("user") => Some(ConversationRole::User),
        Some("assistant") => Some(ConversationRole::Assistant),
        _ => None,
    }
}

/// Preserve only this record's bounded timestamp; clients validate the date before displaying it.
fn recorded_at(record: &Value) -> Option<&str> {
    record.get("timestamp")?.as_str().filter(|value| {
        !value.is_empty() && value.len() <= 64 && !value.chars().any(char::is_control)
    })
}

fn push(
    history: &mut ConversationHistory,
    id: String,
    role: ConversationRole,
    text: &str,
    turn: Option<&str>,
    recorded_at: Option<&str>,
) {
    let mut text: String = text
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect();
    if text.trim().is_empty() {
        return;
    }
    if text.len() > MAX_BYTES {
        let marker = "[…较早内容已省略…]\n";
        let mut start = text.len() - (MAX_BYTES - marker.len());
        while !text.is_char_boundary(start) {
            start += 1;
        }
        text = format!("{marker}{}", &text[start..]);
        history.truncated = true;
    }
    history.messages.push(ConversationMessage {
        id,
        role,
        text,
        recorded_at: recorded_at.map(str::to_owned),
        native_turn_id: turn.map(str::to_owned),
    });
    trim(history);
}

fn push_diagnostic(
    history: &mut ConversationHistory,
    id: String,
    text: &str,
    turn: Option<&str>,
    recorded_at: Option<&str>,
    after_message_id: Option<String>,
) {
    let text: String = text
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect();
    if text.trim().is_empty() || text.len() > MAX_DIAGNOSTIC_TEXT {
        return;
    }
    history.diagnostics.push(ConversationDiagnostic {
        id,
        kind: ConversationDiagnosticKind::Error,
        after_message_id,
        text,
        recorded_at: recorded_at.map(str::to_owned),
        native_turn_id: turn.map(str::to_owned),
    });
    trim(history);
}

fn trim(history: &mut ConversationHistory) {
    let mut bytes: usize = history
        .messages
        .iter()
        .map(|message| message.text.len())
        .sum();
    while history.messages.len() > MAX_MESSAGES || bytes > MAX_BYTES {
        bytes -= history.messages.remove(0).text.len();
        history.truncated = true;
    }
    let mut diagnostic_bytes: usize = history
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.text.len())
        .sum();
    while history.diagnostics.len() > MAX_DIAGNOSTICS || diagnostic_bytes > MAX_DIAGNOSTIC_BYTES {
        diagnostic_bytes -= history.diagnostics.remove(0).text.len();
        history.truncated = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn old_message_contract_omits_unknown_times_and_roundtrips_native_times() {
        let mut message: ConversationMessage =
            serde_json::from_value(json!({"id":"old", "role":"user", "text":"body"}))
                .expect("old message");
        assert!(message.recorded_at.is_none());
        assert!(
            serde_json::to_value(&message)
                .unwrap()
                .get("recorded_at")
                .is_none()
        );
        message.recorded_at = Some("2026-10-06T05:00:00Z".into());
        let decoded: ConversationMessage =
            serde_json::from_value(serde_json::to_value(&message).unwrap()).unwrap();
        assert_eq!(decoded, message);
        let history: ConversationHistory = serde_json::from_value(json!({
            "messages": [{"id":"old", "role":"user", "text":"body"}],
            "truncated": false
        }))
        .expect("old history without diagnostics");
        assert!(history.diagnostics.is_empty());
        let diagnostic: ConversationDiagnostic = serde_json::from_value(json!({
            "id":"legacy-error", "kind":"error", "text":"bounded error"
        }))
        .expect("legacy diagnostic without message anchor");
        assert!(diagnostic.after_message_id.is_none());
        assert!(
            serde_json::to_value(diagnostic)
                .unwrap()
                .get("after_message_id")
                .is_none()
        );
        assert!(
            serde_json::to_value(&history)
                .unwrap()
                .get("diagnostics")
                .is_none()
        );
    }

    #[test]
    fn message_times_follow_visible_native_records_for_both_tools_and_fallback() {
        for tool in ["codex", "codex-event", "claude"] {
            let mut history = HistoryCollector::default();
            for (role, text, timestamp) in [
                ("user", "question", json!("2026-10-05T23:59:58.123+08:00")),
                ("assistant", "progress", json!("2026-10-06T00:00:02Z")),
                ("assistant", "final", json!("2026-10-06T00:00:04.567Z")),
                ("user", "old record", Value::Null),
                ("user", "numeric", json!(1_700_000_000)),
                ("user", "empty", json!("")),
                ("user", "oversized", json!("x".repeat(65))),
                ("user", "control", json!("2026-10-06\n")),
            ] {
                let record = match tool {
                    "codex" => {
                        json!({"type":"response_item", "timestamp":timestamp, "payload":{"type":"message", "role":role, "content":[{"type":"output_text", "text":text}]}})
                    }
                    "codex-event" => {
                        json!({"type":"event_msg", "timestamp":timestamp, "payload":{"type":if role == "user" { "user_message" } else { "agent_message" }, "message":text}})
                    }
                    _ => json!({"type":role, "timestamp":timestamp, "message":{"content":text}}),
                };
                if tool == "claude" {
                    history.claude(&record);
                } else {
                    history.codex(&record);
                }
            }
            // Newer hidden records and turn completion never overwrite visible message times.
            if tool == "claude" {
                history.claude(&json!({"type":"assistant", "timestamp":"2026-10-07T00:00:00Z", "message":{"content":[{"type":"thinking", "thinking":"PRIVATE"}]}}));
            } else {
                history.codex(&json!({"type":"event_msg", "timestamp":"2026-10-07T00:00:00Z", "payload":{"type":"task_complete"}}));
            }
            let result = history.finish();
            assert_eq!(result.messages.len(), 8, "{tool}");
            assert_eq!(
                result.messages[0].recorded_at.as_deref(),
                Some("2026-10-05T23:59:58.123+08:00")
            );
            assert_eq!(
                result.messages[1].recorded_at.as_deref(),
                Some("2026-10-06T00:00:02Z")
            );
            assert_eq!(
                result.messages[2].recorded_at.as_deref(),
                Some("2026-10-06T00:00:04.567Z")
            );
            assert!(
                result.messages[3..]
                    .iter()
                    .all(|message| message.recorded_at.is_none())
            );
        }
    }

    #[test]
    fn canonical_message_time_wins_over_event_mirror_time() {
        let mut history = HistoryCollector::default();
        history.codex(&json!({"type":"event_msg", "timestamp":"2026-10-06T01:00:00Z", "payload":{"type":"agent_message", "message":"answer"}}));
        history.codex(&json!({"type":"response_item", "timestamp":"2026-10-06T01:00:01Z", "payload":{"type":"message", "role":"assistant", "content":[{"type":"output_text", "text":"answer"}]}}));
        let result = history.finish();
        assert_eq!(result.messages.len(), 1);
        assert_eq!(
            result.messages[0].recorded_at.as_deref(),
            Some("2026-10-06T01:00:01Z")
        );
    }

    #[test]
    fn canonical_codex_text_avoids_mirrored_events_and_private_reasoning() {
        let mut history = HistoryCollector::default();
        history.codex(
            &json!({"type":"event_msg","payload":{"type":"user_message","message":"hello"}}),
        );
        history.codex(&json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}));
        history.codex(&json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"},{"type":"thinking","text":"PRIVATE"}]}}));
        let result = history.finish();
        assert_eq!(result.messages.len(), 2);
        assert_eq!(result.messages[1].text, "answer");
        assert!(!format!("{result:?}").contains("hello"));
        assert!(!format!("{result:?}").contains("answer"));
    }

    #[test]
    fn image_only_user_history_has_safe_placeholder_without_image_payload() {
        let mut history = HistoryCollector::default();
        history.codex(&json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,PRIVATE"}]}}));
        let output = history.finish();
        assert_eq!(output.messages.len(), 1);
        assert_eq!(output.messages[0].text, "[图片]");
        assert!(!serde_json::to_string(&output).unwrap().contains("PRIVATE"));
    }

    #[test]
    fn codex_projects_structured_errors_without_promoting_warnings_or_plain_text() {
        let mut history = HistoryCollector::default();
        history.codex(
            &json!({"type":"event_msg","timestamp":"2026-10-14T13:47:22Z","payload":{"type":"task_started","turn_id":"turn-a"}}),
        );
        history.codex(&json!({"type":"response_item","timestamp":"2026-10-14T13:47:23Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}}));
        history.codex(&json!({"type":"event_msg","timestamp":"2026-10-14T13:48:11Z","payload":{"type":"task_complete","turn_id":"turn-a","error":{"message":"temporary capacity error","codex_error_info":{"kind":"other"}}}}));
        history.codex(&json!({"type":"event_msg","payload":{"type":"warning","turn_id":"turn-a","message":"not an error"}}));
        history.codex(&json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"turn-b","reason":"interrupted"}}));
        history.codex(&json!({"type":"event_msg","payload":{"type":"agent_message","turn_id":"turn-b","message":"error: ordinary visible text"}}));
        let result = history.finish();
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].text, "temporary capacity error");
        assert_eq!(
            result.diagnostics[0].native_turn_id.as_deref(),
            Some("turn-a")
        );
        assert_eq!(
            result.diagnostics[0].recorded_at.as_deref(),
            Some("2026-10-14T13:48:11Z")
        );
        assert!(!format!("{:?}", result.diagnostics[0]).contains("capacity"));
    }

    #[test]
    fn codex_diagnostic_projection_is_bounded() {
        let mut history = HistoryCollector::default();
        history.codex(&json!({"type":"event_msg","payload":{"type":"task_complete","error":{"message":"x".repeat(MAX_DIAGNOSTIC_TEXT + 1)}}}));
        for index in 0..(MAX_DIAGNOSTICS + 2) {
            history.codex(&json!({"type":"event_msg","payload":{"type":"error","turn_id":format!("turn-{index}"),"message":"bounded"}}));
        }
        let result = history.finish();
        assert_eq!(result.diagnostics.len(), MAX_DIAGNOSTICS);
        assert!(result.truncated);
        assert_eq!(
            result.diagnostics[0].native_turn_id.as_deref(),
            Some("turn-2")
        );
    }

    #[test]
    fn codex_attributes_service_confirmed_turns_to_messages() {
        let mut history = HistoryCollector::default();
        history.codex(
            &json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-a"}}),
        );
        history.codex(&json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"first"}]}}));
        history.codex(&json!({"type":"turn_context","payload":{"turn_id":"turn-b"}}));
        history.codex(&json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"second"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn-b"}}}));
        let result = history.finish();
        assert_eq!(
            result
                .messages
                .iter()
                .map(|message| message.native_turn_id.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("turn-a"), Some("turn-b")]
        );
        let mut unproven = HistoryCollector::default();
        unproven.codex(&json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"orphan"}]}}));
        assert_eq!(unproven.finish().messages[0].native_turn_id, None);
        let mut boundary = HistoryCollector::default();
        boundary
            .codex(&json!({"type":"turn_context","payload":{"turn_id":"x".repeat(MAX_TURN_ID)}}));
        boundary.codex(&json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"at-boundary"}]}}));
        assert_eq!(
            boundary.finish().messages[0]
                .native_turn_id
                .as_deref()
                .map(str::len),
            Some(MAX_TURN_ID)
        );
        let mut oversized = HistoryCollector::default();
        oversized.codex(
            &json!({"type":"turn_context","payload":{"turn_id":"x".repeat(MAX_TURN_ID + 1)}}),
        );
        oversized.codex(&json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"too-long"}]}}));
        assert_eq!(oversized.finish().messages[0].native_turn_id, None);
    }

    #[test]
    fn expanded_history_keeps_long_replies_and_the_latest_utf8_tail() {
        for tool in ["codex", "claude"] {
            let mut history = HistoryCollector::default();
            for index in 0..200 {
                let text = format!("{index}:{}", "中文🙂".repeat(150));
                if tool == "codex" {
                    history.codex(&json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}}));
                } else {
                    history.claude(&json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}}));
                }
            }
            let result = history.finish();
            assert!(!result.truncated);
            assert_eq!(result.messages.len(), 200);
            assert!(result.messages[0].text.starts_with("0:"));
            assert!(result.messages[199].text.ends_with("中文🙂"));
        }
        let mut history = ConversationHistory::default();
        push(
            &mut history,
            "long".into(),
            ConversationRole::Assistant,
            &format!("{}最新结论🙂", "中文🙂".repeat(MAX_BYTES / 5)),
            None,
            None,
        );
        assert!(history.truncated);
        assert_eq!(history.messages.len(), 1);
        assert!(history.messages[0].text.starts_with("[…较早内容已省略…]"));
        assert!(history.messages[0].text.ends_with("最新结论🙂"));
        assert!(history.messages[0].text.len() <= MAX_BYTES);
    }

    fn canonical_reply(metadata_turn: &str) -> Value {
        json!({"type":"response_item","payload":{"type":"message","role":"assistant",
            "phase":"final_answer","content":[{"type":"output_text","text":"visible answer"}],
            "internal_chat_message_metadata_passthrough":{"turn_id":metadata_turn}}})
    }

    #[test]
    fn codex_task_boundaries_override_internal_message_turn_ids() {
        let mut history = HistoryCollector::default();
        history.codex(
            &json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"task-a"}}),
        );
        history.codex(&canonical_reply("request-a"));
        // Tool/diagnostic IDs must not change the surrounding task's identity.
        history.codex(&json!({"type":"event_msg","payload":{"type":"error","turn_id":"diagnostic-id","message":"transient"}}));
        history.codex(&canonical_reply("request-b"));
        history.codex(&json!({"type":"turn_context","payload":{"turn_id":"task-b"}}));
        history.codex(&canonical_reply("request-c"));
        let result = history.finish();
        assert_eq!(
            result
                .messages
                .iter()
                .map(|m| m.native_turn_id.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("task-a"), Some("task-a"), Some("task-b")]
        );
        assert_eq!(
            result.diagnostics[0].native_turn_id.as_deref(),
            Some("diagnostic-id")
        );
    }

    #[test]
    fn codex_unproven_or_closed_boundaries_never_inherit_metadata_identity() {
        let invalid_boundaries = [
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"task-a"}}),
            json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"task-a"}}),
            json!({"type":"event_msg","payload":{"type":"task_started"}}),
            json!({"type":"turn_context"}),
            json!({"type":"turn_context","payload":{"turn_id":""}}),
            json!({"type":"turn_context","payload":{"turn_id":"x".repeat(MAX_TURN_ID + 1)}}),
            json!({"type":"turn_context","payload":{"turn_id":"bad\nturn"}}),
        ];
        for boundary in invalid_boundaries {
            let mut history = HistoryCollector::default();
            history.codex(&canonical_reply("metadata-only"));
            history.codex(
                &json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"task-a"}}),
            );
            history.codex(&canonical_reply("internal-a"));
            history.codex(&boundary);
            history.codex(&canonical_reply("task-a"));
            history.codex(&json!({"type":"turn_context","payload":{"turn_id":"task-b"}}));
            history.codex(&canonical_reply("internal-b"));
            assert_eq!(
                history
                    .finish()
                    .messages
                    .iter()
                    .map(|m| m.native_turn_id.as_deref())
                    .collect::<Vec<_>>(),
                vec![None, Some("task-a"), None, Some("task-b")],
                "boundary: {boundary}"
            );
        }
    }

    #[test]
    fn codex_explicit_event_identity_does_not_seed_canonical_messages() {
        let mut history = HistoryCollector::default();
        history.codex(&json!({"type":"event_msg","payload":{"type":"agent_message","turn_id":"event-task","message":"event reply"}}));
        assert_eq!(
            history.fallback.messages[0].native_turn_id.as_deref(),
            Some("event-task")
        );
        history.codex(&canonical_reply("event-task"));
        assert_eq!(history.finish().messages[0].native_turn_id, None);
    }

    #[test]
    fn claude_keeps_text_blocks_and_bounds_history_on_utf8_boundaries() {
        let mut history = HistoryCollector::default();
        history.claude(&json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"PRIVATE"},{"type":"tool_use","input":"PRIVATE"},{"type":"text","text":"回答"}]}}));
        assert_eq!(history.canonical.messages[0].text, "回答");
        for _ in 0..(MAX_MESSAGES + 12) {
            history.claude(&json!({"type":"user","message":{"content":"中文".repeat(200)}}));
        }
        let result = history.finish();
        assert!(result.truncated);
        assert!(result.messages.len() <= MAX_MESSAGES);
        assert!(
            result
                .messages
                .iter()
                .map(|message| message.text.len())
                .sum::<usize>()
                <= MAX_BYTES
        );
        let mut large = HistoryCollector::default();
        large.claude(&json!({"type":"user","message":{"content":"中".repeat(MAX_BYTES)}}));
        assert!(large.finish().truncated);
    }
}

#[cfg(test)]
mod summary_identity_tests {
    use super::*;
    #[test]
    fn summary_uses_the_same_latest_identity_without_retaining_text() {
        for tool in ["codex", "claude"] {
            let mut full = HistoryCollector::default();
            let mut summary = HistoryCollector::default();
            for index in 0..5 {
                let record = if tool == "codex" {
                    serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"repeated answer"}]}})
                } else {
                    serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"repeated answer"}]}})
                };
                let bytes = serde_json::to_vec(&record).expect("record");
                for collector in [&mut full, &mut summary] {
                    collector.set_record_identity("test-session", index * 100, &bytes);
                    if tool == "codex" {
                        collector.codex(&record);
                    } else {
                        collector.claude(&record);
                    }
                }
                summary.retain_latest_identity();
            }
            let full = full.finish();
            let summary = summary.finish();
            assert_eq!(summary.messages.len(), 1);
            assert_eq!(
                summary.messages[0].id,
                full.messages.last().expect("message").id
            );
            assert!(summary.messages[0].text.is_empty());
        }
    }
}
