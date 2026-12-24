//! Durable completion identity, separate from notification delivery and historical read receipts.
use std::collections::{BTreeMap, HashMap, VecDeque};

use serde::{Deserialize, Serialize};
use vibe_protocol::ConversationRuntimeStatus;

use crate::attention::AttentionObservation;

const LIMIT: usize = 4096;
const ID_LIMIT: usize = 512;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    turn: Option<String>,
    pending: bool,
    handled: bool,
    order: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionCheckpoint {
    version: u8,
    entries: BTreeMap<String, Entry>,
    emitted: VecDeque<(String, String)>,
    sequence: u64,
}

impl Default for CompletionCheckpoint {
    fn default() -> Self {
        Self {
            version: 1,
            entries: BTreeMap::new(),
            emitted: VecDeque::new(),
            sequence: 0,
        }
    }
}

#[derive(Clone, Default)]
pub struct CompletionTracker {
    checkpoint: CompletionCheckpoint,
    // Deliberately never persisted: disk state cannot prove continuous observation.
    previous: HashMap<String, (ConversationRuntimeStatus, Option<String>)>,
    // ADR0523: mirrors `checkpoint.emitted` (with multiplicity) for O(1) lookups.
    emitted_index: HashMap<String, HashMap<String, u32>>,
    // ADR0523: bumped on every checkpoint mutation so callers persist only real changes.
    revision: u64,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= ID_LIMIT && !id.chars().any(char::is_control)
}

impl CompletionTracker {
    /// Rejects corrupt/version-incompatible data; restoration itself never exposes a dot.
    #[must_use]
    pub fn restore(mut checkpoint: CompletionCheckpoint) -> Option<Self> {
        if checkpoint.version != 1
            || checkpoint.entries.len() > LIMIT
            || checkpoint.emitted.len() > LIMIT
            || checkpoint.entries.iter().any(|(id, entry)| {
                !valid_id(id)
                    || entry.turn.as_deref().is_some_and(|turn| !valid_id(turn))
                    || (entry.pending && !entry.handled)
                    || entry.order > checkpoint.sequence
            })
            || checkpoint
                .emitted
                .iter()
                .any(|(id, turn)| !valid_id(id) || !valid_id(turn))
        {
            return None;
        }
        let mut revision = 0;
        for entry in checkpoint.entries.values_mut() {
            if entry.turn.is_none() && entry.pending {
                entry.pending = false;
                revision = 1;
            }
        }
        let mut tracker = Self {
            checkpoint,
            previous: HashMap::new(),
            emitted_index: HashMap::new(),
            revision,
        };
        tracker.rebuild_emitted_index();
        Some(tracker)
    }

    #[must_use]
    pub const fn checkpoint(&self) -> &CompletionCheckpoint {
        &self.checkpoint
    }

    /// Changes whenever the checkpoint may have changed; never persisted. A restored checkpoint
    /// starts at 0 unless restoration itself normalized it.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Every session the checkpoint remembers (entries and emitted turns), unordered.
    pub fn known_sessions(&self) -> impl Iterator<Item = &str> {
        self.checkpoint.entries.keys().map(String::as_str).chain(
            self.emitted_index
                .keys()
                .filter(|id| !self.checkpoint.entries.contains_key(*id))
                .map(String::as_str),
        )
    }

    /// ADR0523: forgets sessions the caller verified are gone. Unacknowledged dots are kept
    /// with their emitted turns; a forgotten session that returns starts from a new baseline.
    pub fn forget(&mut self, gone: impl Fn(&str) -> bool) -> usize {
        let before = self.checkpoint.entries.len() + self.checkpoint.emitted.len();
        self.checkpoint
            .entries
            .retain(|id, entry| entry.pending || !gone(id));
        let entries = &self.checkpoint.entries;
        self.checkpoint
            .emitted
            .retain(|(id, _)| entries.contains_key(id) || !gone(id));
        let removed = before - self.checkpoint.entries.len() - self.checkpoint.emitted.len();
        if removed > 0 {
            for id in self.previous.keys().cloned().collect::<Vec<_>>() {
                if !self.checkpoint.entries.contains_key(&id) && gone(&id) {
                    self.previous.remove(&id);
                }
            }
            self.rebuild_emitted_index();
            self.revision += 1;
        }
        removed
    }

