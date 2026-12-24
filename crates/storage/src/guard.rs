use rusqlite::{OptionalExtension, params};
use vibe_protocol::{Revision, ToolSessionId};

use crate::{Database, StorageError, database::unix_time_millis};

const MAX_SNAPSHOT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationGuardRecord {
    pub source: GuardSource,
    pub tool_session_id: ToolSessionId,
    pub snapshot_json: String,
    pub revision: Revision,
    pub updated_at_ms: i64,
}

/// Intent provenance is internal. Neither executor nor enabled state proves its origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardSource {
    LegacyAmbiguous,
    NativeSessionDefault,
    ExplicitSession,
    TerminalDefault,
}

impl GuardSource {
    const fn as_str(self) -> &'static str {
        match self {
            Self::LegacyAmbiguous => "legacy_ambiguous",
            Self::NativeSessionDefault => "native_session_default",
            Self::ExplicitSession => "explicit_session",
            Self::TerminalDefault => "terminal_default",
        }
    }
    fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "legacy_ambiguous" => Ok(Self::LegacyAmbiguous),
            "native_session_default" => Ok(Self::NativeSessionDefault),
            "explicit_session" => Ok(Self::ExplicitSession),
            "terminal_default" => Ok(Self::TerminalDefault),
            _ => Err(StorageError::InvalidEnum),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ConversationGuardRepository<'database> {
    database: &'database Database,
}

impl<'database> ConversationGuardRepository<'database> {
    #[must_use]
    pub const fn new(database: &'database Database) -> Self {
        Self { database }
    }

    /// Loads one persisted guard snapshot.
    ///
    /// # Errors
    ///
    /// Returns not-found, storage, or persisted-identity validation errors.
    pub fn get(
        &self,
        tool_session_id: &ToolSessionId,
    ) -> Result<ConversationGuardRecord, StorageError> {
        self.database
            .connection()
            .query_row(
                "SELECT tool_session_id, snapshot_json, revision, updated_at_ms, source
                 FROM conversation_guards WHERE tool_session_id = ?1",
                [tool_session_id.as_str()],
                read_guard,
            )
            .optional()?
            .ok_or(StorageError::NotFound)
            .and_then(parse_guard)
    }

    /// Lists all persisted guard snapshots in deterministic session order.
    ///
    /// # Errors
    ///
    /// Returns storage or persisted-identity validation errors.
    pub fn list(&self) -> Result<Vec<ConversationGuardRecord>, StorageError> {
        let mut statement = self.database.connection().prepare(
            "SELECT tool_session_id, snapshot_json, revision, updated_at_ms, source
             FROM conversation_guards ORDER BY tool_session_id",
        )?;
        statement
            .query_map([], read_guard)?
            .map(|row| parse_guard(row?))
            .collect()
    }

