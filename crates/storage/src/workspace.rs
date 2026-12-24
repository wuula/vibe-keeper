use crate::{
    Database, StorageError,
    database::{WriteStamp, unix_time_millis},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use vibe_protocol::{HostGeneration, TerminalId, ToolKind, ToolSessionId};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceTerminalRecord {
    #[serde(default)]
    pub integration: vibe_protocol::TerminalIntegration,
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub tool: Option<ToolKind>,
    pub tool_home: Option<(ToolKind, PathBuf)>,
    pub context_session_id: Option<ToolSessionId>,
    #[serde(default)]
    pub child_process_id: Option<u32>,
    #[serde(default)]
    pub child_process_started_at: Option<u64>,
    #[serde(default)]
    pub linked_session_id: Option<ToolSessionId>,
    /// Whether this terminal was created with a user shell as the PTY root.
    #[serde(default)]
    pub shell_first: bool,
    /// The one verified foreground AI session, when exactly one can be proven.
    #[serde(default)]
    pub active_session_id: Option<ToolSessionId>,
    /// Every verified AI session observed during this shell's lifetime.
    #[serde(default)]
    pub associated_session_ids: Vec<ToolSessionId>,
}

impl WorkspaceTerminalRecord {
    pub(crate) fn validate(&self) -> Result<(), StorageError> {
        if let vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
            runtime_generation,
            recent,
            origins,
            ..
        } = &self.integration
        {
            if runtime_generation.is_nil()
                || self.tool != Some(ToolKind::Codex)
                || !self.shell_first
                || self.active_session_id.is_some()
                || self.linked_session_id.is_some()
                || !self.associated_session_ids.is_empty()
                || recent
                    .as_ref()
                    .is_some_and(|r| r.runtime_generation != *runtime_generation || r.sequence == 0)
            {
                return Err(StorageError::InvalidIdentity);
            }
            // Namespace membership is required even for display-only provenance.
            let home = self
                .tool_home
                .as_ref()
                .ok_or(StorageError::InvalidIdentity)?;
            let digest = Sha256::digest(home.1.as_os_str().as_encoded_bytes());
            let prefix = format!(
                "codex:{}:",
                digest[..6].iter().fold(String::new(), |mut text, byte| {
                    use std::fmt::Write as _;
                    write!(text, "{byte:02x}").expect("string write");
                    text
                })
            );
            let valid_session = |id: &ToolSessionId| {
                id.as_str()
                    .strip_prefix(&prefix)
                    .and_then(|native| uuid::Uuid::parse_str(native).ok())
                    .is_some_and(|id| !id.is_nil())
            };
            if home.0 != ToolKind::Codex
                || origins.len() > 10_000
                || origins
                    .iter()
                    .any(|o| o.runtime_generation.is_nil() || !valid_session(&o.session_id))
                || recent
                    .as_ref()
                    .is_some_and(|r| !valid_session(&r.session_id))
            {
                return Err(StorageError::InvalidIdentity);
            }
        }
        Ok(())
    }
    /// Returns every verified session association, including the legacy single-value projection.
    ///
    /// New code must consume this full set instead of trusting `linked_session_id` alone.
    #[must_use]
    pub fn authenticated_session_ids(&self) -> Vec<ToolSessionId> {
        // Post-prompt origins/recent are history, not legacy authenticated-current evidence.
        if !self.integration.is_legacy() {
            return Vec::new();
        }
        let mut ids = self.associated_session_ids.clone();
        if let Some(linked) = &self.linked_session_id
            && !ids.contains(linked)
        {
            ids.push(linked.clone());
        }
        ids
    }
}

pub struct WorkspaceRepository<'a> {
    database: &'a Database,
}

