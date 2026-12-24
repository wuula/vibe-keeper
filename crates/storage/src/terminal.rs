use std::str::FromStr;

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use vibe_protocol::{HostGeneration, Revision, TerminalId};

use crate::{Database, StorageError, database::unix_time_millis};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalBackend {
    ManagedHost,
    LegacyTmux,
}

impl TerminalBackend {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ManagedHost => "managed_host",
            Self::LegacyTmux => "legacy_tmux",
        }
    }

    fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "managed_host" => Ok(Self::ManagedHost),
            "legacy_tmux" => Ok(Self::LegacyTmux),
            _ => Err(StorageError::InvalidEnum),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalState {
    Creating,
    Running,
    Ended,
    Unknown,
}

impl TerminalState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Running => "running",
            Self::Ended => "ended",
            Self::Unknown => "unknown",
        }
    }

    fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "creating" => Ok(Self::Creating),
            "running" => Ok(Self::Running),
            "ended" => Ok(Self::Ended),
            "unknown" => Ok(Self::Unknown),
            _ => Err(StorageError::InvalidEnum),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTerminal {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub backend: TerminalBackend,
    pub endpoint: String,
    pub process_id: Option<u32>,
    pub process_started_at: Option<u64>,
    pub display_name: String,
    pub working_directory: String,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRecord {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub backend: TerminalBackend,
    pub state: TerminalState,
    pub revision: Revision,
    pub endpoint: String,
    pub process_id: Option<u32>,
    pub process_started_at: Option<u64>,
    pub output_sequence: u64,
    pub input_sequence: u64,
    pub display_name: String,
    pub working_directory: String,
    pub command: String,
}

#[derive(Debug, Clone, Copy)]
pub struct TerminalRepository<'database> {
    database: &'database Database,
}

impl<'database> TerminalRepository<'database> {
    #[must_use]
    pub const fn new(database: &'database Database) -> Self {
        Self { database }
    }

