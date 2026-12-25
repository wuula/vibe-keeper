use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use vibe_platform::{
    BootstrapLaunchSpec, BootstrapNonce, SecretBytes, build_bootstrap_launch_plan,
    is_npm_launch_environment, missing_locale_environment, terminal_type_environment,
};
use vibe_protocol::{
    HostAttachRequest, HostGeneration, HostGrid, HostInputAck, HostInputKind, HostInputRequest,
    HostOutputChunk, HostResizeRequest, InputDisposition, OperationId, TerminalId,
};

mod bootstrap;
mod mode_state;
mod observations;
mod process;
mod title_hint;
pub use title_hint::{MIN_TITLE_PREFIX_LEN, TitleHint, thread_id_prefix};

pub use bootstrap::{
    BOOTSTRAP_ENDPOINT_ENV, BOOTSTRAP_HELPER_ARGUMENT, BOOTSTRAP_NONCE_ENV,
    BOOTSTRAP_SHELL_ONLY_ARGUMENT, BootstrapEvent, BootstrapReply, run_helper,
};
pub use process::{HostProcessError, HostProcessServer};

const MIN_OUTPUT_CAPACITY: usize = 4;
const INPUT_BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(2);
const INPUT_RECEIPT_CAPACITY: usize = 512;
const INPUT_RECEIPT_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_BACKPRESSURE_HIGH_WATER: usize = 256 * 1024;
const BACKPRESSURE_ACTIVE_ACK_WINDOW: Duration = Duration::from_secs(10);
const BACKPRESSURE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct HostConfig {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    /// In shell-first mode this is the foreground AI tool; otherwise it is the PTY root process.
    pub executable: std::path::PathBuf,
    pub arguments: Vec<String>,
    pub working_directory: std::path::PathBuf,
    pub initial_size: HostResizeRequest,
    pub output_capacity: usize,
    pub authentication: SecretBytes,
    /// When true the PTY root is a user shell and the AI tool is launched by a bootstrap helper.
    pub shell_first: bool,
    /// User shell executable for a shell-first launch.
    pub shell: Option<std::path::PathBuf>,
    /// When true the helper authenticates and exits without starting any AI tool.
    pub shell_only: bool,
    /// When true and `shell_first && !shell_only`, run the AI helper before user shell rc files.
    pub defer_shell_profile: bool,
    /// Private control endpoint the bootstrap helper connects to.
    pub bootstrap_endpoint: Option<String>,
    /// Test-only override for the bootstrap helper executable. Production leaves this `None`
    /// so the currently running Host binary is used.
    pub helper_executable: Option<std::path::PathBuf>,
}

pub struct TerminalHost {
    terminal_id: TerminalId,
    host_generation: HostGeneration,
    authentication_digest: [u8; 32],
    process_id: u32,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    input_gate: Arc<InputGate>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    input: Mutex<InputState>,
    output: Arc<OutputChannel>,
    title: Arc<Mutex<TitleHint>>,
    bootstrap_nonce: Option<BootstrapNonce>,
    _bootstrap_startup: Option<vibe_platform::BootstrapStartupFiles>,
}

impl TerminalHost {
    /// Creates a native pseudo-terminal and starts its child process.
    ///
    /// # Errors
    ///
    /// Returns a validated host error if configuration, PTY creation, child launch, or stream
    /// setup fails.
    pub fn spawn(config: &HostConfig) -> Result<Arc<Self>, HostError> {
        validate_config(config)?;
        let authentication_digest: [u8; 32] =
            Sha256::digest(config.authentication.expose_secret()).into();
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(to_pty_size(&config.initial_size))
            .map_err(|_| HostError::PtySetup)?;
        let (command, bootstrap_nonce, bootstrap_startup) = build_command(config)?;
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|_| HostError::ChildLaunch)?;
        let process_id = child.process_id().ok_or(HostError::MissingProcessId)?;
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|_| HostError::PtySetup)?;
        let writer = Arc::new(Mutex::new(
            pair.master.take_writer().map_err(|_| HostError::PtySetup)?,
        ));
        let output = Arc::new(OutputChannel::with_grid(
            config.output_capacity,
            Some(to_grid(&config.initial_size)),
        ));
        let input_gate = Arc::new(InputGate::new());
        let reader_output = Arc::clone(&output);
        let reader_writer = Arc::clone(&writer);
        let reader_input_gate = Arc::clone(&input_gate);
        let title = Arc::new(Mutex::new(TitleHint::default()));
        let reader_title = Arc::clone(&title);
        thread::Builder::new()
            .name(format!("vibe-pty-reader-{process_id}"))
            .spawn(move || {
                read_pty_output(
                    &mut reader,
                    &reader_output,
                    reader_writer.as_ref(),
                    reader_input_gate.as_ref(),
                    reader_title.as_ref(),
                );
            })
            .map_err(|_| HostError::ReaderThread)?;

        Ok(Arc::new(Self {
            terminal_id: config.terminal_id,
            host_generation: config.host_generation,
            authentication_digest,
            process_id,
            master: Mutex::new(pair.master),
            writer,
            input_gate,
            child: Mutex::new(child),
            input: Mutex::new(InputState::default()),
            output,
            title,
            bootstrap_nonce,
            _bootstrap_startup: bootstrap_startup,
        }))
    }

    #[must_use]
    pub const fn process_id(&self) -> u32 {
        self.process_id
    }

    /// Returns the single-use nonce expected from this launch's bootstrap helper.
    #[must_use]
    pub const fn bootstrap_nonce(&self) -> Option<&BootstrapNonce> {
        self.bootstrap_nonce.as_ref()
    }

    /// Latest terminal-title thread-id prefix (ADR0358); never the rest of the title.
    ///
    /// # Errors
    ///
    /// Returns an error when the title state lock is poisoned.
    pub fn title_hint(&self) -> Result<TitleHint, HostError> {
        Ok(lock(&self.title)?.clone())
    }

    /// Returns the next output byte sequence produced by the PTY.
    ///
    /// # Errors
    ///
    /// Returns an error when the output state lock is poisoned.
    pub fn next_output_sequence(&self) -> Result<u64, HostError> {
        self.output.next_sequence()
    }

    /// Authenticates and attaches a new logical client at a byte sequence.
    ///
    /// Dropping the returned client does not affect the child or PTY. A later client can attach
    /// with the last acknowledged sequence.
    ///
    /// # Errors
    ///
    /// Returns an identity, authentication, or future-sequence error for an invalid attachment.
    pub fn attach(
        self: &Arc<Self>,
        request: &HostAttachRequest,
        authentication: &[u8],
    ) -> Result<HostClient, HostError> {
        if request.terminal_id != self.terminal_id
            || request.host_generation != self.host_generation
        {
            return Err(HostError::IdentityMismatch);
        }
        let supplied: [u8; 32] = Sha256::digest(authentication).into();
        if self.authentication_digest.ct_eq(&supplied).unwrap_u8() != 1 {
            return Err(HostError::AuthenticationFailed);
        }
        if request.resume_from > self.output.next_sequence()? {
            return Err(HostError::FutureSequence);
        }
        Ok(HostClient {
            host: Arc::clone(self),
            acknowledged: Mutex::new(request.resume_from),
        })
    }

    /// Applies the latest terminal dimensions.
    ///
    /// # Errors
    ///
    /// Returns an invalid-size, poisoned-state, or PTY error.
    pub fn resize(&self, request: &HostResizeRequest) -> Result<(), HostError> {
        if request.rows == 0 || request.columns == 0 {
            return Err(HostError::InvalidSize);
        }
        let master = lock(&self.master)?;
        // Recorded first, so the redraw a resize triggers is never attributed to the old grid.
        // The output lock is not held across the call: ConPTY may need its output drained.
        let previous = self.output.record_grid(Some(to_grid(request)))?;
        master.resize(to_pty_size(request)).map_err(|_| {
            let _ = self.output.record_grid(previous);
            HostError::PtyOperation
        })
    }

    /// Terminates only this host's child process.
    ///
    /// # Errors
    ///
    /// Returns a safe host error when the child cannot be signalled.
    pub fn terminate(&self) -> Result<(), HostError> {
        lock(&self.child)?
            .kill()
            .map_err(|_| HostError::PtyOperation)
    }

    /// Checks whether the child has exited without blocking.
    ///
    /// # Errors
    ///
    /// Returns a safe host error if process status cannot be read.
    pub fn has_exited(&self) -> Result<bool, HostError> {
        lock(&self.child)?
            .try_wait()
            .map(|status| status.is_some())
            .map_err(|_| HostError::PtyOperation)
    }

    /// Checks that both the shell child and the PTY output stream remain live.
    ///
    /// # Errors
    /// Returns a poisoned-state or process-status error.
    pub fn input_ready(&self) -> Result<bool, HostError> {
        Ok(!self.has_exited()? && !lock(&self.output.state)?.ended)
    }

    /// Writes one Escape byte outside the input sequence, serialized with sequenced input.
    ///
    /// Returns `None` without writing while startup input is still gated, so a caller never
    /// blocks on the bootstrap window. Callers must verify the foreground tool first.
    ///
    /// # Errors
    /// Returns a poisoned-state error when Host state cannot be read.
    pub fn write_interrupt(&self) -> Result<Option<InputDisposition>, HostError> {
        self.write_verified_tool_bytes(b"\x1b")
    }

    /// Writes already-validated tool input bytes outside the input sequence (ADR0377).
    ///
    /// # Errors
    /// Returns a poisoned-state error when Host state cannot be read.
    pub fn write_verified_tool_bytes(
        &self,
        bytes: &[u8],
    ) -> Result<Option<InputDisposition>, HostError> {
        self.write_verified_tool_bytes_at(bytes, None)
            .map(|written| written.unwrap_or(None))
    }

    /// The next sequenced user-input number (ADR0410); it advances on every attached input.
    ///
    /// # Errors
    /// Returns a poisoned-state error when Host state cannot be read.
    pub fn input_sequence(&self) -> Result<u64, HostError> {
        Ok(lock(&self.input)?.next_sequence)
    }

    /// Like [`Self::write_verified_tool_bytes`], but with `expected` set writes only while no
    /// sequenced user input arrived since that sequence (checked under the input lock).
    /// The outer `None` means the sequence changed and nothing was written.
    ///
    /// # Errors
    /// Returns a poisoned-state error when Host state cannot be read.
    pub fn write_verified_tool_bytes_at(
        &self,
        bytes: &[u8],
        expected: Option<u64>,
    ) -> Result<Option<Option<InputDisposition>>, HostError> {
        let input = lock(&self.input)?;
        if expected.is_some_and(|expected| expected != input.next_sequence) {
            return Ok(None);
        }
        let _input = input;
        if !*lock(&self.input_gate.ready)? {
            return Ok(Some(None));
        }
        let written = lock(self.writer.as_ref()).and_then(|mut writer| {
            writer
                .write_all(bytes)
                .and_then(|()| writer.flush())
                .map_err(|_| HostError::InputOutcomeUnknown)
        });
        match written {
            Ok(()) => Ok(Some(Some(InputDisposition::Confirmed))),
            Err(HostError::InputOutcomeUnknown) => Ok(Some(Some(InputDisposition::OutcomeUnknown))),
            Err(error) => Err(error),
        }
    }

    fn submit_input(&self, request: &HostInputRequest) -> Result<HostInputAck, HostError> {
        validate_input(&request.input)?;
        let now = Instant::now();
        let mut input = lock(&self.input)?;
        input.prune_expired(now);
        let existing = input
            .receipts
            .get(&request.operation_id)
            .map(|receipt| (receipt.request.clone(), receipt.ack.clone()));
        if let Some((existing_request, ack)) = existing {
            if existing_request == *request {
                input.touch(request.operation_id);
                return Ok(ack);
            }
            return Err(HostError::OperationConflict);
        }
        if request.sequence != input.next_sequence {
            return Err(HostError::InputSequence {
                expected: input.next_sequence,
                actual: request.sequence,
            });
        }

        self.input_gate.wait_until_ready()?;
        let disposition = match lock(self.writer.as_ref()).and_then(|mut writer| {
            writer
                .write_all(&request.input.to_bytes())
                .and_then(|()| writer.flush())
                .map_err(|_| HostError::InputOutcomeUnknown)
        }) {
            Ok(()) => InputDisposition::Confirmed,
            Err(HostError::InputOutcomeUnknown) => InputDisposition::OutcomeUnknown,
            Err(error) => return Err(error),
        };
        let ack = HostInputAck {
            operation_id: request.operation_id,
            sequence: request.sequence,
            disposition,
        };
        input.next_sequence = input
            .next_sequence
            .checked_add(1)
            .ok_or(HostError::SequenceOverflow)?;
        input.remember(request, ack.clone(), Instant::now());
        Ok(ack)
    }
}

