//! Exclusive per-user-turn Claude SDK processes. Original interactive TUIs are never enrolled.
use super::{
    Entry, MessagesHistory, RunningGateway, TurnLease, TurnOutcome, TurnReceipt, messages_replay,
};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use vibe_integrations::{CLAUDE_ROUTING_VERSION, ClaudeRoutingCatalog};
use vibe_model_router::{Affinity, Capabilities, History, TurnRequest, WireApi};
use vibe_platform::{MaterializedModelHome, ModelConfigFiles, NativeRoutingExecutable};
use vibe_protocol::{OperationId, ToolKind};
use vibe_storage::{
    Database, RoutingRun, RoutingRunOutcome, RoutingRunRepository, RoutingRunWriter,
};

const OUTPUT_LIMIT: usize = 1024 * 1024;
const PROMPT_LIMIT: usize = 64 * 1024;
#[cfg(not(test))]
const TURN_TIMEOUT: Duration = Duration::from_secs(240);
#[cfg(test)]
const TURN_TIMEOUT: Duration = Duration::from_secs(35);

pub struct ClaudeRoutingSpec {
    pub executable: PathBuf,
    pub working_directory: PathBuf,
    pub operation: OperationId,
    pub catalog: ClaudeRoutingCatalog,
    pub trust_directory: bool,
}
impl std::fmt::Debug for ClaudeRoutingSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaudeRoutingSpec([REDACTED])")
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClaudeRoutingError {
    #[error("Claude routing launch contract is unavailable or incompatible")]
    InvalidPlan,
    #[error("Claude routing native version is unsupported")]
    UnsupportedVersion,
    #[error("Claude routing runtime is closed or its outcome is unknown")]
    Closed,
    #[error("Claude routing durable receipt is unavailable")]
    Storage,
    #[error("Claude routing native turn failed or exceeded its budget")]
    Native,
    #[error("Claude routing transport rejected the turn")]
    Gateway,
}
/// Native output belongs to the caller in memory only. Debug never includes conversation text.
pub struct ClaudeTurnResult {
    pub text: String,
    pub receipt: TurnReceipt,
    pub session: uuid::Uuid,
}
impl std::fmt::Debug for ClaudeTurnResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaudeTurnResult([REDACTED])")
    }
}

#[derive(Clone)]
pub struct ClaudeRoutingControl(tokio::sync::watch::Sender<bool>);
impl std::fmt::Debug for ClaudeRoutingControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaudeRoutingControl([REDACTED])")
    }
}
impl ClaudeRoutingControl {
    /// Stops this owner independently of the per-session turn lock.
    pub fn stop(&self) {
        self.0.send_replace(true);
    }
    #[must_use]
    pub fn is_closed(&self) -> bool {
        *self.0.borrow()
    }
}
struct ActiveTurn(Option<ClaudeRoutingControl>);
impl Drop for ActiveTurn {
    fn drop(&mut self) {
        if let Some(control) = &self.0 {
            control.stop();
        }
    }
}
pub struct ClaudeRoutingSession {
    state: Option<Ready>,
    control: ClaudeRoutingControl,
}
impl Drop for ClaudeRoutingSession {
    fn drop(&mut self) {
        self.control.stop();
    }
}
impl std::fmt::Debug for ClaudeRoutingSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaudeRoutingSession([REDACTED])")
    }
}
#[derive(serde::Deserialize)]
struct ResultMessage {
    #[serde(rename = "type")]
    kind: String,
    subtype: String,
    is_error: bool,
    session_id: uuid::Uuid,
    uuid: uuid::Uuid,
    result: String,
}

struct Ready {
    control: ClaudeRoutingControl,
    gateway: Weak<super::Shared>,
    owner_stop: Option<tokio::sync::watch::Receiver<bool>>,
    executable: NativeRoutingExecutable,
    home: MaterializedModelHome,
    cwd: PathBuf,
    catalog: ClaudeRoutingCatalog,
    database: Option<Database>,
    record: RoutingRun,
    session: uuid::Uuid,
    writer: Option<Affinity>,
    witness: Option<messages_replay::Witness>,
}

async fn transact<T: Send + 'static>(
    slot: &mut Option<Database>,
    operation: impl FnOnce(&Database) -> Result<T, vibe_storage::StorageError> + Send + 'static,
) -> Result<T, ClaudeRoutingError> {
    let database = slot.take().ok_or(ClaudeRoutingError::Closed)?;
    let (database, result) = tokio::task::spawn_blocking(move || {
        let result = operation(&database);
        (database, result)
    })
    .await
    .map_err(|_| ClaudeRoutingError::Storage)?;
    *slot = Some(database);
    result.map_err(|_| ClaudeRoutingError::Storage)
}

