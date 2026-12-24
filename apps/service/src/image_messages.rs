use super::{ServiceState, conversations::session_tool, decode_receipt};
use sha2::{Digest, Sha256};
use vibe_protocol::{
    ApiError, ConversationSendRequest, ConversationSendResult, ErrorCode, ToolKind, ToolSessionId,
};

impl ServiceState {
    pub(super) async fn send_image_message(
        &self,
        session: ToolSessionId,
        message: vibe_remote::RemoteImageMessageRequest,
        device: uuid::Uuid,
    ) -> Result<ConversationSendResult, ApiError> {
        if message.images.is_empty() {
            return Err(super::invalid_request("images required"));
        }
        vibe_integrations::image_input(&message.text, &message.images)
            .map_err(|_| super::invalid_request("invalid raster image or image limit"))?;
        let operation = self.session_operation(&session);
        let _operation = operation.lock().await;
        self.refuse_while_compacting(&session)?;
        let fingerprint = serde_json::json!({"kind":"image_message_v1","session_id":session,"operation_id":message.operation_id,"text":message.text,
            "image_sha256":message.images.iter().map(|s|format!("{:x}",Sha256::digest(s.as_bytes()))).collect::<Vec<_>>()});
        if let Some(receipt) = self.begin_or_replay_owned(
            "conversation.send",
            session.as_str(),
            None,
            message.operation_id,
            &fingerprint,
            Some(device),
        )? {
            return decode_receipt(receipt);
        }
        let outcome = async {
            self.check_interaction_device(device)?;
            if session_tool(&session)? == ToolKind::Pi {
                let request = ConversationSendRequest {
                    session_id: session,
                    operation_id: message.operation_id,
                    text: message.text,
                };
                return self.send_pi_input(&request, &message.images).await;
            }
            if session_tool(&session)? != ToolKind::Codex {
                return Err(ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "image input is unavailable for this runtime",
                    false,
                ));
            }
            let request = ConversationSendRequest {
                session_id: session,
                operation_id: message.operation_id,
                text: message.text,
            };
            self.send_codex_conversation_input(&request, Some(device), &message.images)
                .await
        }
        .await;
        self.finish_conversation_action(message.operation_id, outcome)
    }
}
