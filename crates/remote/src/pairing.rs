use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;
use vibe_protocol::{AccessPairState, AccessPairStatusResult};
use vibe_storage::{
    CredentialDigest, Database, DeviceRepository, NewPairedDevice, PairedDeviceRecord,
};
use zeroize::Zeroize;

const CODE_DOMAIN: &[u8] = b"vibe-keeper-pairing-code-v1\0";
const CREDENTIAL_DOMAIN: &[u8] = b"vibe-keeper-device-credential-v1\0";

pub struct PairingCode {
    code: String,
    id: Uuid,
}

impl PairingCode {
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.code
    }

    #[must_use]
    pub fn id(&self) -> Uuid {
        self.id
    }
}

impl std::fmt::Debug for PairingCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PairingCode([REDACTED])")
    }
}

impl Drop for PairingCode {
    fn drop(&mut self) {
        self.code.zeroize();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PairingError {
    #[error("pairing is unavailable")]
    Unavailable,
    #[error("pairing request is invalid")]
    InvalidRequest,
    #[error("pairing persistence failed")]
    Persistence,
}

#[derive(Clone)]
struct PendingPairing {
    digest: [u8; 32],
    expires_at_ms: i64,
    remaining_attempts: u8,
}

pub(crate) struct PairedCredential {
    pub record: PairedDeviceRecord,
    pub token: String,
}

impl std::fmt::Debug for PairedCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PairedCredential")
            .field("record", &self.record)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Default)]
pub(crate) struct PairingAuthority {
    pending: Option<PendingPairing>,
    latest: Option<AccessPairStatusResult>,
}

impl PairingAuthority {
    pub fn issue(
        &mut self,
        now_ms: i64,
        ttl_ms: i64,
        max_attempts: u8,
    ) -> Result<PairingCode, PairingError> {
        if now_ms < 0 || ttl_ms <= 0 || max_attempts == 0 {
            return Err(PairingError::InvalidRequest);
        }
        let expires_at_ms = now_ms
            .checked_add(ttl_ms)
            .ok_or(PairingError::InvalidRequest)?;
        let code = numeric_code();
        let id = Uuid::new_v4();
        self.pending = Some(PendingPairing {
            digest: pairing_digest(&code),
            expires_at_ms,
            remaining_attempts: max_attempts,
        });
        self.latest = Some(AccessPairStatusResult {
            state: AccessPairState::Waiting,
            ..AccessPairStatusResult::unavailable(id)
        });
        Ok(PairingCode { code, id })
    }

    pub fn status(&mut self, pairing_id: Uuid, now_ms: i64) -> AccessPairStatusResult {
        self.expire(now_ms);
        self.latest
            .as_ref()
            .filter(|status| status.pairing_id == pairing_id)
            .cloned()
            .unwrap_or_else(|| AccessPairStatusResult::unavailable(pairing_id))
    }

    fn expire(&mut self, now_ms: i64) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| now_ms >= pending.expires_at_ms)
        {
            self.pending = None;
            self.set_state(AccessPairState::Expired);
        }
    }

    fn set_state(&mut self, state: AccessPairState) {
        if let Some(status) = &mut self.latest {
            status.state = state;
        }
    }

    pub fn consume(
        &mut self,
        database: &Database,
        submitted_code: &str,
        display_name: &str,
        now_ms: i64,
        device_ttl_ms: i64,
    ) -> Result<PairedCredential, PairingError> {
        if display_name.is_empty()
            || display_name.len() > 80
            || display_name.chars().any(char::is_control)
            || device_ttl_ms <= 0
        {
            return Err(PairingError::InvalidRequest);
        }
        self.expire(now_ms);
        let pending = self.pending.as_mut().ok_or(PairingError::Unavailable)?;
        let submitted = pairing_digest(submitted_code);
        if !bool::from(pending.digest.ct_eq(&submitted)) {
            pending.remaining_attempts = pending.remaining_attempts.saturating_sub(1);
            if pending.remaining_attempts == 0 {
                self.pending = None;
                self.set_state(AccessPairState::Exhausted);
            }
            return Err(PairingError::Unavailable);
        }
        self.pending = None;
        // Consume before persistence, but never report success for a failed write.
        self.set_state(AccessPairState::Unavailable);
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let digest = credential_digest(&token);
        let expires_at_ms = now_ms
            .checked_add(device_ttl_ms)
            .ok_or(PairingError::InvalidRequest)?;
        let record = DeviceRepository::new(database)
            .pair(&NewPairedDevice {
                device_id: Uuid::new_v4(),
                display_name: display_name.to_owned(),
                credential_digest: digest,
                paired_at_ms: now_ms,
                expires_at_ms: Some(expires_at_ms),
            })
            .map_err(|_| PairingError::Persistence)?;
        if let Some(status) = &mut self.latest {
            status.state = AccessPairState::Paired;
            status.device_id = Some(record.device_id);
            status.device_name = Some(record.display_name.clone());
        }
        Ok(PairedCredential { record, token })
    }
}

