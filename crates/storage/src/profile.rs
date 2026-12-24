use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use vibe_protocol::{ProfileId, Revision, ToolKind};

use crate::{Database, StorageError, database::unix_time_millis};

const MAX_NAME_BYTES: usize = 160;
const MAX_MODEL_BYTES: usize = 160;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProfile {
    pub profile_id: ProfileId,
    pub tool: ToolKind,
    pub name: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileRecord {
    pub profile_id: ProfileId,
    pub tool: ToolKind,
    pub name: String,
    pub model: String,
    pub active: bool,
    pub revision: Revision,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct ProfileRepository<'database> {
    database: &'database Database,
}

impl<'database> ProfileRepository<'database> {
    #[must_use]
    pub const fn new(database: &'database Database) -> Self {
        Self { database }
    }

    /// Creates profile metadata. Private configuration bytes belong to the Service's private-file
    /// boundary and are deliberately not accepted by this repository.
    ///
    /// # Errors
    ///
    /// Returns validation, uniqueness, clock, or storage errors.
    pub fn create(&self, profile: &NewProfile) -> Result<ProfileRecord, StorageError> {
        validate_profile(&profile.name, &profile.model)?;
        let now = unix_time_millis()?;
        self.database.connection().execute(
            "INSERT INTO profiles(
                profile_id, name, revision, body_json, created_at_ms, updated_at_ms,
                tool, model, active
             ) VALUES(?1, ?2, 0, '{}', ?3, ?3, ?4, ?5, 0)",
            params![
                profile.profile_id.to_string(),
                profile.name,
                now,
                tool_text(profile.tool),
                profile.model,
            ],
        )?;
        self.get(profile.profile_id)
    }

    /// Loads one profile metadata record.
    ///
    /// # Errors
    ///
    /// Returns not-found, storage, or persisted-identity validation errors.
    pub fn get(&self, profile_id: ProfileId) -> Result<ProfileRecord, StorageError> {
        self.database
            .connection()
            .query_row(
                "SELECT profile_id, tool, name, model, active, revision, updated_at_ms
                 FROM profiles WHERE profile_id = ?1",
                [profile_id.to_string()],
                read_profile,
            )
            .optional()?
            .ok_or(StorageError::NotFound)
            .and_then(parse_profile)
    }

    /// Lists profile metadata in deterministic tool and name order.
    ///
    /// # Errors
    ///
    /// Returns storage or persisted-identity validation errors.
    pub fn list(&self) -> Result<Vec<ProfileRecord>, StorageError> {
        let mut statement = self.database.connection().prepare(
            "SELECT profile_id, tool, name, model, active, revision, updated_at_ms
             FROM profiles ORDER BY tool, active DESC, name, profile_id",
        )?;
        statement
            .query_map([], read_profile)?
            .map(|row| parse_profile(row?))
            .collect()
    }

    /// Updates the exact profile revision.
    ///
    /// # Errors
    ///
    /// Returns validation, stale-revision, clock, or storage errors.
    pub fn update(
        &self,
        profile_id: ProfileId,
        expected_revision: Revision,
        name: &str,
        model: &str,
    ) -> Result<ProfileRecord, StorageError> {
        validate_profile(name, model)?;
        let next = next_revision(expected_revision)?;
        let changed = self.database.connection().execute(
            "UPDATE profiles SET name = ?1, model = ?2, revision = ?3, updated_at_ms = ?4
             WHERE profile_id = ?5 AND revision = ?6",
            params![
                name,
                model,
                revision_i64(next)?,
                unix_time_millis()?,
                profile_id.to_string(),
                revision_i64(expected_revision)?,
            ],
        )?;
        if changed != 1 {
            return Err(self.missing_or_stale(profile_id)?);
        }
        self.get(profile_id)
    }

    /// Activates the exact profile revision and deactivates the prior profile for that tool.
    ///
    /// # Errors
    ///
    /// Returns not-found, stale-revision, clock, or storage errors.
    pub fn activate(
        &self,
        profile_id: ProfileId,
        expected_revision: Revision,
    ) -> Result<ProfileRecord, StorageError> {
        let next = next_revision(expected_revision)?;
        let now = unix_time_millis()?;
        let transaction =
            Transaction::new_unchecked(self.database.connection(), TransactionBehavior::Immediate)?;
        let tool: String = transaction
            .query_row(
                "SELECT tool FROM profiles WHERE profile_id = ?1 AND revision = ?2",
                params![profile_id.to_string(), revision_i64(expected_revision)?],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                self.missing_or_stale(profile_id)
                    .unwrap_or(StorageError::NotFound)
            })?;
        transaction.execute(
            "UPDATE profiles SET active = 0, revision = revision + 1, updated_at_ms = ?1
             WHERE tool = ?2 AND active = 1 AND profile_id != ?3",
            params![now, tool, profile_id.to_string()],
        )?;
        transaction.execute(
            "UPDATE profiles SET active = 1, revision = ?1, updated_at_ms = ?2
             WHERE profile_id = ?3 AND revision = ?4",
            params![
                revision_i64(next)?,
                now,
                profile_id.to_string(),
                revision_i64(expected_revision)?,
            ],
        )?;
        transaction.commit()?;
        self.get(profile_id)
    }

    /// Deletes a non-active exact profile revision.
    ///
    /// # Errors
    ///
    /// Returns active-profile, not-found, stale-revision, or storage errors.
    pub fn delete(
        &self,
        profile_id: ProfileId,
        expected_revision: Revision,
    ) -> Result<(), StorageError> {
        let record = self.get(profile_id)?;
        if record.revision != expected_revision {
            return Err(StorageError::StaleRevision);
        }
        if record.active {
            return Err(StorageError::ActiveProfile);
        }
        let changed = self.database.connection().execute(
            "DELETE FROM profiles WHERE profile_id = ?1 AND revision = ?2",
            params![profile_id.to_string(), revision_i64(expected_revision)?],
        )?;
        (changed == 1)
            .then_some(())
            .ok_or(StorageError::StaleRevision)
    }

    fn missing_or_stale(self, profile_id: ProfileId) -> Result<StorageError, StorageError> {
        let exists: bool = self.database.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM profiles WHERE profile_id = ?1)",
            [profile_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(if exists {
            StorageError::StaleRevision
        } else {
            StorageError::NotFound
        })
    }
}

