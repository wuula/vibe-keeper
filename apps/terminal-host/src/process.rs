use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::de::DeserializeOwned;
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot, watch};
use vibe_platform::{
    BootstrapNonce, BootstrapReport, LocalConnection, LocalEndpoint, LocalListener, LocalTransport,
    PlatformError, PlatformErrorCode, ProcessIdentity, SecretBytes, TerminalTreeGuard,
    TerminalTreeTermination, process_identity, process_is_descendant, verify_bootstrap_report,
};
use vibe_protocol::{
    ApiError, ErrorCode, HostAcknowledgeRequest, HostAcknowledgeResult, HostAttachHandshake,
    HostAttachResult, HostForeground, HostInputRequest, HostInterruptToolRequest,
    HostInterruptToolResult, HostObserveToolRequest, HostObserveToolResult, HostReadRequest,
    HostReady, HostResizeRequest, HostResizeResult, HostStartupConfig, HostStatus,
    HostTerminateOutcome, HostTerminateResult, HostToolInput, HostToolInputRequest,
    HostToolInputResult, HostToolWriteOutcome, InputDisposition, PROTOCOL_VERSION, ProtocolRange,
    Request, Response,
};

use crate::observations::CodexHostObserver;
use crate::{BootstrapEvent, BootstrapReply, HostClient, HostConfig, HostError, TerminalHost};

const MAX_READ_BYTES: u32 = 1024 * 1024;
const MAX_READ_WAIT_MS: u32 = 30_000;
const HELPER_EXIT_TIMEOUT: Duration = Duration::from_secs(2);
/// Bound for reaping the PTY child while the platform guard terminates the whole tree.
const TREE_REAP_TIMEOUT: Duration = Duration::from_secs(6);

pub struct HostProcessServer {
    codex_runtime: Option<Arc<vibe_platform::OwnedCodexEngine>>,
    codex_observer: Option<Arc<CodexHostObserver>>,
    listener: Box<dyn LocalListener>,
    bootstrap_listener: Option<Box<dyn LocalListener>>,
    host: Arc<TerminalHost>,
    ready: HostReady,
    shell_first: bool,
    shell_identity: Option<ProcessIdentity>,
    tree_guard: Option<TerminalTreeGuard>,
    foreground: Arc<Mutex<ForegroundState>>,
    expected_nonce: Option<BootstrapNonce>,
}

#[derive(Debug, Default)]
struct ForegroundState {
    status: HostStatus,
    helper: Option<ProcessIdentity>,
    tool: Option<ProcessIdentity>,
    precise_tool: Option<vibe_platform::NativeProcessIdentity>,
    control_failed: bool,
    bootstrap_finished: bool,
    observed_tool: bool,
}

impl ForegroundState {
    const fn snapshot(&self) -> HostStatus {
        let mut status = self.status;
        status.tool_process = match (
            self.status.foreground,
            self.observed_tool,
            self.status.tool_exit_count,
            self.tool,
        ) {
            (HostForeground::Tool, false, 0, Some(tool)) => {
                Some(vibe_protocol::HostProcessIdentity {
                    process_id: tool.process_id,
                    started_at: tool.started_at,
                })
            }
            _ => None,
        };
        status
    }

    fn set_foreground(&mut self, foreground: HostForeground) {
        if self.status.foreground != foreground {
            self.status.foreground = foreground;
            self.status.foreground_sequence = self.status.foreground_sequence.saturating_add(1);
        }
    }

    fn record_tool_exit(&mut self) {
        self.status.tool_exit_count = self.status.tool_exit_count.saturating_add(1);
        self.set_foreground(HostForeground::Unknown);
    }
}

struct HostShared {
    codex_runtime: Option<Arc<vibe_platform::OwnedCodexEngine>>,
    codex_observer: Option<Arc<CodexHostObserver>>,
    host: Arc<TerminalHost>,
    shell_identity: Option<ProcessIdentity>,
    foreground: Arc<Mutex<ForegroundState>>,
    expected_nonce: Option<BootstrapNonce>,
    termination_in_progress: AtomicBool,
    bootstrap_authenticated: AtomicBool,
    terminate_tx: mpsc::Sender<TerminateRequest>,
    shutdown: watch::Sender<bool>,
}

struct TerminateRequest {
    reply: oneshot::Sender<Result<TerminalTreeTermination, HostError>>,
}

impl HostProcessServer {
    /// Binds the private endpoint and creates the PTY only after validating the startup contract.
    ///
    /// # Errors
    ///
    /// Returns a safe error before spawning a PTY when the protocol, endpoint, or authentication
    /// material is invalid, and otherwise propagates private IPC or PTY setup failures.
    pub async fn bind(
        transport: &dyn LocalTransport,
        mut startup: HostStartupConfig,
    ) -> Result<Self, HostProcessError> {
        validate_runtime_startup(&startup)?;
        let endpoint = LocalEndpoint::parse(startup.endpoint.clone())?;
        let authentication = SecretBytes::new(std::mem::take(&mut startup.authentication))?;
        // Bind the private bootstrap endpoint before spawning the shell so the helper can never
        // race the listener. A bind failure degrades to foreground=unknown, never a fake shell.
        let bootstrap_listener = if startup.shell_first {
            let raw = startup
                .bootstrap_endpoint
                .as_deref()
                .ok_or(HostProcessError::InvalidStartup)?;
            let bootstrap_endpoint = LocalEndpoint::parse(raw.to_owned())?;
            transport.bind(&bootstrap_endpoint).await.ok()
        } else {
            None
        };
        let listener = transport.bind(&endpoint).await?;
        let owned = launch_owned_runtime(&mut startup).await?;
        let codex_runtime = owned.as_ref().map(|runtime| Arc::clone(&runtime.engine));
        let codex_observer = owned.map(|runtime| runtime.observer);
        let spawned = TerminalHost::spawn(&HostConfig {
            terminal_id: startup.terminal_id,
            host_generation: startup.host_generation,
            executable: startup.executable.clone(),
            arguments: startup.arguments.clone(),
            working_directory: startup.working_directory.clone(),
            initial_size: startup.initial_size.clone(),
            output_capacity: startup.output_capacity,
            authentication,
            shell_first: startup.shell_first,
            shell: startup.shell.clone(),
            shell_only: startup.shell_only,
            defer_shell_profile: startup.defer_shell_profile,
            bootstrap_endpoint: startup.bootstrap_endpoint.clone(),
            helper_executable: None,
        });
        let host = match spawned {
            Ok(host) => host,
            Err(error) => {
                if let Some(engine) = &codex_runtime
                    && matches!(
                        engine.terminate().await,
                        Ok(TerminalTreeTermination::Confirmed)
                    )
                    && let Some(observer) = &codex_observer
                {
                    observer.cleanup_confirmed();
                }
                return Err(error.into());
            }
        };
        let shell_identity = if startup.shell_first {
            Some(process_identity(host.process_id()).await?)
        } else {
            None
        };
        // A missing guard is not fatal: termination must then report outcome_unknown rather
        // than guess a process boundary.
        let tree_guard = if let Some(shell) = shell_identity {
            if codex_runtime.is_some() {
                TerminalTreeGuard::attach_precise(shell).await.ok()
            } else {
                TerminalTreeGuard::attach(shell).await.ok()
            }
        } else {
            None
        };
        let expected_nonce = host.bootstrap_nonce().cloned();
        let ready = HostReady {
            codex_runtime: codex_runtime.as_ref().map(|e| e.identity().clone()),
            terminal_id: startup.terminal_id,
            host_generation: startup.host_generation,
            host_process_id: std::process::id(),
            child_process_id: host.process_id(),
            endpoint: endpoint.as_str().to_owned(),
            component_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocols: ProtocolRange::CURRENT,
            shell_first: startup.shell_first,
        };
        Ok(Self {
            codex_runtime,
            codex_observer,
            listener,
            bootstrap_listener,
            host,
            ready,
            shell_first: startup.shell_first,
            shell_identity,
            tree_guard,
            foreground: Arc::new(Mutex::new(ForegroundState::default())),
            expected_nonce,
        })
    }