pub(crate) fn credential_digest(token: &str) -> CredentialDigest {
    let mut hasher = Sha256::new();
    hasher.update(CREDENTIAL_DOMAIN);
    hasher.update(token.as_bytes());
    CredentialDigest::new(hasher.finalize().into())
}

fn numeric_code() -> String {
    loop {
        // The first four UUID v4 bytes are entirely system-random (no version/variant bits).
        let random = Uuid::new_v4();
        let bytes = random.as_bytes();
        let value = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if let Some(code) = numeric_candidate(value) {
            return code;
        }
    }
}

fn numeric_candidate(value: u32) -> Option<String> {
    const SPACE: u32 = 100_000_000;
    const LIMIT: u32 = u32::MAX - u32::MAX % SPACE;
    (value < LIMIT).then(|| format!("{:08}", value % SPACE))
}

fn pairing_digest(code: &str) -> [u8; 32] {
    let normalized: String = code
        .chars()
        .filter(|character| *character != '-' && !character.is_whitespace())
        .flat_map(char::to_uppercase)
        .collect();
    let mut hasher = Sha256::new();
    hasher.update(CODE_DOMAIN);
    hasher.update(normalized.as_bytes());
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_device_write_consumes_the_code_without_reporting_success() {
        struct TestDirectory(std::path::PathBuf);
        impl Drop for TestDirectory {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let directory = TestDirectory(
            std::env::temp_dir().join(format!("vibe-pairing-test-{}", Uuid::new_v4())),
        );
        std::fs::create_dir(&directory.0).expect("directory");
        let path = directory.0.join("state.sqlite3");
        let database = Database::open(&path).expect("database");
        let connection = rusqlite::Connection::open(&path).expect("test connection");
        connection.execute_batch("CREATE TRIGGER reject_test_pair BEFORE INSERT ON paired_devices BEGIN SELECT RAISE(ABORT, 'test failure'); END;").expect("reject device writes");
        let mut authority = PairingAuthority::default();
        let code = authority.issue(0, 300_000, 5).expect("code");
        assert!(matches!(
            authority.consume(&database, code.expose_secret(), "Phone", 1, 1000),
            Err(PairingError::Persistence)
        ));
        let status = authority.status(code.id(), 2);
        assert_eq!(status.state, AccessPairState::Unavailable);
        assert!(status.device_id.is_none() && status.device_name.is_none());
        connection
            .execute_batch("DROP TRIGGER reject_test_pair")
            .expect("restore writes");
        assert!(
            authority
                .consume(&database, code.expose_secret(), "Phone", 3, 1000)
                .is_err()
        );
        assert!(
            DeviceRepository::new(&database)
                .list(3)
                .expect("devices")
                .is_empty()
        );
    }

    #[test]
    fn numeric_codes_keep_leading_zeroes_and_reject_biased_random_values() {
        assert_eq!(numeric_candidate(0).as_deref(), Some("00000000"));
        assert_eq!(numeric_candidate(12_345).as_deref(), Some("00012345"));
        assert_eq!(numeric_candidate(99_999_999).as_deref(), Some("99999999"));
        assert_eq!(
            numeric_candidate(4_199_999_999).as_deref(),
            Some("99999999")
        );
        assert_eq!(numeric_candidate(4_200_000_000), None);
        assert_eq!(numeric_candidate(u32::MAX), None);
        let mut authority = PairingAuthority::default();
        let code = authority.issue(0, 1000, 5).expect("code");
        assert_eq!(code.expose_secret().len(), 8);
        assert!(
            code.expose_secret()
                .bytes()
                .all(|byte| byte.is_ascii_digit())
        );
        assert!(!format!("{code:?}").contains(code.expose_secret()));
    }

    #[test]
    fn local_status_tracks_only_the_current_identity_and_actual_consumption() {
        let database = Database::open_in_memory().expect("database");
        let mut authority = PairingAuthority::default();
        let old = authority.issue(0, 300_000, 5).expect("old code");
        let code = authority.issue(1, 300_000, 5).expect("new code");
        assert_ne!(old.id(), code.id());
        assert_eq!(
            authority.status(old.id(), 2).state,
            AccessPairState::Unavailable
        );
        assert_eq!(
            authority.status(code.id(), 2).state,
            AccessPairState::Waiting
        );
        let raw = code.expose_secret();
        let formatted = format!(" {} - {}\n", &raw[..4], &raw[4..]);
        let paired = authority
            .consume(&database, &formatted, "Phone", 3, 1000)
            .expect("pair");
        let status = authority.status(code.id(), 300_002);
        assert_eq!(status.state, AccessPairState::Paired);
        assert_eq!(status.device_id, Some(paired.record.device_id));
        assert_eq!(status.device_name.as_deref(), Some("Phone"));
        let json = serde_json::to_value(&status).expect("status");
        assert!(json.get("code").is_none() && json.get("digest").is_none());
        assert!(!json.to_string().contains(&paired.token));
        assert!(
            authority
                .consume(&database, raw, "Second phone", 4, 1000)
                .is_err()
        );
        assert_eq!(authority.status(code.id(), 4), status);
    }

    #[test]
    fn status_expires_without_a_remote_attempt_and_exhaustion_cannot_pair() {
        let database = Database::open_in_memory().expect("database");
        let mut authority = PairingAuthority::default();
        let expired = authority.issue(100, 300_000, 5).expect("code");
        assert_eq!(
            authority.status(expired.id(), 300_099).state,
            AccessPairState::Waiting
        );
        assert_eq!(
            authority.status(expired.id(), 300_100).state,
            AccessPairState::Expired
        );
        assert!(
            authority
                .consume(&database, expired.expose_secret(), "Phone", 300_100, 1000)
                .is_err()
        );
        let limited = authority.issue(300_101, 300_000, 5).expect("limited code");
        for attempt in 0..5 {
            assert!(
                authority
                    .consume(&database, "wrong", "Phone", 300_102, 1000)
                    .is_err()
            );
            let state = if attempt == 4 {
                AccessPairState::Exhausted
            } else {
                AccessPairState::Waiting
            };
            assert_eq!(authority.status(limited.id(), 300_102).state, state);
        }
        assert!(
            authority
                .consume(&database, limited.expose_secret(), "Phone", 300_103, 1000)
                .is_err()
        );
        assert_eq!(
            authority.status(limited.id(), 300_103).state,
            AccessPairState::Exhausted
        );
        assert_eq!(
            PairingAuthority::default()
                .status(limited.id(), 300_103)
                .state,
            AccessPairState::Unavailable
        );
    }

    #[test]
    fn pairing_is_single_use_attempt_bounded_and_stores_only_a_digest() {
        let database = Database::open_in_memory().expect("database");
        let mut authority = PairingAuthority::default();
        let code = authority.issue(100, 60_000, 2).expect("issue");
        assert!(matches!(
            authority.consume(&database, "WRONG-CODE", "phone", 101, 100_000),
            Err(PairingError::Unavailable)
        ));
        let paired = authority
            .consume(&database, code.expose_secret(), "phone", 102, 100_000)
            .expect("pair");
        let paired_debug = format!("{paired:?}");
        assert!(!paired_debug.contains(&paired.token));
        assert!(paired_debug.contains("[REDACTED]"));
        assert_eq!(paired.record.display_name, "phone");
        assert!(matches!(
            authority.consume(
                &database,
                code.expose_secret(),
                "second phone",
                103,
                100_000,
            ),
            Err(PairingError::Unavailable)
        ));
        let authenticated = DeviceRepository::new(&database)
            .authenticate(credential_digest(&paired.token), 103)
            .expect("authenticate token digest");
        assert_eq!(authenticated.device_id, paired.record.device_id);
    }

    #[test]
    fn expired_codes_and_attempt_exhaustion_are_indistinguishable() {
        let database = Database::open_in_memory().expect("database");
        let mut expired = PairingAuthority::default();
        let code = expired.issue(100, 10, 3).expect("issue");
        assert!(matches!(
            expired.consume(&database, code.expose_secret(), "phone", 110, 1000),
            Err(PairingError::Unavailable)
        ));

        let mut exhausted = PairingAuthority::default();
        exhausted.issue(100, 1000, 1).expect("issue");
        assert!(matches!(
            exhausted.consume(&database, "wrong", "phone", 101, 1000),
            Err(PairingError::Unavailable)
        ));
        assert!(matches!(
            exhausted.consume(&database, "wrong", "phone", 102, 1000),
            Err(PairingError::Unavailable)
        ));
    }
}
