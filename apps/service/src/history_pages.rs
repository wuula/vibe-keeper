use super::{
    ServiceState,
    conversations::{claude_adapter, codex_adapter},
    internal_error,
};
use vibe_protocol::{
    ApiError, ConversationHistoryPage, ConversationReadRequest, ErrorCode, ToolKind, ToolSessionId,
};

impl ServiceState {
    pub(super) async fn conversation_history_page(
        &self,
        session: ToolSessionId,
        before: Option<String>,
    ) -> Result<ConversationHistoryPage, ApiError> {
        // Reuse admission and do not let a cursor grant access to a closed/unproven session.
        let initial = self
            .read_conversation(ConversationReadRequest {
                session_id: session.clone(),
            })
            .await?;
        if initial.conversation.not_started {
            return started_page(initial.history.unwrap_or_default(), before.as_deref());
        }
        let tool = super::conversations::session_tool(&session)?;
        if tool == ToolKind::Pi {
            return self.pi_history_page(&session, before).await;
        }
        if tool == ToolKind::Antigravity {
            return self.agy_history_page(&session, before).await;
        }
        let owner = self.owned_codex_target(&session).await?;
        if let Some(owner) = &owner {
            let adapter = owner.adapter.clone();
            let session = session.clone();
            let page = tokio::task::spawn_blocking(move || {
                adapter.read_history_page(&session, before.as_deref())
            })
            .await
            .map_err(|_| internal_error())?
            .map_err(|_| stale())?;
            owner.revalidate(self).await?;
            return Ok(page);
        }
        let runtime = self
            .session_runtime(tool, &session)?
            .ok_or_else(internal_error)?;
        let page = tokio::task::spawn_blocking(move || {
            let result = match tool {
                ToolKind::Codex => {
                    codex_adapter(&runtime)?.read_history_page(&session, before.as_deref())
                }
                ToolKind::Claude => {
                    claude_adapter(&runtime)?.read_history_page(&session, before.as_deref())
                }
                ToolKind::Antigravity | ToolKind::Pi => return Err(crate::tool_not_integrated()),
            };
            result.map_err(|e| match e {
                vibe_integrations::HistoryPageError::StaleCursor => stale(),
                vibe_integrations::HistoryPageError::Unavailable => ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "history unavailable",
                    false,
                ),
            })
        })
        .await
        .map_err(|_| internal_error())??;
        if let Some(owner) = owner {
            owner.revalidate(self).await?;
        }
        Ok(page)
    }
}
/// ADR0582: a conversation without its own record can still show the messages it was branched with.
fn started_page(
    mut history: vibe_protocol::ConversationHistory,
    before: Option<&str>,
) -> Result<ConversationHistoryPage, ApiError> {
    if let Some(cursor) = before {
        let end = history
            .messages
            .iter()
            .position(|message| message.id == cursor)
            .ok_or_else(stale)?;
        history.messages.truncate(end);
    }
    let source_truncated = history.truncated;
    let start = history.messages.len().saturating_sub(50);
    history.messages.drain(..start);
    let next_cursor = (start > 0).then(|| history.messages[0].id.clone());
    history.truncated |= start > 0;
    Ok(ConversationHistoryPage {
        history,
        next_cursor,
        source_truncated,
    })
}

fn stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "history cursor expired; reload recent history",
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_protocol::{ConversationHistory, ConversationMessage, ConversationRole};

    #[test]
    fn a_conversation_without_a_record_pages_through_its_branched_messages() {
        let history = ConversationHistory {
            messages: (0..120)
                .map(|index| ConversationMessage {
                    id: format!("m{index}"),
                    role: ConversationRole::User,
                    text: "text".into(),
                    recorded_at: None,
                    native_turn_id: None,
                })
                .collect(),
            ..ConversationHistory::default()
        };
        let page = |before| started_page(history.clone(), before).unwrap();
        assert_eq!(page(None).next_cursor.as_deref(), Some("m70"));
        let last = page(Some("m20"));
        assert_eq!(last.history.messages.len(), 20);
        assert_eq!(last.next_cursor, None);
        assert!(started_page(history.clone(), Some("gone")).is_err());
        let empty = started_page(ConversationHistory::default(), None).unwrap();
        assert!(empty.history.messages.is_empty() && empty.next_cursor.is_none());
    }
}
