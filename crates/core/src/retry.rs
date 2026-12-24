use crate::GuardError;
use vibe_protocol::{
    GuardPreviewRequest, GuardPreviewResult, GuardRetryPolicy, GuardRetrySchedule,
    GuardRuleTriggerKind, GuardRuleTriggerOutcome,
};

pub(crate) fn validate_retry_policy(policy: &GuardRetryPolicy) -> Result<(), GuardError> {
    if policy.enter.is_empty() || policy.enter.len() > 32 || policy.stop.len() > 32 {
        return Err(GuardError::InvalidConfig);
    }
    let mut ids = std::collections::HashSet::new();
    for rule in &policy.enter {
        if !ids.insert(&rule.id)
            || rule.id.is_empty()
            || rule.id.len() > 128
            || !valid_pattern(&rule.pattern)
            || rule.max_attempts == Some(0)
            || matches!(rule.schedule, GuardRetrySchedule::Interval { min_ms, max_ms } if min_ms < 1000 || max_ms > 86_400_000 || min_ms > max_ms)
            || matches!(rule.schedule, GuardRetrySchedule::At { at_ms: 0 })
            || matches!(rule.schedule, GuardRetrySchedule::At { .. })
                && rule.max_attempts != Some(1)
        {
            return Err(GuardError::InvalidConfig);
        }
    }
    for rule in &policy.stop {
        if !ids.insert(&rule.id)
            || rule.id.is_empty()
            || rule.id.len() > 128
            || !valid_pattern(&rule.pattern)
        {
            return Err(GuardError::InvalidConfig);
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum RuleSelection {
    Stop(usize),
    Enter(usize),
    Exhausted(usize),
    NoMatch,
}

pub(crate) fn select_retry_rule(
    policy: &GuardRetryPolicy,
    detail: Option<&str>,
    now_ms: u64,
    attempts: &[u32],
) -> RuleSelection {
    if let Some(index) = policy
        .stop
        .iter()
        .position(|rule| pattern_matches(&rule.pattern, detail))
    {
        return RuleSelection::Stop(index);
    }
    let Some((index, rule)) = policy.enter.iter().enumerate().find(|(_, rule)| {
        pattern_matches(&rule.pattern, detail)
            && !matches!(rule.schedule, GuardRetrySchedule::At { at_ms } if at_ms <= now_ms)
    }) else {
        return RuleSelection::NoMatch;
    };
    if rule
        .max_attempts
        .is_some_and(|max| attempts.get(index).copied().unwrap_or(0) >= max)
    {
        RuleSelection::Exhausted(index)
    } else {
        RuleSelection::Enter(index)
    }
}

/// Evaluates a sample with exactly the rule selection used by the running guard. No platform,
/// random generator, persistence, or input executor is accessed.
/// # Errors
/// Rejects invalid rules, oversized samples/counters and overflowing time/attempt values.
pub fn preview_retry_policy(
    request: &GuardPreviewRequest,
) -> Result<GuardPreviewResult, GuardError> {
    validate_retry_policy(&request.policy)?;
    if request
        .error_detail
        .as_ref()
        .is_some_and(|text| text.len() > 8192)
        || (!request.rule_attempts.is_empty()
            && request.rule_attempts.len() != request.policy.enter.len())
    {
        return Err(GuardError::InvalidConfig);
    }
    let attempts = request
        .rule_attempts
        .iter()
        .try_fold(0u32, |sum, count| sum.checked_add(*count))
        .ok_or(GuardError::InvalidSnapshot)?;
    let selection = select_retry_rule(
        &request.policy,
        request.error_detail.as_deref(),
        request.now_ms,
        &request.rule_attempts,
    );
    let mut result = GuardPreviewResult {
        outcome: GuardRuleTriggerOutcome::NoMatch,
        rule_kind: None,
        rule_index: None,
        rule_id: None,
        attempt: attempts,
        earliest_at_ms: None,
        latest_at_ms: None,
    };
    match selection {
        RuleSelection::Stop(index) => {
            result.outcome = GuardRuleTriggerOutcome::Stopped;
            result.rule_kind = Some(GuardRuleTriggerKind::Stop);
            result.rule_index = Some(index);
            result.rule_id = Some(request.policy.stop[index].id.clone());
        }
        RuleSelection::Enter(index) | RuleSelection::Exhausted(index) => {
            result.rule_kind = Some(GuardRuleTriggerKind::Enter);
            result.rule_index = Some(index);
            result.rule_id = Some(request.policy.enter[index].id.clone());
            if matches!(selection, RuleSelection::Exhausted(_)) {
                result.outcome = GuardRuleTriggerOutcome::AttemptsExhausted;
            } else {
                result.outcome = GuardRuleTriggerOutcome::Scheduled;
                result.attempt = attempts.checked_add(1).ok_or(GuardError::InvalidSnapshot)?;
                let (early, late) = match request.policy.enter[index].schedule {
                    GuardRetrySchedule::At { at_ms } => (at_ms, at_ms),
                    GuardRetrySchedule::Interval { min_ms, max_ms } => (
                        request
                            .now_ms
                            .checked_add(min_ms)
                            .ok_or(GuardError::ClockOverflow)?,
                        request
                            .now_ms
                            .checked_add(max_ms)
                            .ok_or(GuardError::ClockOverflow)?,
                    ),
                };
                result.earliest_at_ms = Some(early);
                result.latest_at_ms = Some(late);
            }
        }
        RuleSelection::NoMatch => {}
    }
    Ok(result)
}

fn valid_pattern(pattern: &str) -> bool {
    !pattern.is_empty()
        && pattern.len() <= 512
        && (pattern == "*"
            || regex::RegexBuilder::new(pattern)
                .size_limit(1 << 20)
                .build()
                .is_ok())
}

fn pattern_matches(pattern: &str, detail: Option<&str>) -> bool {
    if pattern == "*" {
        return true;
    }
    detail.is_some_and(|text| {
        regex::RegexBuilder::new(pattern)
            .size_limit(1 << 20)
            .build()
            .is_ok_and(|regex| regex.is_match(text))
    })
}
