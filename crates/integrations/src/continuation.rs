//! Bounded visible-text export; no summarization, diagnostics, or execution state.
mod preview;
pub use preview::{HANDOFF_MAX_BYTES, HANDOFF_MAX_MESSAGES, continuation_preview};

/// Native mechanisms depend on source/Home evidence, never a CLI version allowlist.
#[must_use]
pub fn native_continuation_capability(
    source: vibe_protocol::ToolKind,
    target: vibe_protocol::ToolKind,
    _version: Option<&str>,
    same_home: bool,
    complete_record: bool,
) -> Option<vibe_protocol::ContinuationFailure> {
    use vibe_protocol::{ContinuationFailure as F, ToolKind as T};
    // pi forks read the source file from its own agent directory (ADR0391); agy has no native
    // fork (ADR0403) and only exports one-way into Codex/Claude/pi (ADR0413).
    if source != target
        || target == T::Antigravity
        || !complete_record
        || (matches!(target, T::Codex | T::Pi) && !same_home)
    {
        Some(F::NativeContinuationUnavailable)
    } else {
        None
    }
}

/// Checks native parent/boundary evidence after an exact target terminal proves the new ID.
/// No titles, timestamps, recent messages, or guessed discovery candidates establish identity.
#[must_use]
pub fn native_fork_evidence(
    tool: vibe_protocol::ToolKind,
    source: uuid::Uuid,
    target: uuid::Uuid,
    original: &[u8],
    fork: &[u8],
) -> bool {
    if source == target {
        return false;
    }
    let records = |bytes: &[u8]| -> Option<Vec<serde_json::Value>> {
        if !bytes.ends_with(b"\n") {
            return None;
        }
        bytes
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(serde_json::from_slice)
            .collect::<Result<Vec<_>, _>>()
            .ok()
    };
    let (Some(original_records), Some(target_records)) = (records(original), records(fork)) else {
        return false;
    };
    let Some(first) = target_records.first() else {
        return false;
    };
    match tool {
        vibe_protocol::ToolKind::Codex => {
            let payload = &first["payload"];
            let last = original_records
                .iter()
                .filter_map(|r| r["ordinal"].as_u64())
                .max()
                .and_then(|v| v.checked_add(1));
            first["type"] == "session_meta"
                && payload["id"].as_str() == Some(target.to_string().as_str())
                && payload["forked_from_id"].as_str() == Some(source.to_string().as_str())
                && last.is_some()
                && payload["forked_from_ordinal_exclusive"].as_u64() == last
                && payload["history_base"]["thread_id"].as_str()
                    == Some(source.to_string().as_str())
                && payload["history_base"]["end_byte_offset"].as_u64()
                    == Some(original.len() as u64)
                && payload["history_base"]["end_ordinal_exclusive"].as_u64() == last
        }
        vibe_protocol::ToolKind::Claude => {
            let inherited = original_records
                .iter()
                .filter(|r| matches!(r["type"].as_str(), Some("user" | "assistant")))
                .filter_map(|r| r["uuid"].as_str())
                .collect::<Vec<_>>();
            !inherited.is_empty()
                && first["sessionId"].as_str() == Some(target.to_string().as_str())
                && inherited.iter().all(|id| {
                    target_records.iter().any(|r| {
                        r["uuid"].as_str() == Some(*id)
                            && r["sessionId"].as_str() == Some(target.to_string().as_str())
                    })
                })
        }
        // ADR0387: no native fork adapter yet.
        vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => false,
    }
}

#[cfg(test)]
mod native_tests {
    use super::*;
    use vibe_protocol::{ContinuationFailure as F, ToolKind as T};
    #[test]
    fn pi_native_fork_needs_a_pi_source_in_the_same_home_and_a_complete_file() {
        assert_eq!(
            native_continuation_capability(T::Pi, T::Pi, Some("0.74.2"), true, true),
            None
        );
        for (source, same_home, complete_record) in [
            (T::Pi, false, true),
            (T::Pi, true, false),
            (T::Claude, true, true),
            (T::Codex, true, true),
        ] {
            assert_eq!(
                native_continuation_capability(
                    source,
                    T::Pi,
                    Some("0.74.2"),
                    same_home,
                    complete_record
                ),
                Some(F::NativeContinuationUnavailable)
            );
        }
        // A pi source never forks natively into another tool.
        assert_eq!(
            native_continuation_capability(T::Pi, T::Claude, Some("2.1.0"), true, true),
            Some(F::NativeContinuationUnavailable)
        );
    }

