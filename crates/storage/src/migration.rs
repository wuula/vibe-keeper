#![allow(clippy::cast_possible_truncation, clippy::too_many_lines)]

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Database, StorageError, database::unix_time_millis};

const FILES: &[&str] = &[
    "model-configs.json",
    "desktop-settings.json",
    "tool-integrations.json",
    "service/terminals.json",
    "service/access.json",
    "service/conversation-receipts.json",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MigrationSummary {
    pub profiles: u32,
    pub terminals: u32,
    pub tool_sessions: u32,
    pub devices: u32,
    pub receipts: u32,
    pub skipped: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationPreview {
    pub source_digest: String,
    pub source_version: String,
    pub summary: MigrationSummary,
    pub already_imported: bool,
}

#[derive(Debug, Clone)]
pub struct LegacyImporter {
    root: PathBuf,
}

impl LegacyImporter {
    /// Creates an importer for a legacy 0.11 state directory. Reads use a fixed file allowlist.
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    /// Builds a deterministic, read-only preview. No legacy or destination file is changed.
    ///
    /// # Errors
    ///
    /// Returns an error when an allowlisted file is malformed, unsafe, or the database cannot be queried.
    pub fn preview(&self, database: &Database) -> Result<MigrationPreview, StorageError> {
        let source = Source::load(&self.root)?;
        let already_imported = database.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM migration_imports WHERE source_digest = ?1)",
            [source.digest.as_str()],
            |row| row.get(0),
        )?;
        Ok(MigrationPreview {
            source_digest: source.digest,
            source_version: "0.11.0".to_owned(),
            summary: source.summary,
            already_imported,
        })
    }

    /// Imports the preview in one transaction. Repeating the same source is a no-op.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, database writes, or the atomic transaction fails.
    pub fn import(&self, database: &Database) -> Result<MigrationPreview, StorageError> {
        let source = Source::load(&self.root)?;
        let transaction =
            Transaction::new_unchecked(database.connection(), TransactionBehavior::Immediate)?;
        let exists: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM migration_imports WHERE source_digest = ?1)",
            [source.digest.as_str()],
            |row| row.get(0),
        )?;
        if exists {
            return Ok(MigrationPreview {
                source_digest: source.digest,
                source_version: "0.11.0".to_owned(),
                summary: source.summary,
                already_imported: true,
            });
        }
        let now = unix_time_millis()?;
        for profile in &source.profiles {
            transaction.execute("INSERT OR IGNORE INTO profiles(profile_id,name,revision,body_json,created_at_ms,updated_at_ms) VALUES(?1,?2,0,?3,?4,?4)", params![profile.id, profile.name, profile.body, now])?;
        }
        for terminal in &source.terminals {
            transaction.execute("INSERT OR IGNORE INTO terminals(terminal_id,backend,state,revision,created_at_ms,updated_at_ms) VALUES(?1,'legacy_tmux',?2,0,?3,?3)", params![terminal.id, terminal.state, terminal.created_at])?;
            transaction.execute("INSERT OR IGNORE INTO terminal_hosts(host_generation,terminal_id,endpoint,process_id,created_at_ms) VALUES(?1,?2,?3,?4,?5)", params![terminal.host_generation, terminal.id, terminal.endpoint, terminal.pid, terminal.created_at])?;
        }
        for session in &source.sessions {
            transaction.execute("INSERT OR IGNORE INTO tool_sessions(tool_session_id,terminal_id,revision,created_at_ms,updated_at_ms) VALUES(?1,?2,0,?3,?3)", params![session.id, session.terminal_id, session.created_at])?;
        }
        for device in &source.devices {
            transaction.execute("INSERT OR IGNORE INTO paired_devices(device_id,display_name,credential_digest,paired_at_ms,expires_at_ms,revoked_at_ms,revision) VALUES(?1,?2,?3,?4,?5,NULL,0)", params![device.id, device.name, device.digest, device.created_at, device.expires_at])?;
        }
        for receipt in &source.receipts {
            transaction.execute("INSERT OR IGNORE INTO operation_receipts(operation_id,method,target_id,target_generation,request_digest,state,result_json,error_code,created_at_ms,updated_at_ms,expires_at_ms,revision) VALUES(?1,'legacy.import',?2,NULL,?3,'succeeded',?4,NULL,?5,?5,?6,0)", params![receipt.id, receipt.target, receipt.digest, receipt.body, receipt.created_at, receipt.created_at.saturating_add(90*24*60*60*1000)])?;
        }
        let summary_json = serde_json::to_string(&SummaryJson::from(source.summary))
            .map_err(|_| StorageError::InvalidMigration)?;
        transaction.execute("INSERT INTO migration_imports(source_digest,source_version,imported_at_ms,summary_json) VALUES(?1,'0.11.0',?2,?3)", params![source.digest, now, summary_json])?;
        transaction.commit()?;
        Ok(MigrationPreview {
            source_digest: source.digest,
            source_version: "0.11.0".to_owned(),
            summary: source.summary,
            already_imported: false,
        })
    }
}

