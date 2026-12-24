//! Pure scheduling: observations are evidence, never guesses based on lack of output.
use jiff::{
    Timestamp,
    civil::Time,
    tz::{AmbiguousOffset, TimeZone},
};
use serde::{Deserialize, Serialize};
use vibe_protocol::{
    AutomationConfig, AutomationDetail, AutomationExecution, AutomationOutcome, AutomationSchedule,
    AutomationState, AutomationSummary, OperationId, Revision,
};

pub const EXECUTION_WINDOW_MS: u64 = 30_000;
pub const MAX_HISTORY: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    /// Only a confirmed idle/completed native turn may establish this baseline.
    Idle(String),
    Busy,
    Unknown,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationJob {
    pub config: AutomationConfig,
    pub enabled: bool,
    pub next_due_at_ms: Option<u64>,
    pub sent_count: u32,
    pub pause_reason: Option<String>,
    pub pending: Option<AutomationExecution>,
    pub completed: bool,
    pub history: Vec<AutomationExecution>,
    #[serde(default)]
    awaiting_turn: Option<String>,
}

/// Checks bounds and timezone names without consulting a platform clock.
/// # Errors
/// Returns a stable, non-sensitive validation reason.
pub fn validate(config: &AutomationConfig) -> Result<(), &'static str> {
    if config.id.is_nil()
        || config.text.trim().is_empty()
        || config.text.len() > 8192
        || config.text.contains('\0')
        || config.max_sends == Some(0)
        || config.session_id.as_str().len() > 256
    {
        return Err("invalid_automation_config");
    }
    match &config.schedule {
        AutomationSchedule::Interval {
            every_ms,
            start_at_ms,
        } if !(60_000..=31_536_000_000).contains(every_ms)
            || *start_at_ms > 253_402_214_400_000 =>
        {
            Err("invalid_interval")
        }
        AutomationSchedule::Once { at_ms } if *at_ms > 253_402_214_400_000 => Err("invalid_time"),
        AutomationSchedule::Daily {
            hour,
            minute,
            time_zone,
        } if *hour > 23
            || *minute > 59
            || time_zone.len() > 128
            || TimeZone::get(time_zone).is_err() =>
        {
            Err("invalid_time_zone")
        }
        _ => Ok(()),
    }
}

/// Computes the first occurrence strictly after `after_ms`.
#[must_use]
pub fn next_after(schedule: &AutomationSchedule, after_ms: u64) -> Option<u64> {
    match schedule {
        AutomationSchedule::Once { at_ms } => (*at_ms > after_ms).then_some(*at_ms),
        AutomationSchedule::Interval {
            start_at_ms,
            every_ms,
        } => {
            if *every_ms == 0 {
                return None;
            }
            if *start_at_ms > after_ms {
                return Some(*start_at_ms);
            }
            let steps = (after_ms - start_at_ms)
                .checked_div(*every_ms)?
                .checked_add(1)?;
            start_at_ms.checked_add(steps.checked_mul(*every_ms)?)
        }
        AutomationSchedule::Daily {
            hour,
            minute,
            time_zone,
        } => {
            let tz = TimeZone::get(time_zone).ok()?;
            let stamp = Timestamp::from_millisecond(i64::try_from(after_ms).ok()?).ok()?;
            let mut date = stamp.to_zoned(tz.clone()).date();
            for _ in 0..370 {
                let datetime = date.to_datetime(
                    Time::new(i8::try_from(*hour).ok()?, i8::try_from(*minute).ok()?, 0, 0).ok()?,
                );
                let ambiguous = tz.to_ambiguous_timestamp(datetime);
                // Gaps are skipped; a fold uses only its first occurrence.
                if !matches!(ambiguous.offset(), AmbiguousOffset::Gap { .. }) {
                    let at = u64::try_from(ambiguous.earlier().ok()?.as_millisecond()).ok()?;
                    if at > after_ms {
                        return Some(at);
                    }
                }
                date = date.tomorrow().ok()?;
            }
            None
        }
    }
}

impl AutomationJob {
    /// Creates disabled or explicitly enabled intent; no observation is implied.
    #[must_use]
    pub fn new(config: AutomationConfig, enabled: bool, now: u64) -> Self {
        Self {
            next_due_at_ms: next_after(&config.schedule, now),
            config,
            enabled,
            sent_count: 0,
            pause_reason: None,
            pending: None,
            completed: false,
            history: Vec::new(),
            awaiting_turn: None,
        }
    }

