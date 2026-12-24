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
            if before.is_some() {
                return Err(stale());
            }
            return Ok(ConversationHistoryPage {
                history: initial.history.unwrap_or_default(),
                next_cursor: None,
                source_truncated: false,
            });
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
fn stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "history cursor expired; reload recent history",
        false,
    )
}