pub struct HostClient {
    host: Arc<TerminalHost>,
    acknowledged: Mutex<u64>,
}

impl HostClient {
    /// Reads from the last acknowledged output sequence, waiting up to `timeout` for new data.
    ///
    /// # Errors
    ///
    /// Returns an invalid-limit, future-sequence, or poisoned-state error.
    pub fn read_output(
        &self,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<HostOutputChunk, HostError> {
        let sequence = *lock(&self.acknowledged)?;
        self.host.output.read(sequence, max_bytes, timeout)
    }

    /// Acknowledges a sequence previously delivered to this client.
    ///
    /// # Errors
    ///
    /// Returns an error for acknowledgement regression or a sequence beyond produced output.
    pub fn acknowledge(&self, sequence: u64) -> Result<(), HostError> {
        let next = self.host.output.next_sequence()?;
        let mut acknowledged = lock(&self.acknowledged)?;
        if sequence < *acknowledged {
            return Err(HostError::AcknowledgementRegression);
        }
        if sequence > next {
            return Err(HostError::FutureSequence);
        }
        *acknowledged = sequence;
        drop(acknowledged);
        self.host.output.record_acknowledgement(sequence)?;
        Ok(())
    }

    /// Submits one idempotent input stage.
    ///
    /// # Errors
    ///
    /// Returns a sequence, validation, conflict, or host I/O error. An uncertain write is returned
    /// as a persisted [`InputDisposition::OutcomeUnknown`] acknowledgement and must not be retried
    /// under a new operation identity.
    pub fn submit_input(&self, request: &HostInputRequest) -> Result<HostInputAck, HostError> {
        self.host.submit_input(request)
    }

    /// Resizes the attached terminal.
    ///
    /// # Errors
    ///
    /// Returns an invalid-size, poisoned-state, or PTY error.
    pub fn resize(&self, request: &HostResizeRequest) -> Result<(), HostError> {
        self.host.resize(request)
    }

    #[must_use]
    pub fn host(&self) -> &Arc<TerminalHost> {
        &self.host
    }
}

#[derive(Debug, Default)]
struct InputState {
    next_sequence: u64,
    receipts: HashMap<OperationId, InputReceipt>,
    receipt_order: VecDeque<OperationId>,
}

#[derive(Debug)]
struct InputReceipt {
    request: HostInputRequest,
    ack: HostInputAck,
    recorded_at: Instant,
}

impl InputState {
    fn prune_expired(&mut self, now: Instant) {
        let mut expired = Vec::new();
        for (operation_id, receipt) in &self.receipts {
            if now.saturating_duration_since(receipt.recorded_at) > INPUT_RECEIPT_TTL {
                expired.push(*operation_id);
            }
        }
        if expired.is_empty() {
            return;
        }
        for operation_id in expired {
            self.receipts.remove(&operation_id);
        }
        self.receipt_order
            .retain(|operation_id| self.receipts.contains_key(operation_id));
    }

    fn touch(&mut self, operation_id: OperationId) {
        if let Some(index) = self
            .receipt_order
            .iter()
            .position(|candidate| *candidate == operation_id)
        {
            self.receipt_order.remove(index);
        }
        self.receipt_order.push_back(operation_id);
    }

    fn remember(&mut self, request: &HostInputRequest, ack: HostInputAck, now: Instant) {
        self.prune_expired(now);
        self.receipts.insert(
            request.operation_id,
            InputReceipt {
                request: request.clone(),
                ack,
                recorded_at: now,
            },
        );
        self.touch(request.operation_id);
        self.enforce_capacity();
    }

    fn enforce_capacity(&mut self) {
        while self.receipts.len() > INPUT_RECEIPT_CAPACITY {
            let Some(operation_id) = self.receipt_order.pop_front() else {
                break;
            };
            self.receipts.remove(&operation_id);
        }
    }
}

#[derive(Debug)]
struct InputGate {
    ready: Mutex<bool>,
    changed: Condvar,
}

impl InputGate {
    fn new() -> Self {
        Self {
            ready: Mutex::new(!cfg!(windows)),
            changed: Condvar::new(),
        }
    }

    fn wait_until_ready(&self) -> Result<(), HostError> {
        let ready = lock(&self.ready)?;
        if *ready {
            return Ok(());
        }
        let (mut ready, _) = self
            .changed
            .wait_timeout_while(ready, INPUT_BOOTSTRAP_TIMEOUT, |ready| !*ready)
            .map_err(|_| HostError::PoisonedState)?;
        // A program that does not emit a bootstrap query must still accept input. Once the
        // bounded startup window elapses, all later input proceeds without another delay.
        *ready = true;
        self.changed.notify_all();
        Ok(())
    }

