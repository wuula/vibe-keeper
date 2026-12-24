//! Write-once file baselines. No native configuration text or credentials enter `SQLite`.
use crate::{Database, StorageError, database::unix_time_millis};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::fmt;
use vibe_protocol::{ToolKind, ToolSessionId};

const PREFIX: &str = "conversation.config_baseline.";
const GENERATION_PREFIX: &str = "conversation.config_generation.";
pub const MAX_CONFIG_BASELINES: usize = 4096;
pub const MAX_CONFIG_GENERATIONS: usize = 4096;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConfigFileFingerprint {
    Missing,
    Present { sha256: String },
}

impl ConfigFileFingerprint {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Missing => true,
            Self::Present { sha256 } => {
                sha256.len() == 64
                    && sha256
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            }
        }
    }
}

impl fmt::Debug for ConfigFileFingerprint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ConfigFileFingerprint([REDACTED])")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigBindingSource {
    Launch,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigSessionBinding {
    pub home_digest: String,
    pub fingerprint: ConfigFileFingerprint,
    pub source: ConfigBindingSource,
    #[serde(default, skip_serializing_if = "is_false")]
    pub switched_after_creation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredConfigBinding {
    Legacy(ConfigFileFingerprint),
    Bound(ConfigSessionBinding),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigHomeGeneration {
    pub fingerprint: ConfigFileFingerprint,
    pub source: ConfigBindingSource,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredValue {
    Bound(ConfigSessionBinding),
    Legacy(ConfigFileFingerprint),
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

pub struct ConfigBaselineRepository<'a> {
    database: &'a Database,
}

impl<'a> ConfigBaselineRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self { database }
    }

    /// # Errors
    /// Rejects corrupt/oversized records instead of silently resetting a baseline.
    pub fn get(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<ConfigFileFingerprint>, StorageError> {
        Ok(self.get_binding(session)?.map(|stored| match stored {
            StoredConfigBinding::Legacy(fingerprint) => fingerprint,
            StoredConfigBinding::Bound(binding) => binding.fingerprint,
        }))
    }

    /// Reads either a legacy fingerprint or the richer immutable session binding.
    /// # Errors
    /// Rejects corrupt, oversized or unsafe records instead of resetting them.
    pub fn get_binding(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<StoredConfigBinding>, StorageError> {
        read_binding(self.database.connection(), session)
    }

    /// Returns the original baseline, creating it only for a previously unobserved session.
    /// # Errors
    /// Rejects invalid fingerprints, exhausted capacity, corrupt records and write failures.
    pub fn get_or_insert(
        &self,
        session: &ToolSessionId,
        initial: &ConfigFileFingerprint,
    ) -> Result<ConfigFileFingerprint, StorageError> {
        if let Some(baseline) = self.get(session)? {
            return Ok(baseline);
        }
        if !initial.valid() {
            return Err(StorageError::InvalidIdentity);
        }
        make_room_for_baseline(self.database.connection())?;
        let json = serde_json::to_string(initial).map_err(|_| StorageError::InvalidIdentity)?;
        self.database.connection().execute(
            "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES(?1,?2,0,?3)
             ON CONFLICT(key) DO NOTHING",
            params![
                format!("{PREFIX}{}", session.as_str()),
                json,
                unix_time_millis()?
            ],
        )?;
        self.get(session)?.ok_or(StorageError::InvalidIdentity)
    }

    /// Inserts a new immutable binding or upgrades an equivalent legacy fingerprint.
    /// Existing rich bindings always win and are never rewritten.
    /// # Errors
    /// Rejects mismatched legacy data, exhausted capacity, corruption and write failures.
    pub fn bind(
        &self,
        session: &ToolSessionId,
        binding: &ConfigSessionBinding,
    ) -> Result<ConfigSessionBinding, StorageError> {
        bind_on(self.database.connection(), session, binding)
    }

    /// Atomically binds one native session and advances the home generation.
    /// Existing rich bindings win without rewriting their generation identity.
    /// # Errors
    /// Rolls back both records on validation, capacity or storage failure.
    pub fn bind_and_save_generation(
        &self,
        session: &ToolSessionId,
        binding: &ConfigSessionBinding,
        tool: ToolKind,
    ) -> Result<ConfigSessionBinding, StorageError> {
        let transaction = self.database.connection().unchecked_transaction()?;
        let stored = bind_on(&transaction, session, binding)?;
        save_generation_on(
            &transaction,
            tool,
            &stored.home_digest,
            &ConfigHomeGeneration {
                fingerprint: stored.fingerprint.clone(),
                source: stored.source,
            },
        )?;
        transaction.commit()?;
        Ok(stored)
    }

    /// Reads the last generation bound for one verified tool home.
    /// # Errors
    /// Rejects corrupt keys or values instead of inferring a generation.
    pub fn get_generation(
        &self,
        tool: ToolKind,
        home_digest: &str,
    ) -> Result<Option<ConfigHomeGeneration>, StorageError> {
        let key = generation_key(tool, home_digest)?;
        let value: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key=?1",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|json| {
                if json.len() > 384 {
                    return Err(StorageError::InvalidIdentity);
                }
                let generation: ConfigHomeGeneration =
                    serde_json::from_str(&json).map_err(|_| StorageError::InvalidIdentity)?;
                if generation.fingerprint.valid() {
                    Ok(generation)
                } else {
                    Err(StorageError::InvalidIdentity)
                }
            })
            .transpose()
    }

    /// Saves the latest generation only after a native session was successfully bound.
    /// # Errors
    /// Rejects invalid identities, exhausted capacity and storage failures.
    pub fn save_generation(
        &self,
        tool: ToolKind,
        home_digest: &str,
        generation: &ConfigHomeGeneration,
    ) -> Result<(), StorageError> {
        save_generation_on(self.database.connection(), tool, home_digest, generation)
    }
}

fn read_binding(
    connection: &Connection,
    session: &ToolSessionId,
) -> Result<Option<StoredConfigBinding>, StorageError> {
    let value: Option<String> = connection
        .query_row(
            "SELECT value_json FROM settings WHERE key=?1",
            [format!("{PREFIX}{}", session.as_str())],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|json| {
            if json.len() > 1024 {
                return Err(StorageError::InvalidIdentity);
            }
            let stored: StoredValue =
                serde_json::from_str(&json).map_err(|_| StorageError::InvalidIdentity)?;
            match stored {
                StoredValue::Legacy(fingerprint) if fingerprint.valid() => {
                    Ok(StoredConfigBinding::Legacy(fingerprint))
                }
                StoredValue::Bound(binding) if valid_binding(&binding) => {
                    Ok(StoredConfigBinding::Bound(binding))
                }
                _ => Err(StorageError::InvalidIdentity),
            }
        })
        .transpose()
}

fn bind_on(
    connection: &Connection,
    session: &ToolSessionId,
    binding: &ConfigSessionBinding,
) -> Result<ConfigSessionBinding, StorageError> {
    if !valid_binding(binding) {
        return Err(StorageError::InvalidIdentity);
    }
    match read_binding(connection, session)? {
        Some(StoredConfigBinding::Bound(existing)) => return Ok(existing),
        Some(StoredConfigBinding::Legacy(fingerprint)) => {
            if fingerprint != binding.fingerprint {
                return Err(StorageError::InvalidIdentity);
            }
            let json = serde_json::to_string(binding).map_err(|_| StorageError::InvalidIdentity)?;
            let changed = connection.execute(
                "UPDATE settings SET value_json=?1,revision=revision+1,updated_at_ms=?2 WHERE key=?3",
                params![json, unix_time_millis()?, format!("{PREFIX}{}", session.as_str())],
            )?;
            if changed != 1 {
                return Err(StorageError::InvalidIdentity);
            }
        }
        None => {
            make_room_for_baseline(connection)?;
            let json = serde_json::to_string(binding).map_err(|_| StorageError::InvalidIdentity)?;
            connection.execute(
                "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES(?1,?2,0,?3)",
                params![
                    format!("{PREFIX}{}", session.as_str()),
                    json,
                    unix_time_millis()?
                ],
            )?;
        }
    }
    match read_binding(connection, session)? {
        Some(StoredConfigBinding::Bound(stored)) => Ok(stored),
        _ => Err(StorageError::InvalidIdentity),
    }
}

/// ADR0525: a full table evicts the oldest bindings (write time, then key) instead of refusing
/// new sessions. Bindings are write-once, so the oldest belong to the oldest sessions.
fn make_room_for_baseline(connection: &Connection) -> Result<(), StorageError> {
    let count: usize = connection.query_row(
        "SELECT count(*) FROM settings WHERE key GLOB 'conversation.config_baseline.*'",
        [],
        |row| row.get(0),
    )?;
    if count >= MAX_CONFIG_BASELINES {
        let excess = i64::try_from(count + 1 - MAX_CONFIG_BASELINES)
            .map_err(|_| StorageError::InvalidIdentity)?;
        connection.execute(
            "DELETE FROM settings WHERE key IN (
                 SELECT key FROM settings WHERE key GLOB 'conversation.config_baseline.*'
                 ORDER BY updated_at_ms ASC, key ASC LIMIT ?1)",
            [excess],
        )?;
    }
    Ok(())
}

