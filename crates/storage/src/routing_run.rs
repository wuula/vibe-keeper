//! Latest owned runtime barrier. No inputs, transcripts, paths or authentication material.
use crate::{Database, StorageError, database::unix_time_millis};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const PREFIX: &str = "model_routing.run_v1.";
const MAX_BYTES: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingRunPhase {
    Launching,
    Idle,
    Unknown,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingRunOutcome {
    Completed,
    Failed,
    Cancelled,
    Rejected,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingRunWriter {
    pub route: Uuid,
    pub config: Uuid,
    pub revision: u64,
    pub model: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingRunTurn {
    pub intent: Uuid,
    pub thread: Uuid,
    pub native_turn: Option<Uuid>,
    pub outcome: Option<RoutingRunOutcome>,
    pub writer: Option<RoutingRunWriter>,
    pub attempts: Vec<RoutingRunWriter>,
    pub completed_responses: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingRun {
    pub version: u32,
    pub home_operation: Uuid,
    pub generation: Uuid,
    pub phase: RoutingRunPhase,
    pub turn: Option<RoutingRunTurn>,
}
impl std::fmt::Debug for RoutingRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoutingRun([REDACTED])")
    }
}

pub struct RoutingRunRepository<'a>(&'a Database);
impl<'a> RoutingRunRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self(database)
    }

    /// Reserves one runtime before spawning. Only an exact confirmed stop can be replaced.
    /// # Errors
    /// Refuses old/unknown runtimes, corrupt records, capacity, races and database failures.
    pub fn launch(&self, home: Uuid, parent: Option<Uuid>) -> Result<RoutingRun, StorageError> {
        let record = RoutingRun {
            version: 1,
            home_operation: home,
            generation: Uuid::new_v4(),
            phase: RoutingRunPhase::Launching,
            turn: None,
        };
        let text = encode(&record)?;
        if let Some((old, raw)) = self.read(home)? {
            if old.phase != RoutingRunPhase::Stopped || parent != Some(old.generation) {
                return Err(StorageError::InvalidReceipt);
            }
            self.replace_raw(home, &raw, &text)?;
        } else {
            if parent.is_some() {
                return Err(StorageError::InvalidReceipt);
            }
            let changed = self.0.connection().execute(
                "INSERT INTO settings(key,value_json,revision,updated_at_ms)
                 SELECT ?1,?2,0,?3 WHERE (SELECT count(*) FROM settings WHERE key LIKE 'model_routing.run_v1.%') < 1024
                 ON CONFLICT(key) DO NOTHING",
                params![key(home), text, unix_time_millis()?],
            )?;
            if changed != 1 {
                return Err(StorageError::InvalidReceipt);
            }
        }
        Ok(record)
    }

    /// # Errors
    /// Only the current launching generation may become ready for user input.
    pub fn activate(&self, expected: &RoutingRun) -> Result<RoutingRun, StorageError> {
        if expected.phase != RoutingRunPhase::Launching {
            return Err(StorageError::InvalidReceipt);
        }
        let mut next = expected.clone();
        next.phase = RoutingRunPhase::Idle;
        self.replace(expected, &next)?;
        Ok(next)
    }

    /// # Errors
    /// Writes unknown before native turn/start; overlap and stale generations fail closed.
    pub fn begin_turn(
        &self,
        expected: &RoutingRun,
        thread: Uuid,
    ) -> Result<RoutingRun, StorageError> {
        if expected.phase != RoutingRunPhase::Idle || thread.is_nil() {
            return Err(StorageError::InvalidReceipt);
        }
        let mut next = expected.clone();
        next.phase = RoutingRunPhase::Unknown;
        next.turn = Some(RoutingRunTurn {
            intent: Uuid::new_v4(),
            thread,
            native_turn: None,
            outcome: None,
            writer: None,
            attempts: Vec::new(),
            completed_responses: 0,
        });
        self.replace(expected, &next)?;
        Ok(next)
    }

    /// # Errors
    /// The exact pending intent and thread must match a bounded terminal native receipt.
    pub fn finish(
        &self,
        expected: &RoutingRun,
        turn: RoutingRunTurn,
    ) -> Result<RoutingRun, StorageError> {
        let pending = expected.turn.as_ref().ok_or(StorageError::InvalidReceipt)?;
        if expected.phase != RoutingRunPhase::Unknown
            || turn.intent != pending.intent
            || turn.thread != pending.thread
            || turn.outcome.is_none()
        {
            return Err(StorageError::InvalidReceipt);
        }
        let mut next = expected.clone();
        next.phase = RoutingRunPhase::Idle;
        next.turn = Some(turn);
        self.replace(expected, &next)?;
        Ok(next)
    }

    /// # Errors
    /// Only an idle generation can be marked stopped after its child was awaited.
    pub fn stop(&self, expected: &RoutingRun) -> Result<RoutingRun, StorageError> {
        if expected.phase != RoutingRunPhase::Idle {
            return Err(StorageError::InvalidReceipt);
        }
        let mut next = expected.clone();
        next.phase = RoutingRunPhase::Stopped;
        self.replace(expected, &next)?;
        Ok(next)
    }

    /// Reads metadata without granting process ownership or permission to replay inputs.
    /// # Errors
    /// Invalid, unknown-version and oversized data are rejected.
    pub fn get(&self, home: Uuid) -> Result<Option<RoutingRun>, StorageError> {
        Ok(self.read(home)?.map(|(record, _)| record))
    }

    fn replace(&self, expected: &RoutingRun, next: &RoutingRun) -> Result<(), StorageError> {
        let raw = encode(expected)?;
        let next = encode(next)?;
        self.replace_raw(expected.home_operation, &raw, &next)
    }
    fn replace_raw(&self, home: Uuid, expected: &str, next: &str) -> Result<(), StorageError> {
        let changed = self.0.connection().execute(
            "UPDATE settings SET value_json=?1,revision=revision+1,updated_at_ms=?2 WHERE key=?3 AND value_json=?4",
            params![next, unix_time_millis()?, key(home), expected],
        )?;
        if changed != 1 {
            return Err(StorageError::InvalidReceipt);
        }
        Ok(())
    }
    fn read(&self, home: Uuid) -> Result<Option<(RoutingRun, String)>, StorageError> {
        let raw: Option<String> = self
            .0
            .connection()
            .query_row(
                "SELECT substr(value_json,1,8193) FROM settings WHERE key=?1",
                [key(home)],
                |row| row.get(0),
            )
            .optional()?;
        raw.map(|raw| {
            if raw.len() > MAX_BYTES {
                return Err(StorageError::InvalidReceipt);
            }
            let record: RoutingRun =
                serde_json::from_str(&raw).map_err(|_| StorageError::InvalidReceipt)?;
            validate(&record)?;
            if record.home_operation != home {
                return Err(StorageError::InvalidReceipt);
            }
            Ok((record, raw))
        })
        .transpose()
    }
}
fn key(home: Uuid) -> String {
    format!("{PREFIX}{home}")
}
fn encode(record: &RoutingRun) -> Result<String, StorageError> {
    validate(record)?;
    let raw = serde_json::to_string(record).map_err(|_| StorageError::InvalidReceipt)?;
    if raw.len() > MAX_BYTES {
        return Err(StorageError::InvalidReceipt);
    }
    Ok(raw)
}
fn valid_writer(writer: &RoutingRunWriter) -> bool {
    !writer.route.is_nil()
        && !writer.config.is_nil()
        && !writer.model.trim().is_empty()
        && writer.model.len() <= 160
        && !writer.model.chars().any(char::is_control)
}
fn validate(record: &RoutingRun) -> Result<(), StorageError> {
    let valid = match (&record.phase, &record.turn) {
        (RoutingRunPhase::Launching | RoutingRunPhase::Idle | RoutingRunPhase::Stopped, None) => {
            true
        }
        (RoutingRunPhase::Launching, Some(_)) | (RoutingRunPhase::Unknown, None) => false,
        (phase, Some(turn)) => {
            let base = !turn.intent.is_nil()
                && !turn.thread.is_nil()
                && turn.native_turn.is_none_or(|id| !id.is_nil())
                && turn.attempts.len() <= 8
                && turn.attempts.iter().all(valid_writer)
                && (turn.completed_responses == 0 || turn.writer.is_some())
                && turn
                    .writer
                    .as_ref()
                    .is_none_or(|writer| valid_writer(writer) && turn.attempts.contains(writer));
            base && if *phase == RoutingRunPhase::Unknown {
                turn.native_turn.is_none()
                    && turn.outcome.is_none()
                    && turn.writer.is_none()
                    && turn.attempts.is_empty()
                    && turn.completed_responses == 0
            } else {
                match turn.outcome {
                    None => false,
                    Some(RoutingRunOutcome::Rejected) => {
                        turn.native_turn.is_none()
                            && turn.writer.is_none()
                            && turn.attempts.is_empty()
                            && turn.completed_responses == 0
                    }
                    Some(RoutingRunOutcome::Completed) => {
                        turn.native_turn.is_some()
                            && turn.writer.is_some()
                            && turn.completed_responses > 0
                    }
                    Some(RoutingRunOutcome::Failed | RoutingRunOutcome::Cancelled) => {
                        turn.native_turn.is_some()
                    }
                }
            }
        }
    };
    if record.version != 1 || record.home_operation.is_nil() || record.generation.is_nil() || !valid
    {
        return Err(StorageError::InvalidReceipt);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
