//! Internal stopped-session metadata. No transcript, credentials, paths or replay witnesses.
use crate::{Database, StorageError, database::unix_time_millis};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const PREFIX: &str = "model_routing.stopped_v1.";
const MAX_BYTES: usize = 32 * 1024;
const MAX_RECORDS: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingCheckpointPhase {
    Ready,
    Claimed,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingCheckpointThread {
    pub thread: Uuid,
    pub route: Uuid,
    pub config: Uuid,
    pub revision: u64,
    pub model: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingCheckpoint {
    pub version: u32,
    pub home_operation: Uuid,
    pub generation: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_generation: Option<Uuid>,
    pub phase: RoutingCheckpointPhase,
    pub home_digest: [u8; 32],
    pub context_digest: [u8; 32],
    pub catalog_digest: [u8; 32],
    pub threads: Vec<RoutingCheckpointThread>,
}
impl std::fmt::Debug for RoutingCheckpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoutingCheckpoint([REDACTED])")
    }
}

pub struct RoutingCheckpointRepository<'a>(&'a Database);
impl<'a> RoutingCheckpointRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self(database)
    }

    /// Publishes only a confirmed stop. Replacing a claim requires its exact generation.
    /// # Errors
    /// Rejects invalid/oversized data, duplicate publication, stale claims and storage failures.
    pub fn publish(
        &self,
        record: &RoutingCheckpoint,
        expected_claim: Option<Uuid>,
    ) -> Result<(), StorageError> {
        validate(record)?;
        if record.phase != RoutingCheckpointPhase::Ready {
            return Err(StorageError::InvalidReceipt);
        }
        let text = serde_json::to_string(record).map_err(|_| StorageError::InvalidReceipt)?;
        if text.len() > MAX_BYTES {
            return Err(StorageError::InvalidReceipt);
        }
        let key = key(record.home_operation);
        let changed = if let Some((old, raw)) = self.read(record.home_operation)? {
            if old.phase != RoutingCheckpointPhase::Claimed
                || expected_claim != Some(old.generation)
                || record.generation == old.generation
            {
                return Err(StorageError::InvalidReceipt);
            }
            self.0.connection().execute(
                "UPDATE settings SET value_json=?1,revision=revision+1,updated_at_ms=?2 WHERE key=?3 AND value_json=?4",
                params![text, unix_time_millis()?, key, raw],
            )?
        } else {
            if expected_claim.is_some() {
                return Err(StorageError::InvalidReceipt);
            }
            self.0.connection().execute(
                "INSERT INTO settings(key,value_json,revision,updated_at_ms)
                 SELECT ?1,?2,0,?3 WHERE (SELECT count(*) FROM settings WHERE key LIKE 'model_routing.stopped_v1.%') < ?4
                 ON CONFLICT(key) DO NOTHING",
                params![key, text, unix_time_millis()?, MAX_RECORDS],
            )?
        };
        if changed != 1 {
            return Err(StorageError::InvalidReceipt);
        }
        Ok(())
    }

    /// Reads bounded metadata without granting recovery or changing a claim.
    /// # Errors
    /// Rejects corrupt, unknown-version and oversized records.
    pub fn get(&self, operation: Uuid) -> Result<Option<RoutingCheckpoint>, StorageError> {
        Ok(self.read(operation)?.map(|(record, _)| record))
    }

    /// Claims once, durably, before any native spawn. Claimed is never automatically reset.
    /// # Errors
    /// Rejects missing/consumed records, stale generations, races and database failures.
    pub fn claim(
        &self,
        operation: Uuid,
        generation: Uuid,
    ) -> Result<RoutingCheckpoint, StorageError> {
        let (mut record, raw) = self.read(operation)?.ok_or(StorageError::InvalidReceipt)?;
        if record.phase != RoutingCheckpointPhase::Ready || record.generation != generation {
            return Err(StorageError::InvalidReceipt);
        }
        record.phase = RoutingCheckpointPhase::Claimed;
        let text = serde_json::to_string(&record).map_err(|_| StorageError::InvalidReceipt)?;
        let changed = self.0.connection().execute(
            "UPDATE settings SET value_json=?1,revision=revision+1,updated_at_ms=?2 WHERE key=?3 AND value_json=?4",
            params![text, unix_time_millis()?, key(operation), raw],
        )?;
        if changed != 1 {
            return Err(StorageError::InvalidReceipt);
        }
        Ok(record)
    }

    fn read(&self, operation: Uuid) -> Result<Option<(RoutingCheckpoint, String)>, StorageError> {
        let raw: Option<String> = self
            .0
            .connection()
            .query_row(
                "SELECT substr(value_json,1,32769) FROM settings WHERE key=?1",
                [key(operation)],
                |row| row.get(0),
            )
            .optional()?;
        raw.map(|raw| {
            if raw.len() > MAX_BYTES {
                return Err(StorageError::InvalidReceipt);
            }
            let record: RoutingCheckpoint =
                serde_json::from_str(&raw).map_err(|_| StorageError::InvalidReceipt)?;
            validate(&record)?;
            if record.home_operation != operation {
                return Err(StorageError::InvalidReceipt);
            }
            Ok((record, raw))
        })
        .transpose()
    }
}
fn key(operation: Uuid) -> String {
    format!("{PREFIX}{operation}")
}
fn validate(record: &RoutingCheckpoint) -> Result<(), StorageError> {
    let mut ids = std::collections::HashSet::new();
    if record.version != 1
        || record.home_operation.is_nil()
        || record.generation.is_nil()
        || record.runtime_generation.is_some_and(|id| id.is_nil())
        || record.threads.is_empty()
        || record.threads.len() > 32
        || record.threads.iter().any(|thread| {
            thread.thread.is_nil()
                || thread.route.is_nil()
                || thread.config.is_nil()
                || thread.model.trim().is_empty()
                || thread.model.len() > 160
                || thread.model.chars().any(char::is_control)
                || !ids.insert(thread.thread)
        })
    {
        return Err(StorageError::InvalidReceipt);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
