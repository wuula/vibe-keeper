use crate::{Database, StorageError};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeIntegrationPreferences {
    pub revision: u64,
    pub homes: BTreeMap<String, bool>,
}

pub struct ClaudeIntegrationRepository<'a>(&'a Database);
impl<'a> ClaudeIntegrationRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self(database)
    }
    /// Reads bounded application-owned integration preferences.
    /// # Errors
    /// Rejects malformed state and database failures.
    pub fn get(&self) -> Result<ClaudeIntegrationPreferences, StorageError> {
        let raw: Option<String> = self
            .0
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key='claude.integration'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            return Ok(ClaudeIntegrationPreferences::default());
        };
        if raw.len() > 65536 {
            return Err(StorageError::InvalidReceipt);
        }
        let preferences: ClaudeIntegrationPreferences =
            serde_json::from_str(&raw).map_err(|_| StorageError::InvalidReceipt)?;
        validate(&preferences)?;
        Ok(preferences)
    }
    /// Stores desired state before attempting idempotent configuration-file changes.
    /// # Errors
    /// Rejects stale revision, capacity exhaustion and database failures.
    pub fn set(
        &self,
        expected: u64,
        home: String,
        enabled: bool,
    ) -> Result<ClaudeIntegrationPreferences, StorageError> {
        let mut current = self.get()?;
        if current.revision != expected {
            return Err(StorageError::StaleRevision);
        }
        current.homes.insert(home, enabled);
        current.revision = current
            .revision
            .checked_add(1)
            .ok_or(StorageError::RevisionOverflow)?;
        validate(&current)?;
        let encoded = serde_json::to_string(&current).map_err(|_| StorageError::InvalidReceipt)?;
        self.0.connection().execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES ('claude.integration',?1,?2,0) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,revision=excluded.revision", params![encoded,i64::try_from(current.revision).map_err(|_| StorageError::RevisionOverflow)?])?;
        Ok(current)
    }
}
fn validate(p: &ClaudeIntegrationPreferences) -> Result<(), StorageError> {
    if p.homes.len() > 16
        || p.homes
            .keys()
            .any(|h| h.is_empty() || h.len() > 4096 || h.chars().any(char::is_control))
    {
        return Err(StorageError::InvalidReceipt);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desired_state_survives_reopen_and_rejects_stale_switches() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        {
            let db = Database::open(&path).unwrap();
            let repository = ClaudeIntegrationRepository::new(&db);
            assert_eq!(
                repository.set(0, "/probe".into(), true).unwrap().revision,
                1
            );
            assert!(repository.set(0, "/probe".into(), false).is_err());
        }
        let db = Database::open(&path).unwrap();
        let repository = ClaudeIntegrationRepository::new(&db);
        assert_eq!(repository.get().unwrap().homes.get("/probe"), Some(&true));
        assert_eq!(
            repository
                .set(1, "/probe".into(), false)
                .unwrap()
                .homes
                .get("/probe"),
            Some(&false)
        );
        assert_eq!(db.schema_version().unwrap(), crate::CURRENT_SCHEMA_VERSION);
    }
}
