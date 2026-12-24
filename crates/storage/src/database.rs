use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use thiserror::Error;

pub const INITIAL_SCHEMA_VERSION: u32 = 1;
pub const CURRENT_SCHEMA_VERSION: u32 = 15;
pub const APPLICATION_ID: i32 = 0x5649_4245;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

// This version is also the compatibility fence: older Services reject the database
// before they can ignore a new launch route and dispatch it through legacy code.
const SCHEMA_V12: &str = r"
ALTER TABLE conversation_guards ADD COLUMN source TEXT NOT NULL DEFAULT 'legacy_ambiguous'
    CHECK (source IN ('legacy_ambiguous','native_session_default','explicit_session','terminal_default'));
";

const SCHEMA_V11: &str = r"
CREATE TABLE guard_disabled_sessions (
    tool_session_id TEXT PRIMARY KEY NOT NULL
) STRICT;
INSERT INTO guard_disabled_sessions(tool_session_id)
SELECT DISTINCT target_id FROM operation_receipts
WHERE method = 'guard.configure' AND state = 'succeeded'
  AND json_valid(result_json) AND json_type(result_json, '$.guard') = 'null'
  AND NOT EXISTS (SELECT 1 FROM conversation_guards WHERE tool_session_id = target_id);
";

const SCHEMA_V10: &str = r"
CREATE TABLE automations (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    heartbeat INTEGER NOT NULL CHECK(heartbeat IN (0,1)),
    revision INTEGER NOT NULL CHECK(revision >= 0),
    snapshot_json TEXT NOT NULL CHECK(length(snapshot_json) <= 131072)
);
CREATE UNIQUE INDEX automation_one_heartbeat ON automations(session_id) WHERE heartbeat=1;
";