    /// Creates or revisionally updates one bounded serialized guard snapshot.
    ///
    /// # Errors
    ///
    /// Returns validation, stale-revision, or storage errors.
    pub fn save(
        &self,
        tool_session_id: &ToolSessionId,
        snapshot_json: &str,
        expected_revision: Option<Revision>,
    ) -> Result<ConversationGuardRecord, StorageError> {
        validate_snapshot(snapshot_json)?;
        let now = unix_time_millis()?;
        match expected_revision {
            None => {
                self.database.connection().execute(
                    "INSERT INTO conversation_guards(
                        tool_session_id, snapshot_json, revision, updated_at_ms
                     ) VALUES(?1, ?2, 0, ?3)",
                    params![tool_session_id.as_str(), snapshot_json, now],
                )?;
            }
            Some(expected) => {
                let next = expected
                    .checked_next()
                    .ok_or(StorageError::RevisionOverflow)?;
                let changed = self.database.connection().execute(
                    "UPDATE conversation_guards
                     SET snapshot_json = ?1, revision = ?2, updated_at_ms = ?3
                     WHERE tool_session_id = ?4 AND revision = ?5",
                    params![
                        snapshot_json,
                        revision_i64(next)?,
                        now,
                        tool_session_id.as_str(),
                        revision_i64(expected)?,
                    ],
                )?;
                if changed != 1 {
                    return Err(self.missing_or_stale(tool_session_id)?);
                }
            }
        }
        self.get(tool_session_id)
    }

    /// Initializes an active session exactly once unless the user disabled its guard.
    /// # Errors
    /// Returns snapshot validation or storage errors, without replacing existing configuration.
    pub fn create_default(
        &self,
        session: &ToolSessionId,
        snapshot_json: &str,
    ) -> Result<(), StorageError> {
        validate_snapshot(snapshot_json)?;
        self.database.connection().execute(
            "INSERT INTO conversation_guards(tool_session_id, snapshot_json, revision, updated_at_ms, source)
             SELECT ?1, ?2, 0, ?3, 'native_session_default' WHERE NOT EXISTS
               (SELECT 1 FROM guard_disabled_sessions WHERE tool_session_id = ?1)
             ON CONFLICT(tool_session_id) DO NOTHING",
            params![session.as_str(), snapshot_json, unix_time_millis()?],
        )?;
        Ok(())
    }

    /// Explicit configuration records its source atomically with the snapshot/tombstone change.
    /// Existing snapshots keep their provenance during scheduler-only saves.
    /// # Errors
    /// Returns stale revision, validation or storage errors; no partial source update survives.
    pub fn enable_scoped(
        &self,
        session: &ToolSessionId,
        snapshot_json: &str,
        expected: Option<Revision>,
        source: GuardSource,
    ) -> Result<ConversationGuardRecord, StorageError> {
        let transaction = self.database.connection().unchecked_transaction()?;
        self.save(session, snapshot_json, expected)?;
        transaction.execute(
            "DELETE FROM guard_disabled_sessions WHERE tool_session_id=?1",
            [session.as_str()],
        )?;
        transaction.execute(
            "UPDATE conversation_guards SET source=?1 WHERE tool_session_id=?2",
            params![source.as_str(), session.as_str()],
        )?;
        let record = self.get(session)?;
        transaction.commit()?;
        Ok(record)
    }

    /// Explicitly enables a guard and clears its persisted disable decision atomically.
    /// # Errors
    /// Returns stale-revision, validation or storage errors with both changes rolled back.
    pub fn enable(
        &self,
        session: &ToolSessionId,
        snapshot_json: &str,
        expected: Option<Revision>,
    ) -> Result<ConversationGuardRecord, StorageError> {
        let transaction = self.database.connection().unchecked_transaction()?;
        let record = self.save(session, snapshot_json, expected)?;
        transaction.execute(
            "DELETE FROM guard_disabled_sessions WHERE tool_session_id = ?1",
            [session.as_str()],
        )?;
        transaction.commit()?;
        Ok(record)
    }

    /// Persists manual stop even if initialization has not created a guard yet.
    /// # Errors
    /// Returns stale-revision or storage errors with both changes rolled back.
    pub fn disable(
        &self,
        session: &ToolSessionId,
        expected: Option<Revision>,
    ) -> Result<(), StorageError> {
        let transaction = self.database.connection().unchecked_transaction()?;
        if let Some(expected) = expected {
            self.delete(session, expected)?;
        } else {
            transaction.execute(
                "DELETE FROM conversation_guards WHERE tool_session_id = ?1",
                [session.as_str()],
            )?;
        }
        transaction.execute("INSERT INTO guard_disabled_sessions(tool_session_id) VALUES (?1) ON CONFLICT DO NOTHING", [session.as_str()])?;
        transaction.commit()?;
        Ok(())
    }

    /// Deletes the exact guard revision.
    ///
    /// # Errors
    ///
    /// Returns not-found, stale-revision, or storage errors.
    pub fn delete(
        &self,
        tool_session_id: &ToolSessionId,
        expected_revision: Revision,
    ) -> Result<(), StorageError> {
        let changed = self.database.connection().execute(
            "DELETE FROM conversation_guards WHERE tool_session_id = ?1 AND revision = ?2",
            params![tool_session_id.as_str(), revision_i64(expected_revision)?],
        )?;
        if changed == 1 {
            Ok(())
        } else {
            Err(self.missing_or_stale(tool_session_id)?)
        }
    }

    fn missing_or_stale(
        self,
        tool_session_id: &ToolSessionId,
    ) -> Result<StorageError, StorageError> {
        let exists: bool = self.database.connection().query_row(
            "SELECT EXISTS(
                SELECT 1 FROM conversation_guards WHERE tool_session_id = ?1
             )",
            [tool_session_id.as_str()],
            |row| row.get(0),
        )?;
        Ok(if exists {
            StorageError::StaleRevision
        } else {
            StorageError::NotFound
        })
    }
}

type StoredGuard = (String, String, i64, i64, String);