fn save_generation_on(
    connection: &Connection,
    tool: ToolKind,
    home_digest: &str,
    generation: &ConfigHomeGeneration,
) -> Result<(), StorageError> {
    let key = generation_key(tool, home_digest)?;
    if !generation.fingerprint.valid() {
        return Err(StorageError::InvalidIdentity);
    }
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
        [&key],
        |row| row.get(0),
    )?;
    if !exists {
        let count: usize = connection.query_row(
            "SELECT count(*) FROM settings WHERE key GLOB 'conversation.config_generation.*'",
            [],
            |row| row.get(0),
        )?;
        if count >= MAX_CONFIG_GENERATIONS {
            return Err(StorageError::InvalidIdentity);
        }
    }
    let json = serde_json::to_string(generation).map_err(|_| StorageError::InvalidIdentity)?;
    connection.execute(
        "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES(?1,?2,0,?3)
         ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,revision=settings.revision+1,updated_at_ms=excluded.updated_at_ms",
        params![key, json, unix_time_millis()?],
    )?;
    Ok(())
}

fn valid_home_digest(home_digest: &str) -> bool {
    home_digest.len() == 12
        && home_digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_binding(binding: &ConfigSessionBinding) -> bool {
    valid_home_digest(&binding.home_digest) && binding.fingerprint.valid()
}

fn generation_key(tool: ToolKind, home_digest: &str) -> Result<String, StorageError> {
    if !valid_home_digest(home_digest) {
        return Err(StorageError::InvalidIdentity);
    }
    let tool = tool.as_str();
    Ok(format!("{GENERATION_PREFIX}{tool}.{home_digest}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> ToolSessionId {
        ToolSessionId::parse(format!("codex:012345abcdef:{}", uuid::Uuid::new_v4())).unwrap()
    }

    fn fingerprint(byte: char) -> ConfigFileFingerprint {
        ConfigFileFingerprint::Present {
            sha256: byte.to_string().repeat(64),
        }
    }

    #[test]
    fn config_baselines_are_per_session_write_once_and_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let first = session();
        let second = session();
        {
            let database = Database::open(&path).unwrap();
            let repository = ConfigBaselineRepository::new(&database);
            assert_eq!(repository.get(&first).unwrap(), None);
            assert_eq!(
                repository.get_or_insert(&first, &fingerprint('a')).unwrap(),
                fingerprint('a')
            );
            assert_eq!(
                repository.get_or_insert(&first, &fingerprint('b')).unwrap(),
                fingerprint('a')
            );
            assert_eq!(
                repository
                    .get_or_insert(&second, &ConfigFileFingerprint::Missing)
                    .unwrap(),
                ConfigFileFingerprint::Missing
            );
        }
        let database = Database::open(&path).unwrap();
        let repository = ConfigBaselineRepository::new(&database);
        assert_eq!(repository.get(&first).unwrap(), Some(fingerprint('a')));
        assert_eq!(
            repository.get(&second).unwrap(),
            Some(ConfigFileFingerprint::Missing)
        );
    }

    #[test]
    fn config_baseline_corruption_and_invalid_digests_never_reset_records() {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(dir.path().join("state.sqlite")).unwrap();
        let repository = ConfigBaselineRepository::new(&database);
        let id = session();
        assert!(repository.get_or_insert(&id, &fingerprint('z')).is_err());
        assert!(repository.get(&id).unwrap().is_none());
        repository.get_or_insert(&id, &fingerprint('a')).unwrap();
        database
            .connection()
            .execute(
                "UPDATE settings SET value_json='{}' WHERE key=?1",
                [format!("{PREFIX}{}", id.as_str())],
            )
            .unwrap();
        assert!(repository.get_or_insert(&id, &fingerprint('b')).is_err());
        assert!(!format!("{:?}", fingerprint('a')).contains(&"a".repeat(64)));
    }

    #[test]
    fn full_config_baselines_evict_the_oldest_and_keep_existing_records() {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(dir.path().join("state.sqlite")).unwrap();
        let repository = ConfigBaselineRepository::new(&database);
        database
            .connection()
            .execute(
                "WITH RECURSIVE items(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM items WHERE n<?1)
             INSERT INTO settings(key,value_json,revision,updated_at_ms)
             SELECT 'conversation.config_baseline.fixture-' || printf('%05d', n),
                    '{\"state\":\"missing\"}',0,n FROM items",
                [MAX_CONFIG_BASELINES - 1],
            )
            .unwrap();
        let existing = session();
        repository
            .get_or_insert(&existing, &fingerprint('a'))
            .unwrap();
        let count = || -> usize {
            database
                .connection()
                .query_row(
                    "SELECT count(*) FROM settings WHERE key GLOB 'conversation.config_baseline.*'",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        let present = |key: &str| -> bool {
            database
                .connection()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
                    [format!("{PREFIX}{key}")],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert_eq!(count(), MAX_CONFIG_BASELINES);

        // Full: a new session evicts exactly the oldest binding.
        let newer = session();
        assert_eq!(
            repository.get_or_insert(&newer, &fingerprint('b')).unwrap(),
            fingerprint('b')
        );
        assert_eq!(count(), MAX_CONFIG_BASELINES);
        assert!(!present("fixture-00001") && present("fixture-00002"));
        let bound = ConfigSessionBinding {
            home_digest: "0123456789ab".into(),
            fingerprint: fingerprint('c'),
            source: ConfigBindingSource::Launch,
            switched_after_creation: false,
        };
        repository.bind(&session(), &bound).unwrap();
        assert_eq!(count(), MAX_CONFIG_BASELINES);
        assert!(!present("fixture-00002") && present("fixture-00003"));

        // Existing records are read, never rewritten or evicted by their own lookup.
        assert_eq!(
            repository
                .get_or_insert(&existing, &fingerprint('b'))
                .unwrap(),
            fingerprint('a')
        );
        assert_eq!(count(), MAX_CONFIG_BASELINES);
        assert!(present("fixture-00003"));
    }

    #[test]
    fn legacy_baselines_upgrade_once_and_home_generations_can_advance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let session = session();
        {
            let database = Database::open(&path).unwrap();
            let repository = ConfigBaselineRepository::new(&database);
            repository
                .get_or_insert(&session, &fingerprint('a'))
                .unwrap();
            let binding = ConfigSessionBinding {
                home_digest: "012345abcdef".into(),
                fingerprint: fingerprint('a'),
                source: ConfigBindingSource::Launch,
                switched_after_creation: false,
            };
            assert_eq!(repository.bind(&session, &binding).unwrap(), binding);
            let attempted_rewrite = ConfigSessionBinding {
                source: ConfigBindingSource::External,
                switched_after_creation: true,
                ..binding.clone()
            };
            assert_eq!(
                repository.bind(&session, &attempted_rewrite).unwrap(),
                binding
            );
            repository
                .save_generation(
                    ToolKind::Codex,
                    "012345abcdef",
                    &ConfigHomeGeneration {
                        fingerprint: fingerprint('a'),
                        source: ConfigBindingSource::Launch,
                    },
                )
                .unwrap();
            repository
                .save_generation(
                    ToolKind::Codex,
                    "012345abcdef",
                    &ConfigHomeGeneration {
                        fingerprint: fingerprint('b'),
                        source: ConfigBindingSource::External,
                    },
                )
                .unwrap();
        }
        let database = Database::open(&path).unwrap();
        let repository = ConfigBaselineRepository::new(&database);
        assert!(matches!(
            repository.get_binding(&session).unwrap(),
            Some(StoredConfigBinding::Bound(ConfigSessionBinding {
                source: ConfigBindingSource::Launch,
                switched_after_creation: false,
                ..
            }))
        ));
        assert_eq!(
            repository
                .get_generation(ToolKind::Codex, "012345abcdef")
                .unwrap(),
            Some(ConfigHomeGeneration {
                fingerprint: fingerprint('b'),
                source: ConfigBindingSource::External,
            })
        );
        assert!(
            repository
                .get_generation(ToolKind::Claude, "012345abcdef")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn session_binding_and_generation_advance_are_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(dir.path().join("state.sqlite")).unwrap();
        let repository = ConfigBaselineRepository::new(&database);
        let session = session();
        let binding = ConfigSessionBinding {
            home_digest: "012345abcdef".into(),
            fingerprint: fingerprint('a'),
            source: ConfigBindingSource::External,
            switched_after_creation: true,
        };
        database
            .connection()
            .execute_batch(
                "CREATE TRIGGER reject_config_generation BEFORE INSERT ON settings
             WHEN NEW.key GLOB 'conversation.config_generation.*'
             BEGIN SELECT RAISE(FAIL, 'test generation write failure'); END;",
            )
            .unwrap();
        assert!(
            repository
                .bind_and_save_generation(&session, &binding, ToolKind::Codex)
                .is_err()
        );
        assert!(repository.get_binding(&session).unwrap().is_none());
        database
            .connection()
            .execute_batch("DROP TRIGGER reject_config_generation")
            .unwrap();
        assert_eq!(
            repository
                .bind_and_save_generation(&session, &binding, ToolKind::Codex)
                .unwrap(),
            binding
        );
    }
}
