//! Bounded, body-free terminal reply receipts and the local three-state read.
use std::collections::{HashMap, VecDeque};

use vibe_protocol::{
    ApiError, ConversationHistory, ConversationMessage, ConversationReadResult, ConversationRole,
    ConversationRuntimeStatus, ConversationSummary, ConversationTerminalReplyRequest,
    ConversationTerminalReplyResult, ConversationTerminalStatus, TerminalReplyReason, ToolKind,
    ToolSessionId,
};

use super::{
    ServiceState, claude_adapter, claude_api_error, codex_adapter, codex_api_error, internal_error,
    invalid_request,
};

/// Recent terminal turns retained per session, and sessions retained overall.
const MAX_RECEIPTS_PER_SESSION: usize = 4;
const MAX_RECEIPT_SESSIONS: usize = 512;
/// The native turn identity bound shared with stop/fork requests.
const MAX_TERMINAL_TURN_ID: usize = 128;

#[derive(Debug, Clone)]
struct TerminalReplyReceipt {
    terminal_turn_id: String,
    status: ConversationTerminalStatus,
    assistant_message_id: Option<String>,
    recorded_at_ms: u64,
}

struct SessionReceipts {
    tool: ToolKind,
    receipts: VecDeque<TerminalReplyReceipt>,
}

impl Default for SessionReceipts {
    fn default() -> Self {
        Self {
            tool: ToolKind::Codex,
            receipts: VecDeque::new(),
        }
    }
}

/// In-memory evidence that this Service instance observed a terminal turn.
///
/// A receipt never stores a body, transcript path, or `SQLite` row. Service restart, source loss,
/// and capacity eviction drop it, and callers must then degrade instead of guessing a reply.
#[derive(Default)]
pub(super) struct TerminalReplyRegistry {
    sessions: HashMap<String, SessionReceipts>,
    order: VecDeque<String>,
}

impl TerminalReplyRegistry {
    fn record(
        &mut self,
        session_id: &ToolSessionId,
        tool: ToolKind,
        terminal_turn_id: &str,
        status: ConversationTerminalStatus,
        assistant_message_id: Option<String>,
        now_ms: u64,
    ) {
        if terminal_turn_id.is_empty() || terminal_turn_id.len() > MAX_TERMINAL_TURN_ID {
            return;
        }
        let key = session_id.as_str().to_owned();
        let entry = self.sessions.entry(key.clone()).or_default();
        entry.tool = tool;
        // A Claude transcript cannot target an older turn, so a newer terminal event replaces the
        // previous receipt instead of risking a reply from the wrong turn.
        if tool == ToolKind::Claude {
            entry.receipts.clear();
        }
        if let Some(existing) = entry
            .receipts
            .iter_mut()
            .find(|receipt| receipt.terminal_turn_id == terminal_turn_id)
        {
            existing.status = status;
            existing.recorded_at_ms = now_ms;
            if assistant_message_id.is_some() {
                existing.assistant_message_id = assistant_message_id;
            }
        } else {
            entry.receipts.push_back(TerminalReplyReceipt {
                terminal_turn_id: terminal_turn_id.to_owned(),
                status,
                assistant_message_id,
                recorded_at_ms: now_ms,
            });
            while entry.receipts.len() > MAX_RECEIPTS_PER_SESSION {
                entry.receipts.pop_front();
            }
        }
        self.order.retain(|existing| existing != &key);
        self.order.push_back(key);
        while self.order.len() > MAX_RECEIPT_SESSIONS {
            if let Some(evicted) = self.order.pop_front() {
                self.sessions.remove(&evicted);
            }
        }
    }

    fn lookup(
        &self,
        session_id: &ToolSessionId,
        terminal_turn_id: &str,
    ) -> Option<(ToolKind, TerminalReplyReceipt)> {
        let entry = self.sessions.get(session_id.as_str())?;
        let receipt = entry
            .receipts
            .iter()
            .find(|receipt| receipt.terminal_turn_id == terminal_turn_id)?;
        Some((entry.tool, receipt.clone()))
    }