    /// Atomically creates a logical terminal and its first host generation.
    ///
    /// # Errors
    ///
    /// Returns an error if either insert fails. The transaction guarantees that neither record
    /// remains when host creation fails.
    pub fn create_with_host(&self, terminal: &NewTerminal) -> Result<TerminalRecord, StorageError> {
        if terminal.process_id.is_some() != terminal.process_started_at.is_some() {
            return Err(StorageError::InvalidIdentity);
        }
        let now = unix_time_millis()?;
        let transaction =
            Transaction::new_unchecked(self.database.connection(), TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO terminals (
                 terminal_id, backend, state, revision, created_at_ms, updated_at_ms,
                 display_name, working_directory, command
             ) VALUES (?1, ?2, ?3, 0, ?4, ?4, ?5, ?6, ?7)",
            params![
                terminal.terminal_id.to_string(),
                terminal.backend.as_str(),
                TerminalState::Creating.as_str(),
                now,
                terminal.display_name,
                terminal.working_directory,
                terminal.command,
            ],
        )?;
        transaction.execute(
            "INSERT INTO terminal_hosts (
                 host_generation, terminal_id, endpoint, process_id, process_started_at,
                 output_sequence, input_sequence, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, ?6)",
            params![
                terminal.host_generation.to_string(),
                terminal.terminal_id.to_string(),
                terminal.endpoint,
                terminal.process_id,
                terminal.process_started_at.map(|value| value.to_string()),
                now,
            ],
        )?;
        transaction.commit()?;
        Ok(TerminalRecord {
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
            backend: terminal.backend,
            state: TerminalState::Creating,
            revision: Revision::INITIAL,
            endpoint: terminal.endpoint.clone(),
            process_id: terminal.process_id,
            process_started_at: terminal.process_started_at,
            output_sequence: 0,
            input_sequence: 0,
            display_name: terminal.display_name.clone(),
            working_directory: terminal.working_directory.clone(),
            command: terminal.command.clone(),
        })
    }

    /// ADR0524: removes managed terminals that ended before `ended_before_ms`, plus the oldest
    /// ended ones beyond the newest `keep_ended`, together with their workspace metadata (Host
    /// rows cascade). Running/unknown/creating terminals, legacy tmux terminals, terminals with
    /// Codex private-runtime provenance and unreadable metadata are always kept.
    ///
    /// # Errors
    ///
    /// Returns a database error; the transaction then removes nothing.
    pub fn prune_ended(
        &self,
        ended_before_ms: i64,
        keep_ended: usize,
    ) -> Result<usize, StorageError> {
        let transaction =
            Transaction::new_unchecked(self.database.connection(), TransactionBehavior::Immediate)?;
        let candidates = {
            let mut statement = transaction.prepare(
                "SELECT t.terminal_id, t.updated_at_ms, s.value_json
                 FROM terminals t
                 LEFT JOIN settings s ON s.key = 'workspace.terminal.' || t.terminal_id
                 WHERE t.state = 'ended' AND t.backend = 'managed_host'
                 ORDER BY t.updated_at_ms DESC, t.terminal_id DESC",
            )?;
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        let removable = candidates.into_iter().filter(|(_, _, metadata)| {
            metadata.as_deref().is_none_or(|raw| {
                serde_json::from_str::<crate::WorkspaceTerminalRecord>(raw).is_ok_and(|record| {
                    matches!(
                        record.integration,
                        vibe_protocol::TerminalIntegration::Legacy
                    )
                })
            })
        });
        let mut removed = 0;
        for (rank, (terminal_id, ended_at_ms, _)) in removable.enumerate() {
            if rank < keep_ended && ended_at_ms >= ended_before_ms {
                continue;
            }
            transaction.execute(
                "DELETE FROM settings WHERE key = ?1",
                [format!("workspace.terminal.{terminal_id}")],
            )?;
            removed += transaction.execute(
                "DELETE FROM terminals WHERE terminal_id = ?1",
                [&terminal_id],
            )?;
        }
        transaction.commit()?;
        Ok(removed)
    }

    /// Loads a terminal and its newest host generation.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when no terminal exists, or a validation/database error
    /// when persisted data violates the repository contract.
    pub fn get(&self, terminal_id: TerminalId) -> Result<TerminalRecord, StorageError> {
        type StoredTerminal = (
            String,
            String,
            String,
            i64,
            String,
            String,
            Option<u32>,
            Option<String>,
            i64,
            i64,
            String,
            String,
            String,
        );
        let stored: Option<StoredTerminal> = self
            .database
            .connection()
            .query_row(
                "SELECT t.terminal_id, t.backend, t.state, t.revision,
                        h.host_generation, h.endpoint, h.process_id,
                        h.process_started_at, h.output_sequence, h.input_sequence,
                        t.display_name, t.working_directory, t.command
                 FROM terminals t
                 JOIN terminal_hosts h ON h.terminal_id = t.terminal_id
                 WHERE t.terminal_id = ?1
                 ORDER BY h.created_at_ms DESC, h.rowid DESC
                 LIMIT 1",
                [terminal_id.to_string()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                        row.get(12)?,
                    ))
                },
            )
            .optional()?;
        let (
            terminal,
            backend,
            state,
            revision,
            host,
            endpoint,
            process_id,
            process_started_at,
            output_sequence,
            input_sequence,
            display_name,
            working_directory,
            command,
        ) = stored.ok_or(StorageError::NotFound)?;
        Ok(TerminalRecord {
            terminal_id: TerminalId::from_str(&terminal)
                .map_err(|_| StorageError::InvalidIdentity)?,
            host_generation: HostGeneration::from_str(&host)
                .map_err(|_| StorageError::InvalidIdentity)?,
            backend: TerminalBackend::parse(&backend)?,
            state: TerminalState::parse(&state)?,
            revision: Revision::new(
                u64::try_from(revision).map_err(|_| StorageError::RevisionOverflow)?,
            ),
            endpoint,
            process_id,
            process_started_at: process_started_at
                .map(|value| value.parse().map_err(|_| StorageError::InvalidIdentity))
                .transpose()?,
            output_sequence: u64::try_from(output_sequence)
                .map_err(|_| StorageError::InvalidIdentity)?,
            input_sequence: u64::try_from(input_sequence)
                .map_err(|_| StorageError::InvalidIdentity)?,
            display_name,
            working_directory,
            command,
        })
    }

    /// Lists the newest generation for every logical terminal in stable creation order.
    ///
    /// # Errors
    ///
    /// Returns a database or persisted-data validation error.
    pub fn list(&self) -> Result<Vec<TerminalRecord>, StorageError> {
        let mut statement = self.database.connection().prepare(
            "SELECT t.terminal_id
             FROM terminals t
             ORDER BY t.created_at_ms ASC, t.terminal_id ASC",
        )?;
        let terminal_ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        terminal_ids
            .into_iter()
            .map(|terminal_id| {
                TerminalId::from_str(&terminal_id)
                    .map_err(|_| StorageError::InvalidIdentity)
                    .and_then(|terminal_id| self.get(terminal_id))
            })
            .collect()
    }

    /// Records the exact Host process identity after the ready handshake.
    ///
    /// Repeating the same identity is idempotent. A different PID or start token is rejected so a
    /// stale launcher cannot overwrite a newer Host generation's runtime identity.
    ///
    /// # Errors
    ///
    /// Returns not-found, invalid-identity, or `SQLite` errors without changing another generation.
    pub fn record_host_identity(
        &self,
        terminal_id: TerminalId,
        host_generation: HostGeneration,
        process_id: u32,
        process_started_at: u64,
    ) -> Result<(), StorageError> {
        if process_id == 0 || process_started_at == 0 {
            return Err(StorageError::InvalidIdentity);
        }
        let changed = self.database.connection().execute(
            "UPDATE terminal_hosts
             SET process_id = ?1, process_started_at = ?2
             WHERE terminal_id = ?3 AND host_generation = ?4
               AND ((process_id IS NULL AND process_started_at IS NULL)
                    OR (process_id = ?1
                        AND (process_started_at IS NULL OR process_started_at = ?2)))",
            params![
                process_id,
                process_started_at.to_string(),
                terminal_id.to_string(),
                host_generation.to_string(),
            ],
        )?;
        if changed == 1 {
            return Ok(());
        }
        let exists: bool = self.database.connection().query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM terminal_hosts
                 WHERE terminal_id = ?1 AND host_generation = ?2
             )",
            params![terminal_id.to_string(), host_generation.to_string()],
            |row| row.get(0),
        )?;
        if exists {
            Err(StorageError::InvalidIdentity)
        } else {
            Err(StorageError::NotFound)
        }
    }

    /// Advances the last output sequence confirmed by the Service.
    ///
    /// # Errors
    ///
    /// Rejects sequence regression, a missing generation, overflow, or `SQLite` errors.
    pub fn acknowledge_output(
        &self,
        terminal_id: TerminalId,
        host_generation: HostGeneration,
        sequence: u64,
    ) -> Result<(), StorageError> {
        let sequence = i64::try_from(sequence).map_err(|_| StorageError::RevisionOverflow)?;
        let current: Option<i64> = self
            .database
            .connection()
            .query_row(
                "SELECT output_sequence FROM terminal_hosts
                 WHERE terminal_id = ?1 AND host_generation = ?2",
                params![terminal_id.to_string(), host_generation.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let current = current.ok_or(StorageError::NotFound)?;
        if sequence < current {
            return Err(StorageError::StaleRevision);
        }
        self.database.connection().execute(
            "UPDATE terminal_hosts SET output_sequence = ?1
             WHERE terminal_id = ?2 AND host_generation = ?3",
            params![
                sequence,
                terminal_id.to_string(),
                host_generation.to_string()
            ],
        )?;
        Ok(())
    }

    /// Merges a reader acknowledgement without regressing another reader's progress.
    ///
    /// # Errors
    /// Rejects missing generations, sequence overflow, and database failures.
    pub fn merge_output_acknowledgement(
        &self,
        terminal_id: TerminalId,
        host_generation: HostGeneration,
        sequence: u64,
    ) -> Result<(), StorageError> {
        let sequence = i64::try_from(sequence).map_err(|_| StorageError::RevisionOverflow)?;
        let updated = self.database.connection().execute(
            "UPDATE terminal_hosts SET output_sequence = MAX(output_sequence, ?1)
             WHERE terminal_id = ?2 AND host_generation = ?3",
            params![
                sequence,
                terminal_id.to_string(),
                host_generation.to_string()
            ],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    /// Advances the next Host input sequence after an acknowledged input stage.
    ///
    /// # Errors
    ///
    /// Rejects stale sequences, overflow, missing generations, or database errors.
    pub fn advance_input_sequence(
        &self,
        terminal_id: TerminalId,
        host_generation: HostGeneration,
        expected: u64,
    ) -> Result<u64, StorageError> {
        let next = expected
            .checked_add(1)
            .ok_or(StorageError::RevisionOverflow)?;
        let expected = i64::try_from(expected).map_err(|_| StorageError::RevisionOverflow)?;
        let next_stored = i64::try_from(next).map_err(|_| StorageError::RevisionOverflow)?;
        let changed = self.database.connection().execute(
            "UPDATE terminal_hosts SET input_sequence = ?1
             WHERE terminal_id = ?2 AND host_generation = ?3 AND input_sequence = ?4",
            params![
                next_stored,
                terminal_id.to_string(),
                host_generation.to_string(),
                expected,
            ],
        )?;
        if changed == 1 {
            return Ok(next);
        }
        let exists: bool = self.database.connection().query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM terminal_hosts
                 WHERE terminal_id = ?1 AND host_generation = ?2
             )",
            params![terminal_id.to_string(), host_generation.to_string()],
            |row| row.get(0),
        )?;
        if exists {
            Err(StorageError::StaleRevision)
        } else {
            Err(StorageError::NotFound)
        }
    }

    /// Changes state only when the caller's revision is current.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::StaleRevision`] for an existing record with a different revision,
    /// [`StorageError::NotFound`] for a missing record, and [`StorageError::RevisionOverflow`] when
    /// the next revision cannot be represented by `SQLite`.
    pub fn update_state(
        &self,
        terminal_id: TerminalId,
        expected_revision: Revision,
        state: TerminalState,
    ) -> Result<Revision, StorageError> {
        let next_revision = expected_revision
            .checked_next()
            .ok_or(StorageError::RevisionOverflow)?;
        let expected =
            i64::try_from(expected_revision.get()).map_err(|_| StorageError::RevisionOverflow)?;
        let next =
            i64::try_from(next_revision.get()).map_err(|_| StorageError::RevisionOverflow)?;
        let changed = self.database.connection().execute(
            "UPDATE terminals
             SET state = ?1, revision = ?2, updated_at_ms = ?3
             WHERE terminal_id = ?4 AND revision = ?5",
            params![
                state.as_str(),
                next,
                unix_time_millis()?,
                terminal_id.to_string(),
                expected,
            ],
        )?;
        if changed == 1 {
            return Ok(next_revision);
        }
        let exists: bool = self.database.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM terminals WHERE terminal_id = ?1)",
            [terminal_id.to_string()],
            |row| row.get(0),
        )?;
        if exists {
            Err(StorageError::StaleRevision)
        } else {
            Err(StorageError::NotFound)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(endpoint: &str) -> NewTerminal {
        NewTerminal {
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
            backend: TerminalBackend::ManagedHost,
            endpoint: endpoint.to_owned(),
            process_id: Some(4242),
            process_started_at: Some(9001),
            display_name: "Test terminal".to_owned(),
            working_directory: "/workspace".to_owned(),
            command: "shell".to_owned(),
        }
    }

    #[test]
    fn terminal_and_host_creation_is_atomic() {
        let database = Database::open_in_memory().expect("database");
        let repository = TerminalRepository::new(&database);
        let invalid = fixture("");

        assert!(repository.create_with_host(&invalid).is_err());
        assert!(matches!(
            repository.get(invalid.terminal_id),
            Err(StorageError::NotFound)
        ));
        let terminal_count: u32 = database
            .connection()
            .query_row("SELECT count(*) FROM terminals", [], |row| row.get(0))
            .expect("terminal count");
        assert_eq!(terminal_count, 0);
    }

    #[test]
    fn terminal_round_trips_and_stale_revisions_are_rejected() {
        let database = Database::open_in_memory().expect("database");
        let repository = TerminalRepository::new(&database);
        let new_terminal = fixture("local-endpoint");
        let created = repository
            .create_with_host(&new_terminal)
            .expect("create terminal");
        assert_eq!(created, repository.get(created.terminal_id).expect("get"));

        repository
            .record_host_identity(created.terminal_id, created.host_generation, 4242, 9001)
            .expect("same host identity is idempotent");
        repository
            .acknowledge_output(created.terminal_id, created.host_generation, 12)
            .expect("advance output sequence");
        assert_eq!(
            repository
                .get(created.terminal_id)
                .expect("record with output acknowledgement")
                .output_sequence,
            12
        );
        assert!(matches!(
            repository.acknowledge_output(created.terminal_id, created.host_generation, 11),
            Err(StorageError::StaleRevision)
        ));

        repository
            .merge_output_acknowledgement(created.terminal_id, created.host_generation, 7)
            .expect("slow reader does not regress ACK");
        assert_eq!(
            repository
                .get(created.terminal_id)
                .expect("record")
                .output_sequence,
            12
        );
        repository
            .merge_output_acknowledgement(created.terminal_id, created.host_generation, 20)
            .expect("fast reader advances ACK");
        assert_eq!(
            repository
                .get(created.terminal_id)
                .expect("record")
                .output_sequence,
            20
        );
        assert!(matches!(
            repository.merge_output_acknowledgement(created.terminal_id, HostGeneration::new(), 21),
            Err(StorageError::NotFound)
        ));

        let revision = repository
            .update_state(
                created.terminal_id,
                Revision::INITIAL,
                TerminalState::Running,
            )
            .expect("update state");
        assert_eq!(revision, Revision::new(1));
        assert!(matches!(
            repository.update_state(created.terminal_id, Revision::INITIAL, TerminalState::Ended),
            Err(StorageError::StaleRevision)
        ));

        let loaded = repository.get(created.terminal_id).expect("updated record");
        assert_eq!(loaded.state, TerminalState::Running);
        assert_eq!(loaded.revision, Revision::new(1));
        assert_eq!(loaded.display_name, "Test terminal");
        assert_eq!(repository.list().expect("list terminals"), vec![loaded]);
    }

    #[test]
    fn input_sequence_advances_once_for_the_exact_generation() {
        let database = Database::open_in_memory().expect("database");
        let repository = TerminalRepository::new(&database);
        let terminal = repository
            .create_with_host(&fixture("local-endpoint"))
            .expect("create terminal");
        assert_eq!(
            repository
                .advance_input_sequence(terminal.terminal_id, terminal.host_generation, 0)
                .expect("advance input"),
            1
        );
        assert!(matches!(
            repository.advance_input_sequence(terminal.terminal_id, terminal.host_generation, 0),
            Err(StorageError::StaleRevision)
        ));
    }

    #[derive(Clone, Copy)]
    enum Metadata {
        None,
        Legacy,
        Provenance,
        Unreadable,
    }

    const DAY_MS: i64 = 86_400_000;
    const NOW_MS: i64 = 100 * DAY_MS;

    fn add_aged(
        database: &Database,
        backend: TerminalBackend,
        state: TerminalState,
        age_days: i64,
        metadata: Metadata,
    ) -> TerminalId {
        use vibe_protocol::TerminalIntegration;
        let mut terminal = fixture("endpoint");
        terminal.backend = backend;
        TerminalRepository::new(database)
            .create_with_host(&terminal)
            .expect("create");
        database
            .connection()
            .execute(
                "UPDATE terminals SET state=?1, updated_at_ms=?2 WHERE terminal_id=?3",
                params![
                    state.as_str(),
                    NOW_MS - age_days * DAY_MS,
                    terminal.terminal_id.to_string()
                ],
            )
            .expect("age");
        let record = |integration| crate::WorkspaceTerminalRecord {
            integration,
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
            tool: None,
            tool_home: None,
            context_session_id: None,
            child_process_id: None,
            child_process_started_at: None,
            linked_session_id: None,
            shell_first: true,
            active_session_id: None,
            associated_session_ids: Vec::new(),
        };
        let raw = match metadata {
            Metadata::None => return terminal.terminal_id,
            Metadata::Legacy => serde_json::to_string(&record(TerminalIntegration::Legacy)),
            Metadata::Provenance => {
                serde_json::to_string(&record(TerminalIntegration::CodexPostPromptV1 {
                    runtime_generation: uuid::Uuid::new_v4(),
                    capabilities: vibe_protocol::PostPromptCapabilities::default(),
                    recent: None,
                    origins: vec![],
                }))
            }
            Metadata::Unreadable => Ok(r#"{"integration":{"route":"future"}}"#.to_owned()),
        }
        .expect("metadata json");
        database
            .connection()
            .execute(
                "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES(?1,?2,0,0)",
                params![format!("workspace.terminal.{}", terminal.terminal_id), raw],
            )
            .expect("metadata");
        terminal.terminal_id
    }

    #[test]
    fn prune_ended_keeps_live_legacy_provenance_and_unreadable_terminals() {
        let database = Database::open_in_memory().expect("database");
        let repository = TerminalRepository::new(&database);
        let (day, now) = (DAY_MS, NOW_MS);
        let add = |backend, state, age_days, metadata| {
            add_aged(&database, backend, state, age_days, metadata)
        };
        let managed = TerminalBackend::ManagedHost;
        let old_plain = add(managed, TerminalState::Ended, 31, Metadata::None);
        let old_with_record = add(managed, TerminalState::Ended, 40, Metadata::Legacy);
        let recent = add(managed, TerminalState::Ended, 29, Metadata::Legacy);
        let running = add(managed, TerminalState::Running, 90, Metadata::Legacy);
        let unknown = add(managed, TerminalState::Unknown, 90, Metadata::None);
        let tmux = add(
            TerminalBackend::LegacyTmux,
            TerminalState::Ended,
            90,
            Metadata::None,
        );
        let unreadable = add(managed, TerminalState::Ended, 90, Metadata::Unreadable);
        let provenance = add(managed, TerminalState::Ended, 90, Metadata::Provenance);
        let exists = |id: TerminalId| repository.get(id).is_ok();

        assert_eq!(
            repository.prune_ended(now - 30 * day, 1000).expect("prune"),
            2
        );
        assert!(!exists(old_plain) && !exists(old_with_record));
        for id in [recent, running, unknown, tmux, unreadable, provenance] {
            assert!(exists(id));
        }
        let leftovers: i64 = database
            .connection()
            .query_row(
                "SELECT (SELECT count(*) FROM terminal_hosts WHERE terminal_id IN (?1,?2))
                      + (SELECT count(*) FROM settings WHERE key IN (?3,?4))",
                params![
                    old_plain.to_string(),
                    old_with_record.to_string(),
                    format!("workspace.terminal.{old_plain}"),
                    format!("workspace.terminal.{old_with_record}"),
                ],
                |row| row.get(0),
            )
            .expect("leftovers");
        assert_eq!(leftovers, 0);
        let records: i64 = database
            .connection()
            .query_row(
                "SELECT count(*) FROM settings WHERE key LIKE 'workspace.terminal.%'",
                [],
                |row| row.get(0),
            )
            .expect("records");
        assert_eq!(records, 4, "kept terminals keep their metadata");

        // The count cap removes the oldest removable ended terminals first.
        let newer = add(managed, TerminalState::Ended, 1, Metadata::None);
        assert_eq!(repository.prune_ended(now - 30 * day, 1).expect("cap"), 1);
        assert!(exists(newer) && !exists(recent));
        assert!(exists(provenance) && exists(unreadable));
    }
}
