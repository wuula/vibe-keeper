use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use uuid::Uuid;
use vibe_protocol::Revision;

use crate::{Database, StorageError};

const MAX_DISPLAY_NAME_BYTES: usize = 80;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CredentialDigest([u8; 32]);

impl CredentialDigest {
    #[must_use]
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Debug for CredentialDigest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CredentialDigest([REDACTED])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPairedDevice {
    pub device_id: Uuid,
    pub display_name: String,
    pub credential_digest: CredentialDigest,
    pub paired_at_ms: i64,
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    Active,
    Expired,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDeviceRecord {
    pub device_id: Uuid,
    pub display_name: String,
    pub paired_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
    pub revision: Revision,
    pub state: DeviceState,
}

#[derive(Debug, Clone, Copy)]
pub struct DeviceRepository<'database> {
    database: &'database Database,
}

impl<'database> DeviceRepository<'database> {
    #[must_use]
    pub const fn new(database: &'database Database) -> Self {
        Self { database }
    }

    /// Persists a newly paired device and its domain-separated credential digest.
    ///
    /// # Errors
    ///
    /// Rejects invalid names/timestamps, duplicate IDs or digests, and `SQLite` failures.
    pub fn pair(&self, device: &NewPairedDevice) -> Result<PairedDeviceRecord, StorageError> {
        validate_new_device(device)?;
        self.database.connection().execute(
            "INSERT INTO paired_devices (
                 device_id, display_name, credential_digest, paired_at_ms, expires_at_ms,
                 revoked_at_ms, revision
             ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, 0)",
            params![
                device.device_id.to_string(),
                device.display_name,
                device.credential_digest.as_bytes().as_slice(),
                device.paired_at_ms,
                device.expires_at_ms,
            ],
        )?;
        Ok(PairedDeviceRecord {
            device_id: device.device_id,
            display_name: device.display_name.clone(),
            paired_at_ms: device.paired_at_ms,
            expires_at_ms: device.expires_at_ms,
            revoked_at_ms: None,
            revision: Revision::INITIAL,
            state: DeviceState::Active,
        })
    }

    /// Authenticates an active, unexpired device credential digest.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] for unknown, revoked, expired, or malformed records so
    /// callers cannot distinguish credential states remotely.
    pub fn authenticate(
        &self,
        digest: CredentialDigest,
        now_ms: i64,
    ) -> Result<PairedDeviceRecord, StorageError> {
        let stored = self
            .database
            .connection()
            .query_row(
                "SELECT device_id, display_name, paired_at_ms, expires_at_ms, revoked_at_ms, revision
                 FROM paired_devices
                 WHERE credential_digest = ?1
                   AND revoked_at_ms IS NULL
                   AND (expires_at_ms IS NULL OR expires_at_ms > ?2)",
                params![digest.as_bytes().as_slice(), now_ms],
                read_device,
            )
            .optional()?;
        stored
            .ok_or(StorageError::NotFound)
            .and_then(|row| parse_device(row, now_ms))
    }

    /// Lists all devices with state computed at the supplied time.
    ///
    /// # Errors
    ///
    /// Returns a database or stored-identity error.
    pub fn list(&self, now_ms: i64) -> Result<Vec<PairedDeviceRecord>, StorageError> {
        let mut statement = self.database.connection().prepare(
            "SELECT device_id, display_name, paired_at_ms, expires_at_ms, revoked_at_ms, revision
             FROM paired_devices ORDER BY paired_at_ms DESC, device_id",
        )?;
        let rows = statement.query_map([], read_device)?;
        rows.map(|row| parse_device(row?, now_ms)).collect()
    }

    /// Revokes a device using optimistic revision matching.
    ///
    /// # Errors
    ///
    /// Returns stale revision/not found without changing a different generation.
    pub fn revoke(
        &self,
        device_id: Uuid,
        expected_revision: Revision,
        revoked_at_ms: i64,
    ) -> Result<PairedDeviceRecord, StorageError> {
        if revoked_at_ms < 0 {
            return Err(StorageError::InvalidSystemTime);
        }
        let next = expected_revision
            .checked_next()
            .ok_or(StorageError::RevisionOverflow)?;
        let expected =
            i64::try_from(expected_revision.get()).map_err(|_| StorageError::RevisionOverflow)?;
        let next_value = i64::try_from(next.get()).map_err(|_| StorageError::RevisionOverflow)?;
        let transaction =
            Transaction::new_unchecked(self.database.connection(), TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE paired_devices
             SET revoked_at_ms = ?1, revision = ?2
             WHERE device_id = ?3 AND revision = ?4 AND revoked_at_ms IS NULL",
            params![revoked_at_ms, next_value, device_id.to_string(), expected],
        )?;
        if changed != 1 {
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM paired_devices WHERE device_id = ?1)",
                [device_id.to_string()],
                |row| row.get(0),
            )?;
            return Err(if exists {
                StorageError::StaleRevision
            } else {
                StorageError::NotFound
            });
        }
        let stored = transaction.query_row(
            "SELECT device_id, display_name, paired_at_ms, expires_at_ms, revoked_at_ms, revision
             FROM paired_devices WHERE device_id = ?1",
            [device_id.to_string()],
            read_device,
        )?;
        transaction.commit()?;
        parse_device(stored, revoked_at_ms)
    }
}

