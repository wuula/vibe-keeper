use rusqlite::params;
use vibe_protocol::{AccessTailscaleMode, Revision};

use crate::{Database, StorageError, database::unix_time_millis};

#[cfg(test)]
#[path = "settings/tailscale_tests.rs"]
mod tailscale_tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteBindScope {
    Loopback,
    LocalNetwork,
}

/// ADR0385 user-owned Cloudflare relay. Credentials (API token, desktop token, relay identity)
/// live in the platform credential store, never here.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RelaySettings {
    #[serde(default)]
    pub enabled: bool,
    /// Public relay host, e.g. `vibe-keeper-relay.<sub>.workers.dev` or the custom domain.
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub custom_domain: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    /// Worker script version last deployed by this Service (0 = never).
    #[serde(default)]
    pub worker_version: u32,
}

impl RelaySettings {
    /// Hosts are DNS names (optionally with a port); anything else is treated as corrupt.
    #[must_use]
    pub fn valid_host(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= 253
            && value.contains('.')
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
    }

    fn valid(&self) -> bool {
        self.host.as_deref().is_none_or(Self::valid_host)
            && self.custom_domain.as_deref().is_none_or(Self::valid_host)
            && self.account_id.as_deref().is_none_or(|id| {
                !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            && (!self.enabled || self.host.is_some())
    }
}

/// One phone's Web Push subscription (ADR0385, M10-T114). The endpoint is a capability URL on a
/// browser vendor's push service; it never leaves the Service except to that service.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PushSubscriptionRecord {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteAccessSettings {
    pub enabled: bool,
    pub bind_scope: RemoteBindScope,
    pub port: u16,
    pub revision: Revision,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct RemoteAccessRepository<'database> {
    database: &'database Database,
}

impl<'database> RemoteAccessRepository<'database> {
    #[must_use]
    pub const fn new(database: &'database Database) -> Self {
        Self { database }
    }

    /// Loads the singleton remote-access policy.
    ///
    /// # Errors
    ///
    /// Returns storage or persisted-value validation errors.
    pub fn get(&self) -> Result<RemoteAccessSettings, StorageError> {
        let stored: (bool, String, i64, i64, i64) = self.database.connection().query_row(
            "SELECT enabled, bind_scope, port, revision, updated_at_ms
             FROM remote_access_settings WHERE settings_id = 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
        let port = u16::try_from(stored.2).map_err(|_| StorageError::InvalidIdentity)?;
        let revision = u64::try_from(stored.3).map_err(|_| StorageError::RevisionOverflow)?;
        Ok(RemoteAccessSettings {
            enabled: stored.0,
            bind_scope: match stored.1.as_str() {
                "loopback" => RemoteBindScope::Loopback,
                "local_network" => RemoteBindScope::LocalNetwork,
                _ => return Err(StorageError::InvalidEnum),
            },
            port,
            revision: Revision::new(revision),
            updated_at_ms: stored.4,
        })
    }

    /// Reads the last explicitly selected LAN interface address.
    /// # Errors
    /// Rejects corrupt addresses and storage failures.
    pub fn lan_address(&self) -> Result<Option<std::net::Ipv4Addr>, StorageError> {
        use rusqlite::OptionalExtension;
        let value: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'remote.lan.ip'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|value| {
                let ip: std::net::Ipv4Addr =
                    serde_json::from_str(&value).map_err(|_| StorageError::InvalidIdentity)?;
                if !ip.is_private() {
                    return Err(StorageError::InvalidIdentity);
                }
                Ok(ip)
            })
            .transpose()
    }

    /// Reports whether the user explicitly selected the current HTTP LAN mode.
    /// # Errors
    /// Returns an error for unreadable or corrupt settings.
    pub fn lan_http_confirmed(&self) -> Result<bool, StorageError> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'remote.lan.http_confirmed'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        raw.map(|value| serde_json::from_str(&value).map_err(|_| StorageError::InvalidIdentity))
            .transpose()
            .map(|value| value.unwrap_or(false))
    }

