//! Exclusive owned-pipe adapter. No PID attachment, daemon, proxy, event queue or input replay.
use super::{CodexClient, CodexClientLease, CodexStartLease, CodexTurnLease};
use crate::model_gateway::{TurnOutcome, TurnReceipt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::HashMap,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, Command},
};
use vibe_integrations::CodexRoutingConfig;
use vibe_integrations::CodexRoutingIdentity;
use vibe_model_router::TurnRequest;

mod events;
mod frame;
mod history;
use frame::JsonLines;
pub(in crate::model_gateway) use history::ThreadHistory;
const IN_FLIGHT_LIMIT: usize = 16;
const WRITE_BUDGET: Duration = Duration::from_secs(5);
const EXIT_BUDGET: Duration = Duration::from_secs(5);
pub(in crate::model_gateway) const CONTROL_METHODS: &[&str] = &[
    "thread/start",
    "thread/resume",
    "thread/read",
    "thread/list",
    "model/list",
    "config/read",
    "configRequirements/read",
    "account/read",
    "collaborationMode/list",
    "skills/list",
    "thread/loaded/list",
    "thread/turns/list",
    "turn/interrupt",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NativeConnectionError {
    #[error("native routing connection is closed")]
    Closed,
    #[error("native routing pipe is unavailable")]
    Io,
    #[error("native routing protocol is incompatible")]
    Protocol,
    #[error("native routing frame exceeds its limit")]
    FrameLimit,
    #[error("native routing connection is busy")]
    Busy,
    #[error("native routing operation is unsupported")]
    Unsupported,
    #[error("native routing operation timed out")]
    Timeout,
    #[error("native routing authorization was rejected")]
    Authorization,
}

#[derive(Debug)]
pub enum CodexNativeProgress {
    Unchanged,
    Callback(CodexNativeCallback),
    StartRejected,
    TurnStarted(CodexRoutingIdentity),
    TurnFinished {
        identity: CodexRoutingIdentity,
        receipt: TurnReceipt,
    },
}

/// One-shot response capability bound to the native callback, turn and local observation generation.
pub struct CodexNativeCallback {
    identity: CodexRoutingIdentity,
    id: Id,
    sequence: u64,
}
impl std::fmt::Debug for CodexNativeCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexNativeCallback([REDACTED])")
    }
}

pub struct CodexNativeEvent {
    /// Owned native payload, potentially containing conversation text. Do not log or persist it.
    pub message: Value,
    pub progress: CodexNativeProgress,
}
impl std::fmt::Debug for CodexNativeEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexNativeEvent")
            .field("message", &"[REDACTED]")
            .field("progress", &self.progress)
            .finish()
    }
}

#[derive(Clone, Hash, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
enum Id {
    Number(u64),
    Text(String),
}
impl Id {
    fn parse(value: &RawValue) -> Result<Self, NativeConnectionError> {
        let id: Self =
            serde_json::from_str(value.get()).map_err(|_| NativeConnectionError::Protocol)?;
        if matches!(&id, Self::Text(text) if text.is_empty() || text.len() > 256 || text.chars().any(char::is_control))
        {
            return Err(NativeConnectionError::Protocol);
        }
        Ok(id)
    }
}

#[derive(PartialEq, Eq)]
enum Initialization {
    New,
    Sent,
    Ready,
    Done,
}

enum RequestKind {
    Initialize,
    Control,
    Thread { resume: Option<uuid::Uuid> },
    Start,
}
struct Pending {
    request: u64,
    thread: uuid::Uuid,
    expires: Instant,
    returned: Option<uuid::Uuid>,
    notified: Option<uuid::Uuid>,
    intent: CodexStartLease,
}

type Reader = JsonLines<BufReader<Box<dyn AsyncRead + Unpin + Send>>>;
type Writer = Box<dyn AsyncWrite + Unpin + Send>;

/// Trusted composition must prepare the exact verified executable, private home, environment
/// and model catalog. This adapter owns a newly spawned backend, never an existing terminal.
pub struct CodexStdioConnection {
    child: Option<Child>,
    reader: Reader,
    writer: Writer,
    client: CodexClientLease,
    sequence: u64,
    requests: HashMap<u64, RequestKind>,
    callbacks: HashMap<Id, u64>,
    callback_sequence: u64,
    initialization: Initialization,
    initialize_result: Option<Value>,
    pending: Option<Pending>,
    active: Option<(CodexRoutingIdentity, CodexTurnLease)>,
    closed: bool,
    routing_guard: Option<(CodexRoutingConfig, String)>,
    history: Option<ThreadHistory>,
    resume_owner: Option<crate::model_gateway::native_launch::CodexResumeState>,
}

