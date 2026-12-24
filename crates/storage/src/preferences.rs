use crate::{Database, StorageError, database::unix_time_millis};
use rusqlite::{OptionalExtension, params};
use vibe_protocol::{Revision, TerminalId, ToolSessionId, WorkspacePreferences};

pub struct WorkspacePreferencesRepository<'database> {
    database: &'database Database,
}
impl<'database> WorkspacePreferencesRepository<'database> {
    #[must_use]
    pub const fn new(database: &'database Database) -> Self {
        Self { database }
    }

    /// Reads display metadata without accessing tool configuration or conversation content.
    ///
    /// # Errors
    /// Returns database or invalid persisted metadata errors.
    pub fn get(&self) -> Result<WorkspacePreferences, StorageError> {
        let value: Option<(String, u64)> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json, revision FROM settings WHERE key = 'workspace.preferences'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((json, revision)) = value else {
            return Ok(WorkspacePreferences::default());
        };
        let mut preferences: WorkspacePreferences =
            serde_json::from_str(&json).map_err(|_| StorageError::InvalidIdentity)?;
        preferences.revision = Revision::new(revision);
        preferences.normalize_notification_preferences();
        validate(&preferences)?;
        Ok(preferences)
    }

    /// Saves bounded metadata with optimistic revision checking.
    ///
    /// # Errors
    /// Rejects invalid metadata, stale revisions, overflow, and database failures.
    pub fn save(
        &self,
        expected: Revision,
        mut preferences: WorkspacePreferences,
    ) -> Result<WorkspacePreferences, StorageError> {
        preferences.normalize_notification_preferences();
        validate(&preferences)?;
        if preferences.revision != expected || self.get()?.revision != expected {
            return Err(StorageError::StaleRevision);
        }
        let next = expected
            .checked_next()
            .ok_or(StorageError::RevisionOverflow)?;
        preferences.revision = next;
        let json =
            serde_json::to_string(&preferences).map_err(|_| StorageError::InvalidIdentity)?;
        let count = self.database.connection().execute(
            "INSERT INTO settings (key, value_json, revision, updated_at_ms) VALUES ('workspace.preferences', ?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, revision = excluded.revision, updated_at_ms = excluded.updated_at_ms
             WHERE settings.revision = ?4",
            params![json, i64::try_from(next.get()).map_err(|_| StorageError::RevisionOverflow)?, unix_time_millis()?, i64::try_from(expected.get()).map_err(|_| StorageError::RevisionOverflow)?],
        )?;
        if count != 1 {
            return Err(StorageError::StaleRevision);
        }
        Ok(preferences)
    }
}

fn validate(preferences: &WorkspacePreferences) -> Result<(), StorageError> {
    let valid_name = |name: &String| {
        !name.trim().is_empty()
            && name.chars().count() <= 128
            && !name.chars().any(char::is_control)
    };
    if !(1000..=86_400_000).contains(&preferences.retry_delay_ms)
        || !(1..=100).contains(&preferences.max_attempts)
        || preferences.guard_continuations.len() > 1024
        || preferences.session_names.len() > 1024
        || preferences.terminal_names.len() > 1024
        || preferences.favorite_terminals.len() > 1024
        || preferences.guard_rules.len() > 256
        || preferences.guard_exclusions.len() > 1024
        || preferences
            .session_names
            .iter()
            .any(|(id, name)| ToolSessionId::parse(id).is_err() || !valid_name(name))
        || preferences
            .terminal_names
            .iter()
            .any(|(id, name)| id.parse::<TerminalId>().is_err() || !valid_name(name))
        || preferences
            .favorite_terminals
            .iter()
            .any(|id| id.parse::<TerminalId>().is_err())
        || preferences.guard_rules.iter().any(|rule| {
            rule.id.trim().is_empty()
                || rule.id.len() > 128
                || rule.pattern.trim().is_empty()
                || rule.pattern.len() > 512
                || rule.pattern.chars().any(char::is_control)
                || rule
                    .retry_delay_ms
                    .is_some_and(|value| !(1000..=86_400_000).contains(&value))
                || rule
                    .max_attempts
                    .is_some_and(|value| !(1..=100).contains(&value))
        })
        || preferences
            .guard_exclusions
            .iter()
            .any(|id| ToolSessionId::parse(id).is_err())
        || preferences.guard_continuations.iter().any(|(id, text)| {
            ToolSessionId::parse(id).is_err() || text.trim().is_empty() || text.len() > 8192
        })
        || !notification_channels_valid(preferences)
    {
        return Err(StorageError::InvalidIdentity);
    }
    Ok(())
}

