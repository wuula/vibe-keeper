//! Metadata-only invalidation journal. Identical events use an implicit bounded sequence window.
use std::sync::Mutex;

use tokio::sync::watch;
use uuid::Uuid;

use crate::{RemoteEvent, RemoteEventKind, RemoteEvents, RemoteEventsCursor};

const WINDOW: u64 = 128;

#[derive(Debug)]
struct State {
    generation: Uuid,
    sequence: u64,
    fingerprint: Option<[u8; 32]>,
}

#[derive(Debug)]
pub struct RemoteEventJournal {
    state: Mutex<State>,
    changed: watch::Sender<()>,
}

impl Default for RemoteEventJournal {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                generation: Uuid::new_v4(),
                sequence: 0,
                fingerprint: None,
            }),
            changed: watch::channel(()).0,
        }
    }
}

impl RemoteEventJournal {
    /// Publish only normalized observation changes; retain no source data.
    pub fn observe(&self, fingerprint: [u8; 32]) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.fingerprint == Some(fingerprint) {
            return;
        }
        state.fingerprint = Some(fingerprint);
        // Keep cursors exactly representable by browser numbers.
        if state.sequence >= (1_u64 << 53) - 1 {
            state.generation = Uuid::new_v4();
            state.sequence = 0;
        }
        state.sequence += 1;
        self.changed.send_replace(());
    }

    #[must_use]
    pub fn snapshot(&self, cursor: &RemoteEventsCursor) -> RemoteEvents {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let from = cursor.after.unwrap_or(0);
        let gap = cursor.generation != Some(state.generation)
            || cursor.after.is_none()
            || from > state.sequence
            || state.sequence - from.min(state.sequence) > WINDOW;
        RemoteEvents {
            generation: state.generation,
            from_sequence: from,
            to_sequence: state.sequence,
            gap,
            events: if gap {
                vec![]
            } else {
                (from + 1..=state.sequence)
                    .map(|sequence| RemoteEvent {
                        sequence,
                        kind: RemoteEventKind::SessionsChanged,
                    })
                    .collect()
            },
        }
    }

    pub async fn wait(&self, cursor: &RemoteEventsCursor) -> RemoteEvents {
        // Subscribe before snapshot to avoid losing a change between inspection and waiting.
        let mut changed = self.changed.subscribe();
        loop {
            let snapshot = self.snapshot(cursor);
            if snapshot.gap || !snapshot.events.is_empty() {
                return snapshot;
            }
            if changed.changed().await.is_err() {
                return snapshot;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor(result: &RemoteEvents) -> RemoteEventsCursor {
        RemoteEventsCursor {
            generation: Some(result.generation),
            after: Some(result.to_sequence),
        }
    }

    #[test]
    fn deduplicates_and_bounds_history_and_rejects_foreign_future_cursors() {
        let journal = RemoteEventJournal::default();
        let initial = journal.snapshot(&RemoteEventsCursor::default());
        assert!(initial.gap);
        journal.observe([0; 32]);
        journal.observe([0; 32]);
        assert_eq!(journal.snapshot(&cursor(&initial)).events.len(), 1);
        for i in 1..128 {
            journal.observe([i; 32]);
        }
        assert_eq!(journal.snapshot(&cursor(&initial)).events.len(), 128);
        journal.observe([128; 32]);
        assert!(journal.snapshot(&cursor(&initial)).gap);
        assert!(
            journal
                .snapshot(&RemoteEventsCursor {
                    after: Some(999),
                    ..cursor(&initial)
                })
                .gap
        );
        assert!(
            RemoteEventJournal::default()
                .snapshot(&cursor(&initial))
                .gap
        );
    }

    #[tokio::test]
    async fn wait_wakes_for_changes_without_polling() {
        let journal = RemoteEventJournal::default();
        let cursor = cursor(&journal.snapshot(&RemoteEventsCursor::default()));
        let wait = journal.wait(&cursor);
        tokio::pin!(wait);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(5), &mut wait)
                .await
                .is_err()
        );
        journal.observe([1; 32]);
        assert_eq!(wait.await.events[0].sequence, 1);
    }
}
