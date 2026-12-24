use std::collections::{HashMap, VecDeque};

use serde::Serialize;
use vibe_protocol::{ConversationRuntimeStatus, GuardRuntimeState};

const MAX_SESSIONS: usize = 4096;
const MAX_EVENTS: usize = 200;
const MAX_KEYS: usize = 4096;

/// Only fresh, identity-confirmed observations belong in a batch. Missing rows break continuity.
#[derive(Clone)]
pub struct AttentionObservation {
    pub session_id: String,
    pub status: ConversationRuntimeStatus,
    pub turn_id: Option<String>,
    pub guard_state: Option<GuardRuntimeState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    Completed,
    Failed,
    GuardPaused,
}

#[derive(Clone, Debug, Serialize)]
pub struct AttentionEvent {
    pub id: u64,
    pub session_id: String,
    pub kind: AttentionKind,
    pub at_ms: u64,
    pub read: bool,
}

struct PendingCompletion {
    turn_id: Option<String>,
    sequence: u64,
}

#[derive(Default)]
pub struct AttentionTracker {
    pending_completions: HashMap<String, PendingCompletion>,
    previous: HashMap<String, AttentionObservation>,
    events: VecDeque<AttentionEvent>,
    emitted_turns: VecDeque<(String, String, AttentionKind)>,
    sequence: u64,
    muted: bool,
}

impl AttentionTracker {
    /// Clears continuity on disconnection; recorded events remain available to the user.
    pub fn disconnected(&mut self) {
        self.previous.clear();
    }

    /// Records changes and returns only new events eligible for a system notification.
    pub fn observe(&mut self, rows: Vec<AttentionObservation>, now_ms: u64) -> Vec<AttentionEvent> {
        let mut notifications = Vec::new();
        let mut next = HashMap::new();
        for row in rows.into_iter().take(MAX_SESSIONS) {
            // A confirmed new turn also clears the old dot when polling missed in_progress.
            // Retained identities allow this check after a source gap without inventing a completion.
            let advanced = self.pending_completions.get(&row.session_id).is_some_and(
                |pending| matches!((&pending.turn_id, &row.turn_id), (Some(a), Some(b)) if a != b),
            );
            if row.status == ConversationRuntimeStatus::InProgress || advanced {
                self.pending_completions.remove(&row.session_id);
            }
            if let Some(old) = self.previous.get(&row.session_id).cloned() {
                let new_turn = matches!((&old.turn_id, &row.turn_id), (Some(a), Some(b)) if a != b);
                let finished = old.status == ConversationRuntimeStatus::InProgress || new_turn;
                let kind = match row.status {
                    ConversationRuntimeStatus::Completed if finished => {
                        Some(AttentionKind::Completed)
                    }
                    ConversationRuntimeStatus::Failed if finished => Some(AttentionKind::Failed),
                    _ => None,
                };
                if let Some(kind) = kind {
                    let duplicate = row.turn_id.as_ref().is_some_and(|turn| {
                        self.emitted_turns
                            .contains(&(row.session_id.clone(), turn.clone(), kind))
                    });
                    if !duplicate {
                        if let Some(turn) = &row.turn_id {
                            self.emitted_turns.push_back((
                                row.session_id.clone(),
                                turn.clone(),
                                kind,
                            ));
                            if self.emitted_turns.len() > MAX_KEYS {
                                self.emitted_turns.pop_front();
                            }
                        }
                        self.record(&row.session_id, kind, now_ms, &mut notifications);
                        if kind == AttentionKind::Completed {
                            self.pending_completions.insert(
                                row.session_id.clone(),
                                PendingCompletion {
                                    turn_id: row.turn_id.clone(),
                                    sequence: self.sequence,
                                },
                            );
                            if self.pending_completions.len() > MAX_SESSIONS {
                                let oldest = self
                                    .pending_completions
                                    .iter()
                                    .min_by_key(|(_, pending)| pending.sequence)
                                    .map(|(id, _)| id.clone());
                                if let Some(id) = oldest {
                                    self.pending_completions.remove(&id);
                                }
                            }
                        }
                    }
                }
                if matches!(
                    old.guard_state,
                    Some(
                        GuardRuntimeState::Armed
                            | GuardRuntimeState::Waiting
                            | GuardRuntimeState::AwaitingResult
                    )
                ) && row.guard_state == Some(GuardRuntimeState::Paused)
                {
                    self.record(
                        &row.session_id,
                        AttentionKind::GuardPaused,
                        now_ms,
                        &mut notifications,
                    );
                }
            }
            next.insert(row.session_id.clone(), row);
        }
        self.previous = next;
        notifications
    }