    fn rebuild_emitted_index(&mut self) {
        self.emitted_index.clear();
        for (id, turn) in &self.checkpoint.emitted {
            *self
                .emitted_index
                .entry(id.clone())
                .or_default()
                .entry(turn.clone())
                .or_default() += 1;
        }
    }

    fn was_emitted(&self, id: &str, turn: &str) -> bool {
        self.emitted_index
            .get(id)
            .is_some_and(|turns| turns.contains_key(turn))
    }

    fn push_emitted(&mut self, id: &str, turn: &str) {
        self.checkpoint
            .emitted
            .push_back((id.to_owned(), turn.to_owned()));
        *self
            .emitted_index
            .entry(id.to_owned())
            .or_default()
            .entry(turn.to_owned())
            .or_default() += 1;
        if self.checkpoint.emitted.len() > LIMIT
            && let Some((old_id, old_turn)) = self.checkpoint.emitted.pop_front()
            && let Some(turns) = self.emitted_index.get_mut(&old_id)
        {
            if let Some(count) = turns.get_mut(&old_turn) {
                *count -= 1;
                if *count == 0 {
                    turns.remove(&old_turn);
                }
            }
            if turns.is_empty() {
                self.emitted_index.remove(&old_id);
            }
        }
    }

    /// Explicit acknowledgement preserves deduplication and only matches the observed turn.
    pub fn clear_observed(&mut self, targets: &[(String, String)]) -> usize {
        let mut cleared = 0;
        for (id, turn) in targets {
            if let Some(entry) = self.checkpoint.entries.get_mut(id)
                && entry.pending
                && entry.turn.as_ref() == Some(turn)
            {
                entry.pending = false;
                cleared += 1;
            }
        }
        if cleared > 0 {
            self.revision += 1;
        }
        cleared
    }

    pub fn disconnected(&mut self) {
        self.previous.clear();
    }

