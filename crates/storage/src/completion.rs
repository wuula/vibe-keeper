//! Private versioned checkpoint bytes; semantic validation belongs to the core state machine.
use rusqlite::{OptionalExtension, params};

use crate::{Database, StorageError, database::unix_time_millis};

const KEY: &str = "attention.completion.v1";
const MAX_BYTES: usize = 16 * 1024 * 1024;

pub struct CompletionRepository<'a> {
    database: &'a Database,
}

impl<'a> CompletionRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self { database }
    }

    /// # Errors
    /// Rejects unreadable, oversized or malformed checkpoint data.
    pub fn load(&self) -> Result<Option<String>, StorageError> {
        let limit = i64::try_from(MAX_BYTES).map_err(|_| StorageError::InvalidIdentity)?;
        let raw: Option<String> = self.database.connection().query_row(
            "SELECT CASE WHEN length(CAST(value_json AS BLOB)) <= ?2 THEN value_json ELSE '' END
             FROM settings WHERE key = ?1",
            params![KEY, limit],
            |row| row.get(0),
        ).optional()?;
        if let Some(raw) = &raw {
            validate(raw)?;
        }
        Ok(raw)
    }

    /// Atomically replaces only this checkpoint; unchanged polls must not call save.
    /// # Errors
    /// Rejects invalid data or failed writes without modifying the previous value.
    pub fn save(&self, json: &str) -> Result<(), StorageError> {
        validate(json)?;
        self.database.connection().execute(
            "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES(?1,?2,0,?3)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,
             revision=settings.revision+1, updated_at_ms=excluded.updated_at_ms",
            params![KEY, json, unix_time_millis()?],
        )?;
        Ok(())
    }
}

fn validate(json: &str) -> Result<(), StorageError> {
    if json.len() > MAX_BYTES || serde_json::from_str::<serde_json::Value>(json).is_err() {
        return Err(StorageError::InvalidIdentity);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_survives_database_reopen_and_failed_writes_are_atomic() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite3");
        let json = r#"{"version":1,"entries":{},"emitted":[],"sequence":0}"#;
        {
            let database = Database::open(&path).unwrap();
            let repository = CompletionRepository::new(&database);
            assert_eq!(repository.load().unwrap(), None);
            repository.save(json).unwrap();
            assert!(repository.save("corrupt").is_err());
            database
                .connection()
                .execute_batch("PRAGMA query_only = ON;")
                .unwrap();
            assert!(repository.save("{}").is_err());
            assert_eq!(repository.load().unwrap().as_deref(), Some(json));
        }
        let database = Database::open(&path).unwrap();
        assert_eq!(
            CompletionRepository::new(&database)
                .load()
                .unwrap()
                .as_deref(),
            Some(json)
        );
    }

    #[test]
    fn malformed_and_oversized_rows_do_not_load() {
        let database = Database::open_in_memory().unwrap();
        for raw in ["broken".to_owned(), " ".repeat(MAX_BYTES + 1)] {
            database.connection().execute(
                "INSERT OR REPLACE INTO settings(key,value_json,revision,updated_at_ms) VALUES(?1,?2,0,0)",
                params![KEY, raw],
            ).unwrap();
            assert!(CompletionRepository::new(&database).load().is_err());
        }
    }
}
