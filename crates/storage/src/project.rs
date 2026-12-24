use crate::{Database, StorageError, database::unix_time_millis};
use rusqlite::{OptionalExtension, params};
use vibe_protocol::{ProjectCatalog, Revision};

pub struct ProjectRepository<'a> {
    database: &'a Database,
    key: &'static str,
}

impl<'a> ProjectRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self {
            database,
            key: "project.catalog",
        }
    }

    #[must_use]
    pub const fn recent(database: &'a Database) -> Self {
        Self {
            database,
            key: "session.recent_directories",
        }
    }

    /// # Errors
    /// Rejects unreadable or invalid catalog data.
    pub fn get(&self) -> Result<ProjectCatalog, StorageError> {
        let value: Option<(String, u64)> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json, revision FROM settings WHERE key = ?1",
                [self.key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((json, revision)) = value else {
            return Ok(ProjectCatalog::default());
        };
        let mut catalog: ProjectCatalog =
            serde_json::from_str(&json).map_err(|_| StorageError::InvalidIdentity)?;
        catalog.revision = Revision::new(revision);
        validate(&catalog)?;
        if self.key == "session.recent_directories" && catalog.projects.len() > 20 {
            return Err(StorageError::InvalidIdentity);
        }
        Ok(catalog)
    }

    /// # Errors
    /// Rejects stale revisions, invalid projects and storage failures.
    pub fn save(
        &self,
        expected: Revision,
        mut catalog: ProjectCatalog,
    ) -> Result<ProjectCatalog, StorageError> {
        validate(&catalog)?;
        if self.key == "session.recent_directories" && catalog.projects.len() > 20 {
            return Err(StorageError::InvalidIdentity);
        }
        if catalog.revision != expected || self.get()?.revision != expected {
            return Err(StorageError::StaleRevision);
        }
        catalog.revision = expected
            .checked_next()
            .ok_or(StorageError::RevisionOverflow)?;
        let json = serde_json::to_string(&catalog).map_err(|_| StorageError::InvalidIdentity)?;
        let count = self.database.connection().execute(
            "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES(?1,?2,?3,?4)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, revision=excluded.revision, updated_at_ms=excluded.updated_at_ms WHERE settings.revision=?5",
            params![self.key, json, i64::try_from(catalog.revision.get()).map_err(|_| StorageError::RevisionOverflow)?, unix_time_millis()?, i64::try_from(expected.get()).map_err(|_| StorageError::RevisionOverflow)?],
        )?;
        if count != 1 {
            return Err(StorageError::StaleRevision);
        }
        Ok(catalog)
    }
}

fn validate(catalog: &ProjectCatalog) -> Result<(), StorageError> {
    let mut ids = std::collections::HashSet::new();
    let mut paths = std::collections::HashSet::new();
    if catalog.projects.len() > 128
        || catalog.projects.iter().any(|project| {
            !ids.insert(project.project_id)
                || !paths.insert(&project.path)
                || !project.path.is_absolute()
                || project.name.is_empty()
                || project.name.chars().count() > 256
                || project.name.chars().any(char::is_control)
                || project
                    .path
                    .to_str()
                    .is_none_or(|path| path.len() > 32768 || path.chars().any(char::is_control))
        })
    {
        return Err(StorageError::InvalidIdentity);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_survives_reopen_and_rejects_stale_or_duplicate_updates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let saved = {
            let db = Database::open(&path).unwrap();
            let repo = ProjectRepository::new(&db);
            let mut catalog = repo.get().unwrap();
            assert!(catalog.projects.is_empty());
            catalog.projects.push(vibe_protocol::ProjectDirectory {
                project_id: uuid::Uuid::new_v4(),
                name: "项目".into(),
                path: dir.path().canonicalize().unwrap(),
            });
            let saved = repo.save(catalog.revision, catalog.clone()).unwrap();
            assert!(matches!(
                repo.save(catalog.revision, catalog),
                Err(StorageError::StaleRevision)
            ));
            saved
        };
        let db = Database::open(&path).unwrap();
        let repo = ProjectRepository::new(&db);
        assert_eq!(repo.get().unwrap(), saved);
        let mut duplicate = saved.clone();
        duplicate.projects.push(saved.projects[0].clone());
        assert!(repo.save(saved.revision, duplicate).is_err());
    }

    #[test]
    fn recent_directories_persist_without_migrating_the_legacy_allowlist() {
        let directory = tempfile::tempdir().unwrap();
        let database_path = directory.path().join("recent.sqlite");
        let saved = {
            let database = Database::open(&database_path).unwrap();
            let project = vibe_protocol::ProjectDirectory {
                project_id: uuid::Uuid::new_v4(),
                name: "recent".into(),
                path: directory.path().canonicalize().unwrap(),
            };
            let catalog = ProjectCatalog {
                revision: Revision::INITIAL,
                projects: vec![project],
            };
            ProjectRepository::new(&database)
                .save(Revision::INITIAL, catalog.clone())
                .unwrap();
            let recent = ProjectRepository::recent(&database);
            assert!(recent.get().unwrap().projects.is_empty());
            recent.save(Revision::INITIAL, catalog).unwrap()
        };
        let database = Database::open(&database_path).unwrap();
        assert_eq!(ProjectRepository::recent(&database).get().unwrap(), saved);
        assert_eq!(ProjectRepository::new(&database).get().unwrap(), saved);
    }
}