impl std::fmt::Debug for CodexStdioConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexStdioConnection([REDACTED])")
    }
}

impl CodexStdioConnection {
    /// Spawns only the command prepared by trusted composition; no fallback or replay.
    /// # Errors
    /// Returns fixed errors for unavailable spawn/pipes or revoked authorization.
    pub fn spawn(
        mut command: Command,
        client: CodexClientLease,
    ) -> Result<Self, NativeConnectionError> {
        Self::check_client(&client)?;
        if !client
            .client
            .state
            .lock()
            .is_ok_and(|state| state.sequence == 0)
        {
            return Err(NativeConnectionError::Authorization);
        }
        command
            .args(["app-server", "--stdio"])
            .env("VK_ROUTING_LOCAL_TOKEN", client.token())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        vibe_platform::configure_background_tokio_command(&mut command);
        let mut child = command.spawn().map_err(|_| NativeConnectionError::Io)?;
        let input = child.stdin.take().ok_or(NativeConnectionError::Io)?;
        let output = child.stdout.take().ok_or(NativeConnectionError::Io)?;
        Ok(Self::new(output, input, client, Some(child)))
    }

    fn new(
        reader: impl AsyncRead + Unpin + Send + 'static,
        writer: impl AsyncWrite + Unpin + Send + 'static,
        client: CodexClientLease,
        child: Option<Child>,
    ) -> Self {
        Self {
            child,
            reader: JsonLines::new(BufReader::new(Box::new(reader))),
            writer: Box::new(writer),
            client,
            sequence: 0,
            requests: HashMap::new(),
            callbacks: HashMap::new(),
            callback_sequence: 0,
            initialization: Initialization::New,
            initialize_result: None,
            pending: None,
            active: None,
            closed: false,
            routing_guard: None,
            history: None,
            resume_owner: None,
        }
    }

    pub(in crate::model_gateway) fn with_routing_guard(
        mut self,
        config: CodexRoutingConfig,
        cwd: String,
    ) -> Self {
        if config.catalog().is_some() {
            self.history = Some(ThreadHistory::default());
        }
        self.routing_guard = Some((config, cwd));
        self
    }

    pub(in crate::model_gateway) fn with_resume_owner(
        mut self,
        owner: crate::model_gateway::native_launch::CodexResumeState,
        history: Option<ThreadHistory>,
    ) -> Self {
        self.resume_owner = Some(owner);
        if let Some(history) = history {
            self.history = Some(history);
        }
        self
    }

    pub(in crate::model_gateway) fn bind_journal(
        &mut self,
        generation: uuid::Uuid,
    ) -> Result<(), NativeConnectionError> {
        self.resume_owner
            .as_mut()
            .ok_or(NativeConnectionError::Unsupported)?
            .journal_parent = Some(generation);
        Ok(())
    }

    pub(in crate::model_gateway) fn initialize_result(&self) -> Option<&Value> {
        self.initialize_result.as_ref()
    }

