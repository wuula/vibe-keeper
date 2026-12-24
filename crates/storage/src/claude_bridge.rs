//! Private bridge identities and lease digests only; never native tokens or message bodies.
use crate::{Database, StorageError};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeBridgeRecord {
    pub session: String,
    pub identity: serde_json::Value,
    pub lease_digest: [u8; 32],
}

pub struct ClaudeBridgeRepository<'a>(&'a Database);
impl<'a> ClaudeBridgeRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self(database)
    }

    /// Reads bounded metadata. No stored record grants authority without live process checks.
    /// # Errors
    /// Rejects corrupt metadata and database failures.
    pub fn get(&self, session: &str) -> Result<Option<ClaudeBridgeRecord>, StorageError> {
        let raw: Option<String> = self
            .0
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key=?1",
                [format!("claude.bridge.{session}")],
                |r| r.get(0),
            )
            .optional()?;
        raw.map(|raw| {
            if raw.len() > 8192 {
                return Err(StorageError::InvalidReceipt);
            }
            let record: ClaudeBridgeRecord =
                serde_json::from_str(&raw).map_err(|_| StorageError::InvalidReceipt)?;
            if record.session != session {
                return Err(StorageError::InvalidReceipt);
            }
            Ok(record)
        })
        .transpose()
    }

    /// Stores at most 256 bindings. Oldest metadata can retire, never replay a command.
    /// # Errors
    /// Rejects unbounded metadata and database failures.
    pub fn save(&self, record: &ClaudeBridgeRecord) -> Result<(), StorageError> {
        let raw = serde_json::to_string(record).map_err(|_| StorageError::InvalidReceipt)?;
        if raw.len() > 8192 || record.session.len() > 128 {
            return Err(StorageError::InvalidReceipt);
        }
        let tx = self.0.connection().unchecked_transaction()?;
        tx.execute("INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES (?1,?2,0,?3) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,updated_at_ms=excluded.updated_at_ms",
            params![format!("claude.bridge.{}", record.session),raw,crate::database::unix_time_millis()?])?;
        tx.execute("DELETE FROM settings WHERE key IN (SELECT key FROM settings WHERE key LIKE 'claude.bridge.%' AND key<>?1 ORDER BY updated_at_ms DESC,key LIMIT -1 OFFSET 255)", [format!("claude.bridge.{}",record.session)])?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binding_is_bounded_survives_reopen_and_rejects_corruption() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite3");
        let database = Database::open(&path).unwrap();
        let repository = ClaudeBridgeRepository::new(&database);
        for i in 0..258 {
            let record = ClaudeBridgeRecord {
                session: format!("session-{i}"),
                identity: serde_json::json!({"pid":42}),
                lease_digest: [7; 32],
            };
            repository.save(&record).unwrap();
            assert!(repository.get(&record.session).unwrap() == Some(record));
        }
        let count: i64 = database
            .connection()
            .query_row(
                "SELECT count(*) FROM settings WHERE key LIKE 'claude.bridge.%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 256);
        drop(database);
        let database = Database::open(&path).unwrap();
        let repository = ClaudeBridgeRepository::new(&database);
        assert_eq!(
            repository.get("session-257").unwrap().unwrap().lease_digest,
            [7; 32]
        );
        database
            .connection()
            .execute(
                "UPDATE settings SET value_json='broken' WHERE key='claude.bridge.session-257'",
                [],
            )
            .unwrap();
        assert!(repository.get("session-257").is_err());
    }
}
