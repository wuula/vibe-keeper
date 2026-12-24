//! Only model configuration metadata enters `SQLite`; native files belong to the private store.
use crate::{Database, StorageError, database::unix_time_millis};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use vibe_protocol::{ModelConfigSummary, Revision};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedModelConfig {
    pub summary: ModelConfigSummary,
    pub content_id: uuid::Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedModelConfigLaunch {
    pub home_digest: String,
    pub summary: ModelConfigSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_fingerprint: Option<crate::ConfigFileFingerprint>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelConfigCatalog {
    pub revision: Revision,
    pub records: Vec<SavedModelConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launches: Vec<SavedModelConfigLaunch>,
}

pub struct ModelConfigRepository<'a> {
    database: &'a Database,
}

impl<'a> ModelConfigRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self { database }
    }

    /// # Errors
    /// Rejects corrupt or oversized persisted metadata instead of resetting it.
    pub fn get(&self) -> Result<ModelConfigCatalog, StorageError> {
        let value: Option<(String, u64)> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json,revision FROM settings WHERE key='model_config.catalog'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((json, revision)) = value else {
            return Ok(ModelConfigCatalog::default());
        };
        let mut catalog: ModelConfigCatalog =
            serde_json::from_str(&json).map_err(|_| StorageError::InvalidIdentity)?;
        catalog.revision = Revision::new(revision);
        validate(&catalog)?;
        Ok(catalog)
    }

    /// # Errors
    /// Rejects stale catalog revisions, invalid metadata and storage failures.
    pub fn save(
        &self,
        expected: Revision,
        mut catalog: ModelConfigCatalog,
    ) -> Result<(), StorageError> {
        validate(&catalog)?;
        if catalog.revision != expected || self.get()?.revision != expected {
            return Err(StorageError::StaleRevision);
        }
        catalog.revision = expected
            .checked_next()
            .ok_or(StorageError::RevisionOverflow)?;
        let json = serde_json::to_string(&catalog).map_err(|_| StorageError::InvalidIdentity)?;
        let changed = self.database.connection().execute(
            "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES('model_config.catalog',?1,?2,?3)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,revision=excluded.revision,updated_at_ms=excluded.updated_at_ms WHERE settings.revision=?4",
            params![json, i64::try_from(catalog.revision.get()).map_err(|_| StorageError::RevisionOverflow)?, unix_time_millis()?, i64::try_from(expected.get()).map_err(|_| StorageError::RevisionOverflow)?],
        )?;
        if changed != 1 {
            return Err(StorageError::StaleRevision);
        }
        Ok(())
    }
}

fn validate(catalog: &ModelConfigCatalog) -> Result<(), StorageError> {
    let mut ids = std::collections::HashSet::new();
    let mut homes = std::collections::HashSet::new();
    let mut counts = [0_usize; 2];
    if catalog.records.len() > 128
        || catalog.records.iter().any(|record| {
            let summary = &record.summary;
            !ids.insert(summary.config_id) || record.content_id.is_nil() || !valid_summary(summary)
        })
        || catalog.launches.len() > 2048
        || catalog.launches.iter().any(|launch| {
            let tool = usize::from(launch.summary.tool == vibe_protocol::ToolKind::Claude);
            counts[tool] += 1;
            counts[tool] > 1024
                || !valid_summary(&launch.summary)
                || launch
                    .config_fingerprint
                    .as_ref()
                    .is_some_and(|stamp| !stamp.valid())
                || launch.home_digest.len() != 12
                || !launch
                    .home_digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || !homes.insert((tool, &launch.home_digest))
        })
    {
        return Err(StorageError::InvalidIdentity);
    }
    Ok(())
}

fn valid_summary(summary: &ModelConfigSummary) -> bool {
    !summary.config_id.is_nil()
        && !summary.name.trim().is_empty()
        && summary.name.len() <= 160
        && !summary.name.chars().any(char::is_control)
        && !summary
            .model
            .as_ref()
            .is_some_and(|model| model.len() > 160 || model.chars().any(char::is_control))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_protocol::{ModelConfigMode, ToolKind};

    #[test]
    fn config_metadata_persists_and_conflicts_do_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let expected = {
            let db = Database::open(&path).unwrap();
            let repo = ModelConfigRepository::new(&db);
            let mut catalog = repo.get().unwrap();
            catalog.records.push(SavedModelConfig {
                summary: ModelConfigSummary {
                    config_id: uuid::Uuid::new_v4(),
                    revision: Revision::INITIAL,
                    name: "本机测试".into(),
                    tool: ToolKind::Codex,
                    model: Some("model".into()),
                    mode: ModelConfigMode::Simple,
                },
                content_id: uuid::Uuid::new_v4(),
            });
            repo.save(catalog.revision, catalog.clone()).unwrap();
            assert!(matches!(
                repo.save(catalog.revision, catalog),
                Err(StorageError::StaleRevision)
            ));
            repo.get().unwrap()
        };
        let db = Database::open(&path).unwrap();
        let repo = ModelConfigRepository::new(&db);
        assert_eq!(repo.get().unwrap(), expected);
        let mut duplicate = expected.clone();
        duplicate.records.push(duplicate.records[0].clone());
        assert!(repo.save(expected.revision, duplicate).is_err());
    }

    #[test]
    fn launch_metadata_preserves_old_catalogs_and_rejects_duplicate_or_invalid_homes() {
        let old: ModelConfigCatalog =
            serde_json::from_str(r#"{"revision":0,"records":[]}"#).unwrap();
        assert!(old.launches.is_empty());
        let mut catalog = old;
        catalog.launches.push(SavedModelConfigLaunch {
            home_digest: "012345abcdef".into(),
            config_fingerprint: None,
            summary: ModelConfigSummary {
                config_id: uuid::Uuid::new_v4(),
                revision: Revision::new(3),
                name: "启动时名称".into(),
                tool: ToolKind::Codex,
                model: None,
                mode: ModelConfigMode::Advanced,
            },
        });
        validate(&catalog).unwrap();
        catalog.launches.push(catalog.launches[0].clone());
        assert!(validate(&catalog).is_err());
        catalog.launches.pop();
        catalog.launches[0].home_digest = "../untrusted".into();
        assert!(validate(&catalog).is_err());
    }

    #[test]
    fn legacy_catalogs_without_defaults_stay_readable_and_quiet() {
        // A catalog written before the removed per-tool default existed may still carry a
        // `defaults` field; reading it must ignore legacy/unknown keys instead of inventing state.
        let legacy: ModelConfigCatalog = serde_json::from_str(
            r#"{"revision":7,"records":[],"defaults":[{"tool":"codex","config":{"config_id":"00000000-0000-4000-8000-0000000000aa","revision":1}}],"unknown_future_field":true}"#,
        )
        .unwrap();
        assert!(legacy.records.is_empty());
        assert!(legacy.launches.is_empty());
        let serialized = serde_json::to_string(&legacy).unwrap();
        assert!(!serialized.contains("defaults"));
    }
}