    #[cfg(test)]
    pub(in crate::model_gateway) fn test_stream(
        stream: tokio::io::DuplexStream,
        client: CodexClientLease,
    ) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        Self::new(reader, writer, client, None)
    }

    fn check_client(client: &CodexClientLease) -> Result<(), NativeConnectionError> {
        if client.client.state.lock().is_ok_and(|state| !state.closed) {
            Ok(())
        } else {
            Err(NativeConnectionError::Closed)
        }
    }
    fn ready(&self) -> Result<(), NativeConnectionError> {
        if self.closed {
            return Err(NativeConnectionError::Closed);
        }
        Self::check_client(&self.client)
    }
    fn abort(&mut self) {
        self.closed = true;
        self.client.revoke();
        self.pending = None;
        self.active = None;
        if let Some(child) = &mut self.child {
            let _ = child.start_kill();
        }
    }
    fn allocate(&mut self, kind: RequestKind) -> Result<u64, NativeConnectionError> {
        self.ready()?;
        if self.requests.len() >= IN_FLIGHT_LIMIT {
            return Err(NativeConnectionError::Busy);
        }
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(NativeConnectionError::Protocol)?;
        self.requests.insert(self.sequence, kind);
        Ok(self.sequence)
    }
    async fn send(&mut self, message: Value) -> Result<(), NativeConnectionError> {
        self.ready()?;
        let bytes = frame::encode(&message)?;
        let mut guard = WriteGuard {
            client: self.client.client.clone(),
            child: &mut self.child,
            armed: true,
        };
        tokio::time::timeout(WRITE_BUDGET, async {
            self.writer.write_all(&bytes).await?;
            self.writer.flush().await
        })
        .await
        .map_err(|_| NativeConnectionError::Timeout)?
        .map_err(|_| NativeConnectionError::Io)?;
        guard.armed = false;
        Ok(())
    }

    /// Sends a bounded non-inference control request. Only `start_turn` may begin inference.
    /// # Errors
    /// Rejects unsupported methods, invalid initialization, capacity, closed pipes and failed writes.
    pub async fn request(
        &mut self,
        method: &str,
        mut params: Value,
    ) -> Result<u64, NativeConnectionError> {
        let kind = if method == "initialize" {
            if self.initialization != Initialization::New {
                return Err(NativeConnectionError::Protocol);
            }
            self.initialization = Initialization::Sent;
            RequestKind::Initialize
        } else {
            if !CONTROL_METHODS.contains(&method) {
                return Err(NativeConnectionError::Unsupported);
            }
            if self.initialization != Initialization::Done {
                return Err(NativeConnectionError::Protocol);
            }
            if method == "account/read"
                && params
                    .get("refreshToken")
                    .is_some_and(|value| !value.is_null() && value != false)
            {
                return Err(NativeConnectionError::Unsupported);
            }
            if let Some((config, cwd)) = &self.routing_guard
                && ["thread/start", "thread/resume", "config/read"].contains(&method)
            {
                config
                    .validate_params(&params, cwd, method == "thread/resume")
                    .map_err(|_| NativeConnectionError::Unsupported)?;
            }
            if method == "turn/interrupt" {
                let (identity, _) = self
                    .active
                    .as_ref()
                    .ok_or(NativeConnectionError::Protocol)?;
                let thread = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .and_then(|value| value.parse().ok());
                let turn = params
                    .get("turnId")
                    .and_then(Value::as_str)
                    .and_then(|value| value.parse().ok());
                if thread != Some(identity.thread) || turn != Some(identity.turn) {
                    return Err(NativeConnectionError::Protocol);
                }
            }
            if self.history.is_some() && ["thread/start", "thread/resume"].contains(&method) {
                self.prepare_thread(method, &mut params)?
            } else {
                RequestKind::Control
            }
        };
        let id = self.allocate(kind)?;
        if let Err(error) = self
            .send(json!({"id":id,"method":method,"params":params}))
            .await
        {
            self.abort();
            return Err(error);
        }
        Ok(id)
    }

    /// # Errors
    /// Requires a successful initialize response and exactly one initialized notification.
    pub async fn initialized(&mut self) -> Result<(), NativeConnectionError> {
        if self.initialization != Initialization::Ready {
            return Err(NativeConnectionError::Protocol);
        }
        if let Err(error) = self.send(json!({"method":"initialized","params":{}})).await {
            self.abort();
            return Err(error);
        }
        self.initialization = Initialization::Done;
        Ok(())
    }

    /// Registers routing before sending native turn/start. Params must already be capability-checked.
    /// # Errors
    /// Rejects overlap, wrong thread, unsupported native state, capacity and unknown send results.
    pub async fn start_turn(
        &mut self,
        thread: uuid::Uuid,
        params: Value,
        routing: &TurnRequest,
    ) -> Result<u64, NativeConnectionError> {
        self.ready()?;
        if self.initialization != Initialization::Done {
            return Err(NativeConnectionError::Protocol);
        }
        if let Some((config, cwd)) = &self.routing_guard {
            config
                .validate_params(&params, cwd, false)
                .map_err(|_| NativeConnectionError::Unsupported)?;
            if config
                .catalog()
                .is_some_and(|catalog| routing.required.images && !catalog.images())
            {
                return Err(NativeConnectionError::Unsupported);
            }
        }
        if self.pending.is_some() || self.active.is_some() || !self.callbacks.is_empty() {
            return Err(NativeConnectionError::Busy);
        }
        if self
            .requests
            .values()
            .any(|kind| matches!(kind, RequestKind::Thread { .. }))
        {
            return Err(NativeConnectionError::Busy);
        }
        if params
            .get("threadId")
            .and_then(Value::as_str)
            .and_then(|id| id.parse().ok())
            != Some(thread)
        {
            return Err(NativeConnectionError::Protocol);
        }
        let verified_routing = self
            .history
            .as_ref()
            .map(|history| history.routing(thread, routing))
            .transpose()?;
        let routing = verified_routing.as_ref().unwrap_or(routing);
        let owner = self
            .client
            .owner
            .upgrade()
            .ok_or(NativeConnectionError::Authorization)?;
        let expires = Instant::now()
            + owner
                .limits
                .native_start_timeout
                .min(owner.limits.grant_ttl);
        let intent = self
            .client
            .arm_replay(
                thread,
                routing,
                self.history
                    .as_ref()
                    .and_then(|history| history.expected(thread)),
            )
            .map_err(|_| NativeConnectionError::Authorization)?;
        let id = self.allocate(RequestKind::Start)?;
        self.pending = Some(Pending {
            request: id,
            thread,
            expires,
            returned: None,
            notified: None,
            intent,
        });
        if let Err(error) = self
            .send(json!({"id":id,"method":"turn/start","params":params}))
            .await
        {
            self.abort();
            return Err(error);
        }
        Ok(id)
    }

    /// Reads one owned native frame and applies authorization changes before delivering it.
    /// # Errors
    /// Any malformed/ambiguous frame, conflicting event, startup timeout, EOF or I/O fails closed.
    pub async fn next(&mut self) -> Result<CodexNativeEvent, NativeConnectionError> {
        self.ready()?;
        let read = if let Some(pending) = &self.pending {
            tokio::time::timeout_at(pending.expires.into(), self.reader.next())
                .await
                .unwrap_or(Err(NativeConnectionError::Timeout))
        } else {
            self.reader.next().await
        };
        let result = read.and_then(|bytes| {
            let progress = self.observe(&bytes)?;
            let message =
                serde_json::from_slice(&bytes).map_err(|_| NativeConnectionError::Protocol)?;
            Ok(CodexNativeEvent { message, progress })
        });
        if result.is_err() {
            self.abort();
        }
        result
    }

    /// Replies once to an observed native callback; no new user input or routing policy is created.
    /// # Errors
    /// Rejects unknown IDs, idle turns and failed/partial writes.
    pub async fn reply(
        &mut self,
        callback: CodexNativeCallback,
        result: Value,
    ) -> Result<(), NativeConnectionError> {
        self.ready()?;
        if !self
            .active
            .as_ref()
            .is_some_and(|(identity, _)| *identity == callback.identity)
            || self.callbacks.get(&callback.id) != Some(&callback.sequence)
        {
            return Err(NativeConnectionError::Protocol);
        }
        self.callbacks.remove(&callback.id);
        if let Err(error) = self.send(json!({"id":callback.id,"result":result})).await {
            self.abort();
            return Err(error);
        }
        Ok(())
    }

    /// Revokes first, then waits for only this owned backend; never touches a daemon or existing TUI.
    /// # Errors
    /// Reports a fixed I/O/timeout error if the owned child cannot be reaped.
    pub async fn shutdown(mut self) -> Result<(), NativeConnectionError> {
        self.shutdown_child().await
    }

    async fn shutdown_child(&mut self) -> Result<(), NativeConnectionError> {
        self.client.revoke();
        self.pending = None;
        self.active = None;
        self.closed = true;
        // AsyncWrite::shutdown on ChildStdin flushes but does not close its OS handle.
        // Drop the owned pipe before waiting, otherwise native cannot observe EOF.
        let mut input = std::mem::replace(&mut self.writer, Box::new(tokio::io::sink()));
        let _ = tokio::time::timeout(WRITE_BUDGET, input.shutdown()).await;
        drop(input);
        if let Some(child) = &mut self.child {
            if let Ok(result) = tokio::time::timeout(EXIT_BUDGET, child.wait()).await {
                return result.map(|_| ()).map_err(|_| NativeConnectionError::Io);
            }
            let _ = child.start_kill();
            return tokio::time::timeout(EXIT_BUDGET, child.wait())
                .await
                .map_err(|_| NativeConnectionError::Timeout)?
                .map(|_| ())
                .map_err(|_| NativeConnectionError::Io);
        }
        Ok(())
    }
}

impl Drop for CodexStdioConnection {
    fn drop(&mut self) {
        self.abort();
    }
}

struct WriteGuard<'a> {
    client: Arc<CodexClient>,
    child: &'a mut Option<Child>,
    armed: bool,
}
impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.client.revoke();
            if let Some(child) = self.child {
                let _ = child.start_kill();
            }
        }
    }
}
