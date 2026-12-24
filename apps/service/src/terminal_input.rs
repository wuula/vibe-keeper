//! Bounded in-memory idempotency for terminal input operations.
//!
//! Terminal keystrokes are high-frequency and short-lived. Persisting a seven-day receipt for
//! every key adds write amplification without improving safety, because input is never replayed
//! automatically after an unknown outcome. This window keeps recent operation identities in
//! memory only; a Service restart intentionally forgets them.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use vibe_protocol::{OperationId, TerminalInputResult};
use vibe_storage::RequestDigest;

use super::{ApiError, ErrorCode, ServiceState, internal_error};

const INPUT_OPERATION_CAPACITY: usize = 1024;
const INPUT_OPERATION_TTL: Duration = Duration::from_secs(10 * 60);

/// Outcome of registering an input operation identity.
#[derive(Debug)]
pub(crate) enum InputBegin {
    /// This identity is new and the caller owns delivery.
    Proceed,
    /// The same request already succeeded; return the original acknowledgement.
    Replay(TerminalInputResult),
    /// The same request previously failed with this code.
    Failed(ErrorCode),
    /// The same request is still in flight or ended with an unknown outcome.
    OutcomeUnknown,
}

struct InputOperation {
    digest: RequestDigest,
    state: InputOperationState,
    recorded_at: Instant,
}

enum InputOperationState {
    Pending,
    Succeeded(TerminalInputResult),
    Failed(ErrorCode),
    OutcomeUnknown,
}

#[derive(Default)]
pub(crate) struct InputOperationWindow {
    entries: HashMap<OperationId, InputOperation>,
    order: VecDeque<OperationId>,
}

impl InputOperationWindow {
    /// Registers an operation or reports the recorded outcome.
    ///
    /// # Errors
    ///
    /// Returns a conflict when the same identity is reused for a different request.
    pub(crate) fn begin(
        &mut self,
        operation_id: OperationId,
        digest: RequestDigest,
    ) -> Result<InputBegin, ApiError> {
        let now = Instant::now();
        self.prune_expired(now);
        if let Some(existing) = self.entries.get(&operation_id) {
            if existing.digest != digest {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "operation id is already bound to different terminal input",
                    false,
                ));
            }
            let outcome = match &existing.state {
                InputOperationState::Pending | InputOperationState::OutcomeUnknown => {
                    InputBegin::OutcomeUnknown
                }
                InputOperationState::Succeeded(result) => InputBegin::Replay(result.clone()),
                InputOperationState::Failed(code) => InputBegin::Failed(*code),
            };
            self.touch(operation_id);
            return Ok(outcome);
        }
        self.entries.insert(
            operation_id,
            InputOperation {
                digest,
                state: InputOperationState::Pending,
                recorded_at: now,
            },
        );
        self.touch(operation_id);
        self.enforce_capacity();
        Ok(InputBegin::Proceed)
    }

    pub(crate) fn succeed(&mut self, operation_id: OperationId, result: TerminalInputResult) {
        self.resolve(operation_id, InputOperationState::Succeeded(result));
    }

    pub(crate) fn fail(&mut self, operation_id: OperationId, code: ErrorCode) {
        self.resolve(operation_id, InputOperationState::Failed(code));
    }

    pub(crate) fn unknown(&mut self, operation_id: OperationId) {
        self.resolve(operation_id, InputOperationState::OutcomeUnknown);
    }

    fn resolve(&mut self, operation_id: OperationId, state: InputOperationState) {
        if let Some(entry) = self.entries.get_mut(&operation_id) {
            entry.state = state;
            self.touch(operation_id);
        }
    }

    fn prune_expired(&mut self, now: Instant) {
        let mut expired = Vec::new();
        for (operation_id, entry) in &self.entries {
            if now.saturating_duration_since(entry.recorded_at) > INPUT_OPERATION_TTL {
                expired.push(*operation_id);
            }
        }
        if expired.is_empty() {
            return;
        }
        for operation_id in expired {
            self.entries.remove(&operation_id);
        }
        self.order
            .retain(|operation_id| self.entries.contains_key(operation_id));
    }

    fn touch(&mut self, operation_id: OperationId) {
        if let Some(index) = self
            .order
            .iter()
            .position(|candidate| *candidate == operation_id)
        {
            self.order.remove(index);
        }
        self.order.push_back(operation_id);
    }

    fn enforce_capacity(&mut self) {
        while self.entries.len() > INPUT_OPERATION_CAPACITY {
            let Some(operation_id) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&operation_id);
        }
    }
}