impl RunningGateway {
    /// Creates a fresh private Claude session with no native inference and no new worker.
    /// # Errors
    /// Requires explicit directory trust, exact source contracts/version and a fresh durable home.
    pub async fn prepare_claude_session(
        &self,
        files: ModelConfigFiles,
        spec: ClaudeRoutingSpec,
        database: Database,
    ) -> Result<ClaudeRoutingSession, ClaudeRoutingError> {
        if !spec.trust_directory
            || !spec.working_directory.is_absolute()
            || *self.shared.stopped.borrow()
        {
            return Err(ClaudeRoutingError::InvalidPlan);
        }
        self.validate_claude_catalog(&spec.catalog)?;
        let operation = spec.operation.as_uuid();
        let (executable, home, cwd) = tokio::task::spawn_blocking(move || {
            let executable = NativeRoutingExecutable::observe_claude(&spec.executable)
                .map_err(|_| ClaudeRoutingError::InvalidPlan)?;
            let cwd = spec
                .working_directory
                .canonicalize()
                .map_err(|_| ClaudeRoutingError::InvalidPlan)?;
            if !cwd.is_dir() {
                return Err(ClaudeRoutingError::InvalidPlan);
            }
            let home = files
                .materialize_checked(
                    ToolKind::Claude,
                    spec.operation,
                    r#"{"disableAllHooks":true,"enabledPlugins":{}}"#,
                )
                .map_err(|_| ClaudeRoutingError::InvalidPlan)?;
            Ok((executable, home, cwd))
        })
        .await
        .map_err(|_| ClaudeRoutingError::InvalidPlan)??;
        let control = ClaudeRoutingControl(tokio::sync::watch::channel(false).0);
        let mut ready = Ready {
            control: control.clone(),
            gateway: Arc::downgrade(&self.shared),
            owner_stop: None,
            executable,
            home,
            cwd,
            catalog: spec.catalog,
            database: Some(database),
            record: RoutingRun {
                version: 1,
                home_operation: operation,
                generation: uuid::Uuid::nil(),
                phase: vibe_storage::RoutingRunPhase::Launching,
                turn: None,
            },
            session: uuid::Uuid::new_v4(),
            writer: None,
            witness: None,
        };
        ready = ready.verify().await?;
        let mut command = ready.command();
        command.arg("--version");
        let output =
            bounded_output(command, None, Duration::from_secs(8), 256, [None, None]).await?;
        let version =
            std::str::from_utf8(&output).map_err(|_| ClaudeRoutingError::UnsupportedVersion)?;
        if version.trim() != format!("{CLAUDE_ROUTING_VERSION} (Claude Code)") {
            return Err(ClaudeRoutingError::UnsupportedVersion);
        }
        ready = ready.verify().await?;
        ready.record = transact(&mut ready.database, move |db| {
            RoutingRunRepository::new(db).launch(operation, None)
        })
        .await?;
        let expected = ready.record.clone();
        ready.record = transact(&mut ready.database, move |db| {
            RoutingRunRepository::new(db).activate(&expected)
        })
        .await?;
        Ok(ClaudeRoutingSession {
            state: Some(ready),
            control,
        })
    }
    fn validate_claude_catalog(
        &self,
        catalog: &ClaudeRoutingCatalog,
    ) -> Result<(), ClaudeRoutingError> {
        let routes: Vec<_> = self
            .shared
            .endpoints
            .values()
            .filter(|r| r.route.apis.messages)
            .collect();
        if routes.len() != catalog.sources().len() {
            return Err(ClaudeRoutingError::InvalidPlan);
        }
        for source in catalog.sources() {
            if !routes.iter().any(|r| {
                r.route.id.0 == source.route
                    && r.route.config.id == source.config
                    && r.route.config.revision == source.revision
                    && r.route.model == source.model
                    && (!catalog.tools() || r.route.capabilities.tools)
            }) {
                return Err(ClaudeRoutingError::InvalidPlan);
            }
        }
        Ok(())
    }
}