impl<'a> WorkspaceRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self { database }
    }

    /// # Errors
    /// Returns invalid metadata or a database write error.
    pub fn save(&self, record: &WorkspaceTerminalRecord) -> Result<(), StorageError> {
        record.validate()?;
        let json = serde_json::to_string(record).map_err(|_| StorageError::InvalidIdentity)?;
        self.database.connection().execute(
            "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES(?1,?2,0,?3)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, updated_at_ms=excluded.updated_at_ms",
            params![
                format!("workspace.terminal.{}", record.terminal_id),
                json,
                unix_time_millis()?
            ],
        )?;
        Ok(())
    }

    /// # Errors
    /// Returns invalid metadata or a database read error.
    pub fn get(&self, id: TerminalId) -> Result<Option<WorkspaceTerminalRecord>, StorageError> {
        let value: Option<String> = self
            .database
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key=?1",
                [format!("workspace.terminal.{id}")],
                |row| row.get(0),
            )
            .optional()?;
        let record: Option<WorkspaceTerminalRecord> = value
            .map(|raw| serde_json::from_str(&raw).map_err(|_| StorageError::InvalidIdentity))
            .transpose()?;
        if record
            .as_ref()
            .is_some_and(|record| record.terminal_id != id)
        {
            return Err(StorageError::InvalidIdentity);
        }
        if let Some(record) = &record {
            record.validate()?;
        }
        Ok(record)
    }

    /// # Errors
    /// Returns invalid metadata or a database write error.
    pub fn bind_child_process(
        &self,
        id: TerminalId,
        generation: HostGeneration,
        process_id: u32,
        started_at: u64,
    ) -> Result<(), StorageError> {
        let Some(mut record) = self.get(id)? else {
            return Ok(());
        };
        if record.host_generation != generation {
            return Err(StorageError::InvalidIdentity);
        }
        record.child_process_id = Some(process_id);
        record.child_process_started_at = Some(started_at);
        self.save(&record)
    }

    /// Adds verified origin without changing recent/current. Caller must verify the owner.
    /// # Errors
    /// Rejects stale Host/runtime generations and invalid namespaces.
    pub fn record_origin(
        &self,
        id: TerminalId,
        host: HostGeneration,
        runtime: uuid::Uuid,
        session: &ToolSessionId,
    ) -> Result<(), StorageError> {
        let mut record = self.get(id)?.ok_or(StorageError::NotFound)?;
        if record.host_generation != host {
            return Err(StorageError::InvalidIdentity);
        }
        let vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
            runtime_generation,
            origins,
            ..
        } = &mut record.integration
        else {
            return Err(StorageError::InvalidIdentity);
        };
        if *runtime_generation != runtime {
            return Err(StorageError::InvalidIdentity);
        }
        let origin = vibe_protocol::SessionOrigin {
            session_id: session.clone(),
            runtime_generation: runtime,
        };
        if !origins.contains(&origin) {
            origins.push(origin);
        }
        self.save(&record)
    }

    /// Monotonic post-prompt projection. Repeated/late events are dropped, never replayed.
    /// # Errors
    /// Rejects stale Host/runtime generations and invalid identities; no legacy fields change.
    pub fn record_recent(
        &self,
        id: TerminalId,
        host: HostGeneration,
        observation: vibe_protocol::RecentSessionObservation,
    ) -> Result<bool, StorageError> {
        let mut record = self.get(id)?.ok_or(StorageError::NotFound)?;
        if record.host_generation != host {
            return Err(StorageError::InvalidIdentity);
        }
        let vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
            runtime_generation,
            recent,
            ..
        } = &mut record.integration
        else {
            return Err(StorageError::InvalidIdentity);
        };
        if *runtime_generation != observation.runtime_generation {
            return Err(StorageError::InvalidIdentity);
        }
        if recent
            .as_ref()
            .is_some_and(|r| observation.sequence <= r.sequence)
        {
            return Ok(false);
        }
        *recent = Some(observation);
        self.save(&record)?;
        Ok(true)
    }

    /// Records a legacy, ancestry-only association without claiming a verified foreground.
    ///
    /// Legacy terminals have no Host foreground truth, so this must never populate
    /// `active_session_id`; only a Host-verified foreground may do that.
    ///
    /// # Errors
    /// Returns invalid metadata or a database write error.
    pub fn link_session(
        &self,
        id: TerminalId,
        generation: HostGeneration,
        session_id: &ToolSessionId,
    ) -> Result<(), StorageError> {
        self.record_session_association(id, generation, None, std::slice::from_ref(session_id))
    }

    /// Records the verified session associations for one exact terminal generation.
    ///
    /// `active` is set only when the caller has proven exactly one foreground session; passing
    /// `None` clears the active projection while preserving the historical associations.
    /// `newly_associated` is merged into the persisted set, preserving order and de-duplicating.
    ///
    /// # Errors
    /// Returns invalid metadata or a database write error.
    pub fn record_session_association(
        &self,
        id: TerminalId,
        generation: HostGeneration,
        active: Option<&ToolSessionId>,
        newly_associated: &[ToolSessionId],
    ) -> Result<(), StorageError> {
        let Some(mut record) = self.get(id)? else {
            return Ok(());
        };
        if record.host_generation != generation || !record.integration.is_legacy() {
            return Err(StorageError::InvalidIdentity);
        }
        for session_id in newly_associated {
            if !record.associated_session_ids.contains(session_id) {
                record.associated_session_ids.push(session_id.clone());
            }
        }
        if let Some(active) = active {
            if !record.associated_session_ids.contains(active) {
                record.associated_session_ids.push(active.clone());
            }
            record.linked_session_id = Some(active.clone());
        } else if record.linked_session_id.is_none()
            && let Some(last) = record.associated_session_ids.last()
        {
            record.linked_session_id = Some(last.clone());
        }
        record.active_session_id = active.cloned();
        self.save(&record)
    }

    /// # Errors
    /// Returns invalid metadata or a database read error.
    pub fn list(&self) -> Result<Vec<WorkspaceTerminalRecord>, StorageError> {
        Ok(self.snapshot()?.to_vec())
    }

    /// Every validated record, shared until the next write (ADR0522). Hot read paths such as
    /// session ownership checks use this instead of re-reading and re-parsing every record.
    ///
    /// # Errors
    /// Returns invalid metadata or a database read error.
    pub fn snapshot(&self) -> Result<Arc<[WorkspaceTerminalRecord]>, StorageError> {
        let cache = &self.database.workspace_records;
        // The stamp is taken before the read: a write racing the read only invalidates.
        let stamp = self.database.write_stamp();
        if let Some(stamp) = stamp
            && let Some(records) = cache.get(stamp)
        {
            return Ok(records);
        }
        let records: Arc<[WorkspaceTerminalRecord]> = self.read_all()?.into();
        if let Some(stamp) = stamp {
            cache.put(stamp, Arc::clone(&records));
        }
        Ok(records)
    }

    fn read_all(&self) -> Result<Vec<WorkspaceTerminalRecord>, StorageError> {
        let mut statement = self.database.connection().prepare_cached(
            "SELECT value_json FROM settings WHERE key LIKE 'workspace.terminal.%' ORDER BY key",
        )?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut records = Vec::new();
        for row in rows {
            let raw = row?;
            let record: WorkspaceTerminalRecord =
                serde_json::from_str(&raw).map_err(|_| StorageError::InvalidIdentity)?;
            record.validate()?;
            records.push(record);
        }
        Ok(records)
    }
}