fn read_guard(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredGuard> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn parse_guard(stored: StoredGuard) -> Result<ConversationGuardRecord, StorageError> {
    Ok(ConversationGuardRecord {
        source: GuardSource::parse(&stored.4)?,
        tool_session_id: stored
            .0
            .parse()
            .map_err(|_| StorageError::InvalidIdentity)?,
        snapshot_json: stored.1,
        revision: Revision::new(
            u64::try_from(stored.2).map_err(|_| StorageError::RevisionOverflow)?,
        ),
        updated_at_ms: stored.3,
    })
}

fn validate_snapshot(snapshot_json: &str) -> Result<(), StorageError> {
    if snapshot_json.is_empty()
        || snapshot_json.len() > MAX_SNAPSHOT_BYTES
        || serde_json::from_str::<serde_json::Value>(snapshot_json).is_err()
    {
        return Err(StorageError::InvalidIdentity);
    }
    Ok(())
}

fn revision_i64(revision: Revision) -> Result<i64, StorageError> {
    i64::try_from(revision.get()).map_err(|_| StorageError::RevisionOverflow)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn sources_do_not_upgrade_existing_defaults_or_change_scheduler_evidence() {
        let db = Database::open_in_memory().unwrap();
        let repository = ConversationGuardRepository::new(&db);
        let old = session();
        let original = repository
            .save(&old, r#"{"outcome":"unknown","attempts":7}"#, None)
            .unwrap();
        assert_eq!(original.source, GuardSource::LegacyAmbiguous);
        repository.create_default(&old, "{}").unwrap();
        assert_eq!(repository.get(&old).unwrap(), original);
        let fresh = session();
        repository.create_default(&fresh, "{}").unwrap();
        let first = repository.get(&fresh).unwrap();
        assert_eq!(first.source, GuardSource::NativeSessionDefault);
        let explicit = repository
            .enable_scoped(
                &fresh,
                "{\"attempts\":1}",
                Some(first.revision),
                GuardSource::ExplicitSession,
            )
            .unwrap();
        assert_eq!(explicit.source, GuardSource::ExplicitSession);
        assert!(
            repository
                .enable_scoped(
                    &fresh,
                    "{}",
                    Some(first.revision),
                    GuardSource::TerminalDefault
                )
                .is_err()
        );
        assert_eq!(repository.get(&fresh).unwrap(), explicit);
        let saved = repository
            .save(&fresh, "{\"outcome\":\"unknown\"}", Some(explicit.revision))
            .unwrap();
        assert_eq!(saved.source, GuardSource::ExplicitSession);
        db.connection()
            .execute("PRAGMA ignore_check_constraints=ON", [])
            .unwrap();
        db.connection()
            .execute(
                "UPDATE conversation_guards SET source='future' WHERE tool_session_id=?1",
                [fresh.as_str()],
            )
            .unwrap();
        assert!(matches!(
            repository.get(&fresh),
            Err(StorageError::InvalidEnum)
        ));
    }

    fn session() -> ToolSessionId {
        format!("codex:012345abcdef:{}", Uuid::new_v4())
            .parse()
            .expect("session id")
    }

    #[test]
    fn guard_snapshots_are_revisioned_and_bounded() {
        let database = Database::open_in_memory().expect("database");
        let repository = ConversationGuardRepository::new(&database);
        let session = session();
        let created = repository
            .save(&session, r#"{"state":"armed"}"#, None)
            .expect("create guard");
        let updated = repository
            .save(&session, r#"{"state":"waiting"}"#, Some(created.revision))
            .expect("update guard");
        assert_eq!(updated.revision, Revision::new(1));
        assert!(matches!(
            repository.save(&session, "{}", Some(created.revision)),
            Err(StorageError::StaleRevision)
        ));
        repository
            .delete(&session, updated.revision)
            .expect("delete guard");
        assert!(matches!(
            repository.get(&session),
            Err(StorageError::NotFound)
        ));
    }
    #[test]
    fn manual_disable_survives_reopen_and_enable_is_atomic() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite3");
        let session = session();
        {
            let database = Database::open(&path).unwrap();
            let repository = ConversationGuardRepository::new(&database);
            repository.disable(&session, None).unwrap();
            repository.create_default(&session, "{}").unwrap();
            assert!(matches!(
                repository.get(&session),
                Err(StorageError::NotFound)
            ));
            assert!(repository.enable(&session, "invalid", None).is_err());
        }
        let database = Database::open(&path).unwrap();
        let repository = ConversationGuardRepository::new(&database);
        repository.create_default(&session, "{}").unwrap();
        assert!(repository.get(&session).is_err());
        let record = repository
            .enable(&session, r#"{"state":"paused"}"#, None)
            .unwrap();
        repository.create_default(&session, "{}").unwrap();
        assert_eq!(repository.get(&session).unwrap(), record);
        assert!(
            repository
                .disable(&session, Some(Revision::new(99)))
                .is_err()
        );
        assert_eq!(repository.get(&session).unwrap(), record);
        repository.disable(&session, Some(record.revision)).unwrap();
        repository.create_default(&session, "{}").unwrap();
        assert!(repository.get(&session).is_err());
    }

    #[test]
    fn concurrent_default_creation_cannot_undo_a_manual_stop() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite3");
        drop(Database::open(&path).unwrap());
        let session = session();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        std::thread::scope(|scope| {
            let (worker_path, worker_session, worker_barrier) =
                (path.clone(), session.clone(), barrier.clone());
            scope.spawn(move || {
                let database = Database::open(worker_path).unwrap();
                worker_barrier.wait();
                ConversationGuardRepository::new(&database)
                    .create_default(&worker_session, "{}")
                    .unwrap();
            });
            let database = Database::open(&path).unwrap();
            barrier.wait();
            ConversationGuardRepository::new(&database)
                .disable(&session, None)
                .unwrap();
        });
        let database = Database::open(&path).unwrap();
        let repository = ConversationGuardRepository::new(&database);
        repository.create_default(&session, "{}").unwrap();
        assert!(repository.get(&session).is_err());
    }
}