#[derive(Debug, serde::Serialize)]
struct SummaryJson {
    profiles: u32,
    terminals: u32,
    tool_sessions: u32,
    devices: u32,
    receipts: u32,
    skipped: u32,
}
impl From<MigrationSummary> for SummaryJson {
    fn from(s: MigrationSummary) -> Self {
        Self {
            profiles: s.profiles,
            terminals: s.terminals,
            tool_sessions: s.tool_sessions,
            devices: s.devices,
            receipts: s.receipts,
            skipped: s.skipped,
        }
    }
}

struct Source {
    digest: String,
    summary: MigrationSummary,
    profiles: Vec<Profile>,
    terminals: Vec<Terminal>,
    sessions: Vec<Session>,
    devices: Vec<Device>,
    receipts: Vec<Receipt>,
}
struct Profile {
    id: String,
    name: String,
    body: String,
}
struct Terminal {
    id: String,
    host_generation: String,
    endpoint: String,
    pid: Option<u32>,
    state: String,
    created_at: i64,
}
struct Session {
    id: String,
    terminal_id: Option<String>,
    created_at: i64,
}
struct Device {
    id: String,
    name: String,
    digest: Vec<u8>,
    created_at: i64,
    expires_at: Option<i64>,
}
struct Receipt {
    id: String,
    target: String,
    digest: Vec<u8>,
    body: String,
    created_at: i64,
}