    #[cfg(test)]
    fn session_count(&self) -> usize {
        self.sessions.len()
    }
}

impl ServiceState {
    /// Records a body-free receipt whenever a finalized terminal turn is observed.
    pub(super) fn observe_terminal_reply(
        &self,
        conversation: &ConversationSummary,
        assistant_message_id: Option<String>,
    ) {
        let status = match conversation.status {
            ConversationRuntimeStatus::Completed => ConversationTerminalStatus::Completed,
            ConversationRuntimeStatus::Failed => ConversationTerminalStatus::Failed,
            _ => return,
        };
        let Some(turn_id) = conversation.native_turn_id.as_deref() else {
            return;
        };
        self.record_terminal_reply(
            &conversation.session_id,
            conversation.tool,
            turn_id,
            status,
            assistant_message_id,
        );
    }

    fn record_terminal_reply(
        &self,
        session_id: &ToolSessionId,
        tool: ToolKind,
        terminal_turn_id: &str,
        status: ConversationTerminalStatus,
        assistant_message_id: Option<String>,
    ) {
        let Ok(now_ms) = super::unix_time_millis() else {
            return;
        };
        if let Ok(mut registry) = self.terminal_replies.lock() {
            registry.record(
                session_id,
                tool,
                terminal_turn_id,
                status,
                assistant_message_id,
                now_ms,
            );
        }
    }

    /// Reads the bounded final assistant for one observed terminal turn.
    ///
    /// The receipt proves this instance observed the terminal boundary; the transcript is then
    /// re-read and re-validated so no text from another turn, session, or older reply is used.
    pub(super) async fn read_terminal_reply(
        &self,
        request: ConversationTerminalReplyRequest,
    ) -> Result<ConversationTerminalReplyResult, ApiError> {
        if request.terminal_turn_id.is_empty()
            || request.terminal_turn_id.len() > MAX_TERMINAL_TURN_ID
        {
            return Err(invalid_request("terminal turn identity is invalid"));
        }
        let lookup = self
            .terminal_replies
            .lock()
            .map_err(|_| internal_error())?
            .lookup(&request.session_id, &request.terminal_turn_id);
        let Some((tool, receipt)) = lookup else {
            return Ok(rejected(TerminalReplyReason::BaselineMissing));
        };
        if receipt.status != request.terminal_status {
            return Ok(rejected(TerminalReplyReason::IdentityMismatch));
        }
        let evidence = if tool == ToolKind::Pi {
            // ADR0396: only the live pi session whose current turn is the requested one.
            let turn = request.terminal_turn_id.clone();
            let expected = receipt.assistant_message_id.clone();
            self.pi_terminal_history(
                &request.session_id,
                &request.terminal_turn_id,
                move |history| final_reply(tool, history, &turn, expected.as_deref()).is_ok(),
            )
            .await?
        } else if tool == ToolKind::Antigravity {
            // ADR0401: the same rule for a live agy conversation.
            self.agy_terminal_history(&request.session_id, &request.terminal_turn_id)
                .await?
        } else {
            let Some(runtime) = self
                .terminal_reply_runtime(tool, &request.session_id)
                .await?
            else {
                return Ok(rejected(TerminalReplyReason::ReaderUnavailable));
            };
            let session_id = request.session_id.clone();
            let turn = request.terminal_turn_id.clone();
            let expected = receipt.assistant_message_id.clone();
            tokio::task::spawn_blocking(move || {
                read_terminal_history(&runtime, &session_id, tool, |history| {
                    final_reply(tool, history, &turn, expected.as_deref()).is_ok()
                })
            })
            .await
            .unwrap_or_else(|_| Err(internal_error()))?
        };
        let Some((history, record_too_large)) = evidence else {
            return Ok(rejected(TerminalReplyReason::SourceUnavailable));
        };
        let message = match final_reply(
            tool,
            &history,
            &request.terminal_turn_id,
            receipt.assistant_message_id.as_deref(),
        ) {
            Ok(message) => message,
            Err(TerminalReplyReason::TranscriptPending) if record_too_large => {
                return Ok(rejected(TerminalReplyReason::RecordTooLarge));
            }
            Err(reason) => return Ok(rejected(reason)),
        };
        let confirmed = message.clone();
        if receipt.assistant_message_id.as_deref() != Some(confirmed.id.as_str()) {
            self.record_terminal_reply(
                &request.session_id,
                tool,
                &request.terminal_turn_id,
                receipt.status,
                Some(confirmed.id.clone()),
            );
        }
        Ok(ConversationTerminalReplyResult::Confirmed { message: confirmed })
    }