    fn release(&self) -> Result<(), HostError> {
        *lock(&self.ready)? = true;
        self.changed.notify_all();
        Ok(())
    }
}

#[derive(Debug)]
struct OutputChannel {
    capacity: usize,
    state: Mutex<OutputState>,
    changed: Condvar,
    flow: Mutex<FlowState>,
    flow_changed: Condvar,
}

#[derive(Debug, Default)]
struct FlowState {
    acknowledged: u64,
    last_acknowledged_at: Option<Instant>,
}

#[derive(Debug, Default)]
struct OutputState {
    chunks: VecDeque<String>,
    first_offset: usize,
    pending_utf8: Vec<u8>,
    base_sequence: u64,
    /// Modes in effect at `base_sequence`, observed only from trimmed output (ADR0565).
    base_modes: mode_state::ModeTracker,
    /// Grid in effect at `base_sequence` (ADR0590).
    base_grid: Option<HostGrid>,
    /// Later grids by the sequence they start at, strictly increasing and above `base_sequence`.
    grids: VecDeque<(u64, Option<HostGrid>)>,
    next_sequence: u64,
    ended: bool,
}

impl OutputChannel {
    #[cfg(test)]
    fn new(capacity: usize) -> Self {
        Self::with_grid(capacity, None)
    }

    fn with_grid(capacity: usize, grid: Option<HostGrid>) -> Self {
        Self {
            capacity,
            state: Mutex::new(OutputState {
                base_grid: grid,
                ..OutputState::default()
            }),
            changed: Condvar::new(),
            flow: Mutex::new(FlowState::default()),
            flow_changed: Condvar::new(),
        }
    }

    /// Records the grid of all output from here on and returns the one it replaces.
    fn record_grid(&self, grid: Option<HostGrid>) -> Result<Option<HostGrid>, HostError> {
        let mut state = lock(&self.state)?;
        let next = state.next_sequence;
        let previous = state.grids.back().map_or(state.base_grid, |entry| entry.1);
        if previous == grid {
            return Ok(previous);
        }
        // A grid no output was produced for is simply replaced.
        if state.grids.back().is_some_and(|entry| entry.0 == next) {
            state.grids.pop_back();
        }
        if next == state.base_sequence {
            state.base_grid = grid;
        } else if state.grids.back().map_or(state.base_grid, |entry| entry.1) != grid {
            state.grids.push_back((next, grid));
        }
        Ok(previous)
    }

    fn record_acknowledgement(&self, sequence: u64) -> Result<(), HostError> {
        let mut flow = lock(&self.flow)?;
        flow.acknowledged = flow.acknowledged.max(sequence);
        flow.last_acknowledged_at = Some(Instant::now());
        self.flow_changed.notify_all();
        Ok(())
    }

    /// Blocks PTY reads while too much output is unacknowledged.
    ///
    /// Backpressure is only engaged while a client acknowledged recently; an unwatched
    /// terminal must keep draining so the child process never deadlocks. A full timeout or a
    /// stale acknowledgement window resumes reading and lets the bounded ring buffer mark a gap.
    fn wait_for_capacity(&self, timeout: Duration, ack_window: Duration) -> Result<(), HostError> {
        let high = backpressure_high_water(self.capacity);
        let low =
            u64::try_from(backpressure_low_water(high)).map_err(|_| HostError::SequenceOverflow)?;
        let deadline = Instant::now() + timeout;
        let mut flow = lock(&self.flow)?;
        let mut paused = false;
        loop {
            let now = Instant::now();
            let recently_acknowledged = flow
                .last_acknowledged_at
                .is_some_and(|at| now.saturating_duration_since(at) <= ack_window);
            if !recently_acknowledged {
                return Ok(());
            }
            let next = self.next_sequence()?;
            let unacknowledged = next.saturating_sub(flow.acknowledged);
            if !paused && unacknowledged <= high as u64 {
                return Ok(());
            }
            paused = true;
            if unacknowledged <= low || now >= deadline {
                return Ok(());
            }
            let active_until = flow.last_acknowledged_at.unwrap_or(now) + ack_window;
            let remaining = deadline.min(active_until).saturating_duration_since(now);
            let (guard, _) = self
                .flow_changed
                .wait_timeout(flow, remaining)
                .map_err(|_| HostError::PoisonedState)?;
            flow = guard;
        }
    }

    fn push(&self, bytes: &[u8]) -> Result<(), HostError> {
        let mut state = lock(&self.state)?;
        state.pending_utf8.extend_from_slice(bytes);
        decode_pending(&mut state, false)?;
        trim_output(&mut state, self.capacity)?;
        self.changed.notify_all();
        Ok(())
    }

    fn finish(&self) -> Result<(), HostError> {
        let mut state = lock(&self.state)?;
        decode_pending(&mut state, true)?;
        trim_output(&mut state, self.capacity)?;
        state.ended = true;
        self.changed.notify_all();
        Ok(())
    }

    fn next_sequence(&self) -> Result<u64, HostError> {
        Ok(lock(&self.state)?.next_sequence)
    }