    #[must_use]
    pub const fn ready(&self) -> &HostReady {
        &self.ready
    }

    /// Serves clients until the terminal boundary is confirmed gone, retaining unknown cleanup.
    ///
    /// # Errors
    ///
    /// Returns an error only when a listener or the Host state can no longer be used.
    pub async fn run(self) -> Result<(), HostProcessError> {
        let HostProcessServer {
            codex_runtime,
            codex_observer,
            listener,
            bootstrap_listener,
            host,
            ready: _,
            shell_first,
            shell_identity,
            tree_guard,
            foreground,
            expected_nonce,
        } = self;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let _ingress = codex_observer.as_ref().map(CodexHostObserver::spawn);
        let (terminate_tx, mut terminate_rx) = mpsc::channel::<TerminateRequest>(4);
        let shared = Arc::new(HostShared {
            codex_runtime,
            codex_observer,
            host,
            shell_identity,
            foreground,
            expected_nonce,
            termination_in_progress: AtomicBool::new(false),
            bootstrap_authenticated: AtomicBool::new(false),
            terminate_tx,
            shutdown: shutdown_tx,
        });
        let mut child_poll = tokio::time::interval(Duration::from_millis(250));
        let mut exit_cleanup_attempted = false;
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return Ok(());
                    }
                }
                _ = child_poll.tick() => {
                    if !exit_cleanup_attempted && shared.host.has_exited()?
                        && !shared.termination_in_progress.load(Ordering::Acquire)
                    {
                        if !shell_first {
                            return Ok(());
                        }
                        exit_cleanup_attempted = true;
                        if matches!(terminate_tree(shared.host.as_ref(), true, tree_guard.as_ref(), shell_identity, shared.codex_runtime.as_deref()).await,
                            Ok(TerminalTreeTermination::Confirmed)) {
                            if let Some(observer) = &shared.codex_observer { observer.cleanup_confirmed(); }
                            return Ok(());
                        }
                    }
                }
                request = terminate_rx.recv() => {
                    let Some(request) = request else {
                        return Ok(());
                    };
                    exit_cleanup_attempted = true;
                    let outcome = terminate_tree(
                        shared.host.as_ref(),
                        shell_first,
                        tree_guard.as_ref(),
                        shell_identity,
                        shared.codex_runtime.as_deref(),
                    )
                    .await;
                    if matches!(outcome, Ok(TerminalTreeTermination::Confirmed))
                        && let Some(observer) = &shared.codex_observer { observer.cleanup_confirmed(); }
                    let _ = request.reply.send(outcome);
                }
                connection = listener.accept() => {
                    let Ok(connection) = connection else {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        continue;
                    };
                    let shared = Arc::clone(&shared);
                    tokio::spawn(async move {
                        let _ = serve_connection(connection, shared).await;
                    });
                }
                connection = accept_bootstrap(bootstrap_listener.as_deref()) => {
                    if let Some(connection) = connection {
                        let Ok(connection) = connection else {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                            continue;
                        };
                        let shared = Arc::clone(&shared);
                        tokio::spawn(async move {
                            let _ = serve_bootstrap(connection, shared).await;
                        });
                    }
                }
            }
        }
    }
}

async fn accept_bootstrap(
    listener: Option<&(dyn LocalListener)>,
) -> Option<Result<Box<dyn LocalConnection>, PlatformError>> {
    match listener {
        Some(listener) => Some(listener.accept().await),
        None => std::future::pending().await,
    }
}

async fn terminate_tree(
    host: &TerminalHost,
    shell_first: bool,
    guard: Option<&TerminalTreeGuard>,
    shell: Option<ProcessIdentity>,
    runtime: Option<&vibe_platform::OwnedCodexEngine>,
) -> Result<TerminalTreeTermination, HostError> {
    let Some(runtime) = runtime else {
        return terminate_shell_tree(host, shell_first, guard, shell).await;
    };
    let (shell, engine) = tokio::join!(
        terminate_shell_tree(host, shell_first, guard, shell),
        runtime.terminate()
    );
    if matches!(shell, Ok(TerminalTreeTermination::Confirmed))
        && matches!(engine, Ok(TerminalTreeTermination::Confirmed))
    {
        Ok(TerminalTreeTermination::Confirmed)
    } else {
        Ok(TerminalTreeTermination::OutcomeUnknown)
    }
}