fn notification_channels_valid(preferences: &WorkspacePreferences) -> bool {
    preferences
        .notification_channels
        .entries()
        .iter()
        .all(|(kind, channel)| {
            // An enabled channel must be deliverable; a disabled draft may keep empty fields.
            if channel.enabled {
                channel.is_configured(*kind)
            } else {
                (channel.webhook_url.is_empty() || kind.valid_webhook_url(&channel.webhook_url))
                    && (channel.secret.is_empty() || kind.valid_webhook_secret(&channel.secret))
                    && (channel.target.is_empty() || kind.valid_target(&channel.target))
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn version_seven_database_gains_preferences_without_losing_remote_policy() {
        let root = tempdir().expect("temp root");
        let path = root.path().join("v7.sqlite");
        {
            let database = Database::open(&path).expect("database");
            database.connection().execute_batch("DROP TABLE settings; ALTER TABLE conversation_guards DROP COLUMN source; DROP TABLE remote_send_owners; DROP TABLE automations; DROP TABLE guard_disabled_sessions; PRAGMA user_version = 7; UPDATE remote_access_settings SET port = 4321;").expect("v7 fixture");
        }
        let database = Database::open(&path).expect("migrate");
        assert_eq!(
            WorkspacePreferencesRepository::new(&database)
                .get()
                .expect("defaults"),
            WorkspacePreferences::default()
        );
        assert_eq!(
            crate::RemoteAccessRepository::new(&database)
                .get()
                .expect("policy")
                .port,
            4321
        );
    }

    #[test]
    fn preferences_survive_reopen_and_reject_stale_updates_and_invalid_targets() {
        let root = tempdir().expect("temp root");
        let path = root.path().join("preferences.sqlite");
        let terminal = TerminalId::new().to_string();
        let persisted = {
            let database = Database::open(&path).expect("database");
            let repository = WorkspacePreferencesRepository::new(&database);
            let mut prefs = repository.get().expect("defaults");
            assert_eq!(prefs.retry_delay_ms, 1000);
            assert!(!prefs.system_notifications_enabled);
            assert!(prefs.error_notifications_enabled);
            assert!(prefs.system_error_notifications_enabled());
            prefs.system_notifications_enabled = true;
            prefs.error_notifications_enabled = false;
            prefs.system_error_notifications_enabled = Some(false);
            prefs
                .notification_channels
                .dingtalk
                .error_notifications_enabled = Some(false);
            prefs
                .terminal_names
                .insert(terminal.clone(), "Build".to_owned());
            prefs.favorite_terminals.insert(terminal.clone());
            prefs.retry_delay_ms = 7000;
            let saved = repository
                .save(Revision::INITIAL, prefs.clone())
                .expect("save");
            assert!(matches!(
                repository.save(Revision::INITIAL, prefs),
                Err(StorageError::StaleRevision)
            ));
            saved
        };
        let database = Database::open(&path).expect("reopen");
        let repository = WorkspacePreferencesRepository::new(&database);
        assert_eq!(repository.get().expect("persisted"), persisted);
        assert!(!persisted.error_notifications_enabled);
        assert!(!persisted.system_error_notifications_enabled());
        let mut invalid = persisted.clone();
        invalid.favorite_terminals.insert("unknown".to_owned());
        assert!(matches!(
            repository.save(persisted.revision, invalid),
            Err(StorageError::InvalidIdentity)
        ));
        let mut invalid = persisted.clone();
        invalid
            .guard_continuations
            .insert("not-a-session-id".to_owned(), "继续".to_owned());
        assert!(matches!(
            repository.save(persisted.revision, invalid),
            Err(StorageError::InvalidIdentity)
        ));
        assert_eq!(repository.get().expect("unchanged"), persisted);
    }

    #[test]
    fn notification_channels_are_bounded_and_reject_non_official_targets() {
        let root = tempdir().expect("temp root");
        let path = root.path().join("channels.sqlite");
        let database = Database::open(&path).expect("database");
        let repository = WorkspacePreferencesRepository::new(&database);
        let mut prefs = repository.get().expect("defaults");
        assert!(!prefs.notification_channels.dingtalk.enabled);
        assert!(!prefs.notification_channels.wecom.enabled);
        prefs.notification_channels.dingtalk.enabled = true;
        prefs.notification_channels.dingtalk.webhook_url =
            "https://oapi.dingtalk.com/robot/send?access_token=abc".into();
        prefs.notification_channels.dingtalk.secret = "SECtest".into();
        prefs.notification_channels.wecom.enabled = true;
        prefs.notification_channels.wecom.webhook_url =
            "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=xyz".into();
        let saved = repository
            .save(Revision::INITIAL, prefs.clone())
            .expect("save");
        assert_eq!(repository.get().expect("persisted"), saved);

        let mut invalid = saved.clone();
        invalid.notification_channels.dingtalk.webhook_url =
            "https://evil.example.com/robot/send?access_token=abc".into();
        assert!(matches!(
            repository.save(saved.revision, invalid),
            Err(StorageError::InvalidIdentity)
        ));
        let mut invalid = saved.clone();
        invalid.notification_channels.wecom.webhook_url = String::new();
        assert!(matches!(
            repository.save(saved.revision, invalid),
            Err(StorageError::InvalidIdentity)
        ));
        // ADR0385: new channels validate their own fields; disabled drafts may stay empty.
        let mut telegram = saved.clone();
        telegram.notification_channels.telegram.enabled = true;
        telegram.notification_channels.telegram.secret = format!("123456789:{}", "A".repeat(35));
        assert!(matches!(
            repository.save(saved.revision, telegram.clone()),
            Err(StorageError::InvalidIdentity)
        ));
        telegram.notification_channels.telegram.target = "-1001234567890".into();
        telegram.notification_channels.ntfy.webhook_url = "https://ntfy.sh".into();
        let saved = repository
            .save(saved.revision, telegram)
            .expect("telegram and ntfy draft");
        assert_eq!(repository.get().expect("persisted"), saved);
        let mut invalid = saved.clone();
        invalid.notification_channels.ntfy.webhook_url = "http://ntfy.sh".into();
        assert!(matches!(
            repository.save(saved.revision, invalid),
            Err(StorageError::InvalidIdentity)
        ));
        let mut invalid = saved.clone();
        invalid.notification_channels.discord.target = "unexpected".into();
        assert!(matches!(
            repository.save(saved.revision, invalid),
            Err(StorageError::InvalidIdentity)
        ));
        let mut invalid = saved.clone();
        invalid.notification_channels.dingtalk.secret = "bad\nsecret".into();
        assert!(matches!(
            repository.save(saved.revision, invalid),
            Err(StorageError::InvalidIdentity)
        ));
        assert_eq!(repository.get().expect("unchanged"), saved);
    }

    #[test]
    fn legacy_global_error_filter_materializes_for_every_delivery_channel() {
        let root = tempdir().expect("temp root");
        let path = root.path().join("legacy-notifications.sqlite");
        let database = Database::open(&path).expect("database");
        let mut legacy = serde_json::to_value(WorkspacePreferences::default()).unwrap();
        legacy["error_notifications_enabled"] = serde_json::json!(false);
        legacy
            .as_object_mut()
            .unwrap()
            .remove("system_error_notifications_enabled");
        for kind in ["dingtalk", "wecom"] {
            legacy["notification_channels"][kind]
                .as_object_mut()
                .unwrap()
                .remove("error_notifications_enabled");
        }
        database
            .connection()
            .execute(
                "INSERT INTO settings (key, value_json, revision, updated_at_ms) VALUES ('workspace.preferences', ?1, 0, 0)",
                [serde_json::to_string(&legacy).unwrap()],
            )
            .expect("insert legacy preference");

        let loaded = WorkspacePreferencesRepository::new(&database)
            .get()
            .expect("load migrated preference");
        assert_eq!(loaded.system_error_notifications_enabled, Some(false));
        assert_eq!(
            loaded
                .notification_channels
                .dingtalk
                .error_notifications_enabled,
            Some(false)
        );
        assert_eq!(
            loaded
                .notification_channels
                .wecom
                .error_notifications_enabled,
            Some(false)
        );
    }
}
