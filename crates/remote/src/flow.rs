use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use vibe_protocol::HostGeneration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutputFrame {
    pub generation: HostGeneration,
    pub from_sequence: u64,
    pub to_sequence: u64,
    pub text: String,
    pub gap_before: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResumeState {
    pub from_sequence: u64,
    pub gap_before: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum FlowError {
    #[error("terminal generation changed")]
    GenerationMismatch,
    #[error("terminal output sequence is invalid")]
    InvalidSequence,
    #[error("remote consumer exceeded the unacknowledged output limit")]
    SlowConsumer,
    #[error("remote stream is closed")]
    Closed,
    #[error("remote flow limit is invalid")]
    InvalidLimit,
}

#[derive(Debug, Clone)]
pub struct RemoteFlowController {
    generation: HostGeneration,
    acknowledged: u64,
    sent: u64,
    max_unacknowledged_bytes: u64,
    gap_before_next: bool,
    closed: bool,
}

impl RemoteFlowController {
    /// Creates a flow controller at the client's confirmed output sequence.
    ///
    /// # Errors
    ///
    /// Rejects a zero output window.
    pub fn new(
        generation: HostGeneration,
        acknowledged: u64,
        max_unacknowledged_bytes: u64,
    ) -> Result<Self, FlowError> {
        if max_unacknowledged_bytes == 0 {
            return Err(FlowError::InvalidLimit);
        }
        Ok(Self {
            generation,
            acknowledged,
            sent: acknowledged,
            max_unacknowledged_bytes,
            gap_before_next: false,
            closed: false,
        })
    }

    /// Rebinds a disconnected client to verified history bounds.
    ///
    /// The caller supplies the earliest and latest byte sequences retained by Terminal Host.
    /// Requests older than retained history resume at `earliest` with an explicit gap.
    ///
    /// # Errors
    ///
    /// Rejects a changed generation, inverted bounds, or a sequence beyond current history.
    pub fn resume(
        &mut self,
        generation: HostGeneration,
        requested: u64,
        earliest: u64,
        latest: u64,
    ) -> Result<ResumeState, FlowError> {
        if generation != self.generation {
            return Err(FlowError::GenerationMismatch);
        }
        if earliest > latest || requested > latest {
            return Err(FlowError::InvalidSequence);
        }
        let gap_before = requested < earliest;
        let from_sequence = requested.max(earliest);
        self.acknowledged = from_sequence;
        self.sent = from_sequence;
        self.gap_before_next = gap_before;
        self.closed = false;
        Ok(ResumeState {
            from_sequence,
            gap_before,
        })
    }

    /// Adds one ordered UTF-8 output frame while enforcing the unacknowledged byte window.
    ///
    /// # Errors
    ///
    /// A gap, overflow, empty frame, or slow consumer closes this logical stream.
    pub fn push(&mut self, from_sequence: u64, text: String) -> Result<OutputFrame, FlowError> {
        if self.closed {
            return Err(FlowError::Closed);
        }
        if text.is_empty() || from_sequence != self.sent {
            self.closed = true;
            return Err(FlowError::InvalidSequence);
        }
        let length = u64::try_from(text.len()).map_err(|_| FlowError::InvalidSequence)?;
        let to_sequence = from_sequence
            .checked_add(length)
            .ok_or(FlowError::InvalidSequence)?;
        let unacknowledged = to_sequence
            .checked_sub(self.acknowledged)
            .ok_or(FlowError::InvalidSequence)?;
        if unacknowledged > self.max_unacknowledged_bytes {
            self.closed = true;
            return Err(FlowError::SlowConsumer);
        }
        let frame = OutputFrame {
            generation: self.generation,
            from_sequence,
            to_sequence,
            text,
            gap_before: std::mem::take(&mut self.gap_before_next),
        };
        self.sent = to_sequence;
        Ok(frame)
    }

    /// Confirms monotonically consumed output.
    ///
    /// # Errors
    ///
    /// Rejects another host generation, a backwards acknowledgement, or bytes not yet sent.
    pub fn acknowledge(
        &mut self,
        generation: HostGeneration,
        sequence: u64,
    ) -> Result<(), FlowError> {
        if self.closed {
            return Err(FlowError::Closed);
        }
        if generation != self.generation {
            return Err(FlowError::GenerationMismatch);
        }
        if sequence < self.acknowledged || sequence > self.sent {
            return Err(FlowError::InvalidSequence);
        }
        self.acknowledged = sequence;
        Ok(())
    }

    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acknowledgements_bound_output_and_slow_consumers_are_closed() {
        let generation = HostGeneration::new();
        let mut flow = RemoteFlowController::new(generation, 0, 6).expect("flow");
        let first = flow.push(0, "你好".to_owned()).expect("six UTF-8 bytes");
        assert_eq!(first.to_sequence, 6);
        assert_eq!(flow.push(6, "!".to_owned()), Err(FlowError::SlowConsumer));
        assert!(flow.is_closed());
    }

    #[test]
    fn reconnect_reports_history_gap_and_rejects_generation_reuse() {
        let generation = HostGeneration::new();
        let mut flow = RemoteFlowController::new(generation, 10, 64).expect("flow");
        assert_eq!(
            flow.resume(generation, 4, 8, 20).expect("resume"),
            ResumeState {
                from_sequence: 8,
                gap_before: true
            }
        );
        let frame = flow.push(8, "ok".to_owned()).expect("frame");
        assert!(frame.gap_before);
        flow.acknowledge(generation, 10).expect("ack");
        assert_eq!(
            flow.resume(HostGeneration::new(), 10, 8, 20),
            Err(FlowError::GenerationMismatch)
        );
    }

    #[test]
    fn acknowledgements_are_monotonic_and_cannot_confirm_unsent_bytes() {
        let generation = HostGeneration::new();
        let mut flow = RemoteFlowController::new(generation, 50, 64).expect("flow");
        flow.push(50, "hello".to_owned()).expect("frame");
        flow.acknowledge(generation, 53).expect("partial ack");
        assert_eq!(
            flow.acknowledge(generation, 52),
            Err(FlowError::InvalidSequence)
        );
        assert_eq!(
            flow.acknowledge(generation, 56),
            Err(FlowError::InvalidSequence)
        );
    }
}