impl Source {
    fn load(root: &Path) -> Result<Self, StorageError> {
        let mut bytes = Vec::new();
        let mut docs = BTreeMap::new();
        for relative in FILES {
            let path = root.join(relative);
            if let Ok(metadata) = fs::symlink_metadata(&path)
                && metadata.file_type().is_symlink()
            {
                return Err(StorageError::InvalidMigration);
            }
            let data = match fs::read(&path) {
                Ok(v) => v,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(_) => return Err(StorageError::InvalidMigration),
            };
            if !data.is_empty() {
                bytes.extend_from_slice(relative.as_bytes());
                bytes.extend_from_slice(&(data.len() as u64).to_le_bytes());
                bytes.extend_from_slice(&data);
                docs.insert(
                    *relative,
                    serde_json::from_slice::<Value>(&data)
                        .map_err(|_| StorageError::InvalidMigration)?,
                );
            }
        }
        let digest = format!("{:x}", Sha256::digest(bytes));
        let mut summary = MigrationSummary::default();
        let mut profiles = Vec::new();
        let mut terminals = Vec::new();
        let mut sessions = Vec::new();
        let mut devices = Vec::new();
        let mut receipts = Vec::new();
        if let Some(Value::Object(map)) = docs
            .get("model-configs.json")
            .and_then(|v| v.get("profiles"))
        {
            for (id, v) in map {
                if Uuid::parse_str(id).is_err() {
                    summary.skipped += 1;
                    continue;
                }
                let name = v
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Imported profile");
                profiles.push(Profile {
                    id: id.clone(),
                    name: name.to_owned(),
                    body: serde_json::to_string(v).map_err(|_| StorageError::InvalidMigration)?,
                });
            }
        }
        if let Some(Value::Object(map)) = docs
            .get("service/terminals.json")
            .and_then(|v| v.get("sessions"))
        {
            for (id, v) in map {
                let Ok(_) = Uuid::parse_str(id) else {
                    summary.skipped += 1;
                    continue;
                };
                let created = ms(v.get("created_at").and_then(Value::as_f64).unwrap_or(0.0));
                let state = if v.get("active").and_then(Value::as_bool) == Some(true) {
                    "running"
                } else {
                    "ended"
                };
                let host_generation = Uuid::new_v4().to_string();
                let endpoint = v
                    .get("tmux_name")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_owned();
                let pid = v
                    .get("pane_pid")
                    .and_then(Value::as_u64)
                    .and_then(|p| u32::try_from(p).ok());
                terminals.push(Terminal {
                    id: id.clone(),
                    host_generation,
                    endpoint,
                    pid,
                    state: state.to_owned(),
                    created_at: created,
                });
                if let Some(ids) = v.get("thread_ids").and_then(Value::as_array) {
                    for sid in ids.iter().filter_map(Value::as_str) {
                        sessions.push(Session {
                            id: sid.to_owned(),
                            terminal_id: Some(id.clone()),
                            created_at: created,
                        });
                    }
                }
            }
        }
        if let Some(Value::Object(map)) = docs
            .get("service/access.json")
            .and_then(|v| v.get("devices"))
        {
            for (id, v) in map {
                let Ok(_) = Uuid::parse_str(id) else {
                    summary.skipped += 1;
                    continue;
                };
                let Some(hex) = v.get("digest").and_then(Value::as_str) else {
                    summary.skipped += 1;
                    continue;
                };
                let Ok(digest) = decode_hex(hex) else {
                    summary.skipped += 1;
                    continue;
                };
                devices.push(Device {
                    id: id.clone(),
                    name: v
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Imported device")
                        .to_owned(),
                    digest,
                    created_at: ms(v.get("created_at").and_then(Value::as_f64).unwrap_or(0.0)),
                    expires_at: v.get("expires_at").and_then(Value::as_f64).map(ms),
                });
            }
        }
        if let Some(Value::Object(map)) = docs
            .get("service/conversation-receipts.json")
            .and_then(|v| v.get("receipts"))
        {
            for (id, v) in map {
                let Ok(_) = Uuid::parse_str(id) else {
                    summary.skipped += 1;
                    continue;
                };
                let Some(fp) = v.get("fingerprint").and_then(Value::as_str) else {
                    summary.skipped += 1;
                    continue;
                };
                let Ok(digest) = decode_hex(fp) else {
                    summary.skipped += 1;
                    continue;
                };
                receipts.push(Receipt {
                    id: id.clone(),
                    target: v
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or("legacy")
                        .to_owned(),
                    digest,
                    body: serde_json::to_string(v).map_err(|_| StorageError::InvalidMigration)?,
                    created_at: ms(v.get("created_at").and_then(Value::as_f64).unwrap_or(0.0)),
                });
            }
        }
        summary.profiles = profiles.len() as u32;
        summary.terminals = terminals.len() as u32;
        summary.tool_sessions = sessions.len() as u32;
        summary.devices = devices.len() as u32;
        summary.receipts = receipts.len() as u32;
        Ok(Self {
            digest,
            summary,
            profiles,
            terminals,
            sessions,
            devices,
            receipts,
        })
    }
}
fn ms(value: f64) -> i64 {
    if value.is_finite() && value >= 0.0 {
        (value * 1000.0).round() as i64
    } else {
        0
    }
}
fn decode_hex(value: &str) -> Result<Vec<u8>, ()> {
    if value.len() % 2 != 0 {
        return Err(());
    }
    (0..value.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).map_err(|_| ()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn preview_and_import_are_repeatable() {
        let dir = tempdir().unwrap();
        fs::create_dir(dir.path().join("service")).unwrap();
        fs::write(dir.path().join("model-configs.json"),r#"{"version":1,"profiles":{"550e8400-e29b-41d4-a716-446655440000":{"name":"demo","model":"x"}}}"#).unwrap();
        fs::write(dir.path().join("service/terminals.json"),r#"{"version":1,"sessions":{"550e8400-e29b-41d4-a716-446655440001":{"active":true,"created_at":1,"tmux_name":"tmux-demo","thread_ids":[]}}}"#).unwrap();
        fs::write(
            dir.path().join("service/window-guards.json"),
            b"old external-window guards are intentionally ignored",
        )
        .unwrap();
        let db = Database::open_in_memory().unwrap();
        let importer = LegacyImporter::new(dir.path());
        let first = importer.preview(&db).unwrap();
        assert_eq!(first.summary.profiles, 1);
        assert_eq!(first.summary.terminals, 1);
        assert!(!first.already_imported);
        let imported_preview = importer.import(&db).unwrap();
        assert!(!imported_preview.already_imported);
        let again = importer.import(&db).unwrap();
        assert!(again.already_imported);
        assert_eq!(
            db.connection()
                .query_row("SELECT count(*) FROM terminals", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            1
        );
    }
    #[cfg(unix)]
    #[test]
    fn symlink_is_rejected() {
        let dir = tempdir().unwrap();
        std::os::unix::fs::symlink("/tmp/missing", dir.path().join("model-configs.json")).unwrap();
        let db = Database::open_in_memory().unwrap();
        assert!(matches!(
            LegacyImporter::new(dir.path()).preview(&db),
            Err(StorageError::InvalidMigration)
        ));
    }
}