const SCHEMA_V1: &str = r"
CREATE TABLE terminals (
    terminal_id TEXT PRIMARY KEY NOT NULL,
    backend TEXT NOT NULL CHECK (backend IN ('managed_host', 'legacy_tmux')),
    state TEXT NOT NULL CHECK (state IN ('creating', 'running', 'ended', 'unknown')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE terminal_hosts (
    host_generation TEXT PRIMARY KEY NOT NULL,
    terminal_id TEXT NOT NULL REFERENCES terminals(terminal_id) ON DELETE CASCADE,
    endpoint TEXT NOT NULL CHECK (length(endpoint) > 0),
    process_id INTEGER CHECK (process_id > 0),
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX terminal_hosts_terminal_idx ON terminal_hosts(terminal_id, created_at_ms);

CREATE TABLE tool_sessions (
    tool_session_id TEXT PRIMARY KEY NOT NULL,
    terminal_id TEXT REFERENCES terminals(terminal_id) ON DELETE SET NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE operation_receipts (
    operation_id TEXT PRIMARY KEY NOT NULL,
    method TEXT NOT NULL CHECK (length(method) > 0),
    target_id TEXT NOT NULL CHECK (length(target_id) > 0),
    target_generation TEXT,
    request_digest BLOB NOT NULL CHECK (length(request_digest) > 0),
    state TEXT NOT NULL CHECK (state IN ('pending', 'succeeded', 'failed', 'outcome_unknown')),
    result_json TEXT,
    error_code TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;
CREATE INDEX operation_receipts_expiry_idx ON operation_receipts(expires_at_ms);

CREATE TABLE profiles (
    profile_id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(name) > 0),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    body_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE paired_devices (
    device_id TEXT PRIMARY KEY NOT NULL,
    display_name TEXT NOT NULL CHECK (length(display_name) > 0),
    credential_digest BLOB NOT NULL CHECK (length(credential_digest) > 0),
    paired_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    revoked_at_ms INTEGER,
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;

CREATE TABLE component_health (
    component_id TEXT PRIMARY KEY NOT NULL,
    component_kind TEXT NOT NULL CHECK (length(component_kind) > 0),
    status TEXT NOT NULL CHECK (length(status) > 0),
    detail_code TEXT,
    checked_at_ms INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;
";

const SCHEMA_V2: &str = r"
CREATE UNIQUE INDEX paired_devices_credential_idx ON paired_devices(credential_digest);
";

const SCHEMA_V3: &str = r"
CREATE TABLE migration_imports (
    source_digest TEXT PRIMARY KEY NOT NULL,
    source_version TEXT NOT NULL,
    imported_at_ms INTEGER NOT NULL,
    summary_json TEXT NOT NULL
) STRICT;
";

const SCHEMA_V4: &str = r"
ALTER TABLE terminal_hosts ADD COLUMN process_started_at TEXT
    CHECK (process_started_at IS NULL OR length(process_started_at) > 0);
ALTER TABLE terminal_hosts ADD COLUMN output_sequence INTEGER NOT NULL DEFAULT 0
    CHECK (output_sequence >= 0);
";

const SCHEMA_V5: &str = r"
ALTER TABLE terminals ADD COLUMN display_name TEXT NOT NULL DEFAULT ''
    CHECK (length(display_name) <= 160);
ALTER TABLE terminals ADD COLUMN working_directory TEXT NOT NULL DEFAULT ''
    CHECK (length(working_directory) <= 4096);
ALTER TABLE terminals ADD COLUMN command TEXT NOT NULL DEFAULT ''
    CHECK (length(command) <= 512);
ALTER TABLE terminal_hosts ADD COLUMN input_sequence INTEGER NOT NULL DEFAULT 0
    CHECK (input_sequence >= 0);
";

const SCHEMA_V6: &str = r"
ALTER TABLE profiles ADD COLUMN tool TEXT NOT NULL DEFAULT 'codex'
    CHECK (tool IN ('codex', 'claude'));
ALTER TABLE profiles ADD COLUMN model TEXT NOT NULL DEFAULT ''
    CHECK (length(model) <= 160);
ALTER TABLE profiles ADD COLUMN active INTEGER NOT NULL DEFAULT 0
    CHECK (active IN (0, 1));
CREATE UNIQUE INDEX profiles_active_tool_idx ON profiles(tool) WHERE active = 1;

CREATE TABLE remote_access_settings (
    settings_id INTEGER PRIMARY KEY NOT NULL CHECK (settings_id = 1),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    bind_scope TEXT NOT NULL CHECK (bind_scope IN ('loopback', 'local_network')),
    port INTEGER NOT NULL CHECK (port BETWEEN 0 AND 65535),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    updated_at_ms INTEGER NOT NULL
) STRICT;
INSERT INTO remote_access_settings(
    settings_id, enabled, bind_scope, port, revision, updated_at_ms
) VALUES (1, 0, 'loopback', 0, 0, 0);
";

const SCHEMA_V7: &str = r"
CREATE TABLE conversation_guards (
    tool_session_id TEXT PRIMARY KEY NOT NULL,
    snapshot_json TEXT NOT NULL CHECK (length(snapshot_json) > 0),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    updated_at_ms INTEGER NOT NULL
) STRICT;
";

const SCHEMA_V8: &str = r"
CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL,
    value_json TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    updated_at_ms INTEGER NOT NULL
) STRICT;
";

const SCHEMA_V9: &str = r"
CREATE TABLE remote_send_owners (
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES operation_receipts(operation_id) ON DELETE CASCADE,
    device_id TEXT NOT NULL CHECK (length(device_id) = 36)
) STRICT;
";

#[derive(Debug)]
pub struct Database {
    connection: Connection,
    path: Option<PathBuf>,
    pub(crate) workspace_records: crate::workspace::RecordCache,
}

/// ADR0522: fingerprint of every write this connection could observe. Equal stamps mean no
/// statement on this connection changed a row and no other connection committed in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WriteStamp {
    local: u64,
    external: i64,
}

impl Database {
    /// Opens a database, verifies existing bytes without modifying them, and applies migrations.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot be opened, is corrupt, belongs to another
    /// application, is newer than this binary, or cannot be migrated.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = path.as_ref();
        preflight_existing_database(path)?;
        let connection = Connection::open(path)?;
        configure_connection(&connection)?;
        migrate(&connection)?;
        Ok(Self {
            connection,
            path: Some(path.to_path_buf()),
            workspace_records: crate::workspace::RecordCache::default(),
        })
    }

    /// Opens an isolated in-memory database for tests and ephemeral tools.
    ///
    /// # Errors
    ///
    /// Returns an error when `SQLite` connection setup or migration fails.
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let connection = Connection::open_in_memory()?;
        configure_connection(&connection)?;
        migrate(&connection)?;
        Ok(Self {
            connection,
            path: None,
            workspace_records: crate::workspace::RecordCache::default(),
        })
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Returns the schema version observed through this live connection.
    ///
    /// # Errors
    ///
    /// Returns an error when `SQLite` cannot read the schema metadata.
    pub fn schema_version(&self) -> Result<u32, StorageError> {
        Ok(self
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Returns `None` inside an open transaction: a rolled-back write leaves `total_changes`
    /// unchanged, so data read there must never be reused.
    pub(crate) fn write_stamp(&self) -> Option<WriteStamp> {
        if !self.connection.is_autocommit() {
            return None;
        }
        let external = self
            .connection
            .prepare_cached("PRAGMA data_version")
            .ok()?
            .query_row([], |row| row.get::<_, i64>(0))
            .ok()?;
        Some(WriteStamp {
            local: self.connection.total_changes(),
            external,
        })
    }
}

fn preflight_existing_database(path: &Path) -> Result<(), StorageError> {
    preflight_with_schema_limit(path, CURRENT_SCHEMA_VERSION)
}

fn preflight_with_schema_limit(path: &Path, supported: u32) -> Result<(), StorageError> {
    let Ok(metadata) = path.metadata() else {
        return Ok(());
    };
    if metadata.len() == 0 {
        return Ok(());
    }

    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let integrity: String = connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(StorageError::CorruptDatabase);
    }
    let application_id: i32 =
        connection.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    let schema_version: u32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if application_id != 0 && application_id != APPLICATION_ID {
        return Err(StorageError::DifferentApplication(application_id));
    }
    if schema_version > supported {
        return Err(StorageError::NewerSchema(schema_version));
    }
    Ok(())
}

fn configure_connection(connection: &Connection) -> Result<(), StorageError> {
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = FULL;
         PRAGMA journal_mode = WAL;",
    )?;
    let foreign_keys: bool = connection.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
    if !foreign_keys {
        return Err(StorageError::Invariant("foreign keys could not be enabled"));
    }
    Ok(())
}

fn migrate(connection: &Connection) -> Result<(), StorageError> {
    let version: u32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > CURRENT_SCHEMA_VERSION {
        return Err(StorageError::NewerSchema(version));
    }
    if version != 0 {
        verify_application_id(connection)?;
    }
    if version == CURRENT_SCHEMA_VERSION {
        return Ok(());
    }
    let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    // A second opener may have migrated while this connection waited for the lock.
    let version: u32 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > CURRENT_SCHEMA_VERSION {
        return Err(StorageError::NewerSchema(version));
    }
    for (target, schema) in [
        (1, SCHEMA_V1),
        (2, SCHEMA_V2),
        (3, SCHEMA_V3),
        (4, SCHEMA_V4),
        (5, SCHEMA_V5),
        (6, SCHEMA_V6),
        (7, SCHEMA_V7),
        (8, SCHEMA_V8),
        (9, SCHEMA_V9),
        (10, SCHEMA_V10),
        (11, SCHEMA_V11),
        (12, SCHEMA_V12),
    ] {
        if version < target {
            transaction.execute_batch(schema)?;
        }
    }
    // v15 (ADR0357): the removed Codex terminal integration and current-configuration switch
    // leave no preference or receipt behind. v13/v14 only touched these same rows.
    if version < 15 {
        transaction.execute_batch(
            "DELETE FROM settings WHERE key='codex.integration';
             DELETE FROM operation_receipts WHERE method LIKE 'current_config.%';",
        )?;
    }
    transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
    transaction.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
    transaction.commit()?;
    Ok(())
}

fn verify_application_id(connection: &Connection) -> Result<(), StorageError> {
    let application_id: i32 =
        connection.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    if application_id != APPLICATION_ID {
        return Err(StorageError::DifferentApplication(application_id));
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite operation failed")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database integrity check failed")]
    CorruptDatabase,
    #[error("database belongs to a different application (application id {0})")]
    DifferentApplication(i32),
    #[error("database schema version {0} is newer than supported")]
    NewerSchema(u32),
    #[error("storage invariant failed: {0}")]
    Invariant(&'static str),
    #[error("record was not found")]
    NotFound,
    #[error("record revision is stale")]
    StaleRevision,
    #[error("revision cannot be represented or incremented")]
    RevisionOverflow,
    #[error("stored identity is invalid")]
    InvalidIdentity,
    #[error("stored enum value is invalid")]
    InvalidEnum,
    #[error("system clock is before the Unix epoch")]
    InvalidSystemTime,
    #[error("operation id is already bound to a different request")]
    OperationConflict,
    #[error("operation receipt has expired")]
    OperationExpired,
    #[error("operation receipt state transition is invalid")]
    InvalidReceiptTransition,
    #[error("stored operation receipt is invalid")]
    InvalidReceipt,
    #[error("active profile cannot be removed")]
    ActiveProfile,
    #[error("legacy migration source is invalid or unsafe")]
    InvalidMigration,
}

pub(crate) fn unix_time_millis() -> Result<i64, StorageError> {
    let duration = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| StorageError::InvalidSystemTime)?;
    i64::try_from(duration.as_millis()).map_err(|_| StorageError::InvalidSystemTime)
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc, thread};

    use tempfile::tempdir;

    use super::*;
    use crate::{NewTerminal, TerminalBackend, TerminalRepository};
    use vibe_protocol::{HostGeneration, TerminalId};

    #[test]
    fn version_eleven_upgrade_preserves_guard_evidence_and_fences_old_readers() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("v11.sqlite3");
        let session = vibe_protocol::ToolSessionId::parse(format!(
            "codex:012345abcdef:{}",
            uuid::Uuid::new_v4()
        ))
        .unwrap();
        let stopped = vibe_protocol::ToolSessionId::parse(format!(
            "codex:012345abcdef:{}",
            uuid::Uuid::new_v4()
        ))
        .unwrap();
        let snapshot = r#"{"state":{"state":"paused","attempts":4},"outcome":"unknown"}"#;
        {
            let db = Database::open(&path).unwrap();
            let guards = crate::ConversationGuardRepository::new(&db);
            guards.save(&session, snapshot, None).unwrap();
            guards.disable(&stopped, None).unwrap();
            db.connection()
                .execute_batch(
                    "DELETE FROM settings WHERE key='codex.integration'; ALTER TABLE conversation_guards DROP COLUMN source; PRAGMA user_version=11;",
                )
                .unwrap();
        }
        {
            let db = Database::open(&path).unwrap();
            let guards = crate::ConversationGuardRepository::new(&db);
            let record = guards.get(&session).unwrap();
            assert_eq!(record.snapshot_json, snapshot);
            assert_eq!(record.source, crate::GuardSource::LegacyAmbiguous);
            assert_eq!(record.revision, vibe_protocol::Revision::INITIAL);
            guards.create_default(&session, "{}").unwrap();
            assert_eq!(guards.get(&session).unwrap(), record);
            guards.create_default(&stopped, "{}").unwrap();
            assert!(matches!(guards.get(&stopped), Err(StorageError::NotFound)));
        }
        let original = fs::read(&path).unwrap();
        // The v11 read-only preflight version rule must reject the current schema before write setup.
        for supported in [11, 12, 13, 14] {
            assert!(matches!(
                preflight_with_schema_limit(&path, supported),
                Err(StorageError::NewerSchema(CURRENT_SCHEMA_VERSION))
            ));
        }
        assert_eq!(original, fs::read(&path).unwrap());
        let c = Connection::open(&path).unwrap();
        c.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION + 1)
            .unwrap();
        drop(c);
        let future = fs::read(&path).unwrap();
        assert!(matches!(
            Database::open(&path),
            Err(StorageError::NewerSchema(version)) if version == CURRENT_SCHEMA_VERSION + 1
        ));
        assert_eq!(future, fs::read(&path).unwrap());
    }

    #[test]
    fn v15_removes_codex_integration_preference_and_current_config_receipts() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("v14.sqlite3");
        {
            let db = Database::open(&path).unwrap();
            db.connection()
                .execute_batch(
                    "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES('codex.integration','{\"format\":2}',3,0);
                     INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES('kept.setting','{}',0,0);
                     INSERT INTO operation_receipts(operation_id,method,target_id,target_generation,request_digest,state,result_json,error_code,created_at_ms,updated_at_ms,expires_at_ms,revision)
                       VALUES('00000000-0000-4000-8000-000000000001','current_config.apply','t',NULL,X'00','succeeded','{}',NULL,0,0,9999999999999,0),
                             ('00000000-0000-4000-8000-000000000002','continuation.launch','t',NULL,X'00','succeeded','{}',NULL,0,0,9999999999999,0);
                     PRAGMA user_version=14;",
                )
                .unwrap();
        }
        let db = Database::open(&path).unwrap();
        let count = |sql: &str| -> i64 {
            db.connection()
                .query_row(sql, [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(db.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
        assert_eq!(
            count("SELECT COUNT(*) FROM settings WHERE key='codex.integration'"),
            0
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM settings WHERE key='kept.setting'"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM operation_receipts WHERE method LIKE 'current_config.%'"),
            0
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM operation_receipts WHERE method='continuation.launch'"),
            1
        );
    }

    #[test]
    fn migration_is_idempotent_and_all_entities_exist() {
        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join("state.sqlite3");
        drop(Database::open(&path).expect("first open"));
        let database = Database::open(&path).expect("second open");

        let version: u32 = database
            .connection()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("schema version");
        let application_id: i32 = database
            .connection()
            .query_row("PRAGMA application_id", [], |row| row.get(0))
            .expect("application id");
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        assert_eq!(application_id, APPLICATION_ID);

        for table in [
            "terminals",
            "terminal_hosts",
            "tool_sessions",
            "operation_receipts",
            "remote_send_owners",
            "profiles",
            "paired_devices",
            "component_health",
            "remote_access_settings",
            "settings",
            "conversation_guards",
            "guard_disabled_sessions",
            "automations",
        ] {
            let count: u32 = database
                .connection()
                .query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1",
                    [table],
                    |row| row.get(0),
                )
                .expect("schema table query");
            assert_eq!(count, 1, "missing {table}");
        }
    }

    #[test]
    fn version_ten_upgrade_preserves_known_manual_stops_without_disabling_existing_guards() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("v10.sqlite3");
        let stopped: vibe_protocol::ToolSessionId =
            format!("codex:012345abcdef:{}", uuid::Uuid::new_v4())
                .parse()
                .unwrap();
        let enabled: vibe_protocol::ToolSessionId =
            format!("claude:012345abcdef:{}", uuid::Uuid::new_v4())
                .parse()
                .unwrap();
        {
            let db = Database::open(&path).unwrap();
            for target in [&stopped, &enabled] {
                db.connection().execute("INSERT INTO operation_receipts(operation_id,method,target_id,request_digest,state,result_json,created_at_ms,updated_at_ms,expires_at_ms,revision)
                    VALUES (?1,'guard.configure',?2,x'01','succeeded','{\"guard\":null}',1,1,9999999999999,0)",
                    rusqlite::params![uuid::Uuid::new_v4().to_string(), target.as_str()]).unwrap();
            }
            crate::ConversationGuardRepository::new(&db)
                .save(&enabled, "{}", None)
                .unwrap();
            db.connection()
                .execute_batch("DELETE FROM settings WHERE key='codex.integration'; ALTER TABLE conversation_guards DROP COLUMN source; DROP TABLE guard_disabled_sessions; PRAGMA user_version=10;")
                .unwrap();
        }
        let db = Database::open(&path).unwrap();
        let repository = crate::ConversationGuardRepository::new(&db);
        repository.create_default(&stopped, "{}").unwrap();
        assert!(matches!(
            repository.get(&stopped),
            Err(StorageError::NotFound)
        ));
        assert!(repository.get(&enabled).is_ok());
        repository.disable(&enabled, None).unwrap();
        repository.create_default(&enabled, "{}").unwrap();
        assert!(repository.get(&enabled).is_err());
        assert_eq!(db.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
    }

    #[test]
    fn version_nine_upgrade_adds_empty_automations_without_changing_existing_state() {
        let directory = tempdir().expect("directory");
        let path = directory.path().join("v9.sqlite3");
        {
            let db = Database::open(&path).expect("seed");
            db.connection()
                .execute_batch("DELETE FROM settings WHERE key='codex.integration'; ALTER TABLE conversation_guards DROP COLUMN source; DROP TABLE automations; DROP TABLE guard_disabled_sessions; PRAGMA user_version=9;")
                .expect("v9 fixture");
        }
        let db = Database::open(&path).expect("upgrade");
        assert_eq!(db.schema_version().expect("schema"), CURRENT_SCHEMA_VERSION);
        assert!(
            crate::AutomationRepository::new(&db)
                .list()
                .expect("automations")
                .is_empty()
        );
        assert_eq!(
            crate::WorkspacePreferencesRepository::new(&db)
                .get()
                .expect("preferences"),
            vibe_protocol::WorkspacePreferences::default()
        );
    }

    #[test]
    fn version_eight_upgrade_preserves_existing_receipts_without_granting_ownership() {
        let directory = tempdir().expect("directory");
        let path = directory.path().join("v8.sqlite3");
        {
            let db = Database::open(&path).expect("seed");
            db.connection()
                .execute_batch(
                    "DELETE FROM settings WHERE key='codex.integration'; ALTER TABLE conversation_guards DROP COLUMN source; DROP TABLE remote_send_owners; DROP TABLE automations; DROP TABLE guard_disabled_sessions; PRAGMA user_version=8;",
                )
                .expect("v8 fixture");
        }
        let db = Database::open(&path).expect("upgrade");
        assert_eq!(db.schema_version().expect("schema"), CURRENT_SCHEMA_VERSION);
        let owners: u64 = db
            .connection()
            .query_row("SELECT count(*) FROM remote_send_owners", [], |row| {
                row.get(0)
            })
            .expect("owners");
        assert_eq!(owners, 0);
    }

    #[test]
    fn version_one_database_migrates_to_unique_device_credentials() {
        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join("state.sqlite3");
        {
            let connection = Connection::open(&path).expect("version one database");
            configure_connection(&connection).expect("configure");
            connection
                .execute_batch(SCHEMA_V1)
                .expect("version one schema");
            connection
                .pragma_update(None, "application_id", APPLICATION_ID)
                .expect("application id");
            connection
                .pragma_update(None, "user_version", INITIAL_SCHEMA_VERSION)
                .expect("schema version");
        }

        let database = Database::open(&path).expect("migrate database");
        let version: u32 = database
            .connection()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("schema version");
        let index_count: u32 = database
            .connection()
            .query_row(
                "SELECT count(*) FROM sqlite_schema
                 WHERE type = 'index' AND name = 'paired_devices_credential_idx'",
                [],
                |row| row.get(0),
            )
            .expect("credential index");
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        assert_eq!(index_count, 1);
    }

    #[test]
    fn version_three_host_records_gain_runtime_identity_sequences_and_summaries() {
        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join("state.sqlite3");
        let terminal_id = TerminalId::new();
        let host_generation = HostGeneration::new();
        {
            let connection = Connection::open(&path).expect("version three database");
            configure_connection(&connection).expect("configure");
            connection.execute_batch(SCHEMA_V1).expect("version one");
            connection.execute_batch(SCHEMA_V2).expect("version two");
            connection.execute_batch(SCHEMA_V3).expect("version three");
            connection
                .execute(
                    "INSERT INTO terminals(
                         terminal_id, backend, state, revision, created_at_ms, updated_at_ms
                     ) VALUES(?1, 'managed_host', 'running', 0, 1, 1)",
                    [terminal_id.to_string()],
                )
                .expect("legacy terminal");
            connection
                .execute(
                    "INSERT INTO terminal_hosts(
                         host_generation, terminal_id, endpoint, process_id, created_at_ms
                     ) VALUES(?1, ?2, 'legacy-endpoint', 42, 1)",
                    rusqlite::params![host_generation.to_string(), terminal_id.to_string()],
                )
                .expect("legacy host");
            connection
                .pragma_update(None, "application_id", APPLICATION_ID)
                .expect("application id");
            connection
                .pragma_update(None, "user_version", 3)
                .expect("schema version");
        }

        let database = Database::open(&path).expect("migrate version three database");
        let record = TerminalRepository::new(&database)
            .get(terminal_id)
            .expect("migrated terminal");
        assert_eq!(record.process_id, Some(42));
        assert_eq!(record.process_started_at, None);
        assert_eq!(record.output_sequence, 0);
        assert_eq!(record.input_sequence, 0);
        assert_eq!(record.display_name, "");
        assert_eq!(record.working_directory, "");
        assert_eq!(record.command, "");
        TerminalRepository::new(&database)
            .record_host_identity(terminal_id, host_generation, 42, 9_001)
            .expect("complete legacy host identity");
        assert_eq!(
            TerminalRepository::new(&database)
                .get(terminal_id)
                .expect("completed host identity")
                .process_started_at,
            Some(9_001)
        );
        assert_eq!(
            database.schema_version().expect("schema version"),
            CURRENT_SCHEMA_VERSION
        );
    }

    #[test]
    fn every_connection_enables_foreign_keys() {
        let database = Database::open_in_memory().expect("database");
        let enabled: bool = database
            .connection()
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("foreign key setting");
        assert!(enabled);
    }

    #[test]
    fn corrupted_database_bytes_are_preserved() {
        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join("state.sqlite3");
        let original = b"not a sqlite database; preserve this evidence";
        fs::write(&path, original).expect("write corrupt fixture");

        assert!(Database::open(&path).is_err());
        assert_eq!(fs::read(&path).expect("read fixture"), original);
    }

    #[test]
    fn independent_connections_serialize_concurrent_writers() {
        const WRITERS: usize = 4;
        const RECORDS_PER_WRITER: usize = 12;

        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join("state.sqlite3");
        drop(Database::open(&path).expect("initialize database"));
        let barrier = Arc::new(std::sync::Barrier::new(WRITERS));
        let mut threads = Vec::new();

        for writer in 0..WRITERS {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            threads.push(thread::spawn(move || {
                let database = Database::open(path).expect("writer database");
                let repository = TerminalRepository::new(&database);
                barrier.wait();
                for record in 0..RECORDS_PER_WRITER {
                    repository
                        .create_with_host(&NewTerminal {
                            terminal_id: TerminalId::new(),
                            host_generation: HostGeneration::new(),
                            backend: TerminalBackend::ManagedHost,
                            endpoint: format!("writer-{writer}-{record}"),
                            process_id: Some(1000 + u32::try_from(writer).expect("writer fits")),
                            process_started_at: Some(
                                10_000 + u64::try_from(writer).expect("writer fits"),
                            ),
                            display_name: format!("writer {writer} terminal {record}"),
                            working_directory: "/workspace".to_owned(),
                            command: "shell".to_owned(),
                        })
                        .expect("serialized insert");
                }
            }));
        }
        for writer in threads {
            writer.join().expect("writer thread");
        }

        let database = Database::open(&path).expect("verification database");
        let count: usize = database
            .connection()
            .query_row("SELECT count(*) FROM terminals", [], |row| row.get(0))
            .expect("terminal count");
        assert_eq!(count, WRITERS * RECORDS_PER_WRITER);
    }
}