    fn read(
        &self,
        requested_sequence: u64,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<HostOutputChunk, HostError> {
        if max_bytes < MIN_OUTPUT_CAPACITY {
            return Err(HostError::InvalidReadLimit);
        }
        let mut state = lock(&self.state)?;
        if requested_sequence > state.next_sequence {
            return Err(HostError::FutureSequence);
        }
        if requested_sequence == state.next_sequence && !state.ended {
            let (updated, _) = self
                .changed
                .wait_timeout(state, timeout)
                .map_err(|_| HostError::PoisonedState)?;
            state = updated;
        }
        render_chunk(&state, requested_sequence, max_bytes)
    }
}

fn decode_pending(state: &mut OutputState, finishing: bool) -> Result<(), HostError> {
    loop {
        match std::str::from_utf8(&state.pending_utf8) {
            Ok(valid) => {
                let valid = valid.to_owned();
                state.pending_utf8.clear();
                append_output(state, &valid)?;
                return Ok(());
            }
            Err(error) => {
                let valid_length = error.valid_up_to();
                if valid_length > 0 {
                    let valid = std::str::from_utf8(&state.pending_utf8[..valid_length])
                        .map_err(|_| HostError::OutputInvariant)?
                        .to_owned();
                    state.pending_utf8.drain(..valid_length);
                    append_output(state, &valid)?;
                    continue;
                }
                if let Some(invalid_length) = error.error_len() {
                    state.pending_utf8.drain(..invalid_length);
                    append_output(state, "\u{fffd}")?;
                    continue;
                }
                if finishing {
                    state.pending_utf8.clear();
                    append_output(state, "\u{fffd}")?;
                }
                return Ok(());
            }
        }
    }
}

fn append_output(state: &mut OutputState, mut value: &str) -> Result<(), HostError> {
    state.next_sequence = state
        .next_sequence
        .checked_add(u64::try_from(value.len()).map_err(|_| HostError::SequenceOverflow)?)
        .ok_or(HostError::SequenceOverflow)?;
    // Fixed maximum allocation also bounds retained memory after a partial front trim.
    while !value.is_empty() {
        if state.chunks.back().is_none_or(|chunk| chunk.len() >= 8192) {
            state.chunks.push_back(String::with_capacity(8192));
        }
        let chunk = state.chunks.back_mut().ok_or(HostError::OutputInvariant)?;
        let mut take = (8192 - chunk.len()).min(value.len());
        while !value.is_char_boundary(take) {
            take -= 1;
        }
        if take == 0 {
            state.chunks.push_back(String::with_capacity(8192));
            continue;
        }
        chunk.push_str(&value[..take]);
        value = &value[take..];
    }
    Ok(())
}

fn trim_output(state: &mut OutputState, capacity: usize) -> Result<(), HostError> {
    let retained = usize::try_from(state.next_sequence - state.base_sequence)
        .map_err(|_| HostError::SequenceOverflow)?;
    let mut excess = retained.saturating_sub(capacity);
    while excess > 0 {
        let front = state.chunks.front().ok_or(HostError::OutputInvariant)?;
        let available = front.len() - state.first_offset;
        let mut removed = available.min(excess);
        while !front.is_char_boundary(state.first_offset + removed) {
            removed += 1;
        }
        state
            .base_modes
            .observe(&front.as_bytes()[state.first_offset..state.first_offset + removed]);
        state.first_offset += removed;
        state.base_sequence += u64::try_from(removed).map_err(|_| HostError::SequenceOverflow)?;
        excess = excess.saturating_sub(removed);
        if state.first_offset == front.len() {
            state.chunks.pop_front();
            state.first_offset = 0;
        }
    }
    while let Some(&(start, grid)) = state.grids.front() {
        if start > state.base_sequence {
            break;
        }
        state.base_grid = grid;
        state.grids.pop_front();
    }
    Ok(())
}

fn render_chunk(
    state: &OutputState,
    requested_sequence: u64,
    max_bytes: usize,
) -> Result<HostOutputChunk, HostError> {
    let mut from_sequence = requested_sequence.max(state.base_sequence);
    let mut skip = usize::try_from(from_sequence - state.base_sequence)
        .map_err(|_| HostError::SequenceOverflow)?;
    let mut text = String::with_capacity(max_bytes.min(64 * 1024));
    let mut grid = state.base_grid;
    let mut max_bytes = max_bytes;
    for &(start, next) in &state.grids {
        if start > from_sequence {
            // Stop at the resize; the next read continues on the new grid. Grid changes and
            // decoded output both fall on character boundaries.
            let until = usize::try_from(start - from_sequence).unwrap_or(usize::MAX);
            max_bytes = max_bytes.min(until);
            break;
        }
        grid = next;
    }
    for (index, chunk) in state.chunks.iter().enumerate() {
        let offset = if index == 0 { state.first_offset } else { 0 };
        let available = chunk.len() - offset;
        if skip >= available {
            skip -= available;
            continue;
        }
        let mut start = offset + skip;
        skip = 0;
        while !chunk.is_char_boundary(start) {
            start += 1;
            from_sequence += 1;
        }
        let mut end = (start + max_bytes - text.len()).min(chunk.len());
        while !chunk.is_char_boundary(end) {
            end -= 1;
        }
        text.push_str(&chunk[start..end]);
        if end < chunk.len() || text.len() == max_bytes {
            break;
        }
    }
    let to_sequence = from_sequence
        .checked_add(u64::try_from(text.len()).map_err(|_| HostError::SequenceOverflow)?)
        .ok_or(HostError::SequenceOverflow)?;
    let gap_before = from_sequence != requested_sequence;
    let restore = if gap_before {
        modes_at(state, from_sequence)?.restore()
    } else {
        String::new()
    };
    Ok(HostOutputChunk {
        from_sequence,
        to_sequence,
        text,
        gap_before,
        restore,
        grid,
        ended: state.ended && to_sequence == state.next_sequence,
    })
}

/// Modes in effect at a retained sequence. A gap normally starts at `base_sequence`, so the
/// retained history is only scanned for a request inside a multi-byte character.
fn modes_at(state: &OutputState, sequence: u64) -> Result<mode_state::ModeTracker, HostError> {
    let mut modes = state.base_modes.clone();
    let mut remaining =
        usize::try_from(sequence - state.base_sequence).map_err(|_| HostError::SequenceOverflow)?;
    for (index, chunk) in state.chunks.iter().enumerate() {
        if remaining == 0 {
            break;
        }
        let offset = if index == 0 { state.first_offset } else { 0 };
        let taken = remaining.min(chunk.len() - offset);
        modes.observe(&chunk.as_bytes()[offset..offset + taken]);
        remaining -= taken;
    }
    Ok(modes)
}

fn read_pty_output(
    reader: &mut dyn Read,
    output: &OutputChannel,
    writer: &Mutex<Box<dyn Write + Send>>,
    input_gate: &InputGate,
    title: &Mutex<TitleHint>,
) {
    let mut title_observer = title_hint::TitleObserver::default();
    #[cfg(windows)]
    let mut terminal_responder = TerminalQueryResponder::default();
    #[cfg(not(windows))]
    let mut color_probe = ColorProbeResponder::default();
    let mut buffer = [0_u8; 8192];
    loop {
        if output
            .wait_for_capacity(BACKPRESSURE_TIMEOUT, BACKPRESSURE_ACTIVE_ACK_WINDOW)
            .is_err()
        {
            let _ = output.finish();
            return;
        }
        match reader.read(&mut buffer) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(0) | Err(_) => {
                let _ = input_gate.release();
                let _ = output.finish();
                return;
            }
            Ok(length) => {
                let bytes = &buffer[..length];
                // Passive and read-only: the bytes are forwarded unchanged below.
                title_observer.observe(bytes, title);
                if output.push(bytes).is_err() {
                    let _ = output.finish();
                    return;
                }
                #[cfg(not(windows))]
                color_probe.observe(bytes, writer, std::time::Instant::now());
                #[cfg(windows)]
                match terminal_responder.observe(bytes, writer) {
                    Ok(true) => {
                        if input_gate.release().is_err() {
                            let _ = output.finish();
                            return;
                        }
                    }
                    Ok(false) => {}
                    Err(_) => {
                        let _ = output.finish();
                        return;
                    }
                }
            }
        }
    }
}

/// Ends the background-color probe that common Go terminal tools (termenv) send at startup.
///
/// The probe asks for the color and then for the cursor position, only so that a terminal
/// without color reports still answers something; without any answer it waits five seconds. The
/// renderer never forwards device replies, so the Host gives that second answer (ADR0571). A
/// lone cursor position query stays unanswered: its sender would use the position.
#[cfg(not(windows))]
#[derive(Debug, Default)]
struct ColorProbeResponder {
    tail: Vec<u8>,
    answered_at: Option<std::time::Instant>,
}

#[cfg(not(windows))]
impl ColorProbeResponder {
    const PROBES: [&'static [u8]; 2] = [b"\x1b]11;?\x1b\\\x1b[6n", b"\x1b]11;?\x07\x1b[6n"];
    const LONGEST: usize = 12;
    const REPLY: &'static [u8] = b"\x1b[1;1R";
    /// Printed text that repeats the probe must not fill the input of a program not reading it.
    const MIN_INTERVAL: Duration = Duration::from_millis(200);

    fn observe(
        &mut self,
        bytes: &[u8],
        writer: &Mutex<Box<dyn Write + Send>>,
        now: std::time::Instant,
    ) {
        let recent = &bytes[bytes.len().saturating_sub(Self::LONGEST)..];
        self.tail.extend_from_slice(recent);
        let excess = self.tail.len().saturating_sub(Self::LONGEST);
        self.tail.drain(..excess);
        // A program waiting for the answer prints nothing after the probe.
        if !Self::PROBES.iter().any(|probe| self.tail.ends_with(probe))
            || self
                .answered_at
                .is_some_and(|at| now.saturating_duration_since(at) < Self::MIN_INTERVAL)
        {
            return;
        }
        // Never wait here: this thread must keep draining output. Without an answer the program
        // only falls back to its own timeout.
        if let Ok(mut writer) = writer.try_lock() {
            self.answered_at = Some(now);
            let _ = writer.write_all(Self::REPLY).and_then(|()| writer.flush());
        }
    }
}

#[cfg(windows)]
#[derive(Debug, Default)]
struct TerminalQueryResponder {
    pending: Vec<u8>,
    bootstrap_complete: bool,
}

#[cfg(windows)]
impl TerminalQueryResponder {
    const CURSOR_POSITION_QUERY: &'static [u8] = b"\x1b[6n";
    const CURSOR_POSITION_REPORT: &'static [u8] = b"\x1b[1;1R";