type StoredDevice = (String, String, i64, Option<i64>, Option<i64>, i64);

fn read_device(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredDevice> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

fn parse_device(stored: StoredDevice, now_ms: i64) -> Result<PairedDeviceRecord, StorageError> {
    let (device_id, display_name, paired_at_ms, expires_at_ms, revoked_at_ms, revision) = stored;
    let revision = u64::try_from(revision).map_err(|_| StorageError::RevisionOverflow)?;
    let state = if revoked_at_ms.is_some() {
        DeviceState::Revoked
    } else if expires_at_ms.is_some_and(|expires| expires <= now_ms) {
        DeviceState::Expired
    } else {
        DeviceState::Active
    };
    Ok(PairedDeviceRecord {
        device_id: Uuid::parse_str(&device_id).map_err(|_| StorageError::InvalidIdentity)?,
        display_name,
        paired_at_ms,
        expires_at_ms,
        revoked_at_ms,
        revision: Revision::new(revision),
        state,
    })
}

fn validate_new_device(device: &NewPairedDevice) -> Result<(), StorageError> {
    if device.display_name.is_empty()
        || device.display_name.len() > MAX_DISPLAY_NAME_BYTES
        || device.display_name.chars().any(char::is_control)
        || device.paired_at_ms < 0
        || device
            .expires_at_ms
            .is_some_and(|expires| expires <= device.paired_at_ms)
    {
        return Err(StorageError::InvalidIdentity);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(
        database: &Database,
        paired_at_ms: i64,
        expires_at_ms: Option<i64>,
    ) -> (Uuid, CredentialDigest) {
        let id = Uuid::new_v4();
        let digest = CredentialDigest::new([7; 32]);
        DeviceRepository::new(database)
            .pair(&NewPairedDevice {
                device_id: id,
                display_name: "Personal phone".to_owned(),
                credential_digest: digest,
                paired_at_ms,
                expires_at_ms,
            })
            .expect("pair device");
        (id, digest)
    }

    #[test]
    fn credentials_authenticate_until_expiry_or_revocation() {
        let database = Database::open_in_memory().expect("database");
        let repository = DeviceRepository::new(&database);
        let (id, digest) = fixture(&database, 100, Some(500));
        assert_eq!(
            repository
                .authenticate(digest, 499)
                .expect("active")
                .device_id,
            id
        );
        assert!(matches!(
            repository.authenticate(digest, 500),
            Err(StorageError::NotFound)
        ));
        let revoked = repository
            .revoke(id, Revision::INITIAL, 300)
            .expect("revoke");
        assert_eq!(revoked.state, DeviceState::Revoked);
        assert!(matches!(
            repository.authenticate(digest, 301),
            Err(StorageError::NotFound)
        ));
        assert!(matches!(
            repository.revoke(id, Revision::INITIAL, 302),
            Err(StorageError::StaleRevision)
        ));
    }

    #[test]
    fn device_list_preserves_expired_and_revoked_audit_records() {
        let database = Database::open_in_memory().expect("database");
        let repository = DeviceRepository::new(&database);
        let (id, _) = fixture(&database, 100, Some(200));
        assert_eq!(
            repository.list(200).expect("list")[0].state,
            DeviceState::Expired
        );
        repository
            .revoke(id, Revision::INITIAL, 250)
            .expect("revoke expired record");
        let records = repository.list(300).expect("list revoked");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].state, DeviceState::Revoked);
    }

    #[test]
    fn credential_digest_can_belong_to_only_one_device() {
        let database = Database::open_in_memory().expect("database");
        let repository = DeviceRepository::new(&database);
        let (_, digest) = fixture(&database, 100, Some(500));
        let duplicate = repository.pair(&NewPairedDevice {
            device_id: Uuid::new_v4(),
            display_name: "Duplicate credential".to_owned(),
            credential_digest: digest,
            paired_at_ms: 101,
            expires_at_ms: Some(500),
        });
        assert!(matches!(duplicate, Err(StorageError::Sqlite(_))));
        assert_eq!(repository.list(101).expect("list devices").len(), 1);
    }
}