    /// Returns the user configured origin for a separately managed reverse proxy.
    /// # Errors
    /// Returns a storage error if the setting is corrupt or unreadable.
    pub fn external_origin(&self) -> Result<Option<String>, StorageError> {
        use rusqlite::OptionalExtension;
        let value: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'remote.external.origin'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|raw| serde_json::from_str(&raw).map_err(|_| StorageError::InvalidIdentity))
            .transpose()
    }

    /// Returns whether the stored HTTPS external origin was saved explicitly after ADR0385.
    /// # Errors
    /// Returns a storage error if the setting is corrupt or unreadable.
    pub fn external_https_confirmed(&self) -> Result<bool, StorageError> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'remote.external.https_confirmed'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        raw.map(|value| serde_json::from_str(&value).map_err(|_| StorageError::InvalidIdentity))
            .transpose()
            .map(|value| value.unwrap_or(false))
    }

    /// Returns the external origin that may serve traffic: HTTP origins, or HTTPS origins that
    /// the user saved explicitly (ADR0385). A pre-ADR0385 HTTPS origin stays stored but inactive.
    /// # Errors
    /// Returns a storage error if a setting is corrupt or unreadable.
    pub fn active_external_origin(&self) -> Result<Option<String>, StorageError> {
        let Some(origin) = self.external_origin()? else {
            return Ok(None);
        };
        if origin.starts_with("https://") && !self.external_https_confirmed()? {
            return Ok(None);
        }
        Ok(Some(origin))
    }

    /// Web Push subscriptions keyed by paired device id.
    /// # Errors
    /// Returns a storage error if the setting is unreadable or corrupt.
    pub fn push_subscriptions(
        &self,
    ) -> Result<std::collections::BTreeMap<uuid::Uuid, PushSubscriptionRecord>, StorageError> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'remote.push.subscriptions'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        raw.map(|value| serde_json::from_str(&value).map_err(|_| StorageError::InvalidIdentity))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    /// Replaces all Web Push subscriptions (not a user-visible remote revision change).
    /// # Errors
    /// Returns a storage error when the write fails.
    pub fn save_push_subscriptions(
        &self,
        subscriptions: &std::collections::BTreeMap<uuid::Uuid, PushSubscriptionRecord>,
    ) -> Result<(), StorageError> {
        let json =
            serde_json::to_string(subscriptions).map_err(|_| StorageError::InvalidIdentity)?;
        self.database.connection().execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES ('remote.push.subscriptions',?1,0,?2) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, updated_at_ms=excluded.updated_at_ms", params![json, unix_time_millis()?])?;
        Ok(())
    }

    /// Returns the relay settings; absent means never configured.
    /// # Errors
    /// Returns a storage error if the setting is unreadable or invalid.
    pub fn relay(&self) -> Result<RelaySettings, StorageError> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'remote.relay'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let settings = raw
            .map(|value| {
                serde_json::from_str::<RelaySettings>(&value)
                    .map_err(|_| StorageError::InvalidIdentity)
            })
            .transpose()?
            .unwrap_or_default();
        if settings.valid() {
            Ok(settings)
        } else {
            Err(StorageError::InvalidIdentity)
        }
    }

    /// Atomically saves relay settings using the shared remote revision.
    /// # Errors
    /// Rejects stale revisions and invalid settings.
    pub fn update_relay(
        &self,
        expected_revision: Revision,
        relay: &RelaySettings,
    ) -> Result<RemoteAccessSettings, StorageError> {
        if !relay.valid() {
            return Err(StorageError::InvalidIdentity);
        }
        let json = serde_json::to_string(relay).map_err(|_| StorageError::InvalidIdentity)?;
        let tx = rusqlite::Transaction::new_unchecked(
            self.database.connection(),
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let current = self.get()?;
        let updated = self.update(
            expected_revision,
            current.enabled,
            current.bind_scope,
            current.port,
        )?;
        tx.execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES ('remote.relay',?1,?2,?3) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, revision=excluded.revision, updated_at_ms=excluded.updated_at_ms", params![json, i64::try_from(updated.revision.get()).map_err(|_| StorageError::RevisionOverflow)?, unix_time_millis()?])?;
        tx.commit()?;
        Ok(updated)
    }

    /// Returns the persisted Tailscale intent (including legacy HTTP settings).
    /// # Errors
    /// Returns a storage error for invalid or unreadable settings.
    pub fn tailscale_enabled(&self) -> Result<bool, StorageError> {
        use rusqlite::OptionalExtension;
        let value: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'remote.tailscale.enabled'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|raw| serde_json::from_str(&raw).map_err(|_| StorageError::InvalidIdentity))
            .transpose()
            .map(|value| value.unwrap_or(false))
    }

    /// Returns whether the user explicitly enabled the HTTPS replacement.
    /// # Errors
    /// Rejects unreadable or corrupt settings.
    pub fn tailscale_https_confirmed(&self) -> Result<bool, StorageError> {
        self.tailscale_setting("remote.tailscale.https_confirmed")
            .map(|value| value.unwrap_or(false))
    }

    /// Missing mode preserves the HTTPS-only configuration used before explicit modes.
    /// # Errors
    /// Rejects unreadable settings and unknown modes instead of falling back to HTTP.
    pub fn tailscale_mode(&self) -> Result<AccessTailscaleMode, StorageError> {
        self.tailscale_setting("remote.tailscale.mode")
            .map(Option::unwrap_or_default)
    }

    /// The Tailscale intent's revision is independent of subsequent LAN/proxy edits.
    /// # Errors
    /// Rejects unreadable or invalid revisions.
    pub fn tailscale_revision(&self) -> Result<Revision, StorageError> {
        use rusqlite::OptionalExtension;
        let value: Option<i64> = self
            .database
            .connection()
            .query_row(
                "SELECT revision FROM settings WHERE key = 'remote.tailscale.enabled'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        u64::try_from(value.unwrap_or(0))
            .map(Revision::new)
            .map_err(|_| StorageError::RevisionOverflow)
    }

    /// Returns the stable HTTP listener port, separate from the HTTPS loopback upstream.
    /// # Errors
    /// Rejects corrupt or zero ports.
    pub fn tailscale_http_port(&self) -> Result<Option<u16>, StorageError> {
        self.tailscale_port("remote.tailscale.http_port")
    }

    /// Returns the stable, dedicated loopback upstream port.
    /// # Errors
    /// Rejects corrupt settings, including a persisted zero port.
    pub fn tailscale_upstream_port(&self) -> Result<Option<u16>, StorageError> {
        self.tailscale_port("remote.tailscale.upstream_port")
    }

    fn tailscale_port(self, key: &str) -> Result<Option<u16>, StorageError> {
        let port = self.tailscale_setting::<u16>(key)?;
        if port == Some(0) {
            return Err(StorageError::InvalidIdentity);
        }
        Ok(port)
    }

    fn tailscale_setting<T: serde::de::DeserializeOwned>(
        self,
        key: &str,
    ) -> Result<Option<T>, StorageError> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        raw.map(|raw| serde_json::from_str(&raw).map_err(|_| StorageError::InvalidIdentity))
            .transpose()
    }

    /// Saves a port only once; automatic runtime allocation does not change user revision.
    /// # Errors
    /// Rejects zero ports, conflicting allocations, and failed writes.
    pub fn save_tailscale_upstream_port(&self, port: u16) -> Result<(), StorageError> {
        self.save_tailscale_port("remote.tailscale.upstream_port", port)
    }

    /// Saves the selected HTTP port without changing the user's settings revision.
    /// # Errors
    /// Rejects zero ports, conflicting allocations and failed writes.
    pub fn save_tailscale_http_port(&self, port: u16) -> Result<(), StorageError> {
        self.save_tailscale_port("remote.tailscale.http_port", port)
    }

    fn save_tailscale_port(self, key: &str, port: u16) -> Result<(), StorageError> {
        if port == 0 {
            return Err(StorageError::InvalidIdentity);
        }
        self.database.connection().execute(
            "INSERT OR IGNORE INTO settings (key,value_json,revision,updated_at_ms) VALUES (?1,?2,0,?3)",
            params![key, port.to_string(), unix_time_millis()?],
        )?;
        if self.tailscale_port(key)? != Some(port) {
            return Err(StorageError::StaleRevision);
        }
        Ok(())
    }

    /// Pins the node and DNS identity until the next explicit configure request.
    /// # Errors
    /// Rejects invalid state and failed writes; returns false for a different identity.
    pub fn confirm_tailscale_identity(
        &self,
        node_id: &str,
        dns_name: &str,
    ) -> Result<bool, StorageError> {
        self.confirm_tailscale_address("remote.tailscale.identity", node_id, dns_name)
    }

    /// Pins the HTTP node/IP until the next explicit Tailscale configuration.
    /// # Errors
    /// Rejects corrupt settings and failed writes; returns false for changed identity.
    pub fn confirm_tailscale_http_identity(
        &self,
        node_id: &str,
        ip: std::net::Ipv4Addr,
    ) -> Result<bool, StorageError> {
        self.confirm_tailscale_address("remote.tailscale.http_identity", node_id, &ip.to_string())
    }

    fn confirm_tailscale_address(
        self,
        key: &str,
        node_id: &str,
        address: &str,
    ) -> Result<bool, StorageError> {
        let identity = (node_id, address);
        let json = serde_json::to_string(&identity).map_err(|_| StorageError::InvalidIdentity)?;
        self.database.connection().execute(
            "INSERT OR IGNORE INTO settings (key,value_json,revision,updated_at_ms) VALUES (?1,?2,0,?3)",
            params![key, json, unix_time_millis()?],
        )?;
        Ok(self
            .tailscale_setting::<(String, String)>(key)?
            .is_some_and(|(id, saved)| id == node_id && saved == address))
    }

    /// Saves Tailscale intent under the shared remote revision.
    /// # Errors
    /// Returns a storage error for stale revisions or failed transactions.
    pub fn update_tailscale(
        &self,
        expected_revision: Revision,
        enabled: bool,
        mode: AccessTailscaleMode,
    ) -> Result<RemoteAccessSettings, StorageError> {
        let tx = rusqlite::Transaction::new_unchecked(
            self.database.connection(),
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let current = self.get()?;
        let updated = self.update(
            expected_revision,
            current.enabled,
            current.bind_scope,
            current.port,
        )?;
        let mode_json = serde_json::to_string(&mode).map_err(|_| StorageError::InvalidIdentity)?;
        for (key, json) in [
            (
                "remote.tailscale.enabled",
                if enabled { "true" } else { "false" },
            ),
            ("remote.tailscale.mode", mode_json.as_str()),
            (
                "remote.tailscale.https_confirmed",
                if mode == AccessTailscaleMode::Https {
                    "true"
                } else {
                    "false"
                },
            ),
        ] {
            tx.execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES (?1,?2,?3,?4) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, revision=excluded.revision, updated_at_ms=excluded.updated_at_ms", params![key, json, i64::try_from(updated.revision.get()).map_err(|_| StorageError::RevisionOverflow)?, unix_time_millis()?])?;
        }
        tx.execute(
            "DELETE FROM settings WHERE key IN ('remote.tailscale.identity','remote.tailscale.http_identity')",
            [],
        )?;
        tx.commit()?;
        Ok(updated)
    }

    /// Atomically changes the external origin using the remote settings revision.
    /// # Errors
    /// Returns a storage error for a stale revision or failed transaction.
    ///
    /// `https_confirmed` records an explicit HTTPS selection; it is ignored for HTTP or no origin.
    pub fn update_external_origin(
        &self,
        expected_revision: Revision,
        origin: Option<&str>,
        https_confirmed: bool,
    ) -> Result<RemoteAccessSettings, StorageError> {
        let tx = rusqlite::Transaction::new_unchecked(
            self.database.connection(),
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let current = self.get()?;
        let updated = self.update(
            expected_revision,
            current.enabled,
            current.bind_scope,
            current.port,
        )?;
        if let Some(origin) = origin {
            let json = serde_json::to_string(origin).map_err(|_| StorageError::InvalidIdentity)?;
            tx.execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES ('remote.external.origin',?1,?2,?3) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, revision=excluded.revision, updated_at_ms=excluded.updated_at_ms", params![json, i64::try_from(updated.revision.get()).map_err(|_| StorageError::RevisionOverflow)?, unix_time_millis()?])?;
        } else {
            tx.execute(
                "DELETE FROM settings WHERE key = 'remote.external.origin'",
                [],
            )?;
        }
        if https_confirmed && origin.is_some_and(|origin| origin.starts_with("https://")) {
            tx.execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES ('remote.external.https_confirmed','true',?1,?2) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, revision=excluded.revision, updated_at_ms=excluded.updated_at_ms", params![i64::try_from(updated.revision.get()).map_err(|_| StorageError::RevisionOverflow)?, unix_time_millis()?])?;
        } else {
            tx.execute(
                "DELETE FROM settings WHERE key = 'remote.external.https_confirmed'",
                [],
            )?;
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Atomically saves the LAN mode and its explicit local address.
    /// # Errors
    /// Rejects stale revisions, non-private addresses, and storage failures.
    pub fn update_lan(
        &self,
        expected_revision: Revision,
        port: u16,
        ip: std::net::Ipv4Addr,
    ) -> Result<RemoteAccessSettings, StorageError> {
        if !ip.is_private() {
            return Err(StorageError::InvalidIdentity);
        }
        let tx = rusqlite::Transaction::new_unchecked(
            self.database.connection(),
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let settings = self.update(expected_revision, true, RemoteBindScope::LocalNetwork, port)?;
        let json = serde_json::to_string(&ip).map_err(|_| StorageError::InvalidIdentity)?;
        tx.execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES ('remote.lan.ip',?1,?2,?3) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, revision=excluded.revision, updated_at_ms=excluded.updated_at_ms", params![json, i64::try_from(settings.revision.get()).map_err(|_| StorageError::RevisionOverflow)?, unix_time_millis()?])?;
        tx.execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES ('remote.lan.http_confirmed','true',?1,?2) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, revision=excluded.revision, updated_at_ms=excluded.updated_at_ms", params![i64::try_from(settings.revision.get()).map_err(|_| StorageError::RevisionOverflow)?, unix_time_millis()?])?;
        tx.commit()?;
        Ok(settings)
    }

    /// Updates the singleton policy by exact revision.
    ///
    /// # Errors
    ///
    /// Returns stale-revision, clock, or storage errors.
    pub fn update(
        &self,
        expected_revision: Revision,
        enabled: bool,
        bind_scope: RemoteBindScope,
        port: u16,
    ) -> Result<RemoteAccessSettings, StorageError> {
        let next = expected_revision
            .checked_next()
            .ok_or(StorageError::RevisionOverflow)?;
        let changed = self.database.connection().execute(
            "UPDATE remote_access_settings
             SET enabled = ?1, bind_scope = ?2, port = ?3, revision = ?4, updated_at_ms = ?5
             WHERE settings_id = 1 AND revision = ?6",
            params![
                enabled,
                match bind_scope {
                    RemoteBindScope::Loopback => "loopback",
                    RemoteBindScope::LocalNetwork => "local_network",
                },
                i64::from(port),
                i64::try_from(next.get()).map_err(|_| StorageError::RevisionOverflow)?,
                unix_time_millis()?,
                i64::try_from(expected_revision.get())
                    .map_err(|_| StorageError::RevisionOverflow)?,
            ],
        )?;
        if changed != 1 {
            return Err(StorageError::StaleRevision);
        }
        self.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_confirmation_and_stable_port_do_not_silently_upgrade_legacy_intent() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        let database = Database::open(&path).unwrap();
        database.connection().execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES ('remote.tailscale.enabled','true',0,0)", []).unwrap();
        let repository = RemoteAccessRepository::new(&database);
        assert!(repository.tailscale_enabled().unwrap());
        assert!(!repository.tailscale_https_confirmed().unwrap());
        repository.save_tailscale_upstream_port(42834).unwrap();
        assert_eq!(repository.get().unwrap().revision, Revision::INITIAL);
        assert!(repository.save_tailscale_upstream_port(42835).is_err());
        assert!(repository.save_tailscale_upstream_port(0).is_err());
        repository
            .update_tailscale(Revision::INITIAL, true, AccessTailscaleMode::Https)
            .unwrap();
        assert!(repository.tailscale_https_confirmed().unwrap());
        assert!(
            repository
                .confirm_tailscale_identity("first", "first.tail.ts.net")
                .unwrap()
        );
        assert!(
            !repository
                .confirm_tailscale_identity("second", "second.tail.ts.net")
                .unwrap()
        );
        drop(database);
        let database = Database::open(&path).unwrap();
        let repository = RemoteAccessRepository::new(&database);
        assert_eq!(repository.tailscale_upstream_port().unwrap(), Some(42834));
        assert!(repository.tailscale_https_confirmed().unwrap());
        assert!(
            !repository
                .confirm_tailscale_identity("second", "second.tail.ts.net")
                .unwrap()
        );
        repository
            .update_tailscale(
                repository.get().unwrap().revision,
                true,
                AccessTailscaleMode::Https,
            )
            .unwrap();
        assert!(
            repository
                .confirm_tailscale_identity("second", "second.tail.ts.net")
                .unwrap()
        );
    }

    /// ADR0385: HTTPS external origins serve traffic only after an explicit save; a legacy HTTPS
    /// origin (saved without the marker) stays stored but inactive, and HTTP clears the marker.
    #[test]
    fn external_https_origin_is_active_only_after_explicit_confirmation() {
        let database = Database::open_in_memory().expect("database");
        let repository = RemoteAccessRepository::new(&database);
        let initial = repository.get().expect("initial");
        let legacy = repository
            .update_external_origin(initial.revision, Some("https://vibe.example.com"), false)
            .expect("legacy https");
        assert_eq!(
            repository.external_origin().unwrap().as_deref(),
            Some("https://vibe.example.com")
        );
        assert!(!repository.external_https_confirmed().unwrap());
        assert_eq!(repository.active_external_origin().unwrap(), None);
        let confirmed = repository
            .update_external_origin(legacy.revision, Some("https://vibe.example.com"), true)
            .expect("confirm https");
        assert_eq!(
            repository.active_external_origin().unwrap().as_deref(),
            Some("https://vibe.example.com")
        );
        let http = repository
            .update_external_origin(confirmed.revision, Some("http://vibe.example.com"), true)
            .expect("switch to http");
        assert!(!repository.external_https_confirmed().unwrap());
        assert_eq!(
            repository.active_external_origin().unwrap().as_deref(),
            Some("http://vibe.example.com")
        );
        repository
            .update_external_origin(http.revision, None, true)
            .expect("clear");
        assert_eq!(repository.active_external_origin().unwrap(), None);
        assert!(!repository.external_https_confirmed().unwrap());
    }

    #[test]
    fn push_subscriptions_round_trip_per_device_without_changing_the_revision() {
        let database = Database::open_in_memory().expect("database");
        let repository = RemoteAccessRepository::new(&database);
        assert!(repository.push_subscriptions().unwrap().is_empty());
        let device = uuid::Uuid::new_v4();
        let mut subscriptions = std::collections::BTreeMap::new();
        subscriptions.insert(
            device,
            PushSubscriptionRecord {
                endpoint: "https://fcm.googleapis.com/x".into(),
                p256dh: "k".into(),
                auth: "a".into(),
            },
        );
        let before = repository.get().unwrap().revision;
        repository.save_push_subscriptions(&subscriptions).unwrap();
        assert_eq!(repository.push_subscriptions().unwrap(), subscriptions);
        assert_eq!(repository.get().unwrap().revision, before);
    }

    #[test]
    fn relay_settings_persist_with_the_shared_revision_and_reject_invalid_hosts() {
        let database = Database::open_in_memory().expect("database");
        let repository = RemoteAccessRepository::new(&database);
        assert_eq!(repository.relay().unwrap(), RelaySettings::default());
        let initial = repository.get().unwrap();
        let relay = RelaySettings {
            enabled: true,
            host: Some("vibe-keeper-relay.demo.workers.dev".into()),
            custom_domain: None,
            account_id: Some("0123456789abcdef".into()),
            worker_version: 1,
        };
        let saved = repository.update_relay(initial.revision, &relay).unwrap();
        assert_eq!(repository.relay().unwrap(), relay);
        assert!(matches!(
            repository.update_relay(initial.revision, &relay),
            Err(StorageError::StaleRevision)
        ));
        for invalid in [
            RelaySettings {
                enabled: true,
                ..RelaySettings::default()
            },
            RelaySettings {
                host: Some("evil/path".into()),
                ..relay.clone()
            },
            RelaySettings {
                account_id: Some("../x".into()),
                ..relay.clone()
            },
        ] {
            assert!(matches!(
                repository.update_relay(saved.revision, &invalid),
                Err(StorageError::InvalidIdentity)
            ));
        }
    }

    #[test]
    fn tailscale_intent_uses_shared_revision_and_persists_independently() {
        let database = Database::open_in_memory().expect("database");
        let repository = RemoteAccessRepository::new(&database);
        assert!(!repository.tailscale_enabled().expect("default"));
        let initial = repository.get().expect("initial");
        let updated = repository
            .update_tailscale(initial.revision, true, AccessTailscaleMode::Https)
            .expect("enable");
        assert!(repository.tailscale_enabled().expect("enabled"));
        assert!(!updated.enabled);
        assert!(matches!(
            repository.update_tailscale(initial.revision, false, AccessTailscaleMode::Https),
            Err(StorageError::StaleRevision)
        ));
        repository
            .update_tailscale(updated.revision, false, AccessTailscaleMode::Https)
            .expect("disable");
        assert!(!repository.tailscale_enabled().expect("disabled"));
    }

    #[test]
    fn lan_address_and_mode_are_atomic_and_invalid_updates_preserve_previous_settings() {
        let database = Database::open_in_memory().expect("database");
        let repository = RemoteAccessRepository::new(&database);
        assert_eq!(repository.lan_address().expect("none"), None);
        assert!(!repository.lan_http_confirmed().expect("legacy default"));
        let ip = "192.168.5.7".parse().expect("ip");
        let saved = repository
            .update_lan(Revision::INITIAL, 4443, ip)
            .expect("save");
        assert_eq!(repository.lan_address().expect("ip"), Some(ip));
        assert!(repository.lan_http_confirmed().expect("HTTP selection"));
        assert_eq!(saved.bind_scope, RemoteBindScope::LocalNetwork);
        assert!(
            repository
                .update_lan(Revision::INITIAL, 4444, "192.168.5.8".parse().expect("ip"))
                .is_err()
        );
        assert!(
            repository
                .update_lan(saved.revision, 4444, "0.0.0.0".parse().expect("ip"))
                .is_err()
        );
        assert_eq!(repository.get().expect("unchanged"), saved);
        assert_eq!(repository.lan_address().expect("unchanged"), Some(ip));
    }

    #[test]
    fn remote_policy_defaults_off_and_uses_optimistic_revision() {
        let database = Database::open_in_memory().expect("database");
        let repository = RemoteAccessRepository::new(&database);
        let initial = repository.get().expect("initial settings");
        assert!(!initial.enabled);
        assert_eq!(initial.bind_scope, RemoteBindScope::Loopback);
        let enabled = repository
            .update(initial.revision, true, RemoteBindScope::Loopback, 4567)
            .expect("enable");
        assert!(enabled.enabled);
        assert!(matches!(
            repository.update(initial.revision, false, RemoteBindScope::Loopback, 0),
            Err(StorageError::StaleRevision)
        ));
    }
}