    #[test]
    fn codex_native_fork_accepts_any_version_and_keeps_home_and_record_gates() {
        assert_eq!(
            native_continuation_capability(T::Codex, T::Codex, Some("0.167.0"), true, true),
            None
        );
        for (source, same_home, complete_record) in [
            (T::Codex, false, true),
            (T::Codex, true, false),
            (T::Claude, true, true),
        ] {
            assert_eq!(
                native_continuation_capability(
                    source,
                    T::Codex,
                    Some("0.167.0"),
                    same_home,
                    complete_record
                ),
                Some(F::NativeContinuationUnavailable)
            );
        }
        for version in [
            None,
            Some("0.165.0"),
            Some("0.168.0"),
            Some("0.167.1"),
            Some("0.167.0-beta.1"),
        ] {
            assert_eq!(
                native_continuation_capability(T::Codex, T::Codex, version, true, true),
                None
            );
        }
    }
    #[test]
    fn claude_fork_accepts_any_version_and_requires_complete_records() {
        use vibe_protocol::{ContinuationFailure as F, ToolKind as T};
        for same_home in [true, false] {
            assert_eq!(
                native_continuation_capability(
                    T::Claude,
                    T::Claude,
                    Some("2.1.319"),
                    same_home,
                    true
                ),
                None
            );
            assert_eq!(
                native_continuation_capability(
                    T::Claude,
                    T::Claude,
                    Some("2.1.319"),
                    same_home,
                    false
                ),
                Some(F::NativeContinuationUnavailable)
            );
        }
        for version in [
            None,
            Some(""),
            Some("2.1.317"),
            Some("2.1.320"),
            Some("2.1.319-beta"),
        ] {
            assert_eq!(
                native_continuation_capability(T::Claude, T::Claude, version, false, true),
                None
            );
        }
    }

    #[test]
    fn capabilities_are_tool_and_home_specific() {
        assert_eq!(
            native_continuation_capability(T::Claude, T::Claude, Some("2.1.316"), false, true),
            None
        );
        assert_eq!(
            native_continuation_capability(T::Codex, T::Codex, Some("0.166.0"), true, true),
            None
        );
        assert_eq!(
            native_continuation_capability(T::Codex, T::Codex, Some("0.166.0"), false, true),
            Some(F::NativeContinuationUnavailable)
        );
        assert_eq!(
            native_continuation_capability(T::Claude, T::Codex, Some("0.166.0"), true, true),
            Some(F::NativeContinuationUnavailable)
        );
        assert_eq!(
            native_continuation_capability(T::Claude, T::Claude, Some("2.1.317"), true, true),
            None
        );
    }
    #[test]
    fn codex_confirmation_requires_exact_parent_and_selected_boundary() {
        let source = uuid::Uuid::new_v4();
        let target = uuid::Uuid::new_v4();
        let raw = b"{\"type\":\"event_msg\",\"ordinal\":12}\n";
        let payload = serde_json::json!({"type":"session_meta", "payload":{"id":target, "forked_from_id":source, "forked_from_ordinal_exclusive":13,"history_base":{"thread_id":source, "end_ordinal_exclusive":13, "end_byte_offset":raw.len()}}});
        let encode = |value: &serde_json::Value| format!("{value}\n").into_bytes();
        assert!(native_fork_evidence(
            T::Codex,
            source,
            target,
            raw,
            &encode(&payload)
        ));
        for pointer in [
            "/payload/forked_from_id",
            "/payload/history_base/end_byte_offset",
            "/payload/forked_from_ordinal_exclusive",
        ] {
            let mut wrong = payload.clone();
            *wrong.pointer_mut(pointer).unwrap() = serde_json::json!(0);
            assert!(!native_fork_evidence(
                T::Codex,
                source,
                target,
                raw,
                &encode(&wrong)
            ));
        }
        assert!(!native_fork_evidence(
            T::Codex,
            source,
            source,
            raw,
            &encode(&payload)
        ));
    }
    #[test]
    fn claude_confirmation_requires_inherited_native_message_ids() {
        let source = uuid::Uuid::new_v4();
        let target = uuid::Uuid::new_v4();
        let original = format!(
            "{}\n",
            serde_json::json!({"type":"user", "sessionId":source, "uuid":"selected-message"})
        );
        let fork = format!(
            "{}\n",
            serde_json::json!({"type":"user", "sessionId":target, "uuid":"selected-message"})
        );
        assert!(native_fork_evidence(
            T::Claude,
            source,
            target,
            original.as_bytes(),
            fork.as_bytes()
        ));
        assert!(!native_fork_evidence(
            T::Claude,
            source,
            target,
            original.as_bytes(),
            fork.replace("selected-message", "unrelated").as_bytes()
        ));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use vibe_protocol::{ConversationMessage, ConversationRole};
    fn message(id: usize, text: String) -> ConversationMessage {
        ConversationMessage {
            id: id.to_string(),
            role: ConversationRole::User,
            text,
            recorded_at: None,
            native_turn_id: None,
        }
    }
    #[test]
    fn keeps_recent_repeated_prose_and_code_without_keyword_filtering() {
        let messages: Vec<_> = (0..250)
            .map(|i| message(i, "thinking signature 中文\n```xml\n<x/>\n```".into()))
            .collect();
        let preview = continuation_preview(&messages, false);
        assert_eq!(preview.message_count, 200);
        assert_eq!(preview.first_message_id.as_deref(), Some("50"));
        assert_eq!(preview.last_message_id.as_deref(), Some("249"));
        assert!(preview.text.contains("thinking signature 中文"));
        assert!(preview.truncated);
        assert!(!format!("{preview:?}").contains("thinking"));
    }
    #[test]
    fn utf8_budget_and_control_sequences_are_safe() {
        let preview = continuation_preview(
            &[message(1, format!("\u{1b}[31m{}", "中🦀".repeat(9000)))],
            false,
        );
        assert!(preview.text.len() <= HANDOFF_MAX_BYTES);
        assert_eq!(preview.bytes as usize, preview.text.len());
        assert!(preview.truncated);
        assert!(!preview.text.contains('\u{1b}'));
    }
}