    async fn terminal_reply_runtime(
        &self,
        tool: ToolKind,
        session_id: &ToolSessionId,
    ) -> Result<Option<super::ToolRuntimeConfig>, ApiError> {
        let owned = self.owned_codex_target(session_id).await?;
        let runtime = if let Some(target) = &owned {
            Some(super::ToolRuntimeConfig {
                executable: self
                    .codex
                    .as_ref()
                    .ok_or_else(internal_error)?
                    .executable
                    .clone(),
                home: target.adapter.home().to_path_buf(),
            })
        } else {
            self.session_runtime(tool, session_id)?
        };
        Ok(runtime)
    }
}

/// Selects the final assistant message of the observed terminal turn.
///
/// Codex records carry their turn. The other tools only have message order: a receipt may have
/// been taken while the reply was still being written, so assistant messages that directly
/// follow the recorded one belong to the same turn, while a user message ends it (ADR0574).
fn final_reply<'a>(
    tool: ToolKind,
    history: &'a ConversationHistory,
    turn: &str,
    expected: Option<&str>,
) -> Result<&'a ConversationMessage, TerminalReplyReason> {
    let messages = &history.messages;
    let assistant = |message: &&ConversationMessage| message.role == ConversationRole::Assistant;
    if tool == ToolKind::Codex {
        return messages
            .iter()
            .rev()
            .filter(assistant)
            .find(|message| message.native_turn_id.as_deref() == Some(turn))
            .ok_or(TerminalReplyReason::TranscriptPending);
    }
    let Some(expected) = expected else {
        return messages
            .iter()
            .rev()
            .find(assistant)
            .ok_or(TerminalReplyReason::TranscriptPending);
    };
    // The boundary this receipt proved is gone; another assistant must not be substituted.
    let recorded = messages
        .iter()
        .position(|message| message.id == expected)
        .ok_or(TerminalReplyReason::IdentityMismatch)?;
    messages[recorded..]
        .iter()
        .take_while(assistant)
        .last()
        .ok_or(TerminalReplyReason::IdentityMismatch)
}

/// Re-reads the requested session's bounded history without opening the native app-server.
///
/// The newest records normally hold the final reply. Only when `found` rejects them is the full
/// window parsed, which takes about a second for long sessions (ADR0574).
fn read_terminal_history(
    runtime: &super::ToolRuntimeConfig,
    session_id: &ToolSessionId,
    tool: ToolKind,
    found: impl Fn(&ConversationHistory) -> bool,
) -> Result<Option<(ConversationHistory, bool)>, ApiError> {
    match tool {
        ToolKind::Codex => {
            let adapter = codex_adapter(runtime)?;
            if let Ok(Some(session)) = adapter.read_recent_session(session_id)
                && let Some(history) = session.history
                && found(&history)
            {
                return Ok(Some((history, session.record_too_large)));
            }
            let session = adapter.read_session(session_id).map_err(codex_api_error)?;
            Ok(session.and_then(|session| {
                session
                    .history
                    .map(|history| (history, session.record_too_large))
            }))
        }
        ToolKind::Claude => {
            let adapter = claude_adapter(runtime)?;
            if let Ok(Some(session)) = adapter.read_recent_session(session_id)
                && let Some(history) = session.history
                && found(&history)
            {
                return Ok(Some((history, session.record_too_large)));
            }
            let session = adapter.read_session(session_id).map_err(claude_api_error)?;
            Ok(session.and_then(|session| {
                session
                    .history
                    .map(|history| (history, session.record_too_large))
            }))
        }
        ToolKind::Antigravity | ToolKind::Pi => Ok(None),
    }
}