    #[must_use]
    pub fn detail(&self, revision: Revision) -> AutomationDetail {
        let state = if self.pending.is_some() {
            AutomationState::AwaitingResult
        } else if self.pause_reason.is_some() {
            AutomationState::Paused
        } else if self.completed {
            AutomationState::Completed
        } else if !self.enabled {
            AutomationState::Disabled
        } else if self.next_due_at_ms.is_some() {
            AutomationState::Scheduled
        } else {
            AutomationState::Observing
        };
        AutomationDetail {
            summary: AutomationSummary {
                id: self.config.id,
                session_id: self.config.session_id.clone(),
                schedule: self.config.schedule.clone(),
                revision,
                enabled: self.enabled,
                state,
                next_due_at_ms: self.next_due_at_ms,
                sent_count: self.sent_count,
                max_sends: self.config.max_sends,
                pause_reason: self.pause_reason.clone(),
                last_execution: self.history.last().cloned(),
            },
            config: self.config.clone(),
            history: self.history.clone(),
        }
    }

    /// Restart and observation discontinuities never create catch-up inputs.
    pub fn recover(&mut self, now: u64) {
        if let Some(mut execution) = self.pending.take() {
            execution.outcome = AutomationOutcome::OutcomeUnknown;
            execution.reason = Some("restart_during_send".into());
            self.record(execution);
            self.pause_reason = Some("outcome_unknown".into());
        }
        if self.next_due_at_ms.is_some_and(|due| due <= now) {
            self.skip(now, AutomationOutcome::Missed, "observation_gap");
        }
    }

    /// Editing preserves the last submitted turn barrier and the execution history.
    pub fn reconfigure(&mut self, config: AutomationConfig, enabled: bool, now: u64) {
        self.config = config;
        self.enabled = enabled;
        self.completed = false;
        self.advance(now);
    }

    #[must_use]
    pub fn waiting_for_turn(&self, identity: &str) -> bool {
        self.awaiting_turn.as_deref() == Some(identity)
    }

    /// Returns true only when the caller should stage a new, unique send.
    pub fn observe(&mut self, now: u64, observation: &Observation) -> bool {
        if !self.enabled || self.completed || self.pause_reason.is_some() || self.pending.is_some()
        {
            return false;
        }
        if self
            .config
            .max_sends
            .is_some_and(|limit| self.sent_count >= limit)
        {
            self.completed = true;
            self.next_due_at_ms = None;
            return false;
        }
        if matches!(observation, Observation::Missing) {
            self.pause_reason = Some("target_missing".into());
            return false;
        }
        let Some(due) = self.next_due_at_ms else {
            return false;
        };
        if due > now {
            return false;
        }
        if now.saturating_sub(due) > EXECUTION_WINDOW_MS {
            self.skip(now, AutomationOutcome::Missed, "execution_window_elapsed");
            return false;
        }
        if !matches!(observation, Observation::Idle(_)) {
            self.skip(now, AutomationOutcome::SkippedBusy, "session_not_idle");
            return false;
        }
        true
    }

    /// Must be persisted before invoking any tool or input primitive.
    pub fn stage(&mut self, now: u64, operation_id: OperationId, idle_identity: String) {
        self.pending = Some(AutomationExecution {
            operation_id,
            due_at_ms: self.next_due_at_ms.unwrap_or(now),
            at_ms: now,
            outcome: AutomationOutcome::OutcomeUnknown,
            reason: None,
        });
        self.awaiting_turn = Some(idle_identity);
    }

    pub fn finish(&mut self, now: u64, outcome: AutomationOutcome, reason: Option<String>) {
        let Some(mut execution) = self.pending.take() else {
            return;
        };
        execution.at_ms = now;
        execution.outcome = outcome;
        execution.reason = reason;
        self.record(execution);
        match outcome {
            AutomationOutcome::Sent => {
                self.sent_count = self.sent_count.saturating_add(1);
                self.advance(now);
            }
            AutomationOutcome::OutcomeUnknown => self.pause_reason = Some("outcome_unknown".into()),
            _ => self.pause_reason = Some("send_failed".into()),
        }
        if self
            .config
            .max_sends
            .is_some_and(|limit| self.sent_count >= limit)
        {
            self.completed = true;
            self.next_due_at_ms = None;
        }
    }

    /// Explicit review acknowledges uncertain input; only future occurrences may run.
    pub fn review(&mut self, now: u64) {
        self.awaiting_turn = None;
        self.resume(now);
    }

    pub fn resume(&mut self, now: u64) {
        self.pause_reason = None;
        self.enabled = true;
        self.completed = false;
        self.advance(now);
    }

    fn advance(&mut self, now: u64) {
        self.next_due_at_ms = next_after(&self.config.schedule, now);
        if matches!(self.config.schedule, AutomationSchedule::Once { .. })
            && self.next_due_at_ms.is_none()
        {
            self.completed = true;
        }
    }

