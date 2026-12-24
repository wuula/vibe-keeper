use crate::retry::{RuleSelection, select_retry_rule};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use vibe_protocol::{
    GuardRetryPolicy, GuardRetrySchedule, GuardRuleTrigger, GuardRuleTriggerKind,
    GuardRuleTriggerOutcome, HostGeneration, OperationId, TerminalId,
};

const MAX_CONTINUATION_BYTES: usize = 16 * 1024;
const MAX_TRIGGER_LOG: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardConfig {
    pub executor: GuardExecutorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_terminal: Option<ManagedTerminalTarget>,
    pub continuation: String,
    pub retry_delay_ms: u64,
    pub max_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<GuardRetryPolicy>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedTerminalTarget {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardExecutorKind {
    NativeTool,
    ManagedTerminal,
}

impl GuardConfig {
    /// Validates bounded guard configuration before it can become active.
    ///
    /// # Errors
    ///
    /// Rejects empty or oversized continuations, embedded NUL bytes, a zero delay, or no attempts.
    pub fn validate(&self) -> Result<(), GuardError> {
        if self.continuation.is_empty()
            || self.continuation.len() > MAX_CONTINUATION_BYTES
            || self.continuation.contains('\0')
            || self.retry_delay_ms == 0
            || self.max_attempts == 0
            || (self.executor == GuardExecutorKind::ManagedTerminal
                && self.managed_terminal.is_none())
            || (self.executor != GuardExecutorKind::ManagedTerminal
                && self.managed_terminal.is_some())
        {
            return Err(GuardError::InvalidConfig);
        }
        if let Some(policy) = &self.retry_policy {
            crate::retry::validate_retry_policy(policy)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GuardState {
    Armed {
        attempts: u32,
    },
    Waiting {
        failure_id: OperationId,
        attempt: u32,
        due_at_ms: u64,
    },
    AwaitingResult {
        failure_id: OperationId,
        attempt: u32,
    },
    Paused {
        failure_id: Option<OperationId>,
        attempts: u32,
        reason: GuardPauseReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardPauseReason {
    TargetMissing,
    PlatformUnavailable,
    OutcomeUnknown,
    AttemptsExhausted,
    StopRuleMatched,
    NoRetryRule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardSnapshot {
    /// Native turn already present when the user enabled the guard.
    #[serde(default)]
    pub native_turn_at_enable: Option<String>,
    pub config: GuardConfig,
    pub state: GuardState,
    #[serde(default)]
    pub rule_attempts: Vec<u32>,
    #[serde(default)]
    pub active_rule: Option<usize>,
    #[serde(default)]
    pub trigger_log: Vec<GuardRuleTrigger>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardEvent {
    Waiting { due_at_ms: u64, attempt: u32 },
    NotDue { due_at_ms: u64, attempt: u32 },
    Submitted { attempt: u32 },
    Paused(GuardPauseReason),
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum GuardError {
    #[error("invalid guard configuration")]
    InvalidConfig,
    #[error("guard snapshot is inconsistent")]
    InvalidSnapshot,
    #[error("guard is paused and requires explicit review")]
    RequiresReview,
    #[error("clock moved beyond the supported range")]
    ClockOverflow,
}

#[derive(Debug)]
pub struct GuardCoordinator {
    snapshot: GuardSnapshot,
}

impl GuardCoordinator {
    /// Creates an armed guard. No action occurs until an explicit failure is recorded.
    ///
    /// # Errors
    ///
    /// Returns [`GuardError::InvalidConfig`] when bounded retry invariants are not met.
    pub fn new(config: GuardConfig) -> Result<Self, GuardError> {
        config.validate()?;
        let rule_attempts = config
            .retry_policy
            .as_ref()
            .map_or_else(Vec::new, |policy| vec![0; policy.enter.len()]);
        Ok(Self {
            snapshot: GuardSnapshot {
                native_turn_at_enable: None,
                config,
                state: GuardState::Armed { attempts: 0 },
                rule_attempts,
                active_rule: None,
                trigger_log: Vec::new(),
            },
        })
    }

    /// Restores a persisted state after validating its configuration and counters.
    ///
    /// # Errors
    ///
    /// Rejects malformed configuration or a state exceeding the configured attempt bound.
    pub fn restore(mut snapshot: GuardSnapshot) -> Result<Self, GuardError> {
        snapshot.config.validate()?;
        if snapshot.trigger_log.len() > MAX_TRIGGER_LOG {
            let excess = snapshot.trigger_log.len() - MAX_TRIGGER_LOG;
            snapshot.trigger_log.drain(..excess);
        }
        if let Some(policy) = &snapshot.config.retry_policy {
            if snapshot.rule_attempts.is_empty() {
                snapshot.rule_attempts.resize(policy.enter.len(), 0);
            }
            if snapshot.rule_attempts.len() != policy.enter.len()
                || snapshot
                    .active_rule
                    .is_some_and(|index| index >= policy.enter.len())
            {
                return Err(GuardError::InvalidSnapshot);
            }
        }
        let attempts = match snapshot.state {
            GuardState::Armed { attempts }
            | GuardState::Paused { attempts, .. }
            | GuardState::Waiting {
                attempt: attempts, ..
            }
            | GuardState::AwaitingResult {
                attempt: attempts, ..
            } => attempts,
        };
        if snapshot.config.retry_policy.is_none() && attempts > snapshot.config.max_attempts {
            return Err(GuardError::InvalidSnapshot);
        }
        Ok(Self { snapshot })
    }

    #[must_use]
    pub const fn snapshot(&self) -> &GuardSnapshot {
        &self.snapshot
    }

    /// Records an authenticated, explicit tool failure and schedules one bounded continuation.
    /// Duplicate failure IDs are idempotent and a paused guard never resumes implicitly.
    ///
    /// # Errors
    ///
    /// Returns an error if the guard needs review or the due time overflows.
    pub fn record_explicit_failure(
        &mut self,
        failure_id: OperationId,
        now_ms: u64,
    ) -> Result<GuardEvent, GuardError> {
        self.record_failure_with_detail(failure_id, now_ms, None)
    }

    /// Classifies one confirmed failure against stop rules and the first matching entry rule.
    ///
    /// # Errors
    /// Returns an error for a paused guard, invalid counters, or an overflowing due time.
    #[allow(clippy::too_many_lines)]
    pub fn record_failure_with_detail(
        &mut self,
        failure_id: OperationId,
        now_ms: u64,
        detail: Option<&str>,
    ) -> Result<GuardEvent, GuardError> {
        match self.snapshot.state {
            GuardState::Waiting {
                failure_id: current,
                due_at_ms,
                attempt,
            } if current == failure_id => {
                return Ok(GuardEvent::Waiting { due_at_ms, attempt });
            }
            GuardState::AwaitingResult {
                failure_id: current,
                ..
            } if current == failure_id => {
                return Ok(GuardEvent::Unchanged);
            }
            GuardState::Paused { .. } => return Err(GuardError::RequiresReview),
            _ => {}
        }

        let attempts = self.attempts();
        if let Some(policy) = &self.snapshot.config.retry_policy {
            let selection = select_retry_rule(policy, detail, now_ms, &self.snapshot.rule_attempts);
            if let RuleSelection::Stop(index) = selection {
                let rule = &policy.stop[index];
                let rule_id = rule.id.clone();
                let rule_pattern = rule.pattern.clone();
                let event = self.pause(
                    Some(failure_id),
                    attempts,
                    GuardPauseReason::StopRuleMatched,
                );
                self.log_trigger(GuardRuleTrigger {
                    at_ms: now_ms,
                    outcome: GuardRuleTriggerOutcome::Stopped,
                    rule_kind: Some(GuardRuleTriggerKind::Stop),
                    rule_id: Some(rule_id),
                    rule_pattern: Some(rule_pattern),
                    attempt: attempts,
                    due_at_ms: None,
                });
                return Ok(event);
            }
            let selected = match selection {
                RuleSelection::Enter(index) | RuleSelection::Exhausted(index) => {
                    Some((index, &policy.enter[index]))
                }
                _ => None,
            };
            let Some((index, rule)) = selected else {
                let event = self.pause(Some(failure_id), attempts, GuardPauseReason::NoRetryRule);
                self.log_trigger(GuardRuleTrigger {
                    at_ms: now_ms,
                    outcome: GuardRuleTriggerOutcome::NoMatch,
                    rule_kind: None,
                    rule_id: None,
                    rule_pattern: None,
                    attempt: attempts,
                    due_at_ms: None,
                });
                return Ok(event);
            };
            let rule_id = rule.id.clone();
            let rule_pattern = rule.pattern.clone();
            let count = self.snapshot.rule_attempts.get(index).copied().unwrap_or(0);
            if matches!(selection, RuleSelection::Exhausted(_)) {
                let event = self.pause(
                    Some(failure_id),
                    attempts,
                    GuardPauseReason::AttemptsExhausted,
                );
                self.log_trigger(GuardRuleTrigger {
                    at_ms: now_ms,
                    outcome: GuardRuleTriggerOutcome::AttemptsExhausted,
                    rule_kind: Some(GuardRuleTriggerKind::Enter),
                    rule_id: Some(rule_id),
                    rule_pattern: Some(rule_pattern),
                    attempt: attempts,
                    due_at_ms: None,
                });
                return Ok(event);
            }
            let due_at_ms = schedule_due(&rule.schedule, now_ms)?;
            self.snapshot.rule_attempts[index] =
                count.checked_add(1).ok_or(GuardError::InvalidSnapshot)?;
            self.snapshot.active_rule = Some(index);
            let attempt = attempts.checked_add(1).ok_or(GuardError::InvalidSnapshot)?;
            self.snapshot.state = GuardState::Waiting {
                failure_id,
                attempt,
                due_at_ms,
            };
            self.log_trigger(GuardRuleTrigger {
                at_ms: now_ms,
                outcome: GuardRuleTriggerOutcome::Scheduled,
                rule_kind: Some(GuardRuleTriggerKind::Enter),
                rule_id: Some(rule_id),
                rule_pattern: Some(rule_pattern),
                attempt,
                due_at_ms: Some(due_at_ms),
            });
            return Ok(GuardEvent::Waiting { due_at_ms, attempt });
        }
        if attempts >= self.snapshot.config.max_attempts {
            self.snapshot.state = GuardState::Paused {
                failure_id: Some(failure_id),
                attempts,
                reason: GuardPauseReason::AttemptsExhausted,
            };
            return Ok(GuardEvent::Paused(GuardPauseReason::AttemptsExhausted));
        }
        let attempt = attempts + 1;
        let due_at_ms = now_ms
            .checked_add(self.snapshot.config.retry_delay_ms)
            .ok_or(GuardError::ClockOverflow)?;
        self.snapshot.state = GuardState::Waiting {
            failure_id,
            attempt,
            due_at_ms,
        };
        Ok(GuardEvent::Waiting { due_at_ms, attempt })
    }

    fn log_trigger(&mut self, entry: GuardRuleTrigger) {
        if self.snapshot.trigger_log.len() == MAX_TRIGGER_LOG {
            self.snapshot.trigger_log.remove(0);
        }
        self.snapshot.trigger_log.push(entry);
    }

    /// Marks a continuation as submitted after its native or Host executor returned a positive
    /// acknowledgement.
    pub fn mark_submitted(&mut self) -> GuardEvent {
        let GuardState::Waiting {
            failure_id,
            attempt,
            ..
        } = self.snapshot.state
        else {
            return GuardEvent::Unchanged;
        };
        self.snapshot.state = GuardState::AwaitingResult {
            failure_id,
            attempt,
        };
        GuardEvent::Submitted { attempt }
    }

    pub fn record_success(&mut self) {
        self.snapshot.rule_attempts.fill(0);
        self.snapshot.active_rule = None;
        self.snapshot.state = GuardState::Armed { attempts: 0 };
    }

    /// Clears a paused state after a user has reviewed the uncertain condition. This never replays
    /// the prior continuation; a new explicit failure is still required.
    pub fn resume_after_review(&mut self) {
        self.snapshot.rule_attempts.fill(0);
        self.snapshot.active_rule = None;
        self.snapshot.state = GuardState::Armed { attempts: 0 };
    }

    fn attempts(&self) -> u32 {
        match self.snapshot.state {
            GuardState::Armed { attempts }
            | GuardState::Paused { attempts, .. }
            | GuardState::Waiting {
                attempt: attempts, ..
            }
            | GuardState::AwaitingResult {
                attempt: attempts, ..
            } => attempts,
        }
    }

    fn pause(
        &mut self,
        failure_id: Option<OperationId>,
        attempts: u32,
        reason: GuardPauseReason,
    ) -> GuardEvent {
        self.snapshot.state = GuardState::Paused {
            failure_id,
            attempts,
            reason,
        };
        GuardEvent::Paused(reason)
    }
}

fn schedule_due(schedule: &GuardRetrySchedule, now_ms: u64) -> Result<u64, GuardError> {
    match *schedule {
        GuardRetrySchedule::At { at_ms } => Ok(at_ms),
        GuardRetrySchedule::Interval { min_ms, max_ms } => now_ms
            .checked_add(rand::random_range(min_ms..=max_ms))
            .ok_or(GuardError::ClockOverflow),
    }
}

#[cfg(test)]
mod tests {
    use vibe_protocol::{GuardEnterRule, GuardStopRule};

    use super::*;

    #[test]
    fn native_executor_can_commit_a_confirmed_ack() {
        let mut guard = GuardCoordinator::new(GuardConfig {
            executor: GuardExecutorKind::NativeTool,
            managed_terminal: None,
            continuation: "continue safely".to_owned(),
            retry_delay_ms: 100,
            max_attempts: 3,
            retry_policy: None,
        })
        .expect("guard");
        guard
            .record_explicit_failure(OperationId::new(), 0)
            .expect("failure");
        assert_eq!(guard.mark_submitted(), GuardEvent::Submitted { attempt: 1 });
        assert!(matches!(
            guard.snapshot().state,
            GuardState::AwaitingResult { .. }
        ));
    }

    #[test]
    fn managed_terminal_executor_requires_an_explicit_generation_bound_target() {
        let target = ManagedTerminalTarget {
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
        };
        let guard = GuardCoordinator::new(GuardConfig {
            executor: GuardExecutorKind::ManagedTerminal,
            managed_terminal: Some(target),
            continuation: "continue safely".to_owned(),
            retry_delay_ms: 100,
            max_attempts: 3,
            retry_policy: None,
        })
        .expect("managed terminal guard");
        assert_eq!(guard.snapshot().config.managed_terminal, Some(target));
        assert!(
            GuardCoordinator::new(GuardConfig {
                executor: GuardExecutorKind::ManagedTerminal,
                managed_terminal: None,
                continuation: "continue safely".to_owned(),
                retry_delay_ms: 100,
                max_attempts: 3,
                retry_policy: None,
            })
            .is_err()
        );
    }

    #[test]
    fn executor_is_required_in_persisted_guard_config() {
        let value = serde_json::json!({
            "continuation": "continue safely",
            "retry_delay_ms": 100,
            "max_attempts": 3
        });
        assert!(serde_json::from_value::<GuardConfig>(value).is_err());
    }

    fn rule_guard(policy: GuardRetryPolicy) -> GuardCoordinator {
        GuardCoordinator::new(GuardConfig {
            executor: GuardExecutorKind::NativeTool,
            managed_terminal: None,
            continuation: "continue safely".to_owned(),
            retry_delay_ms: 1000,
            max_attempts: 3,
            retry_policy: Some(policy),
        })
        .expect("rule guard")
    }

    #[test]
    fn rule_preview_matches_real_guard_decisions_without_platform_calls() {
        use vibe_protocol::{GuardPreviewRequest, GuardRuleTriggerOutcome};
        let mut policy = GuardRetryPolicy::default();
        policy.enter[0].pattern = "(?i)timeout".into();
        policy.enter[0].max_attempts = Some(2);
        policy.enter[0].schedule = GuardRetrySchedule::Interval {
            min_ms: 1000,
            max_ms: 3000,
        };
        policy.stop.push(GuardStopRule {
            id: "fatal".into(),
            pattern: "fatal".into(),
        });
        for (detail, count) in [
            (Some("TIMEOUT"), 0),
            (Some("timeout fatal"), 0),
            (Some("timeout"), 2),
            (None, 0),
        ] {
            let request = GuardPreviewRequest {
                policy: policy.clone(),
                error_detail: detail.map(str::to_owned),
                now_ms: 10000,
                rule_attempts: vec![count],
            };
            let preview = crate::preview_retry_policy(&request).expect("preview");
            let mut guard = rule_guard(policy.clone());
            guard.snapshot.rule_attempts = vec![count];
            guard.snapshot.state = GuardState::Armed { attempts: count };
            guard
                .record_failure_with_detail(OperationId::new(), 10000, detail)
                .expect("actual decision");
            let actual = guard.snapshot.trigger_log.last().expect("trigger");
            assert_eq!(actual.outcome, preview.outcome);
            assert_eq!(actual.rule_id, preview.rule_id);
            if preview.outcome == GuardRuleTriggerOutcome::Scheduled {
                assert!(
                    (preview.earliest_at_ms.expect("early")..=preview.latest_at_ms.expect("late"))
                        .contains(&actual.due_at_ms.expect("due"))
                );
            }
        }
        policy.enter[0].pattern = "*".into();
        policy.enter[0].schedule = GuardRetrySchedule::At { at_ms: 20000 };
        policy.enter[0].max_attempts = Some(1);
        let mut request = GuardPreviewRequest {
            policy,
            error_detail: None,
            now_ms: 10000,
            rule_attempts: vec![0],
        };
        assert_eq!(
            crate::preview_retry_policy(&request)
                .expect("future")
                .earliest_at_ms,
            Some(20000)
        );
        request.now_ms = 20000;
        assert_eq!(
            crate::preview_retry_policy(&request)
                .expect("expired")
                .outcome,
            GuardRuleTriggerOutcome::NoMatch
        );
        request.policy.enter[0].pattern = "[".into();
        assert_eq!(
            crate::preview_retry_policy(&request),
            Err(GuardError::InvalidConfig)
        );
    }

    #[test]
    fn stop_rule_precedes_first_matching_entry_and_missing_detail_only_matches_wildcard() {
        let policy = GuardRetryPolicy {
            enter: vec![
                GuardEnterRule {
                    id: "first".into(),
                    pattern: "timeout".into(),
                    schedule: GuardRetrySchedule::Interval {
                        min_ms: 2000,
                        max_ms: 2000,
                    },
                    max_attempts: Some(2),
                },
                GuardEnterRule {
                    id: "fallback".into(),
                    pattern: "*".into(),
                    schedule: GuardRetrySchedule::Interval {
                        min_ms: 1000,
                        max_ms: 1000,
                    },
                    max_attempts: None,
                },
            ],
            stop: vec![GuardStopRule {
                id: "fatal".into(),
                pattern: "fatal".into(),
            }],
        };
        let mut guard = rule_guard(policy.clone());
        assert_eq!(
            guard.record_failure_with_detail(OperationId::new(), 100, Some("fatal timeout")),
            Ok(GuardEvent::Paused(GuardPauseReason::StopRuleMatched))
        );
        assert_eq!(
            guard.snapshot().trigger_log[0].rule_id.as_deref(),
            Some("fatal")
        );
        assert_eq!(
            guard.snapshot().trigger_log[0].outcome,
            GuardRuleTriggerOutcome::Stopped
        );
        assert!(
            !serde_json::to_string(guard.snapshot())
                .unwrap()
                .contains("fatal timeout")
        );
        let mut guard = rule_guard(policy);
        assert_eq!(
            guard.record_failure_with_detail(OperationId::new(), 100, Some("timeout")),
            Ok(GuardEvent::Waiting {
                due_at_ms: 2100,
                attempt: 1
            })
        );
        guard.mark_submitted();
        assert_eq!(
            guard.record_failure_with_detail(OperationId::new(), 3000, None),
            Ok(GuardEvent::Waiting {
                due_at_ms: 4000,
                attempt: 2
            })
        );
        assert_eq!(guard.snapshot().rule_attempts, vec![1, 1]);
        assert_eq!(guard.snapshot().trigger_log.len(), 2);
        assert_eq!(
            guard.snapshot().trigger_log[0].rule_id.as_deref(),
            Some("first")
        );
        assert_eq!(
            guard.snapshot().trigger_log[1].rule_id.as_deref(),
            Some("fallback")
        );
    }

    #[test]
    fn one_time_rule_expires_and_rule_counters_survive_restore_then_reset_on_success() {
        let policy = GuardRetryPolicy {
            enter: vec![
                GuardEnterRule {
                    id: "once".into(),
                    pattern: "*".into(),
                    schedule: GuardRetrySchedule::At { at_ms: 5000 },
                    max_attempts: Some(1),
                },
                GuardEnterRule {
                    id: "later".into(),
                    pattern: "*".into(),
                    schedule: GuardRetrySchedule::Interval {
                        min_ms: 1000,
                        max_ms: 1000,
                    },
                    max_attempts: Some(1),
                },
            ],
            stop: vec![],
        };
        let mut guard = rule_guard(policy);
        assert_eq!(
            guard.record_explicit_failure(OperationId::new(), 100),
            Ok(GuardEvent::Waiting {
                due_at_ms: 5000,
                attempt: 1
            })
        );
        guard.mark_submitted();
        let mut restored = GuardCoordinator::restore(guard.snapshot().clone()).expect("restore");
        assert_eq!(
            restored.record_explicit_failure(OperationId::new(), 6000),
            Ok(GuardEvent::Waiting {
                due_at_ms: 7000,
                attempt: 2
            })
        );
        restored.mark_submitted();
        assert_eq!(
            restored.record_explicit_failure(OperationId::new(), 8000),
            Ok(GuardEvent::Paused(GuardPauseReason::AttemptsExhausted))
        );
        restored.record_success();
        assert_eq!(restored.snapshot().rule_attempts, vec![0, 0]);
    }

    #[test]
    fn trigger_log_is_bounded_persisted_and_duplicate_failures_do_not_append() {
        let mut guard = rule_guard(GuardRetryPolicy::default());
        let first = OperationId::new();
        guard.record_explicit_failure(first, 100).unwrap();
        guard.record_explicit_failure(first, 100).unwrap();
        assert_eq!(guard.snapshot().trigger_log.len(), 1);
        guard.mark_submitted();
        for index in 1..=70 {
            guard
                .record_explicit_failure(OperationId::new(), 100 + index * 2000)
                .unwrap();
            guard.mark_submitted();
        }
        assert_eq!(guard.snapshot().trigger_log.len(), MAX_TRIGGER_LOG);
        let json = serde_json::to_string(guard.snapshot()).unwrap();
        let restored = GuardCoordinator::restore(serde_json::from_str(&json).unwrap()).unwrap();
        assert_eq!(restored.snapshot().trigger_log.len(), MAX_TRIGGER_LOG);
        assert_eq!(restored.snapshot().trigger_log[0].at_ms, 100 + 7 * 2000);
    }

    #[test]
    fn random_interval_is_bounded_and_invalid_regex_is_rejected() {
        let mut policy = GuardRetryPolicy::default();
        policy.enter[0].schedule = GuardRetrySchedule::Interval {
            min_ms: 2000,
            max_ms: 4000,
        };
        for _ in 0..20 {
            let mut guard = rule_guard(policy.clone());
            let GuardEvent::Waiting { due_at_ms, .. } = guard
                .record_explicit_failure(OperationId::new(), 100)
                .expect("schedule")
            else {
                panic!("not waiting")
            };
            assert!((2100..=4100).contains(&due_at_ms));
        }
        policy.enter[0].pattern = "[".into();
        assert_eq!(
            GuardCoordinator::new(GuardConfig {
                executor: GuardExecutorKind::NativeTool,
                managed_terminal: None,
                continuation: "x".into(),
                retry_delay_ms: 1000,
                max_attempts: 1,
                retry_policy: Some(policy)
            })
            .err(),
            Some(GuardError::InvalidConfig)
        );
    }
}