/// Last validated workspace record list and the write stamp it was read under.
#[derive(Debug, Default)]
pub(crate) struct RecordCache(Mutex<Option<(WriteStamp, Arc<[WorkspaceTerminalRecord]>)>>);

impl RecordCache {
    fn get(&self, stamp: WriteStamp) -> Option<Arc<[WorkspaceTerminalRecord]>> {
        let slot = self.0.lock().ok()?;
        slot.as_ref()
            .filter(|(seen, _)| *seen == stamp)
            .map(|(_, records)| Arc::clone(records))
    }

    fn put(&self, stamp: WriteStamp, records: Arc<[WorkspaceTerminalRecord]>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some((stamp, records));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post_prompt_record() -> (WorkspaceTerminalRecord, uuid::Uuid, ToolSessionId) {
        let mut record = record(TerminalId::new(), HostGeneration::new());
        let runtime = uuid::Uuid::new_v4();
        let home = PathBuf::from("/synthetic/codex-home");
        let digest = Sha256::digest(home.as_os_str().as_encoded_bytes());
        let prefix = digest[..6].iter().fold(String::new(), |mut text, byte| {
            use std::fmt::Write as _;
            write!(text, "{byte:02x}").expect("string write");
            text
        });
        let session =
            ToolSessionId::parse(format!("codex:{prefix}:{}", uuid::Uuid::new_v4())).unwrap();
        record.tool_home = Some((ToolKind::Codex, home));
        record.integration = vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
            runtime_generation: runtime,
            capabilities: vibe_protocol::PostPromptCapabilities::default(),
            recent: None,
            origins: vec![],
        };
        (record, runtime, session)
    }