    fn skip(&mut self, now: u64, outcome: AutomationOutcome, reason: &str) {
        self.record(AutomationExecution {
            operation_id: OperationId::new(),
            due_at_ms: self.next_due_at_ms.unwrap_or(now),
            at_ms: now,
            outcome,
            reason: Some(reason.into()),
        });
        self.advance(now);
    }

    fn record(&mut self, execution: AutomationExecution) {
        self.history.push(execution);
        if self.history.len() > MAX_HISTORY {
            self.history.drain(..self.history.len() - MAX_HISTORY);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(schedule: AutomationSchedule) -> AutomationConfig {
        AutomationConfig {
            id: "11111111-1111-4111-8111-111111111111".parse().unwrap(),
            session_id: "codex:0123456789ab:11111111-1111-4111-8111-111111111111"
                .parse()
                .unwrap(),
            schedule,
            text: "private message".into(),
            max_sends: None,
            builtin_target: None,
        }
    }
    #[test]
    fn review_resumes_future_occurrences_without_replaying_unknown_input() {
        let mut job = AutomationJob::new(
            config(AutomationSchedule::Interval {
                start_at_ms: 60_000,
                every_ms: 60_000,
            }),
            true,
            0,
        );
        assert!(job.observe(60_000, &Observation::Idle("turn1".into())));
        job.stage(60_000, OperationId::new(), "turn1".into());
        job.finish(60_001, AutomationOutcome::OutcomeUnknown, None);
        job.reconfigure(job.config.clone(), false, 70_000);
        assert!(job.waiting_for_turn("turn1"));
        assert!(job.pause_reason.is_some());
        job.review(100_000);
        assert!(!job.waiting_for_turn("turn1"));
        assert_eq!(job.next_due_at_ms, Some(120_000));
        assert!(!job.observe(119_999, &Observation::Idle("turn1".into())));
        assert!(job.observe(120_000, &Observation::Idle("turn1".into())));
        assert_eq!(job.history.len(), 1);
        assert_eq!(job.sent_count, 0);
    }

    #[test]
    fn busy_skips_and_restart_does_not_catch_up_or_replay() {
        let mut job = AutomationJob::new(
            config(AutomationSchedule::Interval {
                start_at_ms: 60_000,
                every_ms: 60_000,
            }),
            true,
            0,
        );
        assert!(!job.observe(60_000, &Observation::Busy));
        assert_eq!(job.history[0].outcome, AutomationOutcome::SkippedBusy);
        job.recover(300_000);
        assert_eq!(job.next_due_at_ms, Some(360_000));
        assert!(job.observe(360_000, &Observation::Idle("a".into())));
        job.stage(360_000, OperationId::new(), "a".into());
        let mut restored: AutomationJob =
            serde_json::from_str(&serde_json::to_string(&job).unwrap()).unwrap();
        restored.recover(360_001);
        assert_eq!(restored.pause_reason.as_deref(), Some("outcome_unknown"));
        assert!(!restored.observe(420_000, &Observation::Idle("b".into())));
    }
    #[test]
    fn daily_skips_dst_gap_and_does_not_repeat_fold() {
        let ms = |s: &str| u64::try_from(s.parse::<Timestamp>().unwrap().as_millisecond()).unwrap();
        let schedule = AutomationSchedule::Daily {
            hour: 2,
            minute: 30,
            time_zone: "America/New_York".into(),
        };
        assert_eq!(
            next_after(&schedule, ms("2026-03-08T00:00:00Z")),
            Some(ms("2026-03-09T06:30:00Z"))
        );
        let schedule = AutomationSchedule::Daily {
            hour: 1,
            minute: 30,
            time_zone: "America/New_York".into(),
        };
        assert_eq!(
            next_after(&schedule, ms("2026-11-01T05:30:00Z")),
            Some(ms("2026-11-02T06:30:00Z"))
        );
    }
    #[test]
    fn limits_and_deadlines_are_bounded_and_debug_is_private() {
        let mut cfg = config(AutomationSchedule::Once { at_ms: 1 });
        cfg.max_sends = Some(1);
        assert!(validate(&cfg).is_ok());
        assert!(!format!("{cfg:?}").contains("private message"));
        let mut job = AutomationJob::new(cfg, true, 0);
        assert!(!job.observe(30_002, &Observation::Idle("a".into())));
        assert!(job.completed);
        assert_eq!(job.history[0].outcome, AutomationOutcome::Missed);
        assert!(
            validate(&config(AutomationSchedule::Interval {
                start_at_ms: 0,
                every_ms: 1
            }))
            .is_err()
        );
    }
}
