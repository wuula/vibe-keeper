use rusqlite::{OptionalExtension, params};
use uuid::Uuid;
use vibe_protocol::{Revision, ToolSessionId};

use crate::{Database, StorageError};

#[derive(Clone)]
pub struct AutomationRecord {
    pub id: Uuid,
    pub session_id: ToolSessionId,
    pub revision: Revision,
    pub snapshot_json: String,
}

pub struct AutomationRepository<'a> {
    database: &'a Database,
}

impl<'a> AutomationRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self { database }
    }

    /// ADR0506: deletes the idle heartbeat tasks of older versions (the `heartbeat` column marks
    /// them; the column and its index stay, every new row writes 0).
    /// # Errors
    /// Returns database errors.
    pub fn purge_heartbeats(&self) -> Result<usize, StorageError> {
        Ok(self
            .database
            .connection()
            .execute("DELETE FROM automations WHERE heartbeat=1", [])?)
    }

    /// Lists scheduled messages; legacy heartbeat rows are never returned.
    /// # Errors
    /// Returns storage or invalid persisted identity errors.
    pub fn list(&self) -> Result<Vec<AutomationRecord>, StorageError> {
        let mut statement = self.database.connection().prepare(
            "SELECT id, session_id, revision, snapshot_json FROM automations WHERE heartbeat=0 ORDER BY id LIMIT 257")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, u64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut result = Vec::new();
        for row in rows {
            let (id, session, revision, snapshot_json) = row?;
            result.push(AutomationRecord {
                id: id.parse().map_err(|_| StorageError::InvalidIdentity)?,
                session_id: session.parse().map_err(|_| StorageError::InvalidIdentity)?,
                revision: Revision::new(revision),
                snapshot_json,
            });
        }
        if result.len() > 256 {
            return Err(StorageError::InvalidIdentity);
        }
        Ok(result)
    }

    /// Configuration revisions advance only on user changes; runtime updates compare the revision.
    /// # Errors
    /// Returns conflict, bounds, revision, or database errors.
    pub fn save(
        &self,
        record: &AutomationRecord,
        expected: Option<Revision>,
    ) -> Result<(), StorageError> {
        if record.snapshot_json.len() > 128 * 1024
            || serde_json::from_str::<serde_json::Value>(&record.snapshot_json).is_err()
        {
            return Err(StorageError::InvalidIdentity);
        }
        let revision =
            i64::try_from(record.revision.get()).map_err(|_| StorageError::RevisionOverflow)?;
        if let Some(expected) = expected {
            let changed = self.database.connection().execute(
                "UPDATE automations SET snapshot_json=?1, revision=?2 WHERE id=?3 AND session_id=?4 AND heartbeat=0 AND revision=?5",
                params![record.snapshot_json, revision, record.id.to_string(), record.session_id.as_str(),
                    i64::try_from(expected.get()).map_err(|_| StorageError::RevisionOverflow)?])?;
            if changed != 1 {
                return Err(StorageError::StaleRevision);
            }
        } else {
            let count: u64 = self.database.connection().query_row(
                "SELECT COUNT(*) FROM automations",
                [],
                |r| r.get(0),
            )?;
            let session_count: u64 = self.database.connection().query_row(
                "SELECT COUNT(*) FROM automations WHERE session_id=?1",
                [record.session_id.as_str()],
                |r| r.get(0),
            )?;
            if count >= 256 || session_count >= 32 {
                return Err(StorageError::OperationConflict);
            }
            let duplicate: Option<String> = self
                .database
                .connection()
                .query_row(
                    "SELECT id FROM automations WHERE id=?1 LIMIT 1",
                    [record.id.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            if duplicate.is_some() {
                return Err(StorageError::OperationConflict);
            }
            self.database.connection().execute(
                "INSERT INTO automations(id,session_id,heartbeat,revision,snapshot_json) VALUES(?1,?2,0,?3,?4)",
                params![record.id.to_string(), record.session_id.as_str(), revision, record.snapshot_json])?;
        }
        Ok(())
    }

    /// # Errors
    /// Returns stale-revision or database errors.
    pub fn delete(&self, id: Uuid, expected: Revision) -> Result<(), StorageError> {
        let changed = self.database.connection().execute(
            "DELETE FROM automations WHERE id=?1 AND revision=?2",
            params![
                id.to_string(),
                i64::try_from(expected.get()).map_err(|_| StorageError::RevisionOverflow)?
            ],
        )?;
        if changed != 1 {
            return Err(StorageError::StaleRevision);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_snapshots_persist_with_unique_ids_and_revision_checks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite3");
        let db = Database::open(&path).unwrap();
        let repo = AutomationRepository::new(&db);
        let mut record = AutomationRecord {
            id: Uuid::new_v4(),
            session_id: "codex:0123456789ab:11111111-1111-4111-8111-111111111111"
                .parse()
                .unwrap(),
            revision: Revision::new(0),
            snapshot_json: "{\"text\":\"private\"}".into(),
        };
        repo.save(&record, None).unwrap();
        let duplicate = record.clone();
        assert!(matches!(
            repo.save(&duplicate, None),
            Err(StorageError::OperationConflict)
        ));
        record.revision = Revision::new(1);
        repo.save(&record, Some(Revision::new(0))).unwrap();
        assert!(matches!(
            repo.save(&record, Some(Revision::new(0))),
            Err(StorageError::StaleRevision)
        ));
        drop(db);
        let db = Database::open(path).unwrap();
        let repo = AutomationRepository::new(&db);
        assert_eq!(repo.list().unwrap()[0].snapshot_json, record.snapshot_json);
        assert!(repo.delete(record.id, Revision::new(0)).is_err());
        repo.delete(record.id, Revision::new(1)).unwrap();
        assert!(repo.list().unwrap().is_empty());
    }

    #[test]
    fn legacy_heartbeat_rows_are_hidden_and_purged() {
        let db = Database::open_in_memory().unwrap();
        db.connection()
            .execute(
                "INSERT INTO automations(id,session_id,heartbeat,revision,snapshot_json) VALUES(?1,?2,1,0,?3)",
                params![
                    Uuid::new_v4().to_string(),
                    "claude:0123456789ab:11111111-1111-4111-8111-111111111111",
                    r#"{"config":{"schedule":{"kind":"heartbeat","idle_ms":180000}}}"#
                ],
            )
            .unwrap();
        let repo = AutomationRepository::new(&db);
        assert!(repo.list().unwrap().is_empty());
        assert_eq!(repo.purge_heartbeats().unwrap(), 1);
        assert_eq!(repo.purge_heartbeats().unwrap(), 0);
        let remaining: u64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM automations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 0);
    }
}
