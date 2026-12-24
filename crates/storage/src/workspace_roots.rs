//! ADR0428: user-added workspace roots, stored under one `settings` key so older binaries
//! ignore it and no schema version (the compatibility fence) is raised.
use crate::{Database, StorageError, database::unix_time_millis};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use vibe_protocol::{Revision, WORKSPACE_ROOTS_MAX, WorkspaceRootId};

const KEY: &str = "workspace.roots";
const MAX_PATH_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredWorkspaceRoot {
    pub id: WorkspaceRootId,
    pub path: PathBuf,
    pub added_at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredWorkspaceRoots {
    pub roots: Vec<StoredWorkspaceRoot>,
    pub revision: Revision,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Persisted {
    roots: Vec<StoredWorkspaceRoot>,
}

pub struct WorkspaceRootRepository<'database> {
    database: &'database Database,
}

impl<'database> WorkspaceRootRepository<'database> {
    #[must_use]
    pub const fn new(database: &'database Database) -> Self {
        Self { database }
    }

    /// Reads the ordered root list; an absent key is an empty workspace.
    ///
    /// # Errors
    /// Returns database errors, or `InvalidIdentity` when the stored value is malformed.
    pub fn list(&self) -> Result<StoredWorkspaceRoots, StorageError> {
        read(self.database.connection())
    }

    /// Finds one root by id.
    ///
    /// # Errors
    /// Returns database or malformed-value errors.
    pub fn get(&self, id: WorkspaceRootId) -> Result<Option<StoredWorkspaceRoot>, StorageError> {
        Ok(self.list()?.roots.into_iter().find(|root| root.id == id))
    }

    /// Appends a canonical directory, or returns the existing root for the same path.
    ///
    /// # Errors
    /// Rejects relative, oversized or control-character paths, more than
    /// [`WORKSPACE_ROOTS_MAX`] roots, and database failures.
    pub fn add(
        &self,
        path: &Path,
    ) -> Result<(StoredWorkspaceRoot, bool, StoredWorkspaceRoots), StorageError> {
        if !valid_path(path) {
            return Err(StorageError::Invariant("workspace root path is invalid"));
        }
        let connection = self.database.connection();
        let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
        let mut current = read(&transaction)?;
        if let Some(existing) = current.roots.iter().find(|root| root.path == path) {
            let existing = existing.clone();
            transaction.commit()?;
            return Ok((existing, false, current));
        }
        if current.roots.len() >= WORKSPACE_ROOTS_MAX {
            return Err(StorageError::Invariant("workspace root limit reached"));
        }
        let root = StoredWorkspaceRoot {
            id: WorkspaceRootId::new(),
            path: path.to_path_buf(),
            added_at_ms: u64::try_from(unix_time_millis()?)
                .map_err(|_| StorageError::InvalidSystemTime)?,
        };
        current.roots.push(root.clone());
        current.revision = write(&transaction, &current)?;
        transaction.commit()?;
        Ok((root, true, current))
    }

    /// Removes the record only; the directory on disk is never touched.
    ///
    /// # Errors
    /// Returns database or malformed-value errors.
    pub fn remove(
        &self,
        id: WorkspaceRootId,
    ) -> Result<(bool, StoredWorkspaceRoots), StorageError> {
        let connection = self.database.connection();
        let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
        let mut current = read(&transaction)?;
        let before = current.roots.len();
        current.roots.retain(|root| root.id != id);
        if current.roots.len() == before {
            transaction.commit()?;
            return Ok((false, current));
        }
        current.revision = write(&transaction, &current)?;
        transaction.commit()?;
        Ok((true, current))
    }
}

fn valid_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .to_str()
            .is_some_and(|text| text.len() <= MAX_PATH_BYTES && !text.chars().any(char::is_control))
}