    /// Rows must be fresh and source/identity verified. Missing/unknown rows break continuity.
    /// The result is a current projection, never an instruction to send a notification.
    pub fn observe(&mut self, rows: &[AttentionObservation]) -> Vec<String> {
        use ConversationRuntimeStatus::{Completed, InProgress, Unknown};
        let mut next = HashMap::new();
        let mut visible = Vec::new();
        for row in rows.iter().take(LIMIT) {
            if row.status == Unknown
                || !valid_id(&row.session_id)
                || row.turn_id.as_deref().is_some_and(|turn| !valid_id(turn))
                || next.contains_key(&row.session_id)
            {
                continue;
            }
            let old = self.previous.get(&row.session_id);
            let old_entry = self.checkpoint.entries.get(&row.session_id).cloned();
            let mut entry = old_entry.clone().unwrap_or_default();
            let advanced = matches!((&entry.turn, &row.turn_id), (Some(a), Some(b)) if a != b);
            let emitted = row
                .turn_id
                .as_deref()
                .is_some_and(|turn| self.was_emitted(&row.session_id, turn));
            // A late previously completed turn is not evidence that the newer turn went away.
            if advanced && emitted {
                continue;
            }
            let finished = old.is_some_and(|(status, turn)| {
                *status == InProgress
                    || matches!((turn, &row.turn_id), (Some(a), Some(b)) if a != b)
            });
            let gained_identity = entry.turn.is_none() && row.turn_id.is_some();
            if row.status == InProgress || advanced || gained_identity {
                entry.pending = false;
            }
            if advanced || gained_identity || old_entry.is_none() || row.status == InProgress {
                if entry.turn != row.turn_id {
                    entry.handled = false;
                }
                entry.turn.clone_from(&row.turn_id);
            }
            if row.status == Completed {
                let same_turn = entry.turn == row.turn_id;
                if finished && !(emitted || (same_turn && entry.handled)) {
                    entry.turn.clone_from(&row.turn_id);
                    entry.pending = true;
                }
                if entry.turn == row.turn_id {
                    entry.handled = true;
                    if let Some(turn) = &row.turn_id
                        && !emitted
                    {
                        self.push_emitted(&row.session_id, turn);
                        self.revision += 1;
                    }
                    if entry.pending {
                        visible.push(row.session_id.clone());
                    }
                }
            }
            if old_entry.as_ref() != Some(&entry) {
                self.revision += 1;
                self.checkpoint.sequence = self.checkpoint.sequence.saturating_add(1);
                entry.order = self.checkpoint.sequence;
                self.checkpoint
                    .entries
                    .insert(row.session_id.clone(), entry);
                if self.checkpoint.entries.len() > LIMIT {
                    let oldest = self
                        .checkpoint
                        .entries
                        .iter()
                        .min_by_key(|(_, entry)| entry.order)
                        .map(|(id, _)| id.clone());
                    if let Some(id) = oldest {
                        self.checkpoint.entries.remove(&id);
                    }
                }
            }
            next.insert(row.session_id.clone(), (row.status, row.turn_id.clone()));
        }
        self.previous = next;
        visible.retain(|id| self.checkpoint.entries.contains_key(id));
        visible.sort();
        visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ConversationRuntimeStatus::{Completed, InProgress, Unknown};

    fn row(status: ConversationRuntimeStatus, turn: Option<&str>) -> AttentionObservation {
        AttentionObservation {
            session_id: "codex:home:session".into(),
            status,
            turn_id: turn.map(str::to_owned),
            guard_state: None,
        }
    }
    fn reload(tracker: &CompletionTracker) -> CompletionTracker {
        let json = serde_json::to_string(tracker.checkpoint()).unwrap();
        CompletionTracker::restore(serde_json::from_str(&json).unwrap()).unwrap()
    }
    fn completed() -> CompletionTracker {
        let mut tracker = CompletionTracker::default();
        tracker.observe(&[row(InProgress, Some("a"))]);
        assert_eq!(tracker.observe(&[row(Completed, Some("a"))]).len(), 1);
        tracker
    }

    #[test]
    fn explicit_clear_survives_restart_and_preserves_new_completions() {
        let mut tracker = completed();
        let targets = vec![("codex:home:session".into(), "a".into())];
        assert_eq!(tracker.clear_observed(&targets), 1);
        assert_eq!(tracker.clear_observed(&targets), 0);
        assert!(
            reload(&tracker)
                .observe(&[row(Completed, Some("a"))])
                .is_empty()
        );
        tracker.observe(&[row(InProgress, Some("b"))]);
        assert_eq!(tracker.observe(&[row(Completed, Some("b"))]).len(), 1);
        assert_eq!(tracker.clear_observed(&targets), 0);
        assert_eq!(tracker.observe(&[row(Completed, Some("b"))]).len(), 1);
    }

    #[test]
    fn restart_revalidates_same_turn_and_never_infers_offline_completion() {
        let saved = completed();
        let mut tracker = reload(&saved);
        assert_eq!(tracker.observe(&[row(Completed, Some("a"))]).len(), 1);
        for status in [InProgress, Completed] {
            let mut tracker = reload(&saved);
            assert!(tracker.observe(&[row(status, Some("b"))]).is_empty());
            assert!(tracker.observe(&[row(Completed, Some("a"))]).is_empty());
            assert!(
                reload(&tracker)
                    .observe(&[row(Completed, Some("a"))])
                    .is_empty()
            );
        }
        let mut tracker = reload(&saved);
        tracker.observe(&[row(InProgress, Some("b"))]);
        assert_eq!(tracker.observe(&[row(Completed, Some("b"))]).len(), 1);
    }

    #[test]
    fn unknown_and_gaps_hide_without_acknowledging_and_fast_turns_complete() {
        let mut tracker = completed();
        assert!(tracker.observe(&[row(Unknown, None)]).is_empty());
        assert_eq!(tracker.observe(&[row(Completed, Some("a"))]).len(), 1);
        assert_eq!(tracker.observe(&[row(Completed, Some("b"))]).len(), 1);
        tracker.disconnected();
        assert!(tracker.observe(&[row(Completed, Some("c"))]).is_empty());
        assert!(tracker.observe(&[row(Completed, Some("b"))]).is_empty());
    }

    #[test]
    fn initial_completed_baselines_and_clear_is_durable_even_for_same_turn() {
        let mut tracker = CompletionTracker::default();
        assert!(tracker.observe(&[row(Completed, Some("a"))]).is_empty());
        tracker.observe(&[row(InProgress, Some("a"))]);
        assert!(tracker.observe(&[row(Completed, Some("a"))]).is_empty());
        let mut tracker = completed();
        tracker.observe(&[row(InProgress, Some("a"))]);
        let mut tracker = reload(&tracker);
        assert!(tracker.observe(&[row(Completed, Some("a"))]).is_empty());
        assert_eq!(tracker.observe(&[row(Completed, Some("b"))]).len(), 1);
    }

    #[test]
    fn missing_turn_cannot_restore_and_stable_polls_do_not_change_checkpoint() {
        let mut tracker = CompletionTracker::default();
        tracker.observe(&[row(InProgress, None)]);
        assert_eq!(tracker.observe(&[row(Completed, None)]).len(), 1);
        assert!(reload(&tracker).observe(&[row(Completed, None)]).is_empty());
        let mut tracker = completed();
        let saved = serde_json::to_string(tracker.checkpoint()).unwrap();
        tracker.observe(&[row(Completed, Some("a"))]);
        assert_eq!(serde_json::to_string(tracker.checkpoint()).unwrap(), saved);
    }

    #[test]
    fn version_bounds_and_identity_validation_fail_closed() {
        let mut checkpoint = CompletionCheckpoint {
            version: 2,
            ..Default::default()
        };
        assert!(CompletionTracker::restore(checkpoint.clone()).is_none());
        checkpoint.version = 1;
        checkpoint
            .emitted
            .push_back(("bad\nidentity".into(), "a".into()));
        assert!(CompletionTracker::restore(checkpoint).is_none());
        let mut tracker = CompletionTracker::default();
        for n in 0..=LIMIT {
            let mut value = row(InProgress, Some("a"));
            value.session_id = format!("claude:home:{n}");
            tracker.observe(&[value.clone()]);
            value.status = Completed;
            tracker.observe(&[value]);
        }
        assert_eq!(tracker.checkpoint.entries.len(), LIMIT);
        assert_eq!(tracker.checkpoint.emitted.len(), LIMIT);
        assert!(CompletionTracker::restore(tracker.checkpoint).is_some());
    }

    fn named(id: &str, status: ConversationRuntimeStatus, turn: &str) -> AttentionObservation {
        AttentionObservation {
            session_id: id.into(),
            ..row(status, Some(turn))
        }
    }

    fn assert_revision_tracks(tracker: &mut CompletionTracker, rows: &[AttentionObservation]) {
        let before = serde_json::to_string(tracker.checkpoint()).unwrap();
        let revision = tracker.revision();
        tracker.observe(rows);
        let changed = serde_json::to_string(tracker.checkpoint()).unwrap() != before;
        assert_eq!(changed, tracker.revision() != revision);
    }

    #[test]
    fn revision_changes_whenever_the_checkpoint_does_and_only_then() {
        let mut tracker = CompletionTracker::default();
        let steps: Vec<Vec<AttentionObservation>> = vec![
            // Entry-only changes, stable polls, gaps and late turns.
            vec![named("a:h:1", InProgress, "t1")],
            vec![named("a:h:1", InProgress, "t1")],
            vec![named("a:h:1", Completed, "t1")],
            vec![named("a:h:1", Completed, "t1")],
            vec![named("a:h:2", Completed, "u1")],
            vec![named("a:h:1", Unknown, "t1")],
            vec![
                named("a:h:1", Completed, "t2"),
                named("a:h:2", InProgress, "u2"),
            ],
            vec![
                named("a:h:1", Completed, "t1"),
                named("a:h:2", Completed, "u2"),
            ],
            vec![
                named("a:h:1", Completed, "t2"),
                named("a:h:2", Completed, "u2"),
            ],
        ];
        for rows in &steps {
            assert_revision_tracks(&mut tracker, rows);
        }
        let before = tracker.revision();
        assert_eq!(tracker.clear_observed(&[("a:h:2".into(), "u2".into())]), 1);
        assert_ne!(tracker.revision(), before);
        let before = tracker.revision();
        assert_eq!(tracker.clear_observed(&[("a:h:2".into(), "u2".into())]), 0);
        assert_eq!(tracker.revision(), before);
        assert_eq!(reload(&tracker).revision(), 0);

        // Emitted change only: a restored entry already handled but without its emitted pair.
        let mut checkpoint = tracker.checkpoint().clone();
        checkpoint.emitted.clear();
        let mut restored = CompletionTracker::restore(checkpoint).unwrap();
        let entry = restored.checkpoint.entries["a:h:1"].clone();
        assert_revision_tracks(&mut restored, &[named("a:h:1", Completed, "t2")]);
        assert!(restored.checkpoint.entries["a:h:1"] == entry);
        assert!(restored.was_emitted("a:h:1", "t2"));
    }

    #[test]
    fn emitted_lookups_follow_eviction_and_duplicate_restored_pairs() {
        let mut checkpoint = CompletionCheckpoint::default();
        checkpoint.emitted.push_back(("a:h:1".into(), "t".into()));
        checkpoint.emitted.push_back(("a:h:1".into(), "t".into()));
        let mut tracker = CompletionTracker::restore(checkpoint).unwrap();
        for n in 0..LIMIT - 1 {
            tracker.push_emitted(&format!("b:h:{n}"), "x");
        }
        // One duplicate left the window; the other copy still deduplicates.
        assert_eq!(tracker.checkpoint.emitted.len(), LIMIT);
        assert!(tracker.was_emitted("a:h:1", "t"));
        tracker.push_emitted("b:h:last", "x");
        assert!(!tracker.was_emitted("a:h:1", "t"));
        assert!(!tracker.emitted_index.contains_key("a:h:1"));
        assert!(tracker.was_emitted("b:h:0", "x") && tracker.was_emitted("b:h:last", "x"));
        let reloaded = reload(&tracker);
        assert_eq!(reloaded.emitted_index, tracker.emitted_index);
    }

    #[test]
    fn forget_keeps_unacknowledged_dots_and_returning_sessions_rebaseline() {
        let mut tracker = CompletionTracker::default();
        for id in ["a:h:pending", "a:h:done"] {
            tracker.observe(&[named(id, InProgress, "t1")]);
            tracker.observe(&[named(id, Completed, "t1")]);
        }
        tracker.clear_observed(&[("a:h:done".into(), "t1".into())]);
        let before = tracker.revision();
        assert_eq!(tracker.forget(|id| id != "a:h:other"), 2);
        assert_ne!(tracker.revision(), before);
        assert!(tracker.checkpoint.entries.contains_key("a:h:pending"));
        assert!(tracker.was_emitted("a:h:pending", "t1"));
        assert!(!tracker.checkpoint.entries.contains_key("a:h:done"));
        assert_eq!(
            tracker.known_sessions().collect::<Vec<_>>(),
            vec!["a:h:pending"]
        );
        let before = tracker.revision();
        assert_eq!(tracker.forget(|_| true), 0);
        assert_eq!(tracker.revision(), before);
        // A forgotten session that returns completed is a baseline, not a new dot;
        // its next real turn notifies normally.
        assert!(
            tracker
                .observe(&[named("a:h:done", Completed, "t1")])
                .is_empty()
        );
        tracker.observe(&[named("a:h:done", InProgress, "t2")]);
        assert_eq!(
            tracker.observe(&[named("a:h:done", Completed, "t2")]),
            vec!["a:h:done".to_owned()]
        );
    }
}