    fn record(
        &mut self,
        session_id: &str,
        kind: AttentionKind,
        at_ms: u64,
        notifications: &mut Vec<AttentionEvent>,
    ) {
        self.sequence = self.sequence.saturating_add(1);
        let event = AttentionEvent {
            id: self.sequence,
            session_id: session_id.to_owned(),
            kind,
            at_ms,
            read: false,
        };
        if !self.muted {
            notifications.push(event.clone());
        }
        self.events.push_front(event);
        self.events.truncate(MAX_EVENTS);
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    #[must_use]
    pub const fn muted(&self) -> bool {
        self.muted
    }

    pub fn mark_read(&mut self, id: u64) {
        if let Some(event) = self.events.iter_mut().find(|event| event.id == id) {
            event.read = true;
        }
    }

    pub fn mark_read_through(&mut self, through: u64) {
        for event in &mut self.events {
            if event.id <= through {
                event.read = true;
            }
        }
    }

    /// Reading one conversation must not acknowledge other sessions or newer completions.
    pub fn mark_completed_through(&mut self, session_id: &str, through: u64) {
        for event in &mut self.events {
            if event.session_id == session_id
                && event.kind == AttentionKind::Completed
                && event.id <= through
            {
                event.read = true;
            }
        }
    }

    /// Fresh, currently completed sessions awaiting further activity. Browsing/read receipts
    /// and the bounded notification history do not acknowledge these dots.
    #[must_use]
    pub fn completion_sessions(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .previous
            .values()
            .filter(|row| {
                row.status == ConversationRuntimeStatus::Completed
                    && self.pending_completions.contains_key(&row.session_id)
            })
            .map(|row| row.session_id.clone())
            .collect();
        ids.sort();
        ids
    }

    #[must_use]
    pub fn events(&self) -> Vec<AttentionEvent> {
        self.events.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(
        status: ConversationRuntimeStatus,
        turn: &str,
        guard_state: Option<GuardRuntimeState>,
    ) -> AttentionObservation {
        AttentionObservation {
            session_id: "codex:test:session".into(),
            status,
            turn_id: Some(turn.into()),
            guard_state,
        }
    }

    #[test]
    fn dots_follow_activity_not_reading_delivery_or_duplicate_terminal_states() {
        use ConversationRuntimeStatus::{Completed, InProgress};
        let mut tracker = AttentionTracker::default();
        tracker.set_muted(true);
        tracker.observe(vec![row(Completed, "baseline", None)], 0);
        assert!(tracker.completion_sessions().is_empty());
        tracker.observe(vec![row(Completed, "one", None)], 1);
        assert_eq!(tracker.completion_sessions(), ["codex:test:session"]);
        tracker.mark_read_through(u64::MAX);
        assert_eq!(
            tracker.completion_sessions().len(),
            1,
            "viewing is not activity"
        );
        tracker.observe(vec![row(InProgress, "one", None)], 2);
        assert!(tracker.completion_sessions().is_empty());
        tracker.observe(vec![row(Completed, "one", None)], 3);
        assert!(
            tracker.completion_sessions().is_empty(),
            "old terminal state cannot revive a dot"
        );
        tracker.observe(vec![row(InProgress, "two", None)], 4);
        tracker.observe(vec![row(Completed, "two", None)], 5);
        assert_eq!(tracker.completion_sessions().len(), 1);
        tracker.observe(vec![row(Completed, "three", None)], 6);
        assert_eq!(
            tracker.completion_sessions().len(),
            1,
            "fast new turn completes once"
        );
    }

    #[test]
    fn dots_survive_history_eviction_and_source_gaps_but_not_new_activity() {
        use ConversationRuntimeStatus::{Completed, InProgress, Unknown};
        let mut tracker = AttentionTracker::default();
        tracker.observe(vec![row(InProgress, "one", None)], 0);
        tracker.observe(vec![row(Completed, "one", None)], 1);
        let keep = row(Completed, "one", None);
        for n in 0..250 {
            let mut other = row(Completed, &n.to_string(), None);
            other.session_id = "claude:home:other".into();
            tracker.observe(vec![keep.clone(), other], n + 2);
        }
        assert_eq!(tracker.events().len(), MAX_EVENTS);
        assert!(tracker.completion_sessions().contains(&keep.session_id));
        tracker.disconnected();
        assert!(tracker.completion_sessions().is_empty());
        tracker.observe(vec![keep.clone()], 300);
        assert_eq!(
            tracker.completion_sessions().as_slice(),
            std::slice::from_ref(&keep.session_id)
        );
        tracker.observe(vec![row(Unknown, "one", None)], 301);
        assert!(tracker.completion_sessions().is_empty());
        tracker.observe(vec![keep.clone()], 302);
        assert_eq!(
            tracker.completion_sessions().len(),
            1,
            "unknown is not read"
        );
        tracker.disconnected();
        tracker.observe(vec![row(Completed, "new-after-gap", None)], 303);
        assert!(
            tracker.completion_sessions().is_empty(),
            "new identity clears old, recovery does not backfill"
        );
    }

    #[test]
    fn activity_acknowledges_only_its_session_and_not_failures() {
        use ConversationRuntimeStatus::{Completed, Failed, InProgress};
        let mut tracker = AttentionTracker::default();
        let mut other = row(InProgress, "one", None);
        other.session_id = "claude:home:other".into();
        tracker.observe(vec![row(InProgress, "one", None), other.clone()], 0);
        other.status = Completed;
        tracker.observe(vec![row(Completed, "one", None), other.clone()], 1);
        tracker.observe(vec![row(Failed, "failure", None), other.clone()], 2);
        tracker.observe(vec![row(InProgress, "next", None), other], 3);
        assert_eq!(tracker.completion_sessions(), ["claude:home:other"]);
        assert!(
            tracker
                .events()
                .iter()
                .any(|event| event.kind == AttentionKind::Failed && !event.read)
        );
        assert!(
            tracker
                .events()
                .iter()
                .any(|event| event.session_id == "codex:test:session"
                    && event.kind == AttentionKind::Completed
                    && !event.read),
            "activity changes dots, not historical read receipts"
        );
    }

    #[test]
    fn completion_identity_retention_is_bounded_including_absent_sessions() {
        use ConversationRuntimeStatus::{Completed, InProgress};
        let mut tracker = AttentionTracker::default();
        for n in 0..=MAX_SESSIONS {
            let mut value = row(InProgress, "turn", None);
            value.session_id = format!("session-{n}");
            tracker.observe(vec![value.clone()], 0);
            value.status = Completed;
            tracker.observe(vec![value], 1);
        }
        assert_eq!(tracker.pending_completions.len(), MAX_SESSIONS);
        assert!(!tracker.pending_completions.contains_key("session-0"));
        assert!(tracker.pending_completions.contains_key("session-1"));
    }

    #[test]
    fn fresh_transitions_deduplicate_and_gaps_never_complete_a_task() {
        use ConversationRuntimeStatus::{Completed, Failed, InProgress};
        let mut tracker = AttentionTracker::default();
        assert!(
            tracker
                .observe(vec![row(Completed, "old", None)], 1)
                .is_empty()
        );
        assert_eq!(
            tracker.observe(vec![row(Completed, "new", None)], 2).len(),
            1
        );
        assert!(
            tracker
                .observe(vec![row(Completed, "new", None)], 3)
                .is_empty()
        );
        tracker.observe(vec![row(InProgress, "new", None)], 4);
        assert!(
            tracker
                .observe(vec![row(Completed, "new", None)], 5)
                .is_empty()
        );
        tracker.observe(vec![row(InProgress, "third", None)], 6);
        tracker.disconnected();
        assert!(
            tracker
                .observe(vec![row(Completed, "third", None)], 7)
                .is_empty()
        );
        tracker.observe(vec![], 8); // disappearance or stale source
        assert!(
            tracker
                .observe(vec![row(Failed, "fourth", None)], 9)
                .is_empty()
        );
        tracker.observe(vec![row(InProgress, "fifth", None)], 10);
        assert_eq!(
            tracker.observe(vec![row(Failed, "fifth", None)], 11)[0].kind,
            AttentionKind::Failed
        );
    }

    #[test]
    fn completion_read_boundary_preserves_other_sessions_and_newer_events() {
        use ConversationRuntimeStatus::{Completed, Failed};
        let mut tracker = AttentionTracker::default();
        let other = |turn: &str| {
            let mut value = row(Completed, turn, None);
            value.session_id = "other".into();
            value
        };
        tracker.observe(vec![row(Completed, "old", None), other("old")], 0);
        tracker.observe(vec![row(Completed, "one", None), other("one")], 1);
        let boundary = tracker.events().iter().map(|event| event.id).max().unwrap();
        tracker.observe(vec![row(Completed, "two", None)], 2);
        tracker.observe(vec![row(Failed, "three", None)], 3);
        tracker.mark_completed_through("codex:test:session", boundary);
        let events = tracker.events();
        assert_eq!(events.iter().filter(|event| event.read).count(), 1);
        assert!(events.iter().all(|event| !event.read
            || (event.session_id == "codex:test:session" && event.id <= boundary)));
        assert!(
            events
                .iter()
                .any(|event| event.kind == AttentionKind::Failed && !event.read)
        );
    }

    #[test]
    fn paused_guards_mute_read_and_bounded_history_are_independent() {
        use ConversationRuntimeStatus::Idle;
        use GuardRuntimeState::{Armed, Paused};
        let mut tracker = AttentionTracker::default();
        tracker.observe(vec![row(Idle, "a", Some(Paused))], 0);
        assert!(tracker.events().is_empty());
        tracker.set_muted(true);
        for i in 0..250 {
            tracker.observe(vec![row(Idle, "a", Some(Armed))], i);
            assert!(
                tracker
                    .observe(vec![row(Idle, "a", Some(Paused))], i)
                    .is_empty()
            );
        }
        assert_eq!(tracker.events().len(), MAX_EVENTS);
        tracker.mark_read(250);
        assert!(tracker.events()[0].read);
        tracker.mark_read_through(249);
        assert!(tracker.events().iter().all(|event| event.read));
        tracker.set_muted(false);
        tracker.observe(vec![row(Idle, "a", Some(Armed))], 300);
        assert_eq!(
            tracker
                .observe(vec![row(Idle, "a", Some(Paused))], 301)
                .len(),
            1
        );
        assert!(!tracker.events()[0].read);
    }
}