fn read(connection: &rusqlite::Connection) -> Result<StoredWorkspaceRoots, StorageError> {
    let value: Option<(String, u64)> = connection
        .query_row(
            "SELECT value_json, revision FROM settings WHERE key = ?1",
            [KEY],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((json, revision)) = value else {
        return Ok(StoredWorkspaceRoots::default());
    };
    let persisted: Persisted =
        serde_json::from_str(&json).map_err(|_| StorageError::InvalidIdentity)?;
    let mut seen_ids = std::collections::HashSet::new();
    let mut seen_paths = std::collections::HashSet::new();
    if persisted.roots.len() > WORKSPACE_ROOTS_MAX
        || persisted.roots.iter().any(|root| {
            !valid_path(&root.path) || !seen_ids.insert(root.id) || !seen_paths.insert(&root.path)
        })
    {
        return Err(StorageError::InvalidIdentity);
    }
    Ok(StoredWorkspaceRoots {
        roots: persisted.roots,
        revision: Revision::new(revision),
    })
}

fn write(
    connection: &rusqlite::Connection,
    roots: &StoredWorkspaceRoots,
) -> Result<Revision, StorageError> {
    let next = roots
        .revision
        .checked_next()
        .ok_or(StorageError::RevisionOverflow)?;
    let json = serde_json::to_string(&Persisted {
        roots: roots.roots.clone(),
    })
    .map_err(|_| StorageError::InvalidIdentity)?;
    connection.execute(
        "INSERT INTO settings (key, value_json, revision, updated_at_ms) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, revision = excluded.revision, updated_at_ms = excluded.updated_at_ms",
        params![
            KEY,
            json,
            i64::try_from(next.get()).map_err(|_| StorageError::RevisionOverflow)?,
            unix_time_millis()?
        ],
    )?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(index: usize) -> PathBuf {
        std::env::temp_dir().join(format!("vibe-root-{index}"))
    }

    #[test]
    fn roots_add_in_order_dedupe_and_remove_only_records() {
        let database = Database::open_in_memory().unwrap();
        let repository = WorkspaceRootRepository::new(&database);
        assert!(repository.list().unwrap().roots.is_empty());
        let (first, added, list) = repository.add(&root(1)).unwrap();
        assert!(added);
        assert_eq!(list.revision, Revision::new(1));
        let (second, _, _) = repository.add(&root(2)).unwrap();
        let (again, added, list) = repository.add(&root(1)).unwrap();
        assert!(!added);
        assert_eq!(again, first);
        assert_eq!(list.revision, Revision::new(2));
        assert_eq!(
            repository
                .list()
                .unwrap()
                .roots
                .iter()
                .map(|root| root.id)
                .collect::<Vec<_>>(),
            vec![first.id, second.id]
        );
        assert_eq!(repository.get(second.id).unwrap(), Some(second.clone()));
        let (removed, list) = repository.remove(first.id).unwrap();
        assert!(removed);
        assert_eq!(list.roots, vec![second]);
        assert!(!repository.remove(first.id).unwrap().0);
        assert_eq!(repository.list().unwrap().revision, Revision::new(3));
    }

    #[test]
    fn roots_reject_invalid_paths_and_the_limit() {
        let database = Database::open_in_memory().unwrap();
        let repository = WorkspaceRootRepository::new(&database);
        assert!(repository.add(Path::new("relative")).is_err());
        assert!(
            repository
                .add(&std::env::temp_dir().join("bad\nname"))
                .is_err()
        );
        for index in 0..WORKSPACE_ROOTS_MAX {
            repository.add(&root(index)).unwrap();
        }
        assert!(repository.add(&root(WORKSPACE_ROOTS_MAX)).is_err());
        // An existing path is still idempotent at the limit.
        assert!(!repository.add(&root(0)).unwrap().1);
    }

    #[test]
    fn malformed_stored_roots_fail_instead_of_clearing() {
        let database = Database::open_in_memory().unwrap();
        let id = WorkspaceRootId::new();
        for value in [
            "{".to_owned(),
            format!(r#"{{"roots":[{{"id":"{id}","path":"relative","added_at_ms":1}}]}}"#),
            format!(
                r#"{{"roots":[{{"id":"{id}","path":"/a","added_at_ms":1}},{{"id":"{id}","path":"/b","added_at_ms":1}}]}}"#
            ),
        ] {
            database
                .connection()
                .execute(
                    "INSERT INTO settings (key, value_json, revision, updated_at_ms) VALUES ('workspace.roots', ?1, 1, 0)
                     ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                    [value],
                )
                .unwrap();
            let repository = WorkspaceRootRepository::new(&database);
            assert!(matches!(
                repository.list(),
                Err(StorageError::InvalidIdentity)
            ));
            assert!(repository.add(&root(9)).is_err());
        }
    }
}