impl ClaudeRoutingSession {
    pub(crate) fn with_owner_stop(mut self, stop: tokio::sync::watch::Receiver<bool>) -> Self {
        if let Some(state) = &mut self.state {
            state.owner_stop = Some(stop);
        }
        self
    }
    #[must_use]
    pub fn control(&self) -> ClaudeRoutingControl {
        self.control.clone()
    }
    /// Runs one trusted user turn and its tool continuations with one capability/actual writer.
    /// # Errors
    /// Cancellation, native/SQL failure or unknown completion consumes readiness permanently.
    pub async fn run_turn(
        &mut self,
        prompt: &str,
        routing: &TurnRequest,
    ) -> Result<ClaudeTurnResult, ClaudeRoutingError> {
        if prompt.trim().is_empty()
            || prompt.len() > PROMPT_LIMIT
            || prompt.contains('\0')
            || routing.api != WireApi::Messages
            || routing.history != History::Portable
            || routing.required.images
            || (routing.required.tools
                && self
                    .state
                    .as_ref()
                    .is_some_and(|ready| !ready.catalog.tools()))
        {
            return Err(ClaudeRoutingError::InvalidPlan);
        }
        if self.control.is_closed() {
            return Err(ClaudeRoutingError::Closed);
        }
        let ready = self.state.take().ok_or(ClaudeRoutingError::Closed)?;
        let mut active = ActiveTurn(Some(self.control.clone()));
        let mut ready = ready.verify().await?;
        let result = ready.run(prompt, routing).await?;
        self.state = Some(ready);
        active.0 = None;
        Ok(result)
    }
    /// Stops only this idle owner, without reopening or replaying any native input.
    /// # Errors
    /// Unknown/cancelled sessions cannot manufacture a stopped receipt.
    pub async fn shutdown(mut self) -> Result<(), ClaudeRoutingError> {
        let mut ready = self.state.take().ok_or(ClaudeRoutingError::Closed)?;
        let expected = ready.record.clone();
        transact(&mut ready.database, move |db| {
            RoutingRunRepository::new(db).stop(&expected)
        })
        .await?;
        Ok(())
    }
    pub(crate) fn home(&self) -> Option<&std::path::Path> {
        self.state.as_ref().map(|s| s.home.path())
    }
    #[must_use]
    pub fn session_id(&self) -> Option<uuid::Uuid> {
        self.state.as_ref().map(|s| s.session)
    }
}
impl Ready {
    async fn verify(self) -> Result<Self, ClaudeRoutingError> {
        tokio::task::spawn_blocking(move || {
            self.executable
                .verify()
                .map_err(|_| ClaudeRoutingError::InvalidPlan)?;
            self.home
                .verify()
                .map_err(|_| ClaudeRoutingError::InvalidPlan)?;
            Ok(self)
        })
        .await
        .map_err(|_| ClaudeRoutingError::InvalidPlan)?
    }
    fn command(&self) -> Command {
        let mut command = Command::new(self.executable.path());
        command.env_clear();
        for key in [
            "PATH",
            "SystemRoot",
            "WINDIR",
            "COMSPEC",
            "PATHEXT",
            "TMPDIR",
            "TEMP",
            "TMP",
            "LANG",
            "LC_ALL",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        for key in ["NO_PROXY", "no_proxy"] {
            let mut value = std::env::var_os(key).unwrap_or_default();
            if !value.is_empty() {
                value.push(",");
            }
            value.push("127.0.0.1,localhost");
            command.env(key, value);
        }
        command
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .env("CLAUDE_CONFIG_DIR", self.home.path())
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("ANTHROPIC_MAX_RETRIES", "0")
            .env("MAX_THINKING_TOKENS", "0")
            .env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "4096")
            .current_dir(&self.cwd)
            .kill_on_drop(true);
        vibe_platform::configure_background_tokio_command(&mut command);
        command
    }
    fn grant(&self, routing: &TurnRequest) -> Result<TurnLease, ClaudeRoutingError> {
        let owner = self.gateway.upgrade().ok_or(ClaudeRoutingError::Closed)?;
        let mut request = routing.clone();
        request.required = Capabilities {
            tools: self.catalog.tools(),
            images: false,
        };
        if self.witness.is_none()
            && let Some(writer) = &self.writer
        {
            request.history = History::Pinned(writer.clone());
        }
        let mut entry =
            Entry::new(&owner, &request, None).map_err(|_| ClaudeRoutingError::Gateway)?;
        Arc::get_mut(&mut entry)
            .ok_or(ClaudeRoutingError::Closed)?
            .messages = Some(MessagesHistory {
            expected: self.witness,
            failed: self.control.0.clone(),
            proof: std::sync::Mutex::new(None),
        });
        let (digest, token) = owner
            .insert_access(super::native::Access::Turn(entry.clone()))
            .map_err(|_| ClaudeRoutingError::Gateway)?;
        Ok(TurnLease {
            owner: Arc::downgrade(&owner),
            entry,
            digest,
            token,
        })
    }
    fn turn_command(&self, host: &str, lease: &TurnLease) -> Command {
        let mut command = self.command();
        command
            .env("ANTHROPIC_BASE_URL", format!("http://{host}"))
            .env("ANTHROPIC_API_KEY", lease.token())
            .args([
                "-p",
                "--bare",
                "--safe-mode",
                "--output-format",
                "json",
                "--model",
                "vk-routing-claude",
                "--strict-mcp-config",
                "--mcp-config",
                "{\"mcpServers\":{}}",
                "--setting-sources",
                "",
                "--settings",
                "{\"disableAllHooks\":true,\"enabledPlugins\":{}}",
                "--max-turns",
                "16",
                "--tools",
                if self.catalog.tools() {
                    "Bash,Read,Edit,Write,Glob,Grep"
                } else {
                    ""
                },
                "--system-prompt",
                self.catalog.instructions(),
                if self.writer.is_some() {
                    "--resume"
                } else {
                    "--session-id"
                },
            ])
            .arg(self.session.to_string());
        command
    }
    async fn run(
        &mut self,
        prompt: &str,
        routing: &TurnRequest,
    ) -> Result<ClaudeTurnResult, ClaudeRoutingError> {
        let lease = self.grant(routing)?;
        let expected = self.record.clone();
        let session = self.session;
        self.record = transact(&mut self.database, move |db| {
            RoutingRunRepository::new(db).begin_turn(&expected, session)
        })
        .await?;
        let owner = self.gateway.upgrade().ok_or(ClaudeRoutingError::Closed)?;
        let command = self.turn_command(&owner.host, &lease);
        let output = bounded_output(
            command,
            Some(prompt.as_bytes()),
            TURN_TIMEOUT,
            OUTPUT_LIMIT,
            [
                Some(
                    lease
                        .entry
                        .messages
                        .as_ref()
                        .ok_or(ClaudeRoutingError::Closed)?
                        .failed
                        .subscribe(),
                ),
                self.owner_stop.clone(),
            ],
        )
        .await?;
        let native: ResultMessage =
            serde_json::from_slice(&output).map_err(|_| ClaudeRoutingError::Native)?;
        if native.kind != "result"
            || native.subtype != "success"
            || native.is_error
            || native.session_id != session
            || native.uuid.is_nil()
        {
            return Err(ClaudeRoutingError::Native);
        }
        let receipt = lease
            .finish(TurnOutcome::Completed)
            .map_err(|_| ClaudeRoutingError::Gateway)?;
        let witness = lease
            .entry
            .messages
            .as_ref()
            .and_then(|m| m.proof.lock().ok().and_then(|p| *p));
        let mut turn = self.record.turn.clone().ok_or(ClaudeRoutingError::Closed)?;
        turn.native_turn = Some(native.uuid);
        turn.outcome = Some(RoutingRunOutcome::Completed);
        turn.writer = receipt.writer.as_ref().map(writer).transpose()?;
        turn.attempts = receipt
            .attempts
            .iter()
            .map(writer)
            .collect::<Result<_, _>>()?;
        turn.completed_responses = receipt.completed_responses;
        let expected = self.record.clone();
        self.record = transact(&mut self.database, move |db| {
            RoutingRunRepository::new(db).finish(&expected, turn)
        })
        .await?;
        self.writer.clone_from(&receipt.writer);
        self.witness = witness;
        Ok(ClaudeTurnResult {
            text: native.result,
            receipt,
            session,
        })
    }
}
fn writer(value: &Affinity) -> Result<RoutingRunWriter, ClaudeRoutingError> {
    if value.api != WireApi::Messages {
        return Err(ClaudeRoutingError::Gateway);
    }
    Ok(RoutingRunWriter {
        route: uuid::Uuid::from_u128(value.route.0),
        config: uuid::Uuid::from_u128(value.config.id),
        revision: value.config.revision,
        model: value.model.clone(),
    })
}
async fn bounded_output(
    mut command: Command,
    input: Option<&[u8]>,
    budget: Duration,
    limit: usize,
    stop: [Option<tokio::sync::watch::Receiver<bool>>; 2],
) -> Result<Vec<u8>, ClaudeRoutingError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().map_err(|_| ClaudeRoutingError::Native)?;
    let mut stdin = child.stdin.take().ok_or(ClaudeRoutingError::Native)?;
    let stdout = child.stdout.take().ok_or(ClaudeRoutingError::Native)?;
    let mut bytes = Vec::new();
    let execution = tokio::time::timeout(budget, async {
        if let Some(input) = input {
            stdin.write_all(input).await.map_err(|_| ())?;
        }
        stdin.shutdown().await.map_err(|_| ())?;
        drop(stdin);
        stdout
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| ())?;
        if bytes.len() > limit {
            return Err(());
        }
        child
            .wait()
            .await
            .map_err(|_| ())?
            .success()
            .then_some(())
            .ok_or(())
    });
    let wait = async |stop: Option<tokio::sync::watch::Receiver<bool>>| {
        if let Some(mut stop) = stop {
            let _ = stop.wait_for(|v| *v).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    let [local, owner] = stop;
    let success = tokio::select! { biased; ()=wait(local)=>false, ()=wait(owner)=>false, result=execution=>matches!(result,Ok(Ok(()))) };
    if !success {
        let _ = child.start_kill();
        let _ = child.wait().await;
        return Err(ClaudeRoutingError::Native);
    }
    Ok(bytes)
}
#[cfg(test)]
mod tests;