    fn observe(
        &mut self,
        bytes: &[u8],
        writer: &Mutex<Box<dyn Write + Send>>,
    ) -> Result<bool, HostError> {
        // Windows PowerShell asks for a cursor position before a logical terminal renderer can
        // attach. Answer only that bootstrap query; later cursor reports belong to the attached
        // renderer, which has the real screen state.
        if self.bootstrap_complete {
            return Ok(true);
        }
        self.pending.extend_from_slice(bytes);
        if self
            .pending
            .windows(Self::CURSOR_POSITION_QUERY.len())
            .any(|window| window == Self::CURSOR_POSITION_QUERY)
        {
            let mut writer = lock(writer)?;
            writer
                .write_all(Self::CURSOR_POSITION_REPORT)
                .and_then(|()| writer.flush())
                .map_err(|_| HostError::PtyOperation)?;
            self.bootstrap_complete = true;
            self.pending.clear();
            return Ok(true);
        }
        let retained = (1..Self::CURSOR_POSITION_QUERY.len())
            .rev()
            .find(|length| {
                self.pending.len() >= *length
                    && Self::CURSOR_POSITION_QUERY
                        .starts_with(&self.pending[self.pending.len().saturating_sub(*length)..])
            })
            .unwrap_or(0);
        if self.pending.len() > retained {
            self.pending.drain(..self.pending.len() - retained);
        }
        // Ordinary first output means this program is not blocked on the bootstrap query.
        Ok(self.pending.is_empty())
    }
}

fn backpressure_high_water(capacity: usize) -> usize {
    (capacity / 4).min(MAX_BACKPRESSURE_HIGH_WATER)
}

const fn backpressure_low_water(high: usize) -> usize {
    high / 4
}

fn build_command(
    config: &HostConfig,
) -> Result<
    (
        CommandBuilder,
        Option<BootstrapNonce>,
        Option<vibe_platform::BootstrapStartupFiles>,
    ),
    HostError,
> {
    if !config.shell_first {
        let mut command = CommandBuilder::new(&config.executable);
        command.args(&config.arguments);
        command.cwd(vibe_platform::child_directory(&config.working_directory));
        set_terminal_environment(&mut command);
        remove_npm_launch_environment(&mut command);
        return Ok((command, None, None));
    }
    let shell = config.shell.as_ref().ok_or(HostError::InvalidCommand)?;
    let endpoint = config
        .bootstrap_endpoint
        .as_ref()
        .ok_or(HostError::InvalidCommand)?;
    let helper = match &config.helper_executable {
        Some(path) => path.clone(),
        None => std::env::current_exe().map_err(|_| HostError::BootstrapSetup)?,
    };
    let mut helper_arguments = Vec::with_capacity(config.arguments.len() + 2);
    helper_arguments.push(BOOTSTRAP_HELPER_ARGUMENT.to_owned());
    if config.shell_only {
        helper_arguments.push(BOOTSTRAP_SHELL_ONLY_ARGUMENT.to_owned());
    } else {
        let executable = config
            .executable
            .to_str()
            .ok_or(HostError::BootstrapSetup)?;
        helper_arguments.push(executable.to_owned());
        helper_arguments.extend(config.arguments.iter().cloned());
    }
    let nonce = BootstrapNonce::generate();
    let mut plan = build_bootstrap_launch_plan(&BootstrapLaunchSpec {
        shell: shell.clone(),
        working_directory: config.working_directory.clone(),
        helper_executable: helper,
        helper_arguments,
        nonce: nonce.clone(),
        environment: vec![(BOOTSTRAP_ENDPOINT_ENV.to_owned(), endpoint.clone())],
        defer_profile: config.defer_shell_profile && !config.shell_only,
    })
    .map_err(|_| HostError::BootstrapSetup)?;
    let startup = vibe_platform::prepare_bootstrap_startup(&mut plan)
        .map_err(|_| HostError::BootstrapSetup)?;
    let mut command = CommandBuilder::new(&plan.shell_executable);
    command.args(&plan.shell_arguments);
    command.cwd(&plan.working_directory);
    set_terminal_environment(&mut command);
    if plan.defer_profile {
        let path = command.get_env("PATH").map(std::ffi::OsStr::to_owned);
        for (name, value) in vibe_platform::deferred_profile_environment(path.as_deref()) {
            command.env(name, value);
        }
    }
    for (key, value) in &plan.environment {
        command.env(key, value);
    }
    remove_npm_launch_environment(&mut command);
    Ok((command, Some(nonce), startup))
}

fn set_terminal_environment(command: &mut CommandBuilder) {
    for (key, value) in terminal_type_environment() {
        command.env(key, value);
    }
    let configured = |name: &str| command.get_env(name).is_some_and(|value| !value.is_empty());
    if let Some((key, value)) = missing_locale_environment(configured) {
        command.env(key, value);
    }
}

/// Removes npm script lifecycle state inherited from the application's development launcher.
///
/// Interactive shells must start from the same user environment as a normal terminal. In
/// particular, npm sets `npm_config_prefix` for every script child; leaking it makes nvm reject
/// version selection and can leave `node` resolved to an unrelated Homebrew installation.
fn remove_npm_launch_environment(command: &mut CommandBuilder) {
    for (name, _) in std::env::vars_os() {
        if is_npm_launch_environment(&name) {
            command.env_remove(name);
        }
    }
}

fn validate_config(config: &HostConfig) -> Result<(), HostError> {
    if config.output_capacity < MIN_OUTPUT_CAPACITY {
        return Err(HostError::InvalidOutputCapacity);
    }
    if config.initial_size.rows == 0 || config.initial_size.columns == 0 {
        return Err(HostError::InvalidSize);
    }
    if config.working_directory.as_os_str().is_empty() {
        return Err(HostError::InvalidCommand);
    }
    if !(config.shell_first && config.shell_only) && config.executable.as_os_str().is_empty() {
        return Err(HostError::InvalidCommand);
    }
    if config.shell_first {
        let shell_ok = config
            .shell
            .as_ref()
            .is_some_and(|path| !path.as_os_str().is_empty());
        let endpoint_ok = config
            .bootstrap_endpoint
            .as_deref()
            .is_some_and(|value| !value.is_empty());
        if !shell_ok || !endpoint_ok {
            return Err(HostError::InvalidCommand);
        }
    }
    Ok(())
}

fn validate_input(input: &HostInputKind) -> Result<(), HostError> {
    match input {
        HostInputKind::Text { text } if text.is_empty() => Err(HostError::InvalidInput),
        HostInputKind::Control { byte } if !(*byte <= 0x1f || *byte == 0x7f) => {
            Err(HostError::InvalidInput)
        }
        _ => Ok(()),
    }
}

const fn to_grid(request: &HostResizeRequest) -> HostGrid {
    HostGrid {
        rows: request.rows,
        columns: request.columns,
    }
}

const fn to_pty_size(request: &HostResizeRequest) -> PtySize {
    PtySize {
        rows: request.rows,
        cols: request.columns,
        pixel_width: request.pixel_width,
        pixel_height: request.pixel_height,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, HostError> {
    mutex.lock().map_err(|_| HostError::PoisonedState)
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HostError {
    #[error("terminal host identity does not match")]
    IdentityMismatch,
    #[error("terminal host authentication failed")]
    AuthenticationFailed,
    #[error("PTY setup failed")]
    PtySetup,
    #[error("PTY child launch failed")]
    ChildLaunch,
    #[error("shell-first bootstrap launch could not be prepared")]
    BootstrapSetup,
    #[error("terminal process tree termination could not be verified")]
    TreeTermination,
    #[error("PTY child did not report a process id")]
    MissingProcessId,
    #[error("PTY reader thread could not start")]
    ReaderThread,
    #[error("PTY operation failed")]
    PtyOperation,
    #[error("terminal input delivery outcome is unknown")]
    InputOutcomeUnknown,
    #[error("operation id is already bound to different input")]
    OperationConflict,
    #[error("input sequence mismatch: expected {expected}, got {actual}")]
    InputSequence { expected: u64, actual: u64 },
    #[error("sequence overflow")]
    SequenceOverflow,
    #[error("sequence points beyond available output")]
    FutureSequence,
    #[error("output acknowledgement regressed")]
    AcknowledgementRegression,
    #[error("terminal dimensions must be non-zero")]
    InvalidSize,
    #[error("output capacity is too small")]
    InvalidOutputCapacity,
    #[error("read limit is too small")]
    InvalidReadLimit,
    #[error("terminal command is invalid")]
    InvalidCommand,
    #[error("terminal input is invalid")]
    InvalidInput,
    #[error("terminal output invariant failed")]
    OutputInvariant,
    #[error("terminal host state lock is poisoned")]
    PoisonedState,
}

#[cfg(test)]
mod tests {
    #[cfg(any(unix, windows))]
    use std::{path::PathBuf, time::Instant};

    #[cfg(any(unix, windows))]
    use tempfile::tempdir;

    use super::*;

    #[derive(Debug, Clone)]
    struct CapturingWriter {
        bytes: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for CapturingWriter {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.bytes
                .lock()
                .expect("capturing writer")
                .extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn only_a_waiting_color_probe_is_answered() {
        let probe = b"\x1b]11;?\x1b\\\x1b[6n".as_slice();
        let answers = |chunks: &[(&[u8], u64)]| {
            let bytes = Arc::new(Mutex::new(Vec::new()));
            let writer: Mutex<Box<dyn Write + Send>> = Mutex::new(Box::new(CapturingWriter {
                bytes: Arc::clone(&bytes),
            }));
            let mut responder = ColorProbeResponder::default();
            let start = Instant::now();
            for (chunk, at) in chunks {
                responder.observe(chunk, &writer, start + Duration::from_millis(*at));
            }
            let written = bytes.lock().unwrap().clone();
            String::from_utf8(written).unwrap()
        };
        assert_eq!(answers(&[(probe, 0)]), "\x1b[1;1R");
        assert_eq!(answers(&[(b"\x1b]11;?\x07\x1b[6n", 0)]), "\x1b[1;1R");
        assert_eq!(
            answers(&[(b"text\x1b]11;?", 0), (b"\x1b\\\x1b[6", 1), (b"n", 2)]),
            "\x1b[1;1R"
        );
        // Each later start of a tool is answered; a burst is not.
        assert_eq!(answers(&[(probe, 0), (probe, 100)]), "\x1b[1;1R");
        assert_eq!(answers(&[(probe, 0), (probe, 300)]), "\x1b[1;1R\x1b[1;1R");
        // The position itself, the color alone, or a probe inside printed text.
        for other in [
            b"\x1b[6n".as_slice(),
            b"\x1b]11;?\x1b\\",
            b"\x1b]10;?\x1b\\\x1b[6n",
            b"\x1b]11;?\x1b\\x\x1b[6n",
            b"\x1b]11;?\x1b\\\x1b[6n and more",
        ] {
            assert_eq!(answers(&[(other, 0)]), "");
        }
        // A writer in use never blocks output.
        let writer: Mutex<Box<dyn Write + Send>> = Mutex::new(Box::new(std::io::sink()));
        let held = writer.lock().unwrap();
        ColorProbeResponder::default().observe(probe, &writer, Instant::now());
        drop(held);
    }

    #[test]
    fn output_buffer_preserves_split_utf8_and_reports_slow_consumer_gap() {
        let output = OutputChannel::new(7);
        output.push(&[0xe4, 0xbd]).expect("partial character");
        assert_eq!(
            output
                .read(0, 16, Duration::ZERO)
                .expect("empty partial output")
                .text,
            ""
        );
        output.push(&[0xa0]).expect("complete character");
        output.push("世界".as_bytes()).expect("more utf8");
        let chunk = output.read(0, 16, Duration::ZERO).expect("bounded output");
        assert!(chunk.gap_before);
        assert_eq!(chunk.text, "世界");
        assert!(std::str::from_utf8(chunk.text.as_bytes()).is_ok());
    }

    #[test]
    fn a_gap_carries_the_modes_set_by_trimmed_output() {
        let output = OutputChannel::new(8);
        output.push(b"\x1b[?1049h\x1b[?1003;1006h").unwrap();
        output.push("later 你x".as_bytes()).unwrap();
        let gap = output.read(0, 32, Duration::ZERO).unwrap();
        assert!(gap.gap_before);
        assert_eq!(gap.text, "ter 你x");
        assert_eq!(gap.restore, "\x1b[?1049h\x1b[?1003h\x1b[?1006h");
        // The restored modes are outside the byte sequence.
        assert_eq!(gap.to_sequence - gap.from_sequence, gap.text.len() as u64);
        let next = output.read(gap.from_sequence, 32, Duration::ZERO).unwrap();
        assert!(!next.gap_before);
        assert_eq!(next.restore, "");
        // Modes still inside the retained text are applied by the text itself.
        output.push(b"\x1b[?1003l").unwrap();
        let gap = output.read(0, 32, Duration::ZERO).unwrap();
        assert_eq!(gap.text, "\x1b[?1003l");
        assert_eq!(gap.restore, "\x1b[?1049h\x1b[?1003h\x1b[?1006h");
    }

    #[test]
    fn output_keeps_the_grid_it_was_produced_for() {
        let grid = |columns| Some(HostGrid { rows: 24, columns });
        let output = OutputChannel::with_grid(8, grid(80));
        output.push("宽ab".as_bytes()).unwrap();
        output.record_grid(grid(70)).unwrap();
        // No output was produced at 70 columns, so only the last size counts.
        assert_eq!(output.record_grid(grid(60)).unwrap(), grid(70));
        let wide = output.read(0, 32, Duration::ZERO).unwrap();
        assert_eq!((wide.text.as_str(), wide.grid), ("宽ab", grid(80)));
        let idle = output.read(5, 32, Duration::ZERO).unwrap();
        assert_eq!((idle.text.as_str(), idle.grid), ("", grid(60)));
        output.push(b"cd").unwrap();
        // Neither read crosses the resize, and nothing is lost or reported as a gap.
        let wide = output.read(0, 32, Duration::ZERO).unwrap();
        assert_eq!((wide.text.as_str(), wide.to_sequence), ("宽ab", 5));
        let narrow = output.read(5, 32, Duration::ZERO).unwrap();
        assert_eq!((narrow.text.as_str(), narrow.grid), ("cd", grid(60)));
        assert!(!narrow.gap_before);
        // Resizing away and back without output leaves no boundary.
        output.record_grid(grid(50)).unwrap();
        output.record_grid(grid(60)).unwrap();
        output.push(b"efghij").unwrap();
        let trimmed = output.read(0, 32, Duration::ZERO).unwrap();
        assert!(trimmed.gap_before);
        assert_eq!(
            (trimmed.text.as_str(), trimmed.grid),
            ("cdefghij", grid(60))
        );
        let state = output.state.lock().unwrap();
        assert!(state.grids.is_empty());
        assert_eq!(state.base_grid, grid(60));
    }

    #[test]
    fn bulk_trimming_rounds_up_to_utf8_boundaries_and_keeps_byte_sequences() {
        let output = OutputChannel::new(5);
        output.push("ab你好x".as_bytes()).unwrap();
        let first = output.read(0, 32, Duration::ZERO).unwrap();
        assert!(first.gap_before);
        assert_eq!(first.from_sequence, 5);
        assert_eq!(first.to_sequence, 9);
        assert_eq!(first.text, "好x");
        output.push("世界".as_bytes()).unwrap();
        let next = output.read(9, 32, Duration::ZERO).unwrap();
        assert!(next.gap_before);
        assert_eq!(next.from_sequence, 12);
        assert_eq!(next.to_sequence, 15);
        assert_eq!(next.text, "界");
    }

    #[test]
    fn chunk_boundaries_preserve_unicode_and_partial_offsets_without_retaining_old_blocks() {
        let capacity = 16 * 1024;
        let output = OutputChannel::new(capacity);
        let text = format!("{}🙂界{}", "a".repeat(8191), "b".repeat(8192));
        for byte in text.bytes() {
            output.push(&[byte]).unwrap();
        }
        output.finish().unwrap();
        let first = output.read(0, 8192, Duration::ZERO).unwrap();
        assert!(first.gap_before);
        let mut all = first.text;
        let mut sequence = first.to_sequence;
        loop {
            let chunk = output.read(sequence, 4, Duration::ZERO).unwrap();
            assert!(!chunk.gap_before);
            assert_eq!(chunk.from_sequence, sequence);
            sequence = chunk.to_sequence;
            all.push_str(&chunk.text);
            if chunk.ended {
                break;
            }
        }
        assert_eq!(all, text[text.len() - capacity..]);
        assert_eq!(sequence, text.len() as u64);
        let inside = output.read(8193, 4, Duration::ZERO).unwrap();
        assert!(inside.gap_before);
        assert_eq!(inside.from_sequence, 8195);
        assert_eq!(inside.text, "界b");
        let state = output.state.lock().unwrap();
        assert!(state.chunks.iter().map(String::capacity).sum::<usize>() <= capacity + 8192);
    }

    #[test]
    #[ignore = "explicit release microbenchmark; not an end-to-end throughput claim"]
    fn output_buffer_release_benchmark() {
        for count in [1, 32] {
            for trial in 0..3 {
                let buffers: Vec<_> = (0..count)
                    .map(|_| OutputChannel::new(1024 * 1024))
                    .collect();
                let bytes = vec![b'x'; 8192];
                let started = Instant::now();
                for index in 0..32768 {
                    let output = &buffers[index % count];
                    output.push(std::hint::black_box(&bytes)).unwrap();
                    if index % 8 == 0 {
                        let sequence = output.next_sequence().unwrap().saturating_sub(65536);
                        std::hint::black_box(output.read(sequence, 65536, Duration::ZERO).unwrap());
                    }
                }
                println!(
                    "channels={count} trial={trial} mib_per_second={:.2}",
                    256.0 / started.elapsed().as_secs_f64()
                );
            }
        }
    }

    #[test]
    fn full_output_buffer_drains_in_chunks_without_quadratic_copying() {
        let capacity = 1024 * 1024;
        let output = OutputChannel::new(capacity);
        let chunk = vec![b'x'; 8192];
        let started = Instant::now();
        for _ in 0..256 {
            output.push(&chunk).expect("continuous output");
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "output trimming took {:?}",
            started.elapsed()
        );
        let snapshot = output.read(0, capacity, Duration::ZERO).unwrap();
        assert!(snapshot.gap_before);
        assert_eq!(snapshot.from_sequence, capacity as u64);
        assert_eq!(snapshot.to_sequence, (capacity * 2) as u64);
        assert_eq!(snapshot.text.len(), capacity);
    }

    #[test]
    fn npm_launch_environment_detection_is_case_insensitive_and_bounded() {
        for name in [
            "npm_config_prefix",
            "NPM_CONFIG_REGISTRY",
            "npm_package_name",
            "npm_lifecycle_event",
            "npm_command",
            "npm_execpath",
            "npm_node_execpath",
            "INIT_CWD",
        ] {
            assert!(
                is_npm_launch_environment(std::ffi::OsStr::new(name)),
                "{name}"
            );
        }
        for name in [
            "PATH",
            "NVM_DIR",
            "NODE_ENV",
            "npm_config",
            "npm_package",
            "MY_INIT_CWD",
        ] {
            assert!(
                !is_npm_launch_environment(std::ffi::OsStr::new(name)),
                "{name}"
            );
        }
    }

    #[test]
    fn backpressure_watermarks_are_bounded() {
        assert_eq!(backpressure_high_water(4), 1);
        assert_eq!(backpressure_high_water(64 * 1024), 16 * 1024);
        assert_eq!(
            backpressure_high_water(8 * 1024 * 1024),
            MAX_BACKPRESSURE_HIGH_WATER
        );
        assert_eq!(backpressure_low_water(16 * 1024), 4 * 1024);
        assert_eq!(backpressure_low_water(1), 0);
    }

    #[test]
    fn backpressure_does_not_pause_between_low_and_high_water() {
        let output = OutputChannel::new(64);
        output.record_acknowledgement(0).unwrap();
        output.push(&[b'x'; 16]).unwrap();
        let started = Instant::now();
        output
            .wait_for_capacity(Duration::from_millis(250), Duration::from_secs(10))
            .unwrap();
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn backpressure_pauses_until_acknowledgement_reaches_low_water() {
        let output = Arc::new(OutputChannel::new(64));
        output.record_acknowledgement(0).expect("initial ack");
        output.push(&[b'x'; 20]).expect("output");
        let waiting = Arc::clone(&output);
        let handle = thread::spawn(move || {
            let started = Instant::now();
            waiting
                .wait_for_capacity(Duration::from_secs(5), Duration::from_secs(10))
                .expect("capacity wait");
            started.elapsed()
        });
        thread::sleep(Duration::from_millis(50));
        output.record_acknowledgement(16).expect("partial ack");
        let elapsed = handle.join().expect("waiter");
        assert!(elapsed >= Duration::from_millis(40), "waited {elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "waited {elapsed:?}");
    }

    #[test]
    fn backpressure_does_not_block_without_recent_acknowledgement() {
        let output = OutputChannel::new(64);
        output.push(&[b'x'; 200]).expect("output");
        let started = Instant::now();
        output
            .wait_for_capacity(Duration::from_secs(5), Duration::from_secs(10))
            .expect("capacity wait");
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn backpressure_recovers_after_timeout_without_acknowledgement() {
        let output = OutputChannel::new(64);
        output.record_acknowledgement(0).expect("initial ack");
        output.push(&[b'x'; 200]).expect("output");
        let started = Instant::now();
        output
            .wait_for_capacity(Duration::from_millis(50), Duration::from_secs(10))
            .expect("capacity wait");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(40),
            "returned early after {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "returned late after {elapsed:?}"
        );
    }

    #[test]
    fn input_receipts_are_bounded_lru() {
        let mut state = InputState::default();
        let now = Instant::now();
        let mut ids = Vec::new();
        for sequence in 0..INPUT_RECEIPT_CAPACITY {
            let request = HostInputRequest {
                operation_id: OperationId::new(),
                sequence: u64::try_from(sequence).expect("sequence"),
                input: HostInputKind::Text {
                    text: "x".to_owned(),
                },
            };
            let ack = HostInputAck {
                operation_id: request.operation_id,
                sequence: request.sequence,
                disposition: InputDisposition::Confirmed,
            };
            ids.push(request.operation_id);
            state.remember(&request, ack, now);
        }
        assert_eq!(state.receipts.len(), INPUT_RECEIPT_CAPACITY);
        state.touch(ids[0]);
        let extra = HostInputRequest {
            operation_id: OperationId::new(),
            sequence: u64::try_from(INPUT_RECEIPT_CAPACITY).expect("sequence"),
            input: HostInputKind::Enter,
        };
        let ack = HostInputAck {
            operation_id: extra.operation_id,
            sequence: extra.sequence,
            disposition: InputDisposition::Confirmed,
        };
        state.remember(&extra, ack, now);
        assert_eq!(state.receipts.len(), INPUT_RECEIPT_CAPACITY);
        assert!(state.receipts.contains_key(&ids[0]), "replayed entry stays");
        assert!(
            !state.receipts.contains_key(&ids[1]),
            "least recent evicted"
        );
    }

    #[test]
    fn input_receipts_expire_after_ttl() {
        let mut state = InputState::default();
        let now = Instant::now();
        let request = HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 0,
            input: HostInputKind::Text {
                text: "x".to_owned(),
            },
        };
        let ack = HostInputAck {
            operation_id: request.operation_id,
            sequence: 0,
            disposition: InputDisposition::Confirmed,
        };
        state.remember(
            &request,
            ack,
            now.checked_sub(INPUT_RECEIPT_TTL + Duration::from_secs(1))
                .expect("recent instant"),
        );
        state.prune_expired(now);
        assert!(state.receipts.is_empty());
        assert!(state.receipt_order.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn terminal_query_responder_handles_split_cursor_queries() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: Mutex<Box<dyn Write + Send>> = Mutex::new(Box::new(CapturingWriter {
            bytes: Arc::clone(&captured),
        }));
        let mut responder = TerminalQueryResponder::default();
        assert!(
            !responder
                .observe(b"prefix\x1b[", &writer)
                .expect("partial query")
        );
        assert!(captured.lock().expect("captured bytes").is_empty());
        assert!(
            responder
                .observe(b"6nsuffix\x1b[6n", &writer)
                .expect("complete queries")
        );
        assert_eq!(*captured.lock().expect("captured bytes"), b"\x1b[1;1R");
    }

    #[cfg(unix)]
    #[test]
    fn real_pty_supports_shell_utf8_resize_and_reconnect() {
        let directory = tempdir().expect("temporary directory");
        let token = b"isolated-test-token";
        let (host, attach) = spawn_test_shell(directory.path(), token);
        assert_eq!(
            host.attach(&attach, b"wrong-token")
                .err()
                .expect("reject bad token"),
            HostError::AuthenticationFailed
        );
        let client = host.attach(&attach, token).expect("attach");

        submit_text_and_enter(&client, 0, "printf 'VIBE_UTF8_你好\\n'");
        let (mut output, sequence) =
            collect_until(&client, "VIBE_UTF8_你好", Duration::from_secs(5));
        assert!(output.contains("VIBE_UTF8_你好"));

        client
            .resize(&HostResizeRequest {
                rows: 37,
                columns: 91,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("resize");
        submit_text_and_enter(&client, 2, "stty size");
        let (resized_output, resized_sequence) =
            collect_until(&client, "37 91", Duration::from_secs(5));
        output.push_str(&resized_output);
        assert!(output.contains("37 91"));
        // Replayed from the start, each part still carries the size it was printed at (ADR0590).
        let first = client
            .host()
            .output
            .read(0, 64 * 1024, Duration::ZERO)
            .expect("replay");
        assert_ne!(first.grid.expect("grid").columns, 91);
        let second = client
            .host()
            .output
            .read(first.to_sequence, 64 * 1024, Duration::ZERO)
            .expect("replay after resize");
        assert_eq!(
            second.grid,
            Some(HostGrid {
                rows: 37,
                columns: 91
            })
        );
        submit_text_and_enter(&client, 4, "sleep 0.1; printf 'DURING_DISCONNECT\\n'");
        drop(client);

        thread::sleep(Duration::from_millis(200));

        let reconnect = host
            .attach(
                &HostAttachRequest {
                    resume_from: resized_sequence.max(sequence),
                    ..attach
                },
                token,
            )
            .expect("reconnect");
        let (disconnected_output, _) =
            collect_until(&reconnect, "DURING_DISCONNECT", Duration::from_secs(5));
        assert!(disconnected_output.contains("DURING_DISCONNECT"));
        submit_text_and_enter(&reconnect, 6, "printf 'AFTER_RECONNECT\\n'");
        let (reconnected_output, _) =
            collect_until(&reconnect, "AFTER_RECONNECT", Duration::from_secs(5));
        assert!(reconnected_output.contains("AFTER_RECONNECT"));

        assert_idempotent_input(&reconnect, 8, "printf 'IDEMPOTENT\\n'", "IDEMPOTENT");
        host.terminate().expect("terminate shell");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !host.has_exited().expect("child status") && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(host.has_exited().expect("child exited"));
    }

    #[cfg(windows)]
    #[test]
    fn real_conpty_supports_powershell_utf8_resize_control_and_reconnect() {
        let directory = tempdir().expect("temporary directory");
        let token = b"isolated-windows-test-token";
        let (host, attach) = spawn_test_powershell(directory.path(), token);
        assert_eq!(
            host.attach(&attach, b"wrong-token")
                .err()
                .expect("reject bad token"),
            HostError::AuthenticationFailed
        );
        let client = host.attach(&attach, token).expect("attach");

        submit_text_and_enter(
            &client,
            0,
            "$OutputEncoding=[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); Write-Output ('VIBE_UTF8_' + '你好')",
        );
        let (_, utf8_sequence) = collect_until(&client, "VIBE_UTF8_你好", Duration::from_secs(10));

        client
            .resize(&HostResizeRequest {
                rows: 37,
                columns: 91,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("resize");
        submit_text_and_enter(
            &client,
            2,
            "$size=$Host.UI.RawUI.WindowSize; Write-Output \"VIBE_SIZE_$($size.Height)x$($size.Width)\"",
        );
        let (_, resized_sequence) =
            collect_until(&client, "VIBE_SIZE_37x91", Duration::from_secs(10));

        submit_text_and_enter(
            &client,
            4,
            "Write-Output ('VIBE_BEFORE_' + 'CTRL_C'); Start-Sleep -Seconds 30; Write-Output ('VIBE_SLEEP_' + 'FINISHED')",
        );
        let (_, before_control_sequence) =
            collect_until(&client, "VIBE_BEFORE_CTRL_C", Duration::from_secs(10));
        thread::sleep(Duration::from_millis(300));
        let interrupted_at = Instant::now();
        client
            .submit_input(&HostInputRequest {
                operation_id: OperationId::new(),
                sequence: 6,
                input: HostInputKind::Control { byte: 0x03 },
            })
            .expect("control-c");
        let (interrupt_output, _) = collect_until(&client, "PS ", Duration::from_secs(10));
        assert!(!interrupt_output.contains("VIBE_SLEEP_FINISHED"));
        submit_text_and_enter(&client, 7, "Write-Output ('VIBE_AFTER_' + 'CTRL_C')");
        let (_, after_control_sequence) =
            collect_until(&client, "VIBE_AFTER_CTRL_C", Duration::from_secs(10));
        assert!(interrupted_at.elapsed() < Duration::from_secs(10));

        submit_text_and_enter(
            &client,
            9,
            "Start-Sleep -Milliseconds 200; Write-Output ('VIBE_DURING_' + 'DISCONNECT')",
        );
        drop(client);
        thread::sleep(Duration::from_millis(400));

        let reconnect = host
            .attach(
                &HostAttachRequest {
                    resume_from: after_control_sequence
                        .max(before_control_sequence)
                        .max(resized_sequence)
                        .max(utf8_sequence),
                    ..attach
                },
                token,
            )
            .expect("reconnect");
        let (disconnected_output, _) = collect_until(
            &reconnect,
            "VIBE_DURING_DISCONNECT",
            Duration::from_secs(10),
        );
        assert!(disconnected_output.contains("VIBE_DURING_DISCONNECT"));

        assert_idempotent_input(
            &reconnect,
            11,
            "Write-Output ('VIBE_' + 'IDEMPOTENT')",
            "VIBE_IDEMPOTENT",
        );
        host.terminate().expect("terminate powershell");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !host.has_exited().expect("child status") && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(host.has_exited().expect("child exited"));
    }

    #[cfg(unix)]
    #[test]
    fn pty_title_sequence_sets_only_a_thread_prefix_and_output_is_unchanged() {
        let directory = tempdir().expect("temporary directory");
        let host = TerminalHost::spawn(&HostConfig {
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
            executable: PathBuf::from("/bin/sh"),
            arguments: vec![
                "-c".to_owned(),
                r"printf '\033]0;01a1dab5-a75e-76d3-b833-df6d9... | secret name\007'; printf 'VISIBLE-END'".to_owned(),
            ],
            working_directory: directory.path().to_path_buf(),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
            output_capacity: 64 * 1024,
            authentication: SecretBytes::new(b"title-token".to_vec()).expect("secret"),
            shell_first: false,
            shell: None,
            shell_only: false,
            defer_shell_profile: false,
            bootstrap_endpoint: None,
            helper_executable: None,
        })
        .expect("spawn printer");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut text = String::new();
        while !text.contains("VISIBLE-END") && Instant::now() < deadline {
            text = host
                .output
                .read(0, 64 * 1024, Duration::from_millis(50))
                .expect("output")
                .text;
        }
        assert!(text.contains("\u{1b}]0;01a1dab5-a75e-76d3-b833-df6d9... | secret name\u{7}"));
        let hint = host.title_hint().expect("title hint");
        assert_eq!(
            hint.prefix.as_deref(),
            Some("01a1dab5-a75e-76d3-b833-df6d9")
        );
        assert_eq!(hint.sequence, 1);
    }

    #[cfg(unix)]
    fn spawn_test_shell(
        working_directory: &std::path::Path,
        token: &[u8],
    ) -> (Arc<TerminalHost>, HostAttachRequest) {
        let host = TerminalHost::spawn(&HostConfig {
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
            executable: PathBuf::from("/bin/sh"),
            arguments: Vec::new(),
            working_directory: working_directory.to_path_buf(),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
            output_capacity: 64 * 1024,
            authentication: SecretBytes::new(token.to_vec()).expect("secret"),
            shell_first: false,
            shell: None,
            shell_only: false,
            defer_shell_profile: false,
            bootstrap_endpoint: None,
            helper_executable: None,
        })
        .expect("spawn shell");
        let attach = HostAttachRequest {
            terminal_id: host.terminal_id,
            host_generation: host.host_generation,
            resume_from: 0,
        };
        (host, attach)
    }

    #[cfg(windows)]
    fn spawn_test_powershell(
        working_directory: &std::path::Path,
        token: &[u8],
    ) -> (Arc<TerminalHost>, HostAttachRequest) {
        let terminal_id = TerminalId::new();
        let host_generation = HostGeneration::new();
        let host = TerminalHost::spawn(&HostConfig {
            terminal_id,
            host_generation,
            executable: PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
            arguments: vec!["-NoLogo".to_owned(), "-NoProfile".to_owned()],
            working_directory: working_directory.to_path_buf(),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
            output_capacity: 64 * 1024,
            authentication: SecretBytes::new(token.to_vec()).expect("secret"),
            shell_first: false,
            shell: None,
            shell_only: false,
            defer_shell_profile: false,
            bootstrap_endpoint: None,
            helper_executable: None,
        })
        .expect("spawn powershell");
        let attach = HostAttachRequest {
            terminal_id,
            host_generation,
            resume_from: 0,
        };
        (host, attach)
    }

    #[cfg(any(unix, windows))]
    fn assert_idempotent_input(reconnect: &HostClient, sequence: u64, command: &str, marker: &str) {
        let replay_request = HostInputRequest {
            operation_id: OperationId::new(),
            sequence,
            input: HostInputKind::Text {
                text: command.to_owned(),
            },
        };
        let first = reconnect
            .submit_input(&replay_request)
            .expect("first input");
        let replay = reconnect
            .submit_input(&replay_request)
            .expect("replayed input");
        assert_eq!(first, replay);
        let mut conflicting = replay_request.clone();
        conflicting.input = HostInputKind::Text {
            text: "different".to_owned(),
        };
        assert_eq!(
            reconnect
                .submit_input(&conflicting)
                .expect_err("operation conflict"),
            HostError::OperationConflict
        );
        assert_eq!(
            reconnect
                .submit_input(&HostInputRequest {
                    operation_id: OperationId::new(),
                    sequence: sequence + 2,
                    input: HostInputKind::Enter,
                })
                .expect_err("out-of-order input"),
            HostError::InputSequence {
                expected: sequence + 1,
                actual: sequence + 2
            }
        );
        reconnect
            .submit_input(&HostInputRequest {
                operation_id: OperationId::new(),
                sequence: sequence + 1,
                input: HostInputKind::Enter,
            })
            .expect("enter");
        let (idempotent_output, _) = collect_until(reconnect, marker, Duration::from_secs(10));
        assert!(idempotent_output.contains(marker));
    }

    #[cfg(any(unix, windows))]
    fn submit_text_and_enter(client: &HostClient, first_sequence: u64, command: &str) {
        client
            .submit_input(&HostInputRequest {
                operation_id: OperationId::new(),
                sequence: first_sequence,
                input: HostInputKind::Text {
                    text: command.to_owned(),
                },
            })
            .expect("text input");
        client
            .submit_input(&HostInputRequest {
                operation_id: OperationId::new(),
                sequence: first_sequence + 1,
                input: HostInputKind::Enter,
            })
            .expect("enter input");
    }

    #[cfg(any(unix, windows))]
    fn collect_until(client: &HostClient, marker: &str, timeout: Duration) -> (String, u64) {
        let deadline = Instant::now() + timeout;
        let mut collected = String::new();
        while Instant::now() < deadline {
            let chunk = client
                .read_output(4096, Duration::from_millis(100))
                .expect("read output");
            client
                .acknowledge(chunk.to_sequence)
                .expect("acknowledge output");
            collected.push_str(&chunk.text);
            if collected.contains(marker) {
                return (collected, chunk.to_sequence);
            }
        }
        panic!("output marker not found: {marker}; output: {collected:?}");
    }
}
