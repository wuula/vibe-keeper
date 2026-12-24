//! Fresh display evidence, independent of input capabilities and cached transcript summaries.
use super::{
    ApiError, ConversationRuntimeStatus, ConversationSummary, ServiceState, claude_stop::Probe,
};
use vibe_integrations::{ClaudeNativeStatus, ClaudeSessionStatus, ClaudeTurnEndKind};
use vibe_protocol::ToolKind;

/// ADR0426: Claude writes its end marker up to ~0.1s after the registry turns idle. An open
/// transcript this soon after idle is still the reply, so the completion is not missed.
const NATIVE_END_SETTLE_MS: u64 = 1_500;

impl ServiceState {
    pub(super) async fn refresh_claude_status(
        &self,
        conversation: &mut ConversationSummary,
    ) -> Result<(), ApiError> {
        if conversation.tool != ToolKind::Claude || conversation.not_started {
            return Ok(());
        }
        // An unavailable observation must break continuity, including a formerly trusted key.
        conversation.status = ConversationRuntimeStatus::Unknown;
        conversation.native_turn_id = None;
        let hook = self
            .claude_observation(&conversation.session_id, Probe::Display)
            .await;
        if let Ok(observation) = &hook {
            conversation.status = match observation.status {
                ClaudeSessionStatus::Idle | ClaudeSessionStatus::Interrupted => {
                    ConversationRuntimeStatus::Idle
                }
                ClaudeSessionStatus::InProgress => ConversationRuntimeStatus::InProgress,
                ClaudeSessionStatus::Completed => ConversationRuntimeStatus::Completed,
                ClaudeSessionStatus::Failed => ConversationRuntimeStatus::Failed,
                ClaudeSessionStatus::Closed => ConversationRuntimeStatus::Closed,
            };
            // Stop requests recheck this exact Hook generation and process; fork stays unavailable.
            conversation.native_turn_id = observation.event_id.map(|event| {
                format!(
                    "claude-hook:{}:{}:{event}",
                    observation.process.process_id, observation.process.started_at,
                )
            });
        }
        let Ok(native) = self
            .claude_native_status_recent(&conversation.session_id)
            .await
        else {
            return Ok(());
        };
        if let Ok(Some(turn)) = self
            .claude_running_turn_from(&conversation.session_id, &native, Probe::Display)
            .await
        {
            conversation.status = ConversationRuntimeStatus::InProgress;
            conversation.native_turn_id = Some(turn.id);
        } else if hook.is_err() {
            self.apply_claude_native_end(conversation, &native).await;
        }
        Ok(())
    }

    /// ADR0426: without Hook evidence for the live process, Claude's own registry and transcript
    /// decide. Hook state always wins; anything unrecognized stays unknown.
    async fn apply_claude_native_end(
        &self,
        conversation: &mut ConversationSummary,
        native: &ClaudeNativeStatus,
    ) {
        if native.awaiting_user {
            conversation.status = ConversationRuntimeStatus::InProgress;
            return;
        }
        if native.busy {
            return;
        }
        let Ok(Some(runtime)) = self.session_runtime(ToolKind::Claude, &conversation.session_id)
        else {
            return;
        };
        let Ok(adapter) = super::conversations::claude_adapter(&runtime) else {
            return;
        };
        let session = conversation.session_id.clone();
        let Ok(Ok(end)) =
            tokio::task::spawn_blocking(move || adapter.native_turn_end(&session)).await
        else {
            return;
        };
        let Some(end) = end else {
            let settling = native.idle
                && native.status_updated_at_ms.is_some_and(|at| {
                    super::unix_time_millis().unwrap_or(0).saturating_sub(at) < NATIVE_END_SETTLE_MS
                });
            if settling {
                conversation.status = ConversationRuntimeStatus::InProgress;
            }
            return;
        };
        conversation.status = match end.kind {
            ClaudeTurnEndKind::Completed => ConversationRuntimeStatus::Completed,
            ClaudeTurnEndKind::Failed => ConversationRuntimeStatus::Failed,
            ClaudeTurnEndKind::Interrupted => ConversationRuntimeStatus::Idle,
        };
        conversation.native_turn_id = Some(format!("claude-transcript:{}", end.record_id));
    }
}
