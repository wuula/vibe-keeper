//! Shared operation receipt persistence and replay handling.
use super::{
    ApiError, BeginOperation, BeginResult, DeserializeOwned, ErrorCode, Method, ReceiptRepository,
    ReceiptResolution, ReceiptState, RequestDigest, ServiceState, StorageError, error_code_text,
    internal_error, storage_api_error, unix_time_millis,
};

impl ServiceState {
    pub(super) fn finish_conversation_action<T: serde::Serialize>(
        &self,
        operation_id: vibe_protocol::OperationId,
        outcome: Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        match outcome {
            Ok(result) => {
                self.resolve_succeeded(operation_id, &result)?;
                Ok(result)
            }
            Err(error) if error.code == ErrorCode::OutcomeUnknown => {
                self.resolve_unknown(operation_id)?;
                Err(error)
            }
            Err(error) => {
                self.resolve_failed(operation_id, error_code_text(&error))?;
                Err(error)
            }
        }
    }
}

impl ServiceState {
    pub(super) fn receipt_exists(
        &self,
        operation: vibe_protocol::OperationId,
    ) -> Result<bool, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        match ReceiptRepository::new(&database).get(operation) {
            Ok(_) => Ok(true),
            Err(StorageError::NotFound) => Ok(false),
            Err(error) => Err(storage_api_error(error)),
        }
    }

    pub(super) fn begin_or_replay<T: serde::Serialize>(
        &self,
        method: &str,
        target_id: &str,
        target_generation: Option<vibe_protocol::HostGeneration>,
        operation_id: vibe_protocol::OperationId,
        request: &T,
    ) -> Result<Option<vibe_storage::OperationReceipt>, ApiError> {
        self.begin_or_replay_owned(
            method,
            target_id,
            target_generation,
            operation_id,
            request,
            None,
        )
    }

    pub(super) fn begin_or_replay_owned<T: serde::Serialize>(
        &self,
        method: &str,
        target_id: &str,
        target_generation: Option<vibe_protocol::HostGeneration>,
        operation_id: vibe_protocol::OperationId,
        request: &T,
        owner: Option<uuid::Uuid>,
    ) -> Result<Option<vibe_storage::OperationReceipt>, ApiError> {
        let payload = serde_json::to_vec(request).map_err(|_| internal_error())?;
        let now = i64::try_from(unix_time_millis().map_err(|_| internal_error())?)
            .map_err(|_| internal_error())?;
        let database = self.database.lock().map_err(|_| internal_error())?;
        let repository = ReceiptRepository::new(&database);
        let expires_at_ms = match repository.get(operation_id) {
            Ok(receipt) => receipt.expires_at_ms,
            Err(StorageError::NotFound) => now.saturating_add(7 * 24 * 60 * 60 * 1000),
            Err(error) => return Err(storage_api_error(error)),
        };
        let operation = BeginOperation {
            operation_id,
            method: Method::parse(method).map_err(|_| internal_error())?,
            target_id: target_id.to_owned(),
            target_generation,
            request_digest: RequestDigest::sha256(&payload),
            expires_at_ms,
        };
        let begin = match owner {
            Some(device) if method == "conversation.respond" => {
                repository.begin_remote_interaction(&operation, device)
            }
            Some(device) if method == "conversation.stop" => {
                repository.begin_remote_stop(&operation, device)
            }
            Some(device) => repository.begin_remote_send(&operation, device),
            None => repository.begin(&operation),
        }
        .map_err(storage_api_error)?;
        Ok(match begin {
            BeginResult::Acquired(_) => None,
            BeginResult::Replay(receipt) => Some(receipt),
        })
    }

    pub(super) fn resolve_succeeded<T: serde::Serialize>(
        &self,
        operation_id: vibe_protocol::OperationId,
        result: &T,
    ) -> Result<(), ApiError> {
        let value = serde_json::to_value(result).map_err(|_| internal_error())?;
        self.resolve_receipt(operation_id, &ReceiptResolution::Succeeded(value))
    }

    pub(super) fn resolve_failed(
        &self,
        operation_id: vibe_protocol::OperationId,
        error_code: &str,
    ) -> Result<(), ApiError> {
        self.resolve_receipt(
            operation_id,
            &ReceiptResolution::Failed {
                error_code: error_code.to_owned(),
            },
        )
    }

    pub(super) fn resolve_unknown(
        &self,
        operation_id: vibe_protocol::OperationId,
    ) -> Result<(), ApiError> {
        self.resolve_receipt(operation_id, &ReceiptResolution::OutcomeUnknown)
    }

    pub(super) fn resolve_receipt(
        &self,
        operation_id: vibe_protocol::OperationId,
        resolution: &ReceiptResolution,
    ) -> Result<(), ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let repository = ReceiptRepository::new(&database);
        let receipt = repository.get(operation_id).map_err(storage_api_error)?;
        repository
            .resolve(operation_id, receipt.revision, resolution)
            .map_err(storage_api_error)?;
        Ok(())
    }
}

pub(super) fn decode_receipt<T: DeserializeOwned>(
    receipt: vibe_storage::OperationReceipt,
) -> Result<T, ApiError> {
    match receipt.state {
        ReceiptState::Succeeded => {
            serde_json::from_value(receipt.result.ok_or_else(internal_error)?)
                .map_err(|_| internal_error())
        }
        ReceiptState::OutcomeUnknown | ReceiptState::Pending => Err(ApiError::outcome_unknown(
            "operation outcome could not be confirmed",
        )),
        ReceiptState::Failed => Err(ApiError::new(
            receipt
                .error_code
                .as_deref()
                .and_then(parse_error_code)
                .unwrap_or(ErrorCode::Internal),
            "operation previously failed",
            false,
        )),
    }
}

pub(super) fn parse_error_code(value: &str) -> Option<ErrorCode> {
    match value {
        "invalid_request" => Some(ErrorCode::InvalidRequest),
        "protocol_mismatch" => Some(ErrorCode::ProtocolMismatch),
        "not_found" => Some(ErrorCode::NotFound),
        "conflict" => Some(ErrorCode::Conflict),
        "capacity_exceeded" => Some(ErrorCode::CapacityExceeded),
        "stale_target" => Some(ErrorCode::StaleTarget),
        "unauthorized" => Some(ErrorCode::Unauthorized),
        "forbidden" => Some(ErrorCode::Forbidden),
        "capability_unavailable" => Some(ErrorCode::CapabilityUnavailable),
        "outcome_unknown" => Some(ErrorCode::OutcomeUnknown),
        "internal" => Some(ErrorCode::Internal),
        _ => None,
    }
}
