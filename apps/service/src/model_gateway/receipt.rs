use super::{Entry, GatewayError, Slot};
use std::sync::Mutex;
use vibe_model_router::{Affinity, MAX_GROUP_MEMBERS, Route};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportPhase {
    Ready,
    Sending,
    Streaming,
    AwaitingContinuation,
    Finished(TurnOutcome),
}

/// No credentials, URLs or conversation content. A gateway receipt does not attest to the
/// actual implementation behind a third-party relay's model name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnReceipt {
    pub attempts: Vec<Affinity>,
    pub writer: Option<Affinity>,
    pub completed_responses: u64,
    pub phase: TransportPhase,
}

impl Default for TurnReceipt {
    fn default() -> Self {
        Self {
            attempts: Vec::new(),
            writer: None,
            completed_responses: 0,
            phase: TransportPhase::Ready,
        }
    }
}

impl Entry {
    pub(super) fn receipt(&self) -> Result<TurnReceipt, GatewayError> {
        Ok(self
            .receipt
            .lock()
            .map_err(|_| GatewayError::Unavailable)?
            .clone())
    }

    pub(super) fn attempted(&self, route: &Route) -> Result<(), GatewayError> {
        let mut receipt = lock(&self.receipt)?;
        if matches!(receipt.phase, TransportPhase::Finished(_)) {
            return Err(GatewayError::InvalidNativeState);
        }
        let writer = route.affinity(self.api);
        if receipt.attempts.last() != Some(&writer) {
            if receipt.attempts.len() >= MAX_GROUP_MEMBERS {
                return Err(GatewayError::InvalidNativeState);
            }
            receipt.attempts.push(writer);
        }
        receipt.phase = TransportPhase::Sending;
        Ok(())
    }

    pub(super) fn committed(&self, route: &Route) -> Result<(), GatewayError> {
        let mut receipt = lock(&self.receipt)?;
        let writer = route.affinity(self.api);
        if matches!(receipt.phase, TransportPhase::Finished(_))
            || receipt.writer.as_ref().is_some_and(|old| *old != writer)
        {
            return Err(GatewayError::InvalidNativeState);
        }
        receipt.writer = Some(writer);
        receipt.phase = TransportPhase::Streaming;
        Ok(())
    }

    pub(super) fn response_finished(&self) -> Result<(), GatewayError> {
        let mut receipt = lock(&self.receipt)?;
        if receipt.phase != TransportPhase::Streaming {
            return Err(GatewayError::InvalidNativeState);
        }
        receipt.completed_responses = receipt.completed_responses.saturating_add(1);
        receipt.phase = TransportPhase::AwaitingContinuation;
        Ok(())
    }

    pub(super) fn record_outcome(&self, outcome: TurnOutcome) {
        let mut changed = false;
        if let Ok(mut receipt) = self.receipt.lock()
            && !matches!(receipt.phase, TransportPhase::Finished(_))
        {
            receipt.phase = TransportPhase::Finished(outcome);
            changed = true;
        }
        if changed
            && outcome != TurnOutcome::Completed
            && let Some(messages) = &self.messages
        {
            messages.failed.send_replace(true);
        }
    }

    pub(super) fn finish(&self, outcome: TurnOutcome) -> Result<TurnReceipt, GatewayError> {
        // Same ordering as Exchange::ready: the slot serializes EOF against native completion.
        let mut slot = lock(&self.slot)?;
        let mut receipt = lock(&self.receipt)?;
        if matches!(receipt.phase, TransportPhase::Finished(prior) if prior != outcome) {
            return Err(GatewayError::InvalidNativeState);
        }
        if outcome == TurnOutcome::Completed
            && (!matches!(*slot, Slot::Ready(_))
                || receipt.phase != TransportPhase::AwaitingContinuation
                || receipt.completed_responses == 0
                || receipt.writer.is_none())
        {
            return Err(GatewayError::InvalidNativeState);
        }
        receipt.phase = TransportPhase::Finished(outcome);
        self.revoked.send_replace(true);
        *slot = Slot::Finished;
        Ok(receipt.clone())
    }
}

fn lock<T>(value: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, GatewayError> {
    value.lock().map_err(|_| GatewayError::Unavailable)
}