type StoredProfile = (String, String, String, String, bool, i64, i64);

fn read_profile(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredProfile> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn parse_profile(stored: StoredProfile) -> Result<ProfileRecord, StorageError> {
    let (profile_id, tool, name, model, active, revision, updated_at_ms) = stored;
    Ok(ProfileRecord {
        profile_id: profile_id
            .parse()
            .map_err(|_| StorageError::InvalidIdentity)?,
        tool: parse_tool(&tool)?,
        name,
        model,
        active,
        revision: Revision::new(
            u64::try_from(revision).map_err(|_| StorageError::RevisionOverflow)?,
        ),
        updated_at_ms,
    })
}

fn validate_profile(name: &str, model: &str) -> Result<(), StorageError> {
    if name.trim().is_empty()
        || name.len() > MAX_NAME_BYTES
        || name.chars().any(char::is_control)
        || model.trim().is_empty()
        || model.len() > MAX_MODEL_BYTES
        || model.chars().any(char::is_control)
    {
        return Err(StorageError::InvalidIdentity);
    }
    Ok(())
}

const fn tool_text(tool: ToolKind) -> &'static str {
    tool.as_str()
}

fn parse_tool(value: &str) -> Result<ToolKind, StorageError> {
    ToolKind::parse(value).ok_or(StorageError::InvalidEnum)
}

fn next_revision(revision: Revision) -> Result<Revision, StorageError> {
    revision
        .checked_next()
        .ok_or(StorageError::RevisionOverflow)
}

fn revision_i64(revision: Revision) -> Result<i64, StorageError> {
    i64::try_from(revision.get()).map_err(|_| StorageError::RevisionOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_metadata_is_revisioned_and_has_one_active_profile_per_tool() {
        let database = Database::open_in_memory().expect("database");
        let repository = ProfileRepository::new(&database);
        let first = repository
            .create(&NewProfile {
                profile_id: ProfileId::new(),
                tool: ToolKind::Codex,
                name: "Daily".to_owned(),
                model: "gpt-5.6".to_owned(),
            })
            .expect("first profile");
        let second = repository
            .create(&NewProfile {
                profile_id: ProfileId::new(),
                tool: ToolKind::Codex,
                name: "Review".to_owned(),
                model: "gpt-5.6".to_owned(),
            })
            .expect("second profile");
        repository
            .activate(first.profile_id, first.revision)
            .expect("activate first");
        let second = repository
            .activate(second.profile_id, second.revision)
            .expect("activate second");
        let records = repository.list().expect("list");
        assert_eq!(records.iter().filter(|record| record.active).count(), 1);
        assert_eq!(records.iter().find(|record| record.active), Some(&second));
        assert!(matches!(
            repository.delete(second.profile_id, second.revision),
            Err(StorageError::ActiveProfile)
        ));
    }

    #[test]
    fn private_configuration_is_not_part_of_profile_storage() {
        let database = Database::open_in_memory().expect("database");
        let repository = ProfileRepository::new(&database);
        repository
            .create(&NewProfile {
                profile_id: ProfileId::new(),
                tool: ToolKind::Claude,
                name: "Private".to_owned(),
                model: "claude-opus".to_owned(),
            })
            .expect("profile");
        let columns: Vec<String> = {
            let mut statement = database
                .connection()
                .prepare("PRAGMA table_info(profiles)")
                .expect("table info");
            statement
                .query_map([], |row| row.get(1))
                .expect("columns")
                .map(Result::unwrap)
                .collect()
        };
        assert!(!columns.iter().any(|column| column == "private_config"));
    }
}
