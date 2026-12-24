//! Optional observation history, isolated from the primary input/receipt `SQLite` writer.
use crate::{StorageError, WorkspaceTerminalRecord};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{path::Path, time::Duration};
use vibe_protocol::TerminalIntegration;

const APPLICATION_ID: i32 = 0x564b_4f42;
const VERSION: u32 = 1;
const MAX_PROJECTION_BYTES: usize = 4 * 1024 * 1024;

pub struct PostPromptProjectionStore {
    connection: Connection,
}

impl PostPromptProjectionStore {
    /// Opens only the separate observation file. Caller supplies the private state directory.
    /// # Errors
    /// Rejects links, corruption, other applications and future formats before mutating bytes.
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        // Resolve directory aliases (not the file itself): macOS /var points to /private/var.
        // SQLite NOFOLLOW rejects links in any path component; the final file stays no-follow.
        let parent = path
            .parent()
            .and_then(|path| path.canonicalize().ok())
            .ok_or(StorageError::InvalidIdentity)?;
        let path = parent.join(path.file_name().ok_or(StorageError::InvalidIdentity)?);
        let path = path.as_path();
        if let Ok(metadata) = std::fs::symlink_metadata(path) {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(StorageError::InvalidIdentity);
            }
            let connection = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?;
            verify(&connection)?;
        }
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        connection.busy_timeout(Duration::ZERO)?;
        verify(&connection)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.execute_batch(&format!("BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS projections (
                terminal_id TEXT NOT NULL, host_generation TEXT NOT NULL, runtime_generation TEXT NOT NULL,
                integration_json TEXT NOT NULL CHECK(length(integration_json) <= {MAX_PROJECTION_BYTES}),
                PRIMARY KEY(terminal_id,host_generation,runtime_generation)
            ) STRICT;
            PRAGMA application_id={APPLICATION_ID}; PRAGMA user_version={VERSION}; COMMIT;"))?;
        Ok(Self { connection })
    }

    /// # Errors
    /// Rejects another namespace/generation or unsupported metadata instead of restoring current.
    pub fn load(
        &self,
        record: &WorkspaceTerminalRecord,
    ) -> Result<Option<TerminalIntegration>, StorageError> {
        record.validate()?;
        let generation = runtime(record)?;
        let value: Option<String> = self.connection.query_row(
            "SELECT integration_json FROM projections WHERE terminal_id=?1 AND host_generation=?2 AND runtime_generation=?3",
            params![record.terminal_id.to_string(), record.host_generation.to_string(), generation.to_string()], |row| row.get(0)).optional()?;
        value
            .map(|raw| {
                if raw.len() > MAX_PROJECTION_BYTES {
                    return Err(StorageError::InvalidIdentity);
                }
                let integration: TerminalIntegration =
                    serde_json::from_str(&raw).map_err(|_| StorageError::InvalidIdentity)?;
                let mut checked = record.clone();
                checked.integration = integration.clone();
                checked.validate()?;
                if runtime(&checked)? != generation {
                    return Err(StorageError::InvalidIdentity);
                }
                Ok(integration)
            })
            .transpose()
    }

    /// Persists only projection metadata. Never opens or locks the primary state database.
    /// # Errors
    /// Rejects invalid identities/size or concurrent writes without waiting on the input writer.
    pub fn save(&self, record: &WorkspaceTerminalRecord) -> Result<(), StorageError> {
        record.validate()?;
        let generation = runtime(record)?;
        let raw = serde_json::to_string(&record.integration)
            .map_err(|_| StorageError::InvalidIdentity)?;
        if raw.len() > MAX_PROJECTION_BYTES {
            return Err(StorageError::InvalidIdentity);
        }
        self.connection.execute(
            "INSERT INTO projections(terminal_id,host_generation,runtime_generation,integration_json) VALUES(?1,?2,?3,?4)
             ON CONFLICT(terminal_id,host_generation,runtime_generation) DO UPDATE SET integration_json=excluded.integration_json",
            params![record.terminal_id.to_string(), record.host_generation.to_string(), generation.to_string(), raw])?;
        Ok(())
    }
}

fn runtime(record: &WorkspaceTerminalRecord) -> Result<uuid::Uuid, StorageError> {
    match &record.integration {
        TerminalIntegration::CodexPostPromptV1 {
            runtime_generation, ..
        } if !runtime_generation.is_nil() => Ok(*runtime_generation),
        _ => Err(StorageError::InvalidIdentity),
    }
}

