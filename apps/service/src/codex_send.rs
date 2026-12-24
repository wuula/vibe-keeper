//! Send through the existing writer engine; steer the exact running turn when busy.
use super::conversations::{codex_adapter, codex_api_error, find_codex_session};
use super::{ServiceState, internal_error};
use vibe_integrations::{LiveCodex, LiveCodexError};
use vibe_protocol::{
    ApiError, ConversationSendRequest, ConversationSendResult, ErrorCode, ToolKind,
};

impl ServiceState {
    pub(super) async fn send_codex_conversation(
        &self,
        request: &ConversationSendRequest,
        owner: Option<uuid::Uuid>,
    ) -> Result<ConversationSendResult, ApiError> {
        self.send_codex_conversation_input(request, owner, &[])
            .await
    }

    pub(super) async fn send_codex_conversation_input(
        &self,
        request: &ConversationSendRequest,
        owner: Option<uuid::Uuid>,
        images: &[String],
    ) -> Result<ConversationSendResult, ApiError> {
        if let Some(target) = self.owned_codex_target(&request.session_id).await? {
            return self.send_owned_codex(target, request, owner, images).await;
        }
        let runtime = self
            .session_runtime(ToolKind::Codex, &request.session_id)?
            .ok_or_else(|| send_error(LiveCodexError::Unavailable))?;
        let request = request.clone();
        let prepare_request = request.clone();
        let prepared_images = images.to_vec();
        let target = tokio::task::spawn_blocking(move || {
            let adapter = codex_adapter(&runtime)?;
            let session = match find_codex_session(&adapter, &prepare_request.session_id) {
                Ok(session) => session,
                Err(error) if error.code == ErrorCode::NotFound => {
                    return if prepared_images.is_empty() {
                        super::conversations::send_empty_codex(&adapter, &prepare_request)
                    } else {
                        super::conversations::send_empty_codex_input(
                            &adapter,
                            &prepare_request,
                            &prepared_images,
                        )
                    }
                    .map(Err);
                }
                Err(error) => return Err(error),
            };
            if session.is_subagent {
                return Err(send_error(LiveCodexError::StaleRequest));
            }
            let writer = adapter
                .session_writer_process(session.native_id)
                .map_err(codex_api_error)?
                .ok_or_else(|| send_error(LiveCodexError::StaleRequest))?;
            Ok(Ok((adapter, session.native_id, writer)))
        })
        .await
        .map_err(|_| internal_error())??;
        let (adapter, id, writer) = match target {
            Ok(target) => target,
            Err(result) => return Ok(result),
        };
        let native = LiveCodex::connect(&adapter).await.map_err(send_error)?;
        let running_turn = native.prepare_send(id).await.map_err(send_error)?;
        tokio::task::spawn_blocking(move || {
            if adapter
                .session_writer_process(id)
                .map_err(codex_api_error)?
                != Some(writer)
            {
                return Err(send_error(LiveCodexError::StaleRequest));
            }
            Ok(())
        })
        .await
        .map_err(|_| internal_error())??;
        if let Some(device) = owner {
            self.check_interaction_device(device)?;
        }
        let native_action_id = native
            .send_prepared_with_images(
                id,
                request
                    .operation_id
                    .to_string()
                    .parse()
                    .map_err(|_| internal_error())?,
                &request.text,
                images,
                running_turn.as_deref(),
            )
            .await
            .map_err(send_error)?;
        Ok(ConversationSendResult {
            accepted: true,
            native_action_id,
            session_id: None,
        })
    }
    async fn send_owned_codex(
        &self,
        target: super::codex_owner::OwnedCodexTarget,
        request: &ConversationSendRequest,
        owner: Option<uuid::Uuid>,
        images: &[String],
    ) -> Result<ConversationSendResult, ApiError> {
        let _mutation = target.mutation(self).await?;
        if target.record().await?.is_none() {
            if let Some(device) = owner {
                self.check_interaction_device(device)?;
            }
            target.revalidate(self).await?;
            let native = target.native.clone();
            let adapter = target.adapter.clone();
            let id = target.id;
            let request = request.clone();
            let images = images.to_vec();
            let native_action_id = tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current()
                    .block_on(
                        native.start_empty_turn_with_images(
                            &adapter,
                            id,
                            request
                                .operation_id
                                .to_string()
                                .parse()
                                .map_err(|_| internal_error())?,
                            &request.text,
                            &images,
                        ),
                    )
                    .map_err(send_error)
            })
            .await
            .map_err(|_| internal_error())??;
            return Ok(ConversationSendResult {
                accepted: true,
                native_action_id,
                session_id: None,
            });
        }
        let running = target
            .native
            .prepare_send(target.id)
            .await
            .map_err(send_error)?;
        if let Some(device) = owner {
            self.check_interaction_device(device)?;
        }
        target.revalidate(self).await?;
        let native_action_id = target
            .native
            .send_prepared_with_images(
                target.id,
                request
                    .operation_id
                    .to_string()
                    .parse()
                    .map_err(|_| internal_error())?,
                &request.text,
                images,
                running.as_deref(),
            )
            .await
            .map_err(send_error)?;
        Ok(ConversationSendResult {
            accepted: true,
            native_action_id,
            session_id: None,
        })
    }
}

pub(super) fn send_error(error: LiveCodexError) -> ApiError {
    match error {
        LiveCodexError::OutcomeUnknown | LiveCodexError::Disconnected => {
            ApiError::outcome_unknown("Codex message could not be confirmed")
        }
        LiveCodexError::StaleRequest => ApiError::new(
            ErrorCode::StaleTarget,
            "Codex session changed; refresh before sending",
            false,
        ),
        LiveCodexError::Rejected => {
            ApiError::new(ErrorCode::Conflict, "Codex rejected the message", false)
        }
        LiveCodexError::Unavailable | LiveCodexError::Incompatible => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "Codex message connection is unavailable",
            false,
        ),
    }
}
