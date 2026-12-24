use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use vibe_core::{attention::AttentionObservation, completion::CompletionTracker};
use vibe_storage::{CompletionRepository, Database};

use super::{ConversationListResult, ServiceState};

/// ADR0523: an acknowledged session absent this long from an available source is forgotten.
const FORGET_AFTER: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub(super) struct CompletionRuntime {
    tracker: CompletionTracker,
    /// Tracker revision last persisted; `None` until the first save.
    saved: Option<u64>,
    /// When each remembered session was first seen missing from its available source.
    absent_since: HashMap<String, Instant>,
}

impl CompletionRuntime {
    pub fn load(database: &Database) -> Self {
        let raw = CompletionRepository::new(database).load().ok().flatten();
        let tracker = raw
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .and_then(CompletionTracker::restore);
        match tracker {
            Some(tracker) => Self {
                tracker,
                // A normalized restore has revision 1 and is rewritten on the next poll.
                saved: Some(0),
                absent_since: HashMap::new(),
            },
            // Missing, damaged and unknown-version checkpoints establish a fresh baseline.
            None => Self::default(),
        }
    }

    fn clear_observed(
        &mut self,
        database: &Database,
        targets: &[(String, String)],
    ) -> Result<usize, super::ApiError> {
        let mut next = self.tracker.clone();
        let cleared = next.clear_observed(targets);
        let json = serde_json::to_string(next.checkpoint()).map_err(|_| super::internal_error())?;
        CompletionRepository::new(database)
            .save(&json)
            .map_err(super::storage_api_error)?;
        self.saved = Some(next.revision());
        self.tracker = next;
        Ok(cleared)
    }

    fn observe(&mut self, database: &Database, result: &mut ConversationListResult, now: Instant) {
        let rows = result
            .conversations
            .iter()
            .filter(|row| {
                !row.not_started
                    && result.sources.iter().any(|source| {
                        source.available
                            && row
                                .session_id
                                .as_str()
                                .strip_prefix(&source.source_id)
                                .is_some_and(|suffix| suffix.starts_with(':'))
                    })
            })
            .map(|row| AttentionObservation {
                session_id: row.session_id.to_string(),
                status: row.status,
                turn_id: row.native_turn_id.clone(),
                guard_state: None,
            })
            .collect::<Vec<_>>();
        let visible = self.tracker.observe(&rows);
        self.forget_gone(result, now);
        // ADR0523: serialize only when the checkpoint changed, not on every poll.
        if self.saved != Some(self.tracker.revision()) {
            let Ok(json) = serde_json::to_string(self.tracker.checkpoint()) else {
                return;
            };
            if CompletionRepository::new(database).save(&json).is_err() {
                // Keep current activity barriers in memory and retry saving on the next poll.
                // Never expose a stale disk value or fail unrelated conversation operations.
                return;
            }
            self.saved = Some(self.tracker.revision());
        }
        for row in &mut result.conversations {
            row.completion_pending = visible.binary_search(&row.session_id.to_string()).is_ok();
        }
    }
}

impl CompletionRuntime {
    /// Sessions whose source answered without them for `FORGET_AFTER` are handed to
    /// `CompletionTracker::forget`, which still keeps unacknowledged dots.
    fn forget_gone(&mut self, result: &ConversationListResult, now: Instant) {
        let listed: HashSet<&str> = result
            .conversations
            .iter()
            .map(|row| row.session_id.as_str())
            .chain(
                result
                    .hidden_session_ids
                    .iter()
                    .map(vibe_protocol::ToolSessionId::as_str),
            )
            .collect();
        let absent = |id: &str| {
            !listed.contains(id)
                && result.sources.iter().any(|source| {
                    source.available
                        && id
                            .strip_prefix(&source.source_id)
                            .is_some_and(|suffix| suffix.starts_with(':'))
                })
        };
        let known: HashSet<&str> = self.tracker.known_sessions().collect();
        self.absent_since
            .retain(|id, _| known.contains(id.as_str()) && absent(id));
        for id in known {
            if absent(id) && !self.absent_since.contains_key(id) {
                self.absent_since.insert(id.to_owned(), now);
            }
        }
        let gone: HashSet<String> = self
            .absent_since
            .iter()
            .filter(|(_, since)| now.duration_since(**since) >= FORGET_AFTER)
            .map(|(id, _)| id.clone())
            .collect();
        if gone.is_empty() {
            return;
        }
        self.tracker.forget(|id| gone.contains(id));
        // Kept pending dots restart their wait instead of being retried every poll.
        self.absent_since.retain(|id, _| !gone.contains(id));
    }
}

impl ServiceState {
    pub(super) fn clear_completions(
        &self,
        targets: &[(String, String)],
    ) -> Result<usize, super::ApiError> {
        if targets.len() > 4096
            || targets.iter().any(|(id, turn)| {
                id.is_empty() || id.len() > 512 || turn.is_empty() || turn.len() > 512
            })
        {
            return Err(super::invalid_request("invalid completion targets"));
        }
        let mut runtime = self
            .completions
            .lock()
            .map_err(|_| super::internal_error())?;
        let database = self.database.lock().map_err(|_| super::internal_error())?;
        runtime.clear_observed(&database, targets)
    }

    pub(super) fn project_completion_dots(&self, result: &mut ConversationListResult) {
        // Every result starts closed, including storage/lock failure paths.
        for row in &mut result.conversations {
            row.completion_pending = false;
        }
        let Ok(mut runtime) = self.completions.lock() else {
            return;
        };
        let Ok(database) = self.database.lock() else {
            return;
        };
        runtime.observe(&database, result, Instant::now());
    }

    pub(super) fn completion_disconnected(&self) {
        if let Ok(mut runtime) = self.completions.lock() {
            runtime.tracker.disconnected();
        }
    }
}

#[cfg(test)]
mod tests;