fn verify(connection: &Connection) -> Result<(), StorageError> {
    let version: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > VERSION {
        return Err(StorageError::NewerSchema(version));
    }
    let application: i32 =
        connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if application != APPLICATION_ID && (application != 0 || version != 0) {
        return Err(StorageError::DifferentApplication(application));
    }
    if application == 0 && version == 0 {
        let objects: u64 =
            connection.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
        if objects != 0 {
            return Err(StorageError::DifferentApplication(application));
        }
    }
    let valid: String = connection.pragma_query_value(None, "quick_check", |row| row.get(0))?;
    if valid != "ok" {
        return Err(StorageError::CorruptDatabase);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(home: &Path) -> WorkspaceTerminalRecord {
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(home.as_os_str().as_encoded_bytes());
        let prefix = digest[..6].iter().fold(String::new(), |mut text, byte| {
            use std::fmt::Write as _;
            write!(text, "{byte:02x}").unwrap();
            text
        });
        let runtime_generation = uuid::Uuid::new_v4();
        let session_id =
            vibe_protocol::ToolSessionId::parse(format!("codex:{prefix}:{}", uuid::Uuid::new_v4()))
                .unwrap();
        WorkspaceTerminalRecord {
            integration: TerminalIntegration::CodexPostPromptV1 {
                runtime_generation,
                capabilities: vibe_protocol::PostPromptCapabilities::default(),
                recent: None,
                origins: vec![vibe_protocol::SessionOrigin {
                    session_id,
                    runtime_generation,
                }],
            },
            terminal_id: vibe_protocol::TerminalId::new(),
            host_generation: vibe_protocol::HostGeneration::new(),
            tool: Some(vibe_protocol::ToolKind::Codex),
            tool_home: Some((vibe_protocol::ToolKind::Codex, home.to_path_buf())),
            context_session_id: None,
            child_process_id: None,
            child_process_started_at: None,
            linked_session_id: None,
            shell_first: true,
            active_session_id: None,
            associated_session_ids: vec![],
        }
    }

    #[test]
    fn projection_rows_never_cross_home_host_or_runtime_generations() {
        let root = tempfile::tempdir().unwrap();
        let store =
            PostPromptProjectionStore::open(&root.path().join("observations.sqlite3")).unwrap();
        let record = record(root.path());
        store.save(&record).unwrap();
        assert_eq!(
            store.load(&record).unwrap(),
            Some(record.integration.clone())
        );
        let mut other = record.clone();
        other.host_generation = vibe_protocol::HostGeneration::new();
        assert!(store.load(&other).unwrap().is_none());
        other = record.clone();
        if let TerminalIntegration::CodexPostPromptV1 {
            runtime_generation, ..
        } = &mut other.integration
        {
            *runtime_generation = uuid::Uuid::new_v4();
        }
        assert!(store.load(&other).unwrap().is_none());
        other = record.clone();
        other.tool_home.as_mut().unwrap().1.push("other-home");
        assert!(store.load(&other).is_err());
        // A valid row key cannot make tampered projection metadata authoritative.
        let mut raw = serde_json::to_value(&record.integration).unwrap();
        raw["runtime_generation"] = serde_json::json!(uuid::Uuid::new_v4());
        store
            .connection
            .execute(
                "UPDATE projections SET integration_json=?1",
                [raw.to_string()],
            )
            .unwrap();
        assert!(store.load(&record).is_err());
    }

    #[test]
    fn observation_writer_does_not_take_the_primary_sqlite_writer() {
        let root = tempfile::tempdir().unwrap();
        let primary = crate::Database::open(root.path().join("primary.sqlite3")).unwrap();
        let observations =
            PostPromptProjectionStore::open(&root.path().join("observations.sqlite3")).unwrap();
        observations
            .connection
            .execute_batch("BEGIN IMMEDIATE")
            .unwrap();
        // A stalled observation transaction must not prevent primary input/receipt writes.
        primary.connection().execute("INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES('input-fixture','{}',0,0)", []).unwrap();
        observations.connection.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn future_projection_format_is_rejected_without_changing_bytes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("observations.sqlite3");
        let store = PostPromptProjectionStore::open(&path).unwrap();
        store
            .connection
            .pragma_update(None, "user_version", 2)
            .unwrap();
        drop(store);
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            PostPromptProjectionStore::open(&path),
            Err(StorageError::NewerSchema(2))
        ));
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[test]
    fn corrupt_foreign_and_unversioned_nonempty_files_are_not_reinitialized() {
        let root = tempfile::tempdir().unwrap();
        for kind in ["corrupt", "foreign", "unversioned"] {
            let path = root.path().join(format!("{kind}.sqlite3"));
            if kind == "corrupt" {
                std::fs::write(&path, b"invalid SQLite bytes").unwrap();
            } else {
                let db = Connection::open(&path).unwrap();
                db.execute_batch("CREATE TABLE unrelated(value TEXT)")
                    .unwrap();
                if kind == "foreign" {
                    db.pragma_update(None, "application_id", 42).unwrap();
                }
            }
            let before = std::fs::read(&path).unwrap();
            assert!(PostPromptProjectionStore::open(&path).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_link_to_a_projection_database_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("original.sqlite3");
        drop(PostPromptProjectionStore::open(&original).unwrap());
        let linked = root.path().join("linked.sqlite3");
        std::os::unix::fs::symlink(&original, &linked).unwrap();
        let before = std::fs::read(&original).unwrap();
        assert!(PostPromptProjectionStore::open(&linked).is_err());
        assert_eq!(std::fs::read(&original).unwrap(), before);
    }
}