async fn terminate_shell_tree(
    host: &TerminalHost,
    shell_first: bool,
    guard: Option<&TerminalTreeGuard>,
    shell: Option<ProcessIdentity>,
) -> Result<TerminalTreeTermination, HostError> {
    if shell_first {
        let (Some(guard), Some(shell)) = (guard, shell) else {
            return Ok(TerminalTreeTermination::OutcomeUnknown);
        };
        // A terminated shell stays a zombie, and `process_identity` still reports zombies, until
        // this Host reaps it with `try_wait`. Reap concurrently so a confirmed kill is not
        // misreported as `outcome_unknown` merely because the child has not been collected.
        let reap = async {
            let deadline = tokio::time::Instant::now() + TREE_REAP_TIMEOUT;
            loop {
                if host.has_exited()? {
                    return Ok::<(), HostError>(());
                }
                if tokio::time::Instant::now() >= deadline {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let bounded = async {
            tokio::time::timeout(Duration::from_secs(5), guard.terminate(shell))
                .await
                .unwrap_or(Ok(TerminalTreeTermination::OutcomeUnknown))
        };
        let (outcome, reaped) = tokio::join!(bounded, reap);
        reaped?;
        return outcome.map_err(|_| HostError::TreeTermination);
    }
    host.terminate()
        .map(|()| TerminalTreeTermination::Confirmed)
}

async fn serve_connection(
    connection: Box<dyn LocalConnection>,
    shared: Arc<HostShared>,
) -> Result<(), HostProcessError> {
    let mut handshake_bytes = connection.receive().await?;
    let parsed = serde_json::from_slice(&handshake_bytes);
    handshake_bytes.fill(0);
    let mut handshake: HostAttachHandshake = parsed?;
    if handshake.protocol != PROTOCOL_VERSION {
        handshake.authentication.fill(0);
        send_failure(
            connection.as_ref(),
            handshake.request_id,
            ErrorCode::ProtocolMismatch,
            "host protocol is not supported",
        )
        .await?;
        return Ok(());
    }
    let request_id = handshake.request_id;
    let attach_result = shared
        .host
        .attach(&handshake.attach, &handshake.authentication);
    handshake.authentication.fill(0);
    let client = match attach_result {
        Ok(client) => Arc::new(client),
        Err(error) => {
            let (code, message) = host_error_response(&error);
            send_failure(connection.as_ref(), request_id, code, message).await?;
            return Ok(());
        }
    };
    let status = refresh_status(&shared).await?;
    let attached = HostAttachResult {
        terminal_id: handshake.attach.terminal_id,
        host_generation: handshake.attach.host_generation,
        host_process_id: std::process::id(),
        child_process_id: shared.host.process_id(),
        next_output_sequence: shared.host.next_output_sequence()?,
        component_version: env!("CARGO_PKG_VERSION").to_owned(),
        protocols: ProtocolRange::CURRENT,
        status,
    };
    send_response(
        connection.as_ref(),
        &Response::success(request_id, attached),
    )
    .await?;

    loop {
        let Ok(bytes) = connection.receive().await else {
            return Ok(());
        };
        let request: Request<Value> = serde_json::from_slice(&bytes)?;
        let (response, stop) = dispatch(&request, &client, &shared).await;
        let sent = send_response(connection.as_ref(), &response).await;
        if stop {
            let _ = shared.shutdown.send(true);
        }
        sent?;
        if stop {
            return Ok(());
        }
    }
}

// One flat method table keeps every authenticated Host RPC visible in a single place.
#[allow(clippy::too_many_lines)]
async fn dispatch(
    request: &Request<Value>,
    client: &Arc<HostClient>,
    shared: &HostShared,
) -> (Response<Value>, bool) {
    if request.protocol != PROTOCOL_VERSION {
        return (
            failure(
                request,
                ErrorCode::ProtocolMismatch,
                "host protocol is not supported",
            ),
            false,
        );
    }

    let result = match request.method.as_str() {
        "host.output" => match decode_params::<HostReadRequest>(request) {
            Ok(read)
                if read.max_bytes > 0
                    && read.max_bytes <= MAX_READ_BYTES
                    && read.timeout_ms <= MAX_READ_WAIT_MS =>
            {
                let client = Arc::clone(client);
                tokio::task::spawn_blocking(move || {
                    client.read_output(
                        usize::try_from(read.max_bytes).map_err(|_| HostError::InvalidReadLimit)?,
                        Duration::from_millis(u64::from(read.timeout_ms)),
                    )
                })
                .await
                .map_err(|_| HostError::PoisonedState)
                .and_then(|result| result)
                .and_then(to_value)
            }
            Ok(_) => Err(HostError::InvalidReadLimit),
            Err(response) => return (response, false),
        },
        "host.acknowledge" => match decode_params::<HostAcknowledgeRequest>(request) {
            Ok(acknowledge) => client
                .acknowledge(acknowledge.sequence)
                .map(|()| HostAcknowledgeResult {
                    sequence: acknowledge.sequence,
                })
                .and_then(to_value),
            Err(response) => return (response, false),
        },
        "host.input" => match decode_params::<HostInputRequest>(request) {
            Ok(input) => {
                let client = Arc::clone(client);
                tokio::task::spawn_blocking(move || client.submit_input(&input))
                    .await
                    .map_err(|_| HostError::PoisonedState)
                    .and_then(|result| result)
                    .and_then(to_value)
            }
            Err(response) => return (response, false),
        },
        "host.resize" => match decode_params::<HostResizeRequest>(request) {
            Ok(resize) => client
                .resize(&resize)
                .map(|()| HostResizeResult { applied: resize })
                .and_then(to_value),
            Err(response) => return (response, false),
        },
        "host.codex_runtime" => match require_empty_params(request) {
            Ok(()) => runtime_identity(shared).await,
            Err(response) => return (response, false),
        },
        "host.codex_observations" => match require_empty_params(request) {
            Ok(()) => observation_batch(shared).await,
            Err(response) => return (response, false),
        },
        "host.status" => match require_empty_params(request) {
            Ok(()) => refresh_status(shared).await.and_then(to_value),
            Err(response) => return (response, false),
        },
        "host.title_hint" => match require_empty_params(request) {
            Ok(()) => title_hint(shared),
            Err(response) => return (response, false),
        },
        "host.observe_tool" => match decode_params::<HostObserveToolRequest>(request) {
            Ok(candidate) => observe_tool(shared, candidate).await.and_then(to_value),
            Err(response) => return (response, false),
        },
        "host.tool_input" => match decode_params::<HostToolInputRequest>(request) {
            Ok(input) => tool_input(shared, input).await.and_then(to_value),
            Err(response) => return (response, false),
        },
        "host.interrupt_tool" => match decode_params::<HostInterruptToolRequest>(request) {
            Ok(candidate) => interrupt_tool(shared, candidate).await.and_then(to_value),
            Err(response) => return (response, false),
        },
        "host.terminate" => {
            return dispatch_terminate(request, shared).await;
        }
        _ => {
            return (
                failure(
                    request,
                    ErrorCode::InvalidRequest,
                    "unknown host RPC method",
                ),
                false,
            );
        }
    };

    match result {
        Ok(value) => (Response::success(request.request_id, value), false),
        Err(error) => {
            let (code, message) = host_error_response(&error);
            (failure(request, code, message), false)
        }
    }
}

struct OwnedRuntime {
    engine: Arc<vibe_platform::OwnedCodexEngine>,
    observer: Arc<CodexHostObserver>,
}

fn validate_runtime_startup(startup: &HostStartupConfig) -> Result<(), HostProcessError> {
    let version = if startup.codex_runtime.is_some() {
        vibe_protocol::OWNED_CODEX_STARTUP_VERSION
    } else {
        PROTOCOL_VERSION
    };
    if startup.protocol != version {
        return Err(HostProcessError::ProtocolMismatch);
    }
    if startup.codex_runtime.is_some()
        && (!startup.shell_first || startup.shell_only || !startup.arguments.is_empty())
    {
        return Err(HostProcessError::InvalidStartup);
    }
    Ok(())
}

async fn launch_owned_runtime(
    startup: &mut HostStartupConfig,
) -> Result<Option<OwnedRuntime>, HostProcessError> {
    let Some(plan) = &startup.codex_runtime else {
        return Ok(None);
    };
    let helper = std::env::current_exe().map_err(|_| HostProcessError::InvalidStartup)?;
    let observer = CodexHostObserver::stage(plan)?;
    let Ok(flags) =
        vibe_integrations::owned_codex_hook_flags(&plan.home, &helper, &observer.context_path()?)
    else {
        observer.cleanup_confirmed();
        return Err(HostProcessError::InvalidStartup);
    };
    let engine = match vibe_platform::OwnedCodexEngine::launch(
        &helper,
        &startup.executable,
        &startup.working_directory,
        plan,
        &flags,
    )
    .await
    {
        Ok(engine) => engine,
        Err(error) => {
            observer.cleanup_confirmed();
            return Err(error.into());
        }
    };
    if let Err(error) = observer.register(engine.identity()) {
        if matches!(
            engine.terminate().await,
            Ok(TerminalTreeTermination::Confirmed)
        ) {
            observer.cleanup_confirmed();
        }
        return Err(error.into());
    }
    startup
        .arguments
        .extend(["--remote".to_owned(), engine.identity().endpoint.clone()]);
    Ok(Some(OwnedRuntime {
        engine: Arc::new(engine),
        observer: Arc::new(observer),
    }))
}

async fn observation_batch(shared: &HostShared) -> Result<Value, HostError> {
    let runtime = shared
        .codex_runtime
        .as_ref()
        .ok_or(HostError::IdentityMismatch)?;
    if !runtime
        .is_alive()
        .await
        .map_err(|_| HostError::IdentityMismatch)?
    {
        return Err(HostError::IdentityMismatch);
    }
    let initial_tool_live = shared
        .foreground
        .lock()
        .map_err(|_| HostError::PoisonedState)?
        .precise_tool
        .is_some_and(|tool| {
            vibe_platform::native_process_snapshot(tool.process_id)
                .is_ok_and(|current| current.identity == tool)
        });
    let observer = shared
        .codex_observer
        .as_ref()
        .ok_or(HostError::IdentityMismatch)?;
    to_value(vibe_protocol::HostCodexObservationBatch {
        runtime_generation: runtime.identity().runtime_generation,
        initial_tool_live,
        observations: observer.drain(),
    })
}

async fn runtime_identity(shared: &HostShared) -> Result<Value, HostError> {
    if let Some(runtime) = &shared.codex_runtime {
        match runtime.is_alive().await {
            Ok(true) => return to_value(Some(runtime.identity())),
            Ok(false) => {}
            Err(_) => return Err(HostError::IdentityMismatch),
        }
    }
    to_value(Option::<&vibe_protocol::HostCodexRuntimeIdentity>::None)
}

async fn dispatch_terminate(
    request: &Request<Value>,
    shared: &HostShared,
) -> (Response<Value>, bool) {
    if let Err(response) = require_empty_params(request) {
        return (response, false);
    }
    if shared.termination_in_progress.swap(true, Ordering::AcqRel) {
        return (
            failure(
                request,
                ErrorCode::Conflict,
                "terminal termination is already in progress",
            ),
            false,
        );
    }
    let (reply, response) = oneshot::channel();
    if shared
        .terminate_tx
        .send(TerminateRequest { reply })
        .await
        .is_err()
    {
        shared
            .termination_in_progress
            .store(false, Ordering::Release);
        return (
            failure(
                request,
                ErrorCode::Internal,
                "terminal host is shutting down",
            ),
            false,
        );
    }
    match response.await {
        Ok(Ok(TerminalTreeTermination::Confirmed)) => (
            success(
                request,
                HostTerminateResult {
                    accepted: true,
                    outcome: HostTerminateOutcome::Confirmed,
                },
            ),
            true,
        ),
        Ok(Ok(TerminalTreeTermination::OutcomeUnknown)) => {
            shared
                .termination_in_progress
                .store(false, Ordering::Release);
            (
                success(
                    request,
                    HostTerminateResult {
                        accepted: false,
                        outcome: HostTerminateOutcome::OutcomeUnknown,
                    },
                ),
                false,
            )
        }
        Ok(Err(error)) => {
            shared
                .termination_in_progress
                .store(false, Ordering::Release);
            let (code, message) = host_error_response(&error);
            (failure(request, code, message), false)
        }
        Err(_) => {
            shared
                .termination_in_progress
                .store(false, Ordering::Release);
            (
                failure(
                    request,
                    ErrorCode::Internal,
                    "terminal host is shutting down",
                ),
                false,
            )
        }
    }
}

async fn serve_bootstrap(
    connection: Box<dyn LocalConnection>,
    shared: Arc<HostShared>,
) -> Result<(), HostProcessError> {
    let Some(shell) = shared.shell_identity else {
        return Ok(());
    };
    let Some(expected_nonce) = shared.expected_nonce.clone() else {
        return Ok(());
    };

    let mut helper: Option<ProcessIdentity> = None;
    loop {
        let Ok(bytes) = connection.receive().await else {
            break;
        };
        let Ok(event) = serde_json::from_slice::<BootstrapEvent>(&bytes) else {
            let _ = send_bootstrap_reply(
                connection.as_ref(),
                BootstrapReply::rejected("invalid event"),
            )
            .await;
            break;
        };
        let stop = handle_bootstrap_event(
            connection.as_ref(),
            &shared,
            shell,
            &expected_nonce,
            &mut helper,
            event,
        )
        .await?;
        if stop {
            break;
        }
    }

    settle_shell_foreground(&shared, shell, helper).await;
    Ok(())
}

/// Handles one authenticated bootstrap control event.
///
/// Returns `true` when the control channel must close because the event was rejected or the
/// session reached a terminal state for this connection.
async fn handle_bootstrap_event(
    connection: &dyn LocalConnection,
    shared: &HostShared,
    shell: ProcessIdentity,
    expected_nonce: &BootstrapNonce,
    helper: &mut Option<ProcessIdentity>,
    event: BootstrapEvent,
) -> Result<bool, HostProcessError> {
    match event {
        BootstrapEvent::Hello {
            nonce,
            helper_process_id,
        } => {
            handle_hello(
                connection,
                shared,
                shell,
                expected_nonce,
                helper,
                &nonce,
                helper_process_id,
            )
            .await
        }
        BootstrapEvent::ToolStarted {
            helper_process_id,
            tool_process_id,
        } => {
            handle_tool_started(
                connection,
                shared,
                shell,
                expected_nonce,
                helper.as_ref(),
                helper_process_id,
                tool_process_id,
            )
            .await
        }
        BootstrapEvent::ToolExited { tool_process_id } => {
            let Some(identity) = *helper else {
                return Ok(reject_bootstrap(connection, "tool exited before hello").await);
            };
            if !matches!(process_identity(identity.process_id).await, Ok(current) if current == identity)
            {
                return Ok(reject_bootstrap(connection, "helper identity changed").await);
            }
            handle_tool_exited(connection, shared, tool_process_id).await
        }
    }
}

async fn handle_hello(
    connection: &dyn LocalConnection,
    shared: &HostShared,
    shell: ProcessIdentity,
    expected_nonce: &BootstrapNonce,
    helper: &mut Option<ProcessIdentity>,
    nonce: &str,
    helper_process_id: u32,
) -> Result<bool, HostProcessError> {
    if helper.is_some() {
        return Ok(reject_bootstrap(connection, "duplicate hello").await);
    }
    let Ok(received) = BootstrapNonce::from_hex(nonce) else {
        return Ok(reject_bootstrap(connection, "invalid nonce").await);
    };
    if !expected_nonce.matches(&received) {
        return Ok(reject_bootstrap(connection, "nonce mismatch").await);
    }
    let Ok(identity) = process_identity(helper_process_id).await else {
        return Ok(reject_bootstrap(connection, "helper identity unavailable").await);
    };
    if identity == shell || !matches!(process_is_descendant(identity, shell).await, Ok(true)) {
        return Ok(reject_bootstrap(connection, "helper is not a shell descendant").await);
    }
    if shared.bootstrap_authenticated.swap(true, Ordering::AcqRel) {
        return Ok(reject_bootstrap(connection, "bootstrap already authenticated").await);
    }
    *helper = Some(identity);
    if let Ok(mut state) = shared.foreground.lock() {
        state.helper = Some(identity);
    }
    let _ = send_bootstrap_reply(connection, BootstrapReply::accepted()).await;
    Ok(false)
}

async fn handle_tool_started(
    connection: &dyn LocalConnection,
    shared: &HostShared,
    shell: ProcessIdentity,
    expected_nonce: &BootstrapNonce,
    helper: Option<&ProcessIdentity>,
    helper_process_id: u32,
    tool_process_id: u32,
) -> Result<bool, HostProcessError> {
    let Some(helper_identity) = helper else {
        return Ok(reject_bootstrap(connection, "tool started before hello").await);
    };
    if helper_identity.process_id != helper_process_id {
        return Ok(reject_bootstrap(connection, "helper identity mismatch").await);
    }
    let report = BootstrapReport {
        nonce: expected_nonce.clone(),
        helper_process_id,
        tool_process_id,
    };
    match verify_bootstrap_report(expected_nonce, shell, &report).await {
        Ok(verified) if verified.helper == *helper_identity => {
            let precise_tool = if shared.codex_runtime.is_some() {
                let precise = (|| {
                    let helper =
                        vibe_platform::native_process_snapshot(helper_process_id)?.identity;
                    let tool = vibe_platform::native_process_snapshot(tool_process_id)?.identity;
                    if !vibe_platform::native_process_is_descendant(tool, helper)? {
                        return Err(PlatformError::unavailable("precise tool ancestry changed"));
                    }
                    Ok(tool)
                })();
                let Ok(tool) = precise else {
                    return Ok(
                        reject_bootstrap(connection, "precise tool identity unavailable").await,
                    );
                };
                if process_identity(tool_process_id).await.ok() != Some(verified.tool) {
                    return Ok(reject_bootstrap(connection, "tool identity changed").await);
                }
                Some(tool)
            } else {
                None
            };
            let updated = match shared.foreground.lock() {
                Ok(mut state) => {
                    state.tool = Some(verified.tool);
                    state.precise_tool = precise_tool;
                    state.set_foreground(HostForeground::Tool);
                    true
                }
                Err(_) => false,
            };
            if !updated {
                return Ok(reject_bootstrap(connection, "host state unavailable").await);
            }
            let _ = send_bootstrap_reply(connection, BootstrapReply::accepted()).await;
            Ok(false)
        }
        _ => Ok(reject_bootstrap(connection, "tool identity could not be verified").await),
    }
}

async fn handle_tool_exited(
    connection: &dyn LocalConnection,
    shared: &HostShared,
    tool_process_id: u32,
) -> Result<bool, HostProcessError> {
    let current = shared.foreground.lock().ok().and_then(|state| state.tool);
    let Some(tool) = current else {
        return Ok(reject_bootstrap(connection, "no verified tool is running").await);
    };
    if tool.process_id != tool_process_id {
        return Ok(reject_bootstrap(connection, "tool identity mismatch").await);
    }
    if !confirmed_tool_exit(tool).await {
        return Ok(reject_bootstrap(connection, "tool exit could not be verified").await);
    }
    let updated = match shared.foreground.lock() {
        Ok(mut state) if state.tool == Some(tool) => {
            state.tool = None;
            state.precise_tool = None;
            state.record_tool_exit();
            true
        }
        _ => false,
    };
    if !updated {
        return Ok(reject_bootstrap(connection, "tool state changed").await);
    }
    let _ = send_bootstrap_reply(connection, BootstrapReply::accepted()).await;
    Ok(false)
}

async fn confirmed_tool_exit(tool: ProcessIdentity) -> bool {
    matches!(process_identity(tool.process_id).await, Err(error) if error.code == PlatformErrorCode::NotFound)
}

async fn reject_bootstrap(connection: &dyn LocalConnection, reason: &'static str) -> bool {
    let _ = send_bootstrap_reply(connection, BootstrapReply::rejected(reason)).await;
    true
}

async fn settle_shell_foreground(
    shared: &HostShared,
    shell: ProcessIdentity,
    helper: Option<ProcessIdentity>,
) {
    let Some(helper_identity) = helper else {
        return;
    };
    if let Ok(mut state) = shared.foreground.lock()
        && state.tool.is_some()
    {
        state.control_failed = true;
        state.set_foreground(HostForeground::Unknown);
    }
    // The helper owns the control connection. Once it closes, the shell is only interactive if
    // the helper is really gone and the original shell identity is still alive.
    if wait_process_exited(helper_identity, HELPER_EXIT_TIMEOUT).await
        && matches!(process_identity(shell.process_id).await, Ok(current) if current == shell)
        && let Ok(mut state) = shared.foreground.lock()
        && state.tool.is_none()
    {
        state.bootstrap_finished = true;
        state.set_foreground(HostForeground::Shell);
    }
}

async fn refresh_status(shared: &HostShared) -> Result<HostStatus, HostError> {
    let Some(shell) = shared.shell_identity else {
        return Ok(HostStatus::default());
    };
    let observed = {
        let state = shared
            .foreground
            .lock()
            .map_err(|_| HostError::PoisonedState)?;
        state.tool.filter(|_| state.observed_tool)
    };
    if let Some(tool) = observed
        && confirmed_tool_exit(tool).await
    {
        let mut state = shared
            .foreground
            .lock()
            .map_err(|_| HostError::PoisonedState)?;
        if state.observed_tool && state.tool == Some(tool) {
            state.tool = None;
            state.observed_tool = false;
            state.record_tool_exit();
        }
    }
    let (tool, precise_tool, control_failed, bootstrap_finished) = {
        let state = shared
            .foreground
            .lock()
            .map_err(|_| HostError::PoisonedState)?;
        (
            state.tool,
            state.precise_tool,
            state.control_failed,
            state.bootstrap_finished,
        )
    };
    let alive = shared.host.input_ready()?
        && matches!(process_identity(shell.process_id).await, Ok(current) if current == shell);
    let precise_valid = shared.codex_runtime.is_none()
        || tool.is_none()
        || precise_tool.is_some_and(|expected| {
            vibe_platform::native_process_snapshot(expected.process_id)
                .is_ok_and(|current| current.identity == expected)
        });
    let foreground =
        if alive && precise_valid && !control_failed && (tool.is_some() || bootstrap_finished) {
            vibe_platform::terminal_foreground(shell, tool)
                .await
                .unwrap_or(HostForeground::Unknown)
        } else {
            HostForeground::Unknown
        };
    let mut state = shared
        .foreground
        .lock()
        .map_err(|_| HostError::PoisonedState)?;
    if state.tool == tool && state.control_failed == control_failed {
        state.set_foreground(foreground);
    } else {
        state.set_foreground(HostForeground::Unknown);
    }
    state.status.input_ready = alive;
    Ok(state.snapshot())
}

/// Passive terminal-title thread-id prefix (ADR0358); a context hint, never an action grant.
fn title_hint(shared: &HostShared) -> Result<Value, HostError> {
    let hint = shared.host.title_hint()?;
    to_value(vibe_protocol::HostTitleHint {
        prefix: hint.prefix,
        sequence: hint.sequence,
    })
}

async fn observe_tool(
    shared: &HostShared,
    candidate: HostObserveToolRequest,
) -> Result<HostObserveToolResult, HostError> {
    let mut status = refresh_status(shared).await?;
    // This route's initial tool is authenticated by its bootstrap. A later manual command
    // cannot inherit its old runtime through the legacy candidate-observation RPC.
    if shared.codex_runtime.is_some() {
        return Ok(HostObserveToolResult {
            verified: false,
            status,
            input_sequence: None,
        });
    }
    let Some(shell) = shared.shell_identity else {
        return Ok(HostObserveToolResult {
            verified: false,
            status,
            input_sequence: None,
        });
    };
    let identity = ProcessIdentity {
        process_id: candidate.process_id,
        started_at: candidate.started_at,
    };
    let (tool, bootstrap_finished, control_failed) = {
        let state = shared
            .foreground
            .lock()
            .map_err(|_| HostError::PoisonedState)?;
        (state.tool, state.bootstrap_finished, state.control_failed)
    };
    let verified = status.input_ready
        && !control_failed
        && (tool.is_some() || bootstrap_finished)
        && vibe_platform::verify_terminal_tool_candidate(shell, identity, tool)
            .await
            .unwrap_or(false);
    let verified = if verified {
        let mut state = shared
            .foreground
            .lock()
            .map_err(|_| HostError::PoisonedState)?;
        if state.tool == tool
            && state.bootstrap_finished == bootstrap_finished
            && !state.control_failed
        {
            if state.tool.is_none() {
                state.tool = Some(identity);
                state.observed_tool = true;
            }
            state.set_foreground(HostForeground::Tool);
            status = state.snapshot();
            true
        } else {
            false
        }
    } else {
        false
    };
    // ADR0410: read after verification, so a caller pairs it with this foreground tool.
    let input_sequence = if verified {
        Some(shared.host.input_sequence()?)
    } else {
        None
    };
    Ok(HostObserveToolResult {
        verified,
        status,
        input_sequence,
    })
}

/// Writes one Escape only to the exact verified foreground tool of this Host (ADR0376).
///
/// Verification reuses the same Host-owned evidence as `host.observe_tool`; any mismatch is a
/// definite refusal with nothing written. The write never consumes the input sequence.
async fn interrupt_tool(
    shared: &HostShared,
    candidate: HostInterruptToolRequest,
) -> Result<HostInterruptToolResult, HostError> {
    let outcome = write_to_verified_tool(
        shared,
        candidate.process_id,
        candidate.started_at,
        b"\x1b".to_vec(),
        None,
    )
    .await?;
    Ok(HostInterruptToolResult { outcome })
}

/// Longest single-line text accepted for one verified tool input stage.
const MAX_TOOL_TEXT_BYTES: usize = 4096;
/// Longest bracketed paste accepted for one verified tool input stage (ADR0408).
const MAX_TOOL_PASTE_BYTES: usize = 16 * 1024;

/// Types one validated stage into the exact verified foreground tool (ADR0377).
async fn tool_input(
    shared: &HostShared,
    request: HostToolInputRequest,
) -> Result<HostToolInputResult, HostError> {
    let bytes = match request.input {
        HostToolInput::Text { text }
            if !text.is_empty()
                && text.len() <= MAX_TOOL_TEXT_BYTES
                && !text.chars().any(char::is_control) =>
        {
            text.into_bytes()
        }
        HostToolInput::Enter => b"\r".to_vec(),
        // ADR0408: multi-line text as one bracketed paste; only line breaks and tabs survive.
        HostToolInput::Paste { text }
            if !text.trim().is_empty()
                && text.len() <= MAX_TOOL_PASTE_BYTES
                && !text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) =>
        {
            let body = text.replace("\r\n", "\r").replace('\n', "\r");
            [b"\x1b[200~".as_slice(), body.as_bytes(), b"\x1b[201~"].concat()
        }
        // ADR0410: one fixed navigation key of a native choice dialog.
        HostToolInput::Key { key } => key.bytes().to_vec(),
        HostToolInput::Text { .. } | HostToolInput::Paste { .. } => {
            return Err(HostError::InvalidInput);
        }
    };
    let outcome = write_to_verified_tool(
        shared,
        request.process_id,
        request.started_at,
        bytes,
        request.input_sequence,
    )
    .await?;
    Ok(HostToolInputResult { outcome })
}

/// Writes fixed bytes only to the exact verified foreground tool of this Host.
///
/// Verification reuses the same Host-owned evidence as `host.observe_tool`; any mismatch is a
/// definite refusal with nothing written. The write never consumes the input sequence; with
/// `input_sequence` set it is refused unless no user input arrived since then (ADR0410).
async fn write_to_verified_tool(
    shared: &HostShared,
    process_id: u32,
    started_at: u64,
    bytes: Vec<u8>,
    input_sequence: Option<u64>,
) -> Result<HostToolWriteOutcome, HostError> {
    let observed = observe_tool(
        shared,
        HostObserveToolRequest {
            process_id,
            started_at,
        },
    )
    .await?;
    if !observed.verified || observed.status.foreground != HostForeground::Tool {
        return Ok(HostToolWriteOutcome::NotForeground);
    }
    let host = Arc::clone(&shared.host);
    let disposition = tokio::task::spawn_blocking(move || {
        host.write_verified_tool_bytes_at(&bytes, input_sequence)
    })
    .await
    .map_err(|_| HostError::PoisonedState)??;
    Ok(match disposition {
        None => HostToolWriteOutcome::InputChanged,
        Some(Some(InputDisposition::Confirmed)) => HostToolWriteOutcome::Written,
        Some(Some(InputDisposition::OutcomeUnknown)) => HostToolWriteOutcome::OutcomeUnknown,
        Some(None) => HostToolWriteOutcome::NotForeground,
    })
}

async fn send_bootstrap_reply(
    connection: &dyn LocalConnection,
    reply: BootstrapReply,
) -> Result<(), HostProcessError> {
    connection.send(&serde_json::to_vec(&reply)?).await?;
    Ok(())
}

async fn wait_process_exited(identity: ProcessIdentity, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if process_exited(identity).await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn process_exited(identity: ProcessIdentity) -> bool {
    match process_identity(identity.process_id).await {
        Ok(current) => current != identity,
        Err(error) => error.code == PlatformErrorCode::NotFound,
    }
}

fn decode_params<T: DeserializeOwned>(request: &Request<Value>) -> Result<T, Response<Value>> {
    serde_json::from_value(request.params.clone()).map_err(|_| {
        failure(
            request,
            ErrorCode::InvalidRequest,
            "request parameters are invalid",
        )
    })
}

fn require_empty_params(request: &Request<Value>) -> Result<(), Response<Value>> {
    request
        .params
        .as_object()
        .is_some_and(serde_json::Map::is_empty)
        .then_some(())
        .ok_or_else(|| {
            failure(
                request,
                ErrorCode::InvalidRequest,
                "request parameters must be an empty object",
            )
        })
}

fn to_value<T: serde::Serialize>(value: T) -> Result<Value, HostError> {
    serde_json::to_value(value).map_err(|_| HostError::OutputInvariant)
}

fn success<T: serde::Serialize>(request: &Request<Value>, value: T) -> Response<Value> {
    match serde_json::to_value(value) {
        Ok(value) => Response::success(request.request_id, value),
        Err(_) => failure(
            request,
            ErrorCode::Internal,
            "host response serialization failed",
        ),
    }
}

fn failure(request: &Request<Value>, code: ErrorCode, message: &'static str) -> Response<Value> {
    Response::failure(request.request_id, ApiError::new(code, message, false))
}

async fn send_failure(
    connection: &dyn LocalConnection,
    request_id: vibe_protocol::RequestId,
    code: ErrorCode,
    message: &'static str,
) -> Result<(), HostProcessError> {
    let response: Response<Value> =
        Response::failure(request_id, ApiError::new(code, message, false));
    send_response(connection, &response).await
}

async fn send_response<T: serde::Serialize>(
    connection: &dyn LocalConnection,
    response: &Response<T>,
) -> Result<(), HostProcessError> {
    connection.send(&serde_json::to_vec(response)?).await?;
    Ok(())
}

fn host_error_response(error: &HostError) -> (ErrorCode, &'static str) {
    match error {
        HostError::IdentityMismatch => (ErrorCode::StaleTarget, "host identity does not match"),
        HostError::AuthenticationFailed => (ErrorCode::Unauthorized, "host authentication failed"),
        HostError::OperationConflict | HostError::InputSequence { .. } => (
            ErrorCode::Conflict,
            "host input identity or sequence conflicts",
        ),
        HostError::FutureSequence | HostError::AcknowledgementRegression => {
            (ErrorCode::StaleTarget, "host output sequence is invalid")
        }
        HostError::InvalidSize
        | HostError::InvalidOutputCapacity
        | HostError::InvalidReadLimit
        | HostError::InvalidCommand
        | HostError::InvalidInput
        | HostError::BootstrapSetup => (ErrorCode::InvalidRequest, "host request is invalid"),
        HostError::InputOutcomeUnknown => (
            ErrorCode::OutcomeUnknown,
            "terminal input outcome is unknown",
        ),
        _ => (ErrorCode::Internal, "terminal host operation failed"),
    }
}

#[derive(Debug, Error)]
pub enum HostProcessError {
    #[error("terminal host protocol is incompatible")]
    ProtocolMismatch,
    #[error("terminal host startup configuration is invalid")]
    InvalidStartup,
    #[error("local IPC operation failed")]
    Platform(#[from] PlatformError),
    #[error("terminal host operation failed")]
    Host(#[from] HostError),
    #[error("terminal host payload is invalid")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_protocol::{HostForeground, HostStatus};

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn tool_exit_requires_the_process_to_be_gone() {
        let mut child = tokio::process::Command::new("/bin/sleep")
            .arg("10")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let identity = process_identity(child.id().unwrap()).await.unwrap();
        assert!(!confirmed_tool_exit(identity).await);
        child.kill().await.unwrap();
        child.wait().await.unwrap();
        assert!(confirmed_tool_exit(identity).await);
    }

    #[test]
    fn foreground_transitions_bump_sequence_only_on_change() {
        let mut state = ForegroundState::default();
        assert_eq!(state.snapshot(), HostStatus::default());
        state.set_foreground(HostForeground::Shell);
        assert_eq!(state.snapshot().foreground, HostForeground::Shell);
        assert_eq!(state.snapshot().foreground_sequence, 1);
        state.set_foreground(HostForeground::Shell);
        assert_eq!(state.snapshot().foreground_sequence, 1);
        state.set_foreground(HostForeground::Tool);
        assert_eq!(state.snapshot().foreground, HostForeground::Tool);
        assert_eq!(state.snapshot().foreground_sequence, 2);
    }

    #[test]
    fn tool_exit_increments_count_and_returns_to_unknown() {
        let mut state = ForegroundState::default();
        state.set_foreground(HostForeground::Tool);
        let before = state.snapshot();
        state.record_tool_exit();
        let after = state.snapshot();
        assert_eq!(after.tool_exit_count, before.tool_exit_count + 1);
        assert_eq!(after.foreground, HostForeground::Unknown);
        assert_eq!(after.foreground_sequence, before.foreground_sequence + 1);
        state.record_tool_exit();
        assert_eq!(state.snapshot().tool_exit_count, 2);
    }

    #[test]
    fn snapshot_exposes_bootstrap_tool_process_only_while_initial_foreground_tool_lives() {
        let tool = ProcessIdentity {
            process_id: 4242,
            started_at: 99_001,
        };
        let mut state = ForegroundState {
            tool: Some(tool),
            ..Default::default()
        };
        assert_eq!(state.snapshot().tool_process, None);

        state.set_foreground(HostForeground::Tool);
        assert_eq!(
            state.snapshot().tool_process,
            Some(vibe_protocol::HostProcessIdentity {
                process_id: 4242,
                started_at: 99_001,
            })
        );

        state.observed_tool = true;
        assert_eq!(state.snapshot().tool_process, None);
        state.observed_tool = false;

        state.set_foreground(HostForeground::Shell);
        assert_eq!(state.snapshot().tool_process, None);

        state.set_foreground(HostForeground::Tool);
        state.record_tool_exit();
        state.set_foreground(HostForeground::Tool);
        assert_eq!(state.snapshot().tool_process, None);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn tree_termination_reaps_shell_and_confirms() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            path::PathBuf,
            time::{Duration, Instant},
        };
        use vibe_platform::{
            SecretBytes, TerminalTreeGuard, TerminalTreeTermination, process_identity,
        };
        use vibe_protocol::{HostGeneration, HostResizeRequest, TerminalId};

        use crate::{HostConfig, TerminalHost};

        let directory = tempfile::tempdir().expect("temporary directory");
        // A deterministic stand-in for the interactive shell: it is a real PTY session leader
        // that stays alive, so the test exercises killpg + reaping without user shell config.
        let shell_path = directory.path().join("zsh");
        fs::write(&shell_path, "#!/bin/sh\nsleep 30\n").expect("write test shell");
        fs::set_permissions(&shell_path, fs::Permissions::from_mode(0o755))
            .expect("make test shell executable");

        let host = TerminalHost::spawn(&HostConfig {
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
            executable: PathBuf::from("/bin/sh"),
            arguments: vec!["-c".to_owned(), "exit 0".to_owned()],
            working_directory: directory.path().to_path_buf(),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
            output_capacity: 64 * 1024,
            authentication: SecretBytes::new(vec![0x11; 32]).expect("secret"),
            shell_first: true,
            shell: Some(shell_path),
            shell_only: false,
            defer_shell_profile: false,
            bootstrap_endpoint: Some("test-bootstrap-endpoint".to_owned()),
            helper_executable: Some(PathBuf::from("/usr/bin/true")),
        })
        .expect("spawn shell-first host");

        let shell = process_identity(host.process_id())
            .await
            .expect("shell identity");
        let guard = TerminalTreeGuard::attach(shell).await.expect("tree guard");
        let outcome = terminate_tree(host.as_ref(), true, Some(&guard), Some(shell), None)
            .await
            .expect("tree termination");
        assert_eq!(outcome, TerminalTreeTermination::Confirmed);
        assert!(host.has_exited().expect("child status"));

        let deadline = Instant::now() + Duration::from_secs(2);
        while process_identity(host.process_id()).await.is_ok() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            process_identity(host.process_id()).await.is_err(),
            "reaped shell must no longer be visible"
        );
    }
}
