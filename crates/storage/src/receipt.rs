use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use vibe_protocol::{HostGeneration, Method, OperationId, Revision};

use crate::{Database, StorageError, database::unix_time_millis};

const DIGEST_LENGTH: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestDigest([u8; DIGEST_LENGTH]);

impl RequestDigest {
    #[must_use]
    pub fn sha256(payload: &[u8]) -> Self {
        Self(Sha256::digest(payload).into())
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; DIGEST_LENGTH] {
        &self.0
    }

    fn from_stored(value: Vec<u8>) -> Result<Self, StorageError> {
        let bytes: [u8; DIGEST_LENGTH] =
            value.try_into().map_err(|_| StorageError::InvalidReceipt)?;
        Ok(Self(bytes))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeginOperation {
    pub operation_id: OperationId,
    pub method: Method,
    pub target_id: String,
    pub target_generation: Option<HostGeneration>,
    pub request_digest: RequestDigest,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptState {
    Pending,
    Succeeded,
    Failed,
    OutcomeUnknown,
}

impl ReceiptState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }

    fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "pending" => Ok(Self::Pending),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "outcome_unknown" => Ok(Self::OutcomeUnknown),
            _ => Err(StorageError::InvalidReceipt),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationReceipt {
    pub operation_id: OperationId,
    pub method: Method,
    pub target_id: String,
    pub target_generation: Option<HostGeneration>,
    pub request_digest: RequestDigest,
    pub state: ReceiptState,
    pub result: Option<Value>,
    pub error_code: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub expires_at_ms: i64,
    pub revision: Revision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginResult {
    Acquired(OperationReceipt),
    Replay(OperationReceipt),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptResolution {
    Succeeded(Value),
    Failed { error_code: String },
    OutcomeUnknown,
}

impl ReceiptResolution {
    const fn state(&self) -> ReceiptState {
        match self {
            Self::Succeeded(_) => ReceiptState::Succeeded,
            Self::Failed { .. } => ReceiptState::Failed,
            Self::OutcomeUnknown => ReceiptState::OutcomeUnknown,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ReceiptRepository<'database> {
    database: &'database Database,
}

impl<'database> ReceiptRepository<'database> {
    /// Saved connection label for a native window; never replacement-process provenance.
    /// # Errors
    /// Rejects ambiguous exact-generation receipts or malformed summaries.
    pub fn native_config_for_terminal(
        &self,
        terminal: vibe_protocol::TerminalId,
        generation: HostGeneration,
    ) -> Result<Option<vibe_protocol::ModelConfigSummary>, StorageError> {
        let mut statement = self.database.connection().prepare("SELECT result_json FROM operation_receipts WHERE method='continuation.launch' AND state='succeeded' AND json_extract(result_json, '$.terminal.terminal_id')=?1 AND json_extract(result_json, '$.terminal.host_generation')=?2 LIMIT 2")?;
        let rows = statement
            .query_map(
                params![terminal.to_string(), generation.to_string()],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        if rows.len() > 1 {
            return Err(StorageError::InvalidReceipt);
        }
        rows.first()
            .map(|raw| {
                let value: Value =
                    serde_json::from_str(raw).map_err(|_| StorageError::InvalidReceipt)?;
                serde_json::from_value(
                    value
                        .get("current_model_config")
                        .cloned()
                        .unwrap_or(Value::Null),
                )
                .map_err(|_| StorageError::InvalidReceipt)
            })
            .transpose()
            .map(Option::flatten)
    }

    /// Finds the one accepted operation referring to a private continuation snapshot.
    /// # Errors
    /// Rejects unreadable or ambiguous ledgers rather than granting cleanup authority.
    pub fn continuation_for_plan(
        &self,
        plan: uuid::Uuid,
    ) -> Result<Option<OperationReceipt>, StorageError> {
        let mut statement = self.database.connection().prepare("SELECT operation_id FROM operation_receipts WHERE method='continuation.launch' AND target_id LIKE ?1 LIMIT 2")?;
        let ids = statement
            .query_map([format!("local:continuation:%:{plan}:%")], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if ids.len() > 1 {
            return Err(StorageError::InvalidReceipt);
        }
        ids.first()
            .map(|id| self.get(id.parse().map_err(|_| StorageError::InvalidReceipt)?))
            .transpose()
    }

    /// Any unresolved action on this exact session blocks context continuation.
    /// # Errors
    /// Fails closed when the receipt ledger cannot be read.
    pub fn has_unresolved_target(&self, target: &str) -> Result<bool, StorageError> {
        self.has_unresolved_target_except(target, None)
    }

    /// Rechecks a session while excluding the coordinator's own accepted operation.
    /// # Errors
    /// Fails closed when the receipt ledger cannot be read.
    pub fn has_unresolved_target_except(
        &self,
        target: &str,
        accepted: Option<OperationId>,
    ) -> Result<bool, StorageError> {
        Ok(self.database.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE (target_id=?1 OR (method='continuation.launch' AND target_id LIKE 'local:continuation:' || ?1 || ':%')) AND state IN ('pending','outcome_unknown') AND (?2 IS NULL OR operation_id != ?2))",
            rusqlite::params![target, accepted.map(|id| id.to_string())], |row| row.get(0),
        )?)
    }
    #[must_use]
    pub const fn new(database: &'database Database) -> Self {
        Self { database }
    }

    /// Atomically claims a new operation or returns its persisted receipt.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::OperationConflict`] when an operation identity is reused for a
    /// different request, or [`StorageError::OperationExpired`] after its validity window.
    pub fn begin(&self, operation: &BeginOperation) -> Result<BeginResult, StorageError> {
        let now = unix_time_millis()?;
        self.begin_at(operation, now)
    }

    fn begin_at(self, operation: &BeginOperation, now: i64) -> Result<BeginResult, StorageError> {
        self.begin_with_owner(operation, now, None)
    }

    /// Claims a send with an authenticated remote device, atomically with its receipt.
    /// # Errors
    /// Rejects different owners, reused identities, expiry, and storage failures.
    pub fn begin_remote_send(
        &self,
        operation: &BeginOperation,
        device_id: uuid::Uuid,
    ) -> Result<BeginResult, StorageError> {
        if operation.method.as_str() != "conversation.send" {
            return Err(StorageError::InvalidReceipt);
        }
        self.begin_with_owner(operation, unix_time_millis()?, Some(device_id))
    }

    /// Claims a stop with its authenticated device using the existing private ownership table.
    /// # Errors
    /// Rejects other methods, conflicting ownership, expiry, and storage failures.
    pub fn begin_remote_stop(
        &self,
        operation: &BeginOperation,
        device_id: uuid::Uuid,
    ) -> Result<BeginResult, StorageError> {
        if operation.method.as_str() != "conversation.stop" {
            return Err(StorageError::InvalidReceipt);
        }
        self.begin_with_owner(operation, unix_time_millis()?, Some(device_id))
    }

    /// Atomically owns a native interaction response using the existing private ownership table.
    /// # Errors
    /// Rejects other methods, conflicting ownership, expired operations and storage failures.
    pub fn begin_remote_interaction(
        &self,
        operation: &BeginOperation,
        device_id: uuid::Uuid,
    ) -> Result<BeginResult, StorageError> {
        if operation.method.as_str() != "conversation.respond" {
            return Err(StorageError::InvalidReceipt);
        }
        self.begin_with_owner(operation, unix_time_millis()?, Some(device_id))
    }

    fn begin_with_owner(
        self,
        operation: &BeginOperation,
        now: i64,
        owner: Option<uuid::Uuid>,
    ) -> Result<BeginResult, StorageError> {
        if operation.target_id.is_empty() {
            return Err(StorageError::InvalidReceipt);
        }
        if operation.expires_at_ms <= now {
            return Err(StorageError::OperationExpired);
        }

        let transaction =
            Transaction::new_unchecked(self.database.connection(), TransactionBehavior::Immediate)?;
        let inserted = transaction.execute(
            "INSERT INTO operation_receipts (
                 operation_id, method, target_id, target_generation, request_digest, state,
                 result_json, error_code, created_at_ms, updated_at_ms, expires_at_ms, revision
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', NULL, NULL, ?6, ?6, ?7, 0)
             ON CONFLICT(operation_id) DO NOTHING",
            params![
                operation.operation_id.to_string(),
                operation.method.as_str(),
                operation.target_id,
                operation.target_generation.map(|value| value.to_string()),
                operation.request_digest.as_bytes().as_slice(),
                now,
                operation.expires_at_ms,
            ],
        )?;
        let receipt = load_receipt(&transaction, operation.operation_id)?
            .ok_or(StorageError::Invariant("inserted receipt is missing"))?;
        if inserted == 1 {
            if let Some(device_id) = owner {
                transaction.execute(
                    "INSERT INTO remote_send_owners(operation_id, device_id) VALUES (?1, ?2)",
                    params![operation.operation_id.to_string(), device_id.to_string()],
                )?;
            }
            transaction.commit()?;
            return Ok(BeginResult::Acquired(receipt));
        }
        let stored_owner: Option<String> = transaction
            .query_row(
                "SELECT device_id FROM remote_send_owners WHERE operation_id = ?1",
                [operation.operation_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if stored_owner != owner.map(|id| id.to_string()) || !same_request(&receipt, operation) {
            return Err(StorageError::OperationConflict);
        }
        if receipt.expires_at_ms <= now {
            return Err(StorageError::OperationExpired);
        }
        transaction.commit()?;
        Ok(BeginResult::Replay(receipt))
    }

    /// A terminal end request permanently withdraws owned runtime action authority for that
    /// Host generation, including failed/unknown delivery and expired replay windows.
    /// # Errors
    /// Returns a storage error instead of granting authority on an unreadable receipt ledger.
    pub fn terminal_end_requested(
        &self,
        terminal: vibe_protocol::TerminalId,
        generation: vibe_protocol::HostGeneration,
    ) -> Result<bool, StorageError> {
        Ok(self.database.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE method='terminal.end' AND target_id=?1 AND target_generation=?2)",
            params![terminal.to_string(), generation.to_string()], |row| row.get(0),
        )?)
    }

    /// Loads a receipt without changing its state.
    /// # Errors
    /// Returns not-found for an unknown operation, or a database/validation error.
    pub fn get(&self, operation_id: OperationId) -> Result<OperationReceipt, StorageError> {
        load_receipt(self.database.connection(), operation_id)?.ok_or(StorageError::NotFound)
    }

    /// Returns only an unexpired send owned by this device and session. Missing and unauthorized
    /// identities are deliberately indistinguishable. Reading never claims or retries an operation.
    /// # Errors
    /// Returns storage/validation errors; a missing receipt is `None`.
    pub fn remote_send(
        &self,
        operation_id: OperationId,
        device_id: uuid::Uuid,
        session_id: &str,
        now_ms: i64,
    ) -> Result<Option<OperationReceipt>, StorageError> {
        let allowed: bool = self.database.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM remote_send_owners o JOIN operation_receipts r USING(operation_id) WHERE o.operation_id=?1 AND o.device_id=?2 AND r.target_id=?3 AND r.method='conversation.send' AND r.expires_at_ms>?4)",
            params![operation_id.to_string(), device_id.to_string(), session_id, now_ms], |row| row.get(0))?;
        if allowed {
            self.get(operation_id).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Persists an operation result using optimistic revision control.
    ///
    /// `OutcomeUnknown` can later become succeeded or failed when a trustworthy late response
    /// arrives. Succeeded and failed receipts are immutable. Repeating the exact same resolution
    /// is idempotent and returns the existing receipt even with the original revision.
    ///
    /// # Errors
    ///
    /// Returns stale-revision or invalid-transition errors when the proposed result cannot be
    /// safely applied.
    pub fn resolve(
        &self,
        operation_id: OperationId,
        expected_revision: Revision,
        resolution: &ReceiptResolution,
    ) -> Result<OperationReceipt, StorageError> {
        validate_resolution(resolution)?;
        let transaction =
            Transaction::new_unchecked(self.database.connection(), TransactionBehavior::Immediate)?;
        let current = load_receipt(&transaction, operation_id)?.ok_or(StorageError::NotFound)?;
        if resolution_matches(&current, resolution) {
            transaction.commit()?;
            return Ok(current);
        }
        if current.revision != expected_revision {
            return Err(StorageError::StaleRevision);
        }
        let transition_allowed = matches!(
            (current.state, resolution.state()),
            (
                ReceiptState::Pending,
                ReceiptState::Succeeded | ReceiptState::Failed | ReceiptState::OutcomeUnknown
            ) | (
                ReceiptState::OutcomeUnknown,
                ReceiptState::Succeeded | ReceiptState::Failed
            )
        );
        if !transition_allowed {
            return Err(StorageError::InvalidReceiptTransition);
        }

        let next_revision = expected_revision
            .checked_next()
            .ok_or(StorageError::RevisionOverflow)?;
        let expected =
            i64::try_from(expected_revision.get()).map_err(|_| StorageError::RevisionOverflow)?;
        let next =
            i64::try_from(next_revision.get()).map_err(|_| StorageError::RevisionOverflow)?;
        let (result_json, error_code) = resolution_columns(resolution)?;
        let changed = transaction.execute(
            "UPDATE operation_receipts
             SET state = ?1, result_json = ?2, error_code = ?3, updated_at_ms = ?4, revision = ?5
             WHERE operation_id = ?6 AND revision = ?7",
            params![
                resolution.state().as_str(),
                result_json,
                error_code,
                unix_time_millis()?,
                next,
                operation_id.to_string(),
                expected,
            ],
        )?;
        if changed != 1 {
            return Err(StorageError::StaleRevision);
        }
        let updated = load_receipt(&transaction, operation_id)?.ok_or(StorageError::NotFound)?;
        transaction.commit()?;
        Ok(updated)
    }
}

fn same_request(receipt: &OperationReceipt, operation: &BeginOperation) -> bool {
    receipt.method == operation.method
        && receipt.target_id == operation.target_id
        && receipt.target_generation == operation.target_generation
        && receipt.request_digest == operation.request_digest
        && receipt.expires_at_ms == operation.expires_at_ms
}

fn validate_resolution(resolution: &ReceiptResolution) -> Result<(), StorageError> {
    if let ReceiptResolution::Failed { error_code } = resolution
        && (error_code.is_empty() || error_code.len() > 64)
    {
        return Err(StorageError::InvalidReceipt);
    }
    Ok(())
}

fn resolution_columns(
    resolution: &ReceiptResolution,
) -> Result<(Option<String>, Option<&str>), StorageError> {
    match resolution {
        ReceiptResolution::Succeeded(result) => Ok((
            Some(serde_json::to_string(result).map_err(|_| StorageError::InvalidReceipt)?),
            None,
        )),
        ReceiptResolution::Failed { error_code } => Ok((None, Some(error_code))),
        ReceiptResolution::OutcomeUnknown => Ok((None, None)),
    }
}

fn resolution_matches(receipt: &OperationReceipt, resolution: &ReceiptResolution) -> bool {
    match resolution {
        ReceiptResolution::Succeeded(result) => {
            receipt.state == ReceiptState::Succeeded
                && receipt.result.as_ref() == Some(result)
                && receipt.error_code.is_none()
        }
        ReceiptResolution::Failed { error_code } => {
            receipt.state == ReceiptState::Failed
                && receipt.result.is_none()
                && receipt.error_code.as_ref() == Some(error_code)
        }
        ReceiptResolution::OutcomeUnknown => {
            receipt.state == ReceiptState::OutcomeUnknown
                && receipt.result.is_none()
                && receipt.error_code.is_none()
        }
    }
}

fn load_receipt(
    connection: &Connection,
    operation_id: OperationId,
) -> Result<Option<OperationReceipt>, StorageError> {
    type StoredReceipt = (
        String,
        String,
        String,
        Option<String>,
        Vec<u8>,
        String,
        Option<String>,
        Option<String>,
        i64,
        i64,
        i64,
        i64,
    );
    let stored: Option<StoredReceipt> = connection
        .query_row(
            "SELECT operation_id, method, target_id, target_generation, request_digest, state,
                    result_json, error_code, created_at_ms, updated_at_ms, expires_at_ms, revision
             FROM operation_receipts WHERE operation_id = ?1",
            [operation_id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                ))
            },
        )
        .optional()?;
    stored.map(parse_receipt).transpose()
}

fn parse_receipt(stored: StoredReceipt) -> Result<OperationReceipt, StorageError> {
    let (
        operation_id,
        method,
        target_id,
        target_generation,
        request_digest,
        state,
        result_json,
        error_code,
        created_at_ms,
        updated_at_ms,
        expires_at_ms,
        revision,
    ) = stored;
    let state = ReceiptState::parse(&state)?;
    let result = result_json
        .map(|value| serde_json::from_str(&value))
        .transpose()
        .map_err(|_| StorageError::InvalidReceipt)?;
    let receipt = OperationReceipt {
        operation_id: OperationId::from_str(&operation_id)
            .map_err(|_| StorageError::InvalidIdentity)?,
        method: Method::parse(method).map_err(|_| StorageError::InvalidReceipt)?,
        target_id,
        target_generation: target_generation
            .map(|value| HostGeneration::from_str(&value))
            .transpose()
            .map_err(|_| StorageError::InvalidIdentity)?,
        request_digest: RequestDigest::from_stored(request_digest)?,
        state,
        result,
        error_code,
        created_at_ms,
        updated_at_ms,
        expires_at_ms,
        revision: Revision::new(
            u64::try_from(revision).map_err(|_| StorageError::RevisionOverflow)?,
        ),
    };
    if receipt.target_id.is_empty() || !stored_outcome_is_valid(&receipt) {
        return Err(StorageError::InvalidReceipt);
    }
    Ok(receipt)
}

type StoredReceipt = (
    String,
    String,
    String,
    Option<String>,
    Vec<u8>,
    String,
    Option<String>,
    Option<String>,
    i64,
    i64,
    i64,
    i64,
);

fn stored_outcome_is_valid(receipt: &OperationReceipt) -> bool {
    match receipt.state {
        ReceiptState::Pending | ReceiptState::OutcomeUnknown => {
            receipt.result.is_none() && receipt.error_code.is_none()
        }
        ReceiptState::Succeeded => receipt.result.is_some() && receipt.error_code.is_none(),
        ReceiptState::Failed => {
            receipt.result.is_none()
                && receipt
                    .error_code
                    .as_ref()
                    .is_some_and(|code| !code.is_empty() && code.len() <= 64)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread};

    use serde_json::json;
    use tempfile::tempdir;

    use super::*;

    fn operation(operation_id: OperationId) -> BeginOperation {
        BeginOperation {
            operation_id,
            method: Method::parse("terminal.input").expect("method"),
            target_id: "terminal-1".to_owned(),
            target_generation: Some(HostGeneration::new()),
            request_digest: RequestDigest::sha256(b"hello\n"),
            expires_at_ms: unix_time_millis().expect("clock") + 60_000,
        }
    }

    #[test]
    fn native_fork_config_label_is_durable_and_exact_to_its_generation() {
        let root = tempdir().unwrap();
        let path = root.path().join("fork-label.sqlite3");
        let terminal = vibe_protocol::TerminalId::new();
        let generation = HostGeneration::new();
        let summary = json!({"config_id":uuid::Uuid::new_v4(),"revision":0,"name":"Selected fork","tool":"codex","model":"target","mode":"simple"});
        {
            let db = Database::open(&path).unwrap();
            let repo = ReceiptRepository::new(&db);
            let mut request = operation(OperationId::new());
            request.method = Method::parse("continuation.launch").unwrap();
            repo.begin(&request).unwrap();
            repo.resolve(request.operation_id, Revision::INITIAL, &ReceiptResolution::Succeeded(json!({"terminal":{"terminal_id":terminal,"host_generation":generation},"current_model_config":summary}))).unwrap();
            assert!(
                repo.native_config_for_terminal(terminal, HostGeneration::new())
                    .unwrap()
                    .is_none()
            );
            assert!(
                repo.native_config_for_terminal(vibe_protocol::TerminalId::new(), generation)
                    .unwrap()
                    .is_none()
            );
        }
        let db = Database::open(&path).unwrap();
        let repo = ReceiptRepository::new(&db);
        assert_eq!(
            serde_json::to_value(
                repo.native_config_for_terminal(terminal, generation)
                    .unwrap()
            )
            .unwrap(),
            summary
        );
    }

    #[test]
    fn end_intent_revokes_only_its_host_generation_even_after_failed_delivery_and_restart() {
        let root = tempdir().unwrap();
        let path = root.path().join("receipts.sqlite3");
        let terminal = vibe_protocol::TerminalId::new();
        let generation = HostGeneration::new();
        let mut request = operation(OperationId::new());
        request.method = Method::parse("terminal.end").unwrap();
        request.target_id = terminal.to_string();
        request.target_generation = Some(generation);
        request.expires_at_ms = 20;
        {
            let db = Database::open(&path).unwrap();
            let repo = ReceiptRepository::new(&db);
            assert!(!repo.terminal_end_requested(terminal, generation).unwrap());
            repo.begin_at(&request, 10).unwrap();
            assert!(repo.terminal_end_requested(terminal, generation).unwrap());
            repo.resolve(
                request.operation_id,
                Revision::new(0),
                &ReceiptResolution::Failed {
                    error_code: "capability_unavailable".into(),
                },
            )
            .unwrap();
        }
        let db = Database::open(path).unwrap();
        let repo = ReceiptRepository::new(&db);
        assert!(repo.terminal_end_requested(terminal, generation).unwrap());
        assert!(
            !repo
                .terminal_end_requested(terminal, HostGeneration::new())
                .unwrap()
        );
        assert!(
            !repo
                .terminal_end_requested(vibe_protocol::TerminalId::new(), generation)
                .unwrap()
        );
    }

    #[test]
    fn remote_stop_ownership_and_unknown_receipt_survive_restart() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("stop.sqlite3");
        let owner = uuid::Uuid::new_v4();
        let mut request = operation(OperationId::new());
        request.method = Method::parse("conversation.stop").unwrap();
        {
            let database = Database::open(&path).unwrap();
            let repository = ReceiptRepository::new(&database);
            assert!(matches!(
                repository.begin_remote_send(&request, owner),
                Err(StorageError::InvalidReceipt)
            ));
            assert!(matches!(
                repository.begin_remote_stop(&request, owner).unwrap(),
                BeginResult::Acquired(_)
            ));
            repository
                .resolve(
                    request.operation_id,
                    Revision::INITIAL,
                    &ReceiptResolution::OutcomeUnknown,
                )
                .unwrap();
        }
        let database = Database::open(&path).unwrap();
        let repository = ReceiptRepository::new(&database);
        let BeginResult::Replay(receipt) = repository.begin_remote_stop(&request, owner).unwrap()
        else {
            panic!("unknown stop must not be reacquired");
        };
        assert_eq!(receipt.state, ReceiptState::OutcomeUnknown);
        assert!(matches!(
            repository.begin_remote_stop(&request, uuid::Uuid::new_v4()),
            Err(StorageError::OperationConflict)
        ));
        assert!(matches!(
            repository.begin(&request),
            Err(StorageError::OperationConflict)
        ));
        request.request_digest = RequestDigest::sha256(b"different turn");
        assert!(matches!(
            repository.begin_remote_stop(&request, owner),
            Err(StorageError::OperationConflict)
        ));
        request.method = Method::parse("conversation.send").unwrap();
        assert!(matches!(
            repository.begin_remote_stop(&request, owner),
            Err(StorageError::InvalidReceipt)
        ));
    }

    #[test]
    fn native_response_ownership_survives_restart_without_reacquiring_unknown() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("interaction.sqlite3");
        let owner = uuid::Uuid::new_v4();
        let mut request = operation(OperationId::new());
        request.method = Method::parse("conversation.respond").unwrap();
        {
            let database = Database::open(&path).unwrap();
            let repository = ReceiptRepository::new(&database);
            assert!(matches!(
                repository
                    .begin_remote_interaction(&request, owner)
                    .unwrap(),
                BeginResult::Acquired(_)
            ));
            repository
                .resolve(
                    request.operation_id,
                    Revision::INITIAL,
                    &ReceiptResolution::OutcomeUnknown,
                )
                .unwrap();
        }
        let database = Database::open(&path).unwrap();
        let repository = ReceiptRepository::new(&database);
        let BeginResult::Replay(receipt) = repository
            .begin_remote_interaction(&request, owner)
            .unwrap()
        else {
            panic!("must not reacquire")
        };
        assert_eq!(receipt.state, ReceiptState::OutcomeUnknown);
        assert!(matches!(
            repository.begin_remote_interaction(&request, uuid::Uuid::new_v4()),
            Err(StorageError::OperationConflict)
        ));
        assert!(matches!(
            repository.begin(&request),
            Err(StorageError::OperationConflict)
        ));
        assert!(
            repository
                .remote_send(
                    request.operation_id,
                    owner,
                    &request.target_id,
                    unix_time_millis().unwrap()
                )
                .unwrap()
                .is_none()
        );
        request.target_id = "another-session".into();
        assert!(matches!(
            repository.begin_remote_interaction(&request, owner),
            Err(StorageError::OperationConflict)
        ));
    }

    #[test]
    fn remote_send_owner_is_atomic_private_and_survives_reopening() {
        let directory = tempdir().expect("directory");
        let path = directory.path().join("receipts.sqlite3");
        let owner = uuid::Uuid::new_v4();
        let other = uuid::Uuid::new_v4();
        let mut request = operation(OperationId::new());
        request.method = Method::parse("conversation.send").expect("method");
        request.target_generation = None;
        let now = unix_time_millis().expect("clock");
        {
            let database = Database::open(&path).expect("database");
            let repository = ReceiptRepository::new(&database);
            repository
                .begin_remote_send(&request, owner)
                .expect("claim");
            assert!(matches!(
                repository.begin_remote_send(&request, other),
                Err(StorageError::OperationConflict)
            ));
            assert!(matches!(
                repository.begin(&request),
                Err(StorageError::OperationConflict)
            ));
            let before = repository.get(request.operation_id).expect("before");
            for _ in 0..3 {
                assert_eq!(
                    repository
                        .remote_send(request.operation_id, owner, &request.target_id, now)
                        .expect("query"),
                    Some(before.clone())
                );
            }
            assert_eq!(repository.get(request.operation_id).expect("after"), before);
            assert!(
                repository
                    .remote_send(request.operation_id, other, &request.target_id, now)
                    .expect("private")
                    .is_none()
            );
            assert!(
                repository
                    .remote_send(request.operation_id, owner, "another-session", now)
                    .expect("target")
                    .is_none()
            );
            repository
                .resolve(
                    request.operation_id,
                    Revision::INITIAL,
                    &ReceiptResolution::OutcomeUnknown,
                )
                .expect("unknown");
        }
        let database = Database::open(&path).expect("reopen");
        let repository = ReceiptRepository::new(&database);
        let unknown = repository
            .remote_send(request.operation_id, owner, &request.target_id, now)
            .expect("query")
            .expect("owned");
        assert_eq!(unknown.state, ReceiptState::OutcomeUnknown);
        repository
            .resolve(
                request.operation_id,
                unknown.revision,
                &ReceiptResolution::Succeeded(
                    json!({"accepted": true, "native_action_id": "confirmed"}),
                ),
            )
            .expect("late ACK");
        assert_eq!(
            repository
                .remote_send(request.operation_id, owner, &request.target_id, now)
                .expect("query")
                .expect("owned")
                .state,
            ReceiptState::Succeeded
        );
        assert!(
            repository
                .remote_send(
                    request.operation_id,
                    owner,
                    &request.target_id,
                    request.expires_at_ms
                )
                .expect("expired")
                .is_none()
        );
        let mut local = request.clone();
        local.operation_id = OperationId::new();
        repository.begin(&local).expect("local operation");
        assert!(matches!(
            repository.begin_remote_send(&local, owner),
            Err(StorageError::OperationConflict)
        ));
        assert!(
            repository
                .remote_send(local.operation_id, owner, &local.target_id, now)
                .expect("local isolation")
                .is_none()
        );
    }

    #[test]
    fn repeated_request_replays_and_changed_request_conflicts() {
        let database = Database::open_in_memory().expect("database");
        let repository = ReceiptRepository::new(&database);
        let request = operation(OperationId::new());

        let BeginResult::Acquired(acquired) = repository.begin(&request).expect("claim") else {
            panic!("first request must acquire");
        };
        let BeginResult::Replay(replayed) = repository.begin(&request).expect("replay") else {
            panic!("second request must replay");
        };
        assert_eq!(replayed, acquired);

        let mut conflicting = request;
        conflicting.request_digest = RequestDigest::sha256(b"different");
        assert!(matches!(
            repository.begin(&conflicting),
            Err(StorageError::OperationConflict)
        ));
    }

    #[test]
    fn unknown_outcome_accepts_late_confirmation_but_final_result_is_immutable() {
        let database = Database::open_in_memory().expect("database");
        let repository = ReceiptRepository::new(&database);
        let request = operation(OperationId::new());
        repository.begin(&request).expect("claim");

        let unknown = repository
            .resolve(
                request.operation_id,
                Revision::INITIAL,
                &ReceiptResolution::OutcomeUnknown,
            )
            .expect("unknown outcome");
        assert_eq!(unknown.state, ReceiptState::OutcomeUnknown);

        let success = ReceiptResolution::Succeeded(json!({"sequence": 7}));
        let confirmed = repository
            .resolve(request.operation_id, unknown.revision, &success)
            .expect("late confirmation");
        assert_eq!(confirmed.state, ReceiptState::Succeeded);
        assert_eq!(confirmed.result, Some(json!({"sequence": 7})));

        let replay = repository
            .resolve(request.operation_id, unknown.revision, &success)
            .expect("idempotent result replay");
        assert_eq!(replay, confirmed);
        assert!(matches!(
            repository.resolve(
                request.operation_id,
                confirmed.revision,
                &ReceiptResolution::Failed {
                    error_code: "late_failure".to_owned()
                }
            ),
            Err(StorageError::InvalidReceiptTransition)
        ));
    }

    #[test]
    fn expired_operations_cannot_be_started_or_replayed() {
        let database = Database::open_in_memory().expect("database");
        let repository = ReceiptRepository::new(&database);
        let mut request = operation(OperationId::new());
        request.expires_at_ms = 20;
        assert!(matches!(
            repository.begin_at(&request, 20),
            Err(StorageError::OperationExpired)
        ));

        request.expires_at_ms = 100;
        assert!(matches!(
            repository.begin_at(&request, 50),
            Ok(BeginResult::Acquired(_))
        ));
        assert!(matches!(
            repository.begin_at(&request, 100),
            Err(StorageError::OperationExpired)
        ));
    }

    #[test]
    fn accepted_import_excludes_only_its_own_receipt_during_source_revalidation() {
        let db = Database::open_in_memory().unwrap();
        let repo = ReceiptRepository::new(&db);
        let source = format!("claude:012345abcdef:{}", uuid::Uuid::new_v4());
        let mut own = operation(OperationId::new());
        own.method = Method::parse("continuation.launch").unwrap();
        own.target_id = format!(
            "local:continuation:{source}:{}:native_fork",
            uuid::Uuid::new_v4()
        );
        repo.begin(&own).unwrap();
        assert!(repo.has_unresolved_target(&source).unwrap());
        assert!(
            !repo
                .has_unresolved_target_except(&source, Some(own.operation_id))
                .unwrap()
        );
        assert!(
            repo.has_unresolved_target_except(&source, Some(OperationId::new()))
                .unwrap()
        );
        let mut other = operation(OperationId::new());
        other.target_id.clone_from(&source);
        repo.begin(&other).unwrap();
        assert!(
            repo.has_unresolved_target_except(&source, Some(own.operation_id))
                .unwrap()
        );
        repo.resolve(
            other.operation_id,
            Revision::INITIAL,
            &ReceiptResolution::OutcomeUnknown,
        )
        .unwrap();
        assert!(
            repo.has_unresolved_target_except(&source, Some(own.operation_id))
                .unwrap()
        );
    }

    #[test]
    fn continuation_metadata_survives_old_database_upgrade_without_storing_text() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("v11.sqlite3");
        let source = format!("codex:012345abcdef:{}", uuid::Uuid::new_v4());
        let plan = uuid::Uuid::new_v4();
        let mut request = operation(OperationId::new());
        request.method = Method::parse("continuation.launch").unwrap();
        request.target_id = format!("local:continuation:{source}:{plan}:native_fork");
        let original;
        {
            let db = Database::open(&path).unwrap();
            let repo = ReceiptRepository::new(&db);
            repo.begin(&request).unwrap();
            original = repo
                .resolve(
                    request.operation_id,
                    Revision::INITIAL,
                    &ReceiptResolution::OutcomeUnknown,
                )
                .unwrap();
            // The pre-T15 schema fixture uses the same receipt representation.
            db.connection()
                .execute_batch(
                    "DELETE FROM settings WHERE key='codex.integration'; ALTER TABLE conversation_guards DROP COLUMN source; PRAGMA user_version=11;",
                )
                .unwrap();
        }
        let db = Database::open(&path).unwrap();
        let repo = ReceiptRepository::new(&db);
        assert_eq!(db.schema_version().unwrap(), crate::CURRENT_SCHEMA_VERSION);
        assert_eq!(repo.get(request.operation_id).unwrap(), original);
        assert_eq!(repo.continuation_for_plan(plan).unwrap(), Some(original));
        assert!(repo.has_unresolved_target(&source).unwrap());
        assert!(
            !repo
                .has_unresolved_target("codex:012345abcdef:unrelated")
                .unwrap()
        );
        repo.resolve(
            request.operation_id,
            repo.get(request.operation_id).unwrap().revision,
            &ReceiptResolution::Failed {
                error_code: "launch_preflight_failed".into(),
            },
        )
        .unwrap();
        assert!(!repo.has_unresolved_target(&source).unwrap());
    }

    #[test]
    fn concurrent_claims_have_exactly_one_owner() {
        const CLAIMANTS: usize = 6;
        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join("receipts.sqlite3");
        drop(Database::open(&path).expect("initialize database"));
        let request = Arc::new(operation(OperationId::new()));
        let barrier = Arc::new(std::sync::Barrier::new(CLAIMANTS));
        let mut claimants = Vec::new();

        for _ in 0..CLAIMANTS {
            let path = path.clone();
            let request = Arc::clone(&request);
            let barrier = Arc::clone(&barrier);
            claimants.push(thread::spawn(move || {
                let database = Database::open(path).expect("database");
                let repository = ReceiptRepository::new(&database);
                barrier.wait();
                repository.begin(&request).expect("claim result")
            }));
        }

        let results: Vec<_> = claimants
            .into_iter()
            .map(|claimant| claimant.join().expect("claimant"))
            .collect();
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, BeginResult::Acquired(_)))
                .count(),
            1
        );
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, BeginResult::Replay(_)))
                .count(),
            CLAIMANTS - 1
        );
    }
}
