//! Pinned UI targets are revalidated independently of recent-observation updates.
use super::{OwnedCodexTarget, ServiceState, owner_error};
use crate::{internal_error, storage_api_error};
use vibe_protocol::{
    ApiError, ErrorCode, Revision, TerminalIntegration, UuidActionContext, UuidTargetRequest,
};
use vibe_storage::{ConversationGuardRepository, StorageError, WorkspaceRepository};

fn stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "session target changed; reopen settings",
        false,
    )
}

impl ServiceState {
    pub(crate) fn verify_uuid_read_target(
        &self,
        request: &UuidTargetRequest,
    ) -> Result<(), ApiError> {
        let db = self.database.lock().map_err(|_| internal_error())?;
        let record = WorkspaceRepository::new(&db)
            .get(request.terminal_id)
            .map_err(storage_api_error)?
            .filter(|r| r.host_generation == request.host_generation)
            .ok_or_else(stale)?;
        drop(db);
        let TerminalIntegration::CodexPostPromptV1 {
            runtime_generation,
            origins,
            ..
        } = self.post_prompt.overlay(record).integration
        else {
            return Err(stale());
        };
        if runtime_generation != request.runtime_generation
            || !origins.iter().any(|o| {
                o.session_id == request.session_id
                    && o.runtime_generation == request.runtime_generation
            })
        {
            return Err(stale());
        }
        Ok(())
    }

    pub(crate) async fn uuid_action_context(
        &self,
        request: UuidTargetRequest,
    ) -> Result<UuidActionContext, ApiError> {
        self.verify_uuid_read_target(&request)?;
        let target = self
            .owned_codex_target(&request.session_id)
            .await?
            .ok_or_else(|| owner_error("missing owner"))?;
        let _gate = target.mutation(self).await?;
        target.check_pinned(&request)?;
        let turn = target.turn_locked().await?;
        Ok(UuidActionContext {
            session_id: request.session_id.clone(),
            terminal_id: request.terminal_id,
            host_generation: request.host_generation,
            runtime_generation: request.runtime_generation,
            native_turn_id: turn.map(|t| t.id),
            expected_revision: self.uuid_guard_revision(&request.session_id)?,
        })
    }

    fn uuid_guard_revision(&self, id: &vibe_protocol::ToolSessionId) -> Result<Revision, ApiError> {
        let db = self.database.lock().map_err(|_| internal_error())?;
        match ConversationGuardRepository::new(&db).get(id) {
            Ok(record) => Ok(record.revision),
            Err(StorageError::NotFound) => Ok(Revision::new(0)),
            Err(e) => Err(storage_api_error(e)),
        }
    }

    /// The caller holds the global guard-operation lock; keep the runtime gate through mutation.
    pub(crate) async fn validate_uuid_guard_context(
        &self,
        context: &UuidActionContext,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, ApiError> {
        let request = context.target();
        self.verify_uuid_read_target(&request)?;
        let target = self
            .owned_codex_target(&context.session_id)
            .await?
            .ok_or_else(stale)?;
        let gate = target.mutation(self).await?;
        target.check_pinned(&request)?;
        if target.turn_locked().await?.map(|t| t.id) != context.native_turn_id
            || self.uuid_guard_revision(&context.session_id)? != context.expected_revision
        {
            return Err(stale());
        }
        target.revalidate(self).await?;
        Ok(gate)
    }
}

impl OwnedCodexTarget {
    fn check_pinned(&self, request: &UuidTargetRequest) -> Result<(), ApiError> {
        if self.terminal.terminal_id != request.terminal_id
            || self.terminal.host_generation != request.host_generation
            || self.runtime.runtime_generation != request.runtime_generation
        {
            return Err(stale());
        }
        Ok(())
    }
}

impl ServiceState {
    pub(crate) async fn dispatch_uuid_conversation(
        &self,
        request: &vibe_protocol::Request<serde_json::Value>,
    ) -> Result<serde_json::Value, ApiError> {
        use crate::{decode_params, serialize_result};
        match request.method.as_str() {
            "conversation.uuid_context" => {
                match decode_params::<vibe_protocol::UuidTargetRequest>(request) {
                    Ok(params) => self
                        .uuid_action_context(params)
                        .await
                        .and_then(serialize_result),
                    Err(error) => Err(error),
                }
            }
            "conversation.uuid_validate" => {
                match decode_params::<vibe_protocol::UuidTargetRequest>(request) {
                    Ok(params) => self
                        .verify_uuid_read_target(&params)
                        .map(|()| serde_json::json!({})),
                    Err(error) => Err(error),
                }
            }
            "conversation.uuid_read" => {
                match decode_params::<vibe_protocol::UuidTargetRequest>(request) {
                    Ok(params) => {
                        async {
                            self.verify_uuid_read_target(&params)?;
                            self.read_conversation(vibe_protocol::ConversationReadRequest {
                                session_id: params.session_id,
                            })
                            .await
                            .and_then(serialize_result)
                        }
                        .await
                    }
                    Err(error) => Err(error),
                }
            }
            _ => Err(crate::invalid_request("unknown UUID method")),
        }
    }
}
