//! Explicit native session closure, with durable receipts and local automation shutdown.
use super::conversations::{codex_adapter, codex_api_error, verified_codex_guard_target};
use super::{ServiceState, decode_receipt, internal_error};
use vibe_integrations::{LiveCodex, LiveCodexError};
use vibe_protocol::{
    ApiError, ConversationCloseRequest, ConversationCloseResult, ErrorCode, ToolKind,
};

impl ServiceState {
    pub(super) async fn close_conversation(
        &self,
        request: ConversationCloseRequest,
    ) -> Result<ConversationCloseResult, ApiError> {
        let operation = self.session_operation(&request.session_id);
        let _operation = operation.lock().await;
        if let Some(receipt) = self.begin_or_replay(
            "conversation.close",
            request.session_id.as_str(),
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(receipt);
        }
        let outcome = self.close_codex_session(&request).await;
        // An unconfirmed native response may still have invalidated the old display snapshot.
        self.discovery_reads.invalidate();
        self.finish_conversation_action(request.operation_id, outcome)
    }

    async fn close_codex_session(
        &self,
        request: &ConversationCloseRequest,
    ) -> Result<ConversationCloseResult, ApiError> {
        if super::session_tool(&request.session_id)? != ToolKind::Codex {
            return Err(close_error(LiveCodexError::Unavailable));
        }
        if let Some(target) = self.owned_codex_target(&request.session_id).await? {
            let guard = self.guard_operations.lock().await;
            let _mutation = target.mutation(self).await?;
            let running = target
                .native
                .prepare_close(target.id)
                .await
                .map_err(close_error)?;
            self.disable_guard_locked(&request.session_id)?;
            self.disable_session_automations_locked(&request.session_id)
                .await?;
            drop(guard);
            target.revalidate(self).await?;
            target
                .native
                .close_prepared(target.id, running.as_deref())
                .await
                .map_err(close_error)?;
            return Ok(ConversationCloseResult { accepted: true });
        }
        let runtime = self
            .session_runtime(ToolKind::Codex, &request.session_id)?
            .ok_or_else(|| close_error(LiveCodexError::Unavailable))?;
        let target = request.session_id.clone();
        let started = std::time::Instant::now();
        let (adapter, id, writer, empty) = tokio::task::spawn_blocking(move || {
            let adapter = codex_adapter(&runtime)?;
            let (id, empty) = verified_codex_guard_target(&adapter, &target)?;
            let writer = adapter
                .session_writer_process(id)
                .map_err(codex_api_error)?
                .ok_or_else(|| close_error(LiveCodexError::StaleRequest))?;
            Ok((adapter, id, writer, empty))
        })
        .await
        .map_err(|_| internal_error())??;
        super::reads::phase("codex", "close_identity", started);
        let native = LiveCodex::connect(&adapter).await.map_err(close_error)?;
        let running = if empty {
            None
        } else {
            native.prepare_close(id).await.map_err(close_error)?
        };
        let adapter = tokio::task::spawn_blocking(move || {
            if adapter
                .session_writer_process(id)
                .map_err(codex_api_error)?
                != Some(writer)
            {
                return Err(close_error(LiveCodexError::StaleRequest));
            }
            Ok(adapter)
        })
        .await
        .map_err(|_| internal_error())??;
        // Keep session→guard lock order, but never hold the global guard lock for a writer scan.
        let guard_operation = self.guard_operations.lock().await;
        self.disable_guard_locked(&request.session_id)?;
        self.disable_session_automations_locked(&request.session_id)
            .await?;
        // The session lock excludes retries and re-enabling for this target. Do not hold
        // the global guard lock across native I/O and delay unrelated sessions' guards.
        drop(guard_operation);
        if empty {
            tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current().block_on(native.close_empty_thread(&adapter, id))
            })
            .await
            .map_err(|_| internal_error())?
            .map_err(close_error)?;
        } else {
            native
                .close_prepared(id, running.as_deref())
                .await
                .map_err(close_error)?;
        }
        super::reads::phase("codex", "close_total", started);
        Ok(ConversationCloseResult { accepted: true })
    }
}

fn close_error(error: LiveCodexError) -> ApiError {
    match error {
        LiveCodexError::OutcomeUnknown => {
            ApiError::outcome_unknown("Codex session closure could not be confirmed")
        }
        LiveCodexError::StaleRequest => ApiError::new(
            ErrorCode::StaleTarget,
            "Codex session changed; check its state before closing",
            false,
        ),
        LiveCodexError::Rejected => {
            ApiError::new(ErrorCode::Conflict, "Codex rejected session closure", false)
        }
        LiveCodexError::Unavailable
        | LiveCodexError::Incompatible
        | LiveCodexError::Disconnected => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "Codex session closure is unavailable",
            false,
        ),
    }
}