fn rejected(reason: TerminalReplyReason) -> ConversationTerminalReplyResult {
    ConversationTerminalReplyResult::Rejected { reason }
}

/// Extracts the final assistant identity for the conversation's own current terminal turn.
pub(super) fn confirmed_message_id(result: &ConversationReadResult) -> Option<String> {
    if !matches!(
        result.conversation.status,
        ConversationRuntimeStatus::Completed | ConversationRuntimeStatus::Failed
    ) {
        return None;
    }
    let turn = result.conversation.native_turn_id.as_deref()?;
    let history = result.history.as_ref()?;
    match result.conversation.tool {
        ToolKind::Codex => history.messages.iter().rev().find(|message| {
            message.role == ConversationRole::Assistant
                && message.native_turn_id.as_deref() == Some(turn)
        }),
        ToolKind::Claude | ToolKind::Pi | ToolKind::Antigravity => history
            .messages
            .iter()
            .rev()
            .find(|message| message.role == ConversationRole::Assistant),
    }
    .map(|message| message.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(tool: &str, native: &str) -> ToolSessionId {
        ToolSessionId::parse(format!("{tool}:0123456789ab:{native}")).expect("session id")
    }

    const NATIVE: &str = "11111111-1111-1111-1111-111111111111";

    fn message(id: &str, turn: Option<&str>) -> ConversationMessage {
        ConversationMessage {
            id: id.to_owned(),
            role: ConversationRole::Assistant,
            text: "answer".into(),
            recorded_at: None,
            native_turn_id: turn.map(str::to_owned),
        }
    }

    #[test]
    fn receipts_are_body_free_bounded_and_turn_scoped() {
        let mut registry = TerminalReplyRegistry::default();
        let id = session("codex", NATIVE);
        for index in 0..10 {
            registry.record(
                &id,
                ToolKind::Codex,
                &format!("turn-{index}"),
                ConversationTerminalStatus::Completed,
                None,
                1,
            );
        }
        assert!(registry.lookup(&id, "turn-0").is_none());
        assert!(registry.lookup(&id, "turn-9").is_some());
        for index in 0..(MAX_RECEIPT_SESSIONS + 8) {
            let native = format!("{index:08}-1111-1111-1111-111111111111");
            let id = session("claude", &native);
            registry.record(
                &id,
                ToolKind::Claude,
                "turn",
                ConversationTerminalStatus::Completed,
                None,
                1,
            );
        }
        assert_eq!(registry.session_count(), MAX_RECEIPT_SESSIONS);
    }

    #[test]
    fn a_newer_claude_terminal_event_invalidates_the_previous_receipt() {
        let mut registry = TerminalReplyRegistry::default();
        let id = session("claude", NATIVE);
        registry.record(
            &id,
            ToolKind::Claude,
            "hook-1",
            ConversationTerminalStatus::Completed,
            Some("message-1".into()),
            1,
        );
        registry.record(
            &id,
            ToolKind::Claude,
            "hook-2",
            ConversationTerminalStatus::Failed,
            None,
            2,
        );
        assert!(registry.lookup(&id, "hook-1").is_none());
        let (tool, receipt) = registry.lookup(&id, "hook-2").expect("latest receipt");
        assert_eq!(tool, ToolKind::Claude);
        assert_eq!(receipt.status, ConversationTerminalStatus::Failed);
    }

    fn history(messages: &[(&str, ConversationRole)]) -> ConversationHistory {
        ConversationHistory {
            messages: messages
                .iter()
                .map(|(id, role)| ConversationMessage {
                    role: *role,
                    ..message(id, None)
                })
                .collect(),
            ..ConversationHistory::default()
        }
    }

    #[test]
    fn a_receipt_taken_mid_reply_advances_only_within_the_same_turn() {
        use ConversationRole::{Assistant, User};
        let history = history(&[
            ("question", User),
            ("progress", Assistant),
            ("final", Assistant),
            ("next-question", User),
            ("next-answer", Assistant),
        ]);
        let reply = |expected| {
            final_reply(ToolKind::Claude, &history, "hook-1", expected)
                .map(|message| message.id.as_str())
        };
        assert_eq!(reply(Some("progress")), Ok("final"));
        assert_eq!(reply(Some("final")), Ok("final"));
        assert_eq!(reply(Some("next-answer")), Ok("next-answer"));
        assert_eq!(reply(None), Ok("next-answer"));
        // A boundary that is gone, or never was an assistant, is not replaced by another reply.
        for expected in ["gone", "question"] {
            assert_eq!(
                reply(Some(expected)),
                Err(TerminalReplyReason::IdentityMismatch)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_long_session_reply_comes_from_the_newest_records_and_falls_back_to_the_full_read() {
        use std::{fmt::Write as _, os::unix::fs::PermissionsExt as _};
        let directory = tempfile::tempdir().expect("temp");
        let home = directory.path().join("claude-home");
        let project = home.join("projects/project");
        std::fs::create_dir_all(&project).expect("project");
        let executable = directory.path().join("claude");
        std::fs::write(&executable, "#!/bin/sh\necho '2.1.331 (Claude Code)'\n")
            .expect("executable");
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))
            .expect("mode");
        let runtime = super::super::ToolRuntimeConfig {
            executable,
            home: home.clone(),
        };
        let digest = vibe_integrations::session_home_digest(&home.canonicalize().expect("home"));
        let id = ToolSessionId::parse(format!("claude:{digest}:{NATIVE}")).expect("id");
        let reply = |text: &str| serde_json::json!({"type":"assistant","sessionId":NATIVE,"cwd":"/tmp","message":{"content":[{"type":"text","text":text}]}});
        let mut source = format!("{}\n", reply("early"));
        for _ in 0..8 {
            let padding = serde_json::json!({"type":"padding","data":"x".repeat(512 * 1024)});
            writeln!(source, "{padding}").expect("padding");
        }
        writeln!(source, "{}", reply("final")).expect("final");
        std::fs::write(project.join(format!("{NATIVE}.jsonl")), source).expect("transcript");

        let read = |found: &dyn Fn(&ConversationHistory) -> bool| {
            read_terminal_history(&runtime, &id, ToolKind::Claude, found)
                .expect("read")
                .expect("history")
                .0
        };
        let recent = read(&|_| true);
        assert!(recent.truncated);
        let full = read(&|_| false);
        assert!(!full.truncated);
        assert_eq!(full.messages.len(), 2);
        // Both reads name the same reply, so a receipt from one is valid for the other.
        assert_eq!(recent.messages.last(), full.messages.last());
        assert_eq!(full.messages[1].text, "final");
    }

    #[test]
    fn confirmed_message_id_uses_the_last_assistant_message() {
        let mut result = ConversationReadResult {
            error_detail: None,
            record_too_large: false,
            conversation: ConversationSummary {
                completion_pending: false,
                not_started: false,
                embedded_terminal: false,
                guard_enabled: false,
                display_name: None,
                latest_message_id: None,
                session_id: session("codex", NATIVE),
                tool: ToolKind::Codex,
                launch_config: None,
                config_file_state: None,
                session_config: None,
                working_directory: "/tmp".into(),
                created_at: None,
                updated_at: None,
                preview: String::new(),
                status: ConversationRuntimeStatus::Completed,
                actions: vibe_protocol::ConversationActions {
                    send_unavailable_reason: None,
                    send: false,
                    stop: false,
                    fork: false,
                    guard: false,
                },
                native_turn_id: Some("turn-1".into()),
            },
            history: Some(ConversationHistory::default()),
        };
        assert_eq!(confirmed_message_id(&result), None);
        let history = result.history.as_mut().expect("history");
        history.messages.push(message("message-1", Some("turn-1")));
        history
            .messages
            .push(message("message-other", Some("turn-2")));
        history.messages.push(ConversationMessage {
            id: "user-1".into(),
            role: ConversationRole::User,
            text: "question".into(),
            recorded_at: None,
            native_turn_id: None,
        });
        assert_eq!(confirmed_message_id(&result).as_deref(), Some("message-1"));
    }
}