    #[test]
    fn origin_and_recent_never_create_current_or_legacy_authority() {
        let db = Database::open_in_memory().unwrap();
        let repository = WorkspaceRepository::new(&db);
        let (record, runtime, session) = post_prompt_record();
        repository.save(&record).unwrap();
        let (id, host) = (record.terminal_id, record.host_generation);
        repository
            .record_origin(id, host, runtime, &session)
            .unwrap();
        repository
            .record_origin(id, host, runtime, &session)
            .unwrap();
        let observation = vibe_protocol::RecentSessionObservation {
            session_id: session.clone(),
            runtime_generation: runtime,
            sequence: 2,
            observed_at_ms: 100,
        };
        assert!(
            repository
                .record_recent(id, host, observation.clone())
                .unwrap()
        );
        assert!(
            !repository
                .record_recent(id, host, observation.clone())
                .unwrap()
        );
        let mut late = observation.clone();
        late.sequence = 1;
        assert!(!repository.record_recent(id, host, late).unwrap());
        let mut wrong = observation.clone();
        wrong.runtime_generation = uuid::Uuid::new_v4();
        assert!(repository.record_recent(id, host, wrong).is_err());
        assert!(
            repository
                .record_recent(id, HostGeneration::new(), observation.clone())
                .is_err()
        );
        assert!(
            repository
                .record_session_association(id, host, Some(&session), &[])
                .is_err()
        );
        let loaded = repository.get(id).unwrap().unwrap();
        assert!(loaded.active_session_id.is_none());
        assert!(loaded.linked_session_id.is_none());
        assert!(loaded.authenticated_session_ids().is_empty());
        match loaded.integration {
            vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
                recent, origins, ..
            } => {
                assert_eq!(recent, Some(observation));
                assert_eq!(origins.len(), 1);
            }
            vibe_protocol::TerminalIntegration::Legacy => panic!("lost route"),
        }
    }

    #[test]
    fn unknown_persisted_route_and_cross_home_provenance_are_rejected() {
        let db = Database::open_in_memory().unwrap();
        let repository = WorkspaceRepository::new(&db);
        let (mut record, runtime, _) = post_prompt_record();
        let other = session("11111111-1111-1111-1111-111111111111");
        repository.save(&record).unwrap();
        assert!(
            repository
                .record_origin(record.terminal_id, record.host_generation, runtime, &other)
                .is_err()
        );
        record.active_session_id = Some(other);
        assert!(repository.save(&record).is_err());
        db.connection().execute("UPDATE settings SET value_json=json_set(value_json,'$.integration.route','future')", []).unwrap();
        assert!(repository.get(record.terminal_id).is_err());
        assert!(repository.list().is_err());
    }

    fn session(native: &str) -> ToolSessionId {
        ToolSessionId::parse(format!("codex:012345abcdef:{native}")).expect("session id")
    }

    fn record(id: TerminalId, generation: HostGeneration) -> WorkspaceTerminalRecord {
        WorkspaceTerminalRecord {
            integration: vibe_protocol::TerminalIntegration::Legacy,
            terminal_id: id,
            host_generation: generation,
            tool: Some(ToolKind::Codex),
            tool_home: None,
            context_session_id: None,
            child_process_id: None,
            child_process_started_at: None,
            linked_session_id: None,
            shell_first: true,
            active_session_id: None,
            associated_session_ids: Vec::new(),
        }
    }

    #[test]
    fn legacy_json_defaults_to_non_shell_first_without_associations() {
        let id = TerminalId::new();
        let generation = HostGeneration::new();
        let raw = format!(
            r#"{{"terminal_id":"{id}","host_generation":"{generation}","tool":"codex","tool_home":null,"context_session_id":null}}"#
        );
        let decoded: WorkspaceTerminalRecord = serde_json::from_str(&raw).expect("legacy record");
        assert!(!decoded.shell_first);
        assert!(decoded.integration.is_legacy());
        assert!(decoded.active_session_id.is_none());
        assert!(decoded.associated_session_ids.is_empty());
        assert!(decoded.authenticated_session_ids().is_empty());
    }

    #[test]
    fn association_updates_preserve_history_and_clear_active_only() {
        let database = Database::open_in_memory().expect("database");
        let repository = WorkspaceRepository::new(&database);
        let id = TerminalId::new();
        let generation = HostGeneration::new();
        repository.save(&record(id, generation)).expect("save");

        let first = session("11111111-1111-1111-1111-111111111111");
        repository
            .record_session_association(id, generation, Some(&first), std::slice::from_ref(&first))
            .expect("first association");
        let stored = repository.get(id).expect("get").expect("record");
        assert_eq!(stored.active_session_id, Some(first.clone()));
        assert_eq!(stored.linked_session_id, Some(first.clone()));
        assert_eq!(stored.associated_session_ids, vec![first.clone()]);

        // The tool exits: active clears, but history and the compatibility projection remain.
        repository
            .record_session_association(id, generation, None, &[])
            .expect("clear active");
        let stored = repository.get(id).expect("get").expect("record");
        assert!(stored.active_session_id.is_none());
        assert_eq!(stored.linked_session_id, Some(first.clone()));
        assert_eq!(stored.associated_session_ids, vec![first.clone()]);

        let second = session("22222222-2222-2222-2222-222222222222");
        repository
            .record_session_association(
                id,
                generation,
                Some(&second),
                std::slice::from_ref(&second),
            )
            .expect("second association");
        let stored = repository.get(id).expect("get").expect("record");
        assert_eq!(stored.active_session_id, Some(second.clone()));
        assert_eq!(stored.linked_session_id, Some(second.clone()));
        assert_eq!(
            stored.associated_session_ids,
            vec![first.clone(), second.clone()]
        );

        // Re-adding an existing association does not duplicate it.
        repository
            .record_session_association(id, generation, Some(&first), std::slice::from_ref(&first))
            .expect("re-associate first");
        let stored = repository.get(id).expect("get").expect("record");
        assert_eq!(
            stored.associated_session_ids,
            vec![first.clone(), second.clone()]
        );
        assert_eq!(stored.active_session_id, Some(first.clone()));
        assert_eq!(stored.linked_session_id, Some(first));

        let stale = HostGeneration::new();
        assert!(
            repository
                .record_session_association(id, stale, None, &[])
                .is_err()
        );
    }

    #[test]
    fn record_snapshot_is_shared_until_any_write_or_rollback() {
        let database = Database::open_in_memory().expect("database");
        let repository = WorkspaceRepository::new(&database);
        repository
            .save(&record(TerminalId::new(), HostGeneration::new()))
            .expect("save");
        let first = repository.snapshot().expect("snapshot");
        assert!(Arc::ptr_eq(&first, &repository.snapshot().expect("reuse")));
        assert_eq!(repository.list().expect("list").len(), 1);

        repository
            .save(&record(TerminalId::new(), HostGeneration::new()))
            .expect("second save");
        assert_eq!(repository.snapshot().expect("after save").len(), 2);

        // Writes that bypass the repository invalidate too.
        database
            .connection()
            .execute(
                "DELETE FROM settings WHERE key LIKE 'workspace.terminal.%'",
                [],
            )
            .expect("raw delete");
        assert!(repository.snapshot().expect("after delete").is_empty());

        // Data read inside a transaction that rolls back must not be reused.
        database.connection().execute_batch("BEGIN").expect("begin");
        repository
            .save(&record(TerminalId::new(), HostGeneration::new()))
            .expect("uncommitted save");
        assert_eq!(repository.snapshot().expect("inside").len(), 1);
        database
            .connection()
            .execute_batch("ROLLBACK")
            .expect("rollback");
        assert!(repository.snapshot().expect("after rollback").is_empty());
    }

    #[test]
    fn record_snapshot_sees_commits_from_another_connection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.sqlite3");
        let reader = Database::open(&path).expect("reader");
        let writer = Database::open(&path).expect("writer");
        let cached = WorkspaceRepository::new(&reader);
        assert!(cached.snapshot().expect("empty").is_empty());
        WorkspaceRepository::new(&writer)
            .save(&record(TerminalId::new(), HostGeneration::new()))
            .expect("external save");
        assert_eq!(cached.snapshot().expect("external commit").len(), 1);
    }
}