impl ServiceState {
    pub(super) fn succeed_input_operation(
        &self,
        operation_id: OperationId,
        result: TerminalInputResult,
    ) -> Result<(), ApiError> {
        self.input_operations
            .lock()
            .map_err(|_| internal_error())?
            .succeed(operation_id, result);
        Ok(())
    }

    pub(super) fn fail_input_operation(
        &self,
        operation_id: OperationId,
        code: ErrorCode,
    ) -> Result<(), ApiError> {
        self.input_operations
            .lock()
            .map_err(|_| internal_error())?
            .fail(operation_id, code);
        Ok(())
    }

    pub(super) fn unknown_input_operation(
        &self,
        operation_id: OperationId,
    ) -> Result<(), ApiError> {
        self.input_operations
            .lock()
            .map_err(|_| internal_error())?
            .unknown(operation_id);
        Ok(())
    }
}

#[cfg(test)]
use vibe_protocol::{HostInputAck, InputDisposition};

#[cfg(test)]
fn result(operation_id: OperationId, sequence: u64) -> TerminalInputResult {
    TerminalInputResult {
        acknowledgement: HostInputAck {
            operation_id,
            sequence,
            disposition: InputDisposition::Confirmed,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_same_digest_and_conflicts_on_different_digest() {
        let mut window = InputOperationWindow::default();
        let operation_id = OperationId::new();
        let digest = RequestDigest::sha256(b"first");
        assert!(matches!(
            window.begin(operation_id, digest).expect("begin"),
            InputBegin::Proceed
        ));
        assert!(matches!(
            window.begin(operation_id, digest).expect("pending"),
            InputBegin::OutcomeUnknown
        ));
        window.succeed(operation_id, result(operation_id, 1));
        let InputBegin::Replay(replay) = window.begin(operation_id, digest).expect("replay") else {
            panic!("expected replay");
        };
        assert_eq!(replay.acknowledgement.sequence, 1);
        let conflict = window
            .begin(operation_id, RequestDigest::sha256(b"second"))
            .expect_err("conflict");
        assert_eq!(conflict.code, ErrorCode::Conflict);
    }

    #[test]
    fn keeps_recent_failures_and_unknowns() {
        let mut window = InputOperationWindow::default();
        let failed_id = OperationId::new();
        let failed_digest = RequestDigest::sha256(b"failed");
        window.begin(failed_id, failed_digest).expect("begin");
        window.fail(failed_id, ErrorCode::StaleTarget);
        assert!(matches!(
            window.begin(failed_id, failed_digest).expect("failed"),
            InputBegin::Failed(ErrorCode::StaleTarget)
        ));

        let unknown_id = OperationId::new();
        let unknown_digest = RequestDigest::sha256(b"unknown");
        window.begin(unknown_id, unknown_digest).expect("begin");
        window.unknown(unknown_id);
        assert!(matches!(
            window.begin(unknown_id, unknown_digest).expect("unknown"),
            InputBegin::OutcomeUnknown
        ));
    }

    #[test]
    fn window_is_bounded_and_lru() {
        let mut window = InputOperationWindow::default();
        let mut ids = Vec::new();
        for index in 0..INPUT_OPERATION_CAPACITY {
            let operation_id = OperationId::new();
            ids.push(operation_id);
            window
                .begin(operation_id, RequestDigest::sha256(&index.to_le_bytes()))
                .expect("begin");
        }
        let replay = ids[0];
        window
            .begin(replay, RequestDigest::sha256(&0_usize.to_le_bytes()))
            .expect("replay touch");
        let extra = OperationId::new();
        window
            .begin(extra, RequestDigest::sha256(b"extra"))
            .expect("begin extra");
        assert_eq!(window.entries.len(), INPUT_OPERATION_CAPACITY);
        assert!(window.entries.contains_key(&replay));
        assert!(!window.entries.contains_key(&ids[1]));
    }

    #[test]
    fn expired_operations_are_forgotten() {
        let mut window = InputOperationWindow::default();
        let operation_id = OperationId::new();
        window.entries.insert(
            operation_id,
            InputOperation {
                digest: RequestDigest::sha256(b"old"),
                state: InputOperationState::Succeeded(result(operation_id, 3)),
                recorded_at: Instant::now()
                    .checked_sub(INPUT_OPERATION_TTL + Duration::from_secs(1))
                    .expect("recent instant"),
            },
        );
        window.order.push_back(operation_id);
        assert!(matches!(
            window
                .begin(operation_id, RequestDigest::sha256(b"old"))
                .expect("fresh after expiry"),
            InputBegin::Proceed
        ));
    }
}
