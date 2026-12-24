//! Bounded recovery metadata. Native questions and answers are never stored here.
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Database, StorageError};

const PREFIX: &str = "claude.interaction.recovery.";
const TTL_MS: i64 = 600_000;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookRecoveryRecord {
    pub id: Uuid,
    pub session: String,
    pub call_id: String,
    pub fingerprint: [u8; 32],
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub recoverable: bool,
}

pub struct HookRecoveryRepository<'a>(&'a Database);
impl<'a> HookRecoveryRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self(database)
    }

    /// Creates an immutable identity once; duplicate registration never clears a barrier.
    /// # Errors
    /// Rejects corrupt metadata, capacity exhaustion and database failures.
    pub fn register(&self, record: &HookRecoveryRecord) -> Result<bool, StorageError> {
        validate(record)?;
        self.0.connection().execute(
            "DELETE FROM settings WHERE key LIKE 'claude.interaction.recovery.%' AND updated_at_ms <= ?1",
            [record.created_at_ms - TTL_MS],
        )?;
        if let Some(existing) = self.get(record.id)? {
            return Ok(existing.fingerprint == record.fingerprint
                && existing.session == record.session
                && existing.call_id == record.call_id
                && existing.recoverable
                && existing.created_at_ms <= record.created_at_ms
                && existing.expires_at_ms > record.created_at_ms);
        }
        let count: i64 = self.0.connection().query_row(
            "SELECT count(*) FROM settings WHERE key LIKE 'claude.interaction.recovery.%'",
            [],
            |r| r.get(0),
        )?;
        if count >= 128 {
            return Err(StorageError::InvalidReceipt);
        }
        self.save(record)?;
        Ok(true)
    }

    /// Reads metadata, without assuming that the original Hook remains alive.
    /// # Errors
    /// Rejects malformed or unbounded stored records.
    pub fn get(&self, id: Uuid) -> Result<Option<HookRecoveryRecord>, StorageError> {
        let raw: Option<String> = self
            .0
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key=?1",
                [format!("{PREFIX}{id}")],
                |r| r.get(0),
            )
            .optional()?;
        raw.map(|text| {
            if text.len() > 4096 {
                return Err(StorageError::InvalidReceipt);
            }
            let record: HookRecoveryRecord =
                serde_json::from_str(&text).map_err(|_| StorageError::InvalidReceipt)?;
            validate(&record)?;
            if record.id != id {
                return Err(StorageError::InvalidReceipt);
            }
            Ok(record)
        })
        .transpose()
    }

    /// Permanently prevents recovery before an answer can be accepted or claimed.
    /// # Errors
    /// Reports storage errors; callers must not dispatch on failure.
    pub fn block(&self, id: Uuid) -> Result<bool, StorageError> {
        let Some(mut record) = self.get(id)? else {
            return Ok(false);
        };
        record.recoverable = false;
        self.save(&record)?;
        Ok(true)
    }

    /// Withdraws all matching original calls, including records from a previous Service.
    /// # Errors
    /// Rejects corrupt records or failed persistence.
    pub fn withdraw(&self, session: &str, call: Option<&str>) -> Result<(), StorageError> {
        let mut statement = self.0.connection().prepare(
            "SELECT value_json FROM settings WHERE key LIKE 'claude.interaction.recovery.%'",
        )?;
        let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            let record: HookRecoveryRecord =
                serde_json::from_str(&row?).map_err(|_| StorageError::InvalidReceipt)?;
            if record.session == session && call.is_none_or(|id| record.call_id == id) {
                self.block(record.id)?;
            }
        }
        Ok(())
    }

    fn save(&self, record: &HookRecoveryRecord) -> Result<(), StorageError> {
        validate(record)?;
        let text = serde_json::to_string(record).map_err(|_| StorageError::InvalidReceipt)?;
        self.0.connection().execute(
            "INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES (?1,?2,0,?3)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, revision=revision+1",
            params![format!("{PREFIX}{}", record.id), text, record.created_at_ms],
        )?;
        Ok(())
    }
}
fn validate(record: &HookRecoveryRecord) -> Result<(), StorageError> {
    if record.session.is_empty()
        || record.session.len() > 256
        || record.call_id.is_empty()
        || record.call_id.len() > 256
        || record.created_at_ms < 0
        || record.expires_at_ms.checked_sub(record.created_at_ms) != Some(TTL_MS)
    {
        return Err(StorageError::InvalidReceipt);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_barrier_survives_reopen_and_duplicate_registration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let record = HookRecoveryRecord {
            id: Uuid::new_v4(),
            session: "claude:probe".into(),
            call_id: "call".into(),
            fingerprint: [1; 32],
            created_at_ms: 1000,
            expires_at_ms: 601_000,
            recoverable: true,
        };
        {
            let db = Database::open(&path).unwrap();
            let repo = HookRecoveryRepository::new(&db);
            assert!(repo.register(&record).unwrap());
            assert!(repo.block(record.id).unwrap());
        }
        let db = Database::open(&path).unwrap();
        let repo = HookRecoveryRepository::new(&db);
        assert!(!repo.get(record.id).unwrap().unwrap().recoverable);
        assert!(!repo.register(&record).unwrap());
        assert_eq!(db.schema_version().unwrap(), crate::CURRENT_SCHEMA_VERSION);
    }
}
