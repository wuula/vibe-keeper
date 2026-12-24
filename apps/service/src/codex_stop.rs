//! Stop one native turn through the existing daemon, preserving device-owned receipts.
use super::conversations::{codex_adapter, codex_api_error, find_codex_session};
use super::{ServiceState, internal_error};
use vibe_integrations::{LiveCodex, LiveCodexError};
use vibe_protocol::{
    ApiError, ConversationStopRequest, ConversationStopResult, ErrorCode, ToolKind,
};

impl ServiceState {
    pub(super) async fn stop_codex_conversation(
        &self,
        request: &ConversationStopRequest,
        owner: Option<uuid::Uuid>,
    ) -> Result<ConversationStopResult, ApiError> {
        if let Some(target) = self.owned_codex_target(&request.session_id).await? {
            let _guard = self.guard_operations.lock().await;
            let _mutation = target.mutation(self).await?;
            target
                .native
                .prepare_interrupt(target.id, &request.native_turn_id)
                .await
                .map_err(stop_error)?;
            if let Some(device) = owner {
                self.check_interaction_device(device)?;
            }
            self.disable_guard_locked(&request.session_id)?;
            target.revalidate(self).await?;
            target
                .native
                .interrupt(target.id, &request.native_turn_id)
                .await
                .map_err(stop_error)?;
            return Ok(ConversationStopResult { accepted: true });
        }
        let runtime = self
            .session_runtime(ToolKind::Codex, &request.session_id)?
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "Codex integration is unavailable",
                    false,
                )
            })?;
        let target = request.session_id.clone();
        let (adapter, id, writer) = tokio::task::spawn_blocking(move || {
            let adapter = codex_adapter(&runtime)?;
            let session = find_codex_session(&adapter, &target)?;
            if session.is_subagent {
                return Err(stale_writer());
            }
            let writer = adapter
                .session_writer_process(session.native_id)
                .map_err(codex_api_error)?
                .ok_or_else(stale_writer)?;
            Ok((adapter, session.native_id, writer))
        })
        .await
        .map_err(|_| internal_error())??;
        let native = LiveCodex::connect(&adapter).await.map_err(stop_error)?;
        native
            .prepare_interrupt(id, &request.native_turn_id)
            .await
            .map_err(stop_error)?;
        let _guard_operation = self.guard_operations.lock().await;
        if let Some(device) = owner {
            self.check_interaction_device(device)?;
        }
        tokio::task::spawn_blocking(move || {
            if adapter
                .session_writer_process(id)
                .map_err(codex_api_error)?
                != Some(writer)
            {
                return Err(stale_writer());
            }
            Ok(())
        })
        .await
        .map_err(|_| internal_error())??;
        self.disable_guard_locked(&request.session_id)?;
        native
            .interrupt(id, &request.native_turn_id)
            .await
            .map_err(stop_error)?;
        Ok(ConversationStopResult { accepted: true })
    }
}

fn stale_writer() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "Codex session writer changed or is unavailable",
        false,
    )
}

fn stop_error(error: LiveCodexError) -> ApiError {
    match error {
        LiveCodexError::OutcomeUnknown | LiveCodexError::Disconnected => {
            ApiError::outcome_unknown("Codex stop could not be confirmed")
        }
        LiveCodexError::StaleRequest => ApiError::new(
            ErrorCode::StaleTarget,
            "the requested Codex turn is no longer running",
            false,
        ),
        LiveCodexError::Rejected => ApiError::new(
            ErrorCode::Conflict,
            "Codex rejected the stop operation",
            false,
        ),
        LiveCodexError::Unavailable | LiveCodexError::Incompatible => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "Codex stop connection is unavailable",
            false,
        ),
    }
}
