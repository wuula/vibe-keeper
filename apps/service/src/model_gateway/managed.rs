//! Service composition for newly created, explicitly routed native sessions.
mod claude;
pub(crate) mod product;
mod product_claude;
use super::{
    CodexLaunchSpec, CodexTuiBridge, CodexTuiControl, CodexTuiError, CodexTuiStatus, GatewaySpec,
    Limits, RunningGateway,
};
use crate::{ServiceServer, ServiceState, workspace::TerminalSpawnPlan};
pub use claude::ManagedClaudeRequest;
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::task::JoinHandle;
use vibe_model_router::TurnRequest;
use vibe_protocol::{
    ApiError, ErrorCode, HostGeneration, TerminalCreateRequest, TerminalCreateResult, TerminalId,
    ToolKind,
};

/// Trusted composition input. Public IPC must resolve executable/home/catalog on the Service side.
pub struct ManagedCodexRequest {
    pub create: TerminalCreateRequest,
    pub gateway: GatewaySpec,
    pub limits: Limits,
    pub native: CodexLaunchSpec,
    pub routing: TurnRequest,
    /// Must represent an explicit user choice for this directory, never an inferred default.
    pub trust_directory: bool,
}
impl std::fmt::Debug for ManagedCodexRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ManagedCodexRequest([REDACTED])")
    }
}

pub(crate) struct Frontend {
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
    pub directory: PathBuf,
    pub home: PathBuf,
}
impl Frontend {
    fn from_command(command: &tokio::process::Command, home: PathBuf) -> Result<Self, ApiError> {
        let command = command.as_std();
        let text =
            |value: &std::ffi::OsStr| value.to_str().map(str::to_owned).ok_or_else(unavailable);
        Ok(Self {
            executable: PathBuf::from(command.get_program()),
            arguments: command.get_args().map(text).collect::<Result<_, _>>()?,
            environment: command
                .get_envs()
                .filter_map(|(k, v)| v.map(|v| (k, v)))
                .map(|(k, v)| Ok((text(k)?, text(v)?)))
                .collect::<Result<_, ApiError>>()?,
            directory: command
                .get_current_dir()
                .ok_or_else(unavailable)?
                .to_owned(),
            home,
        })
    }
    fn plan(&self) -> TerminalSpawnPlan {
        TerminalSpawnPlan {
            codex_runtime: None,
            executable: self.executable.clone(),
            arguments: self.arguments.clone(),
            working_directory: self.directory.clone(),
            tool_home: Some((ToolKind::Codex, self.home.clone())),
            workspace: Some((Some(ToolKind::Codex), None)),
            shell_first: false,
            shell_only: false,
            shell: None,
        }
    }
}

type Key = (TerminalId, HostGeneration);
struct Session {
    policy: Option<Arc<vibe_protocol::RoutingCatalog>>,
    control: CodexTuiControl,
    task: Option<JoinHandle<Result<Option<vibe_protocol::OperationId>, CodexTuiError>>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        // The task owns/reaps the native child. Never abort it at an arbitrary durable write.
        self.control.stop();
    }
}
impl Session {
    async fn stop(mut self) {
        self.control.stop();
        if let Some(mut task) = self.task.take() {
            // Normal shutdown awaits pipe closure and child wait. The fallback is bounded and
            // cancels ownership without manufacturing a successful/stopped receipt.
            if tokio::time::timeout(std::time::Duration::from_secs(12), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }
}
struct Snapshot {
    spec: GatewaySpec,
    limits: Limits,
    gateway: Arc<RunningGateway>,
}
#[derive(Default)]
pub(crate) struct ManagedRuntime {
    snapshot: Option<Snapshot>,
    sessions: HashMap<Key, Session>,
    claude: HashMap<uuid::Uuid, claude::Session>,
    closed: bool,
}
impl ManagedRuntime {
    #[cfg(test)]
    pub(crate) fn session_count(&self) -> usize {
        self.active_count()
    }
    #[cfg(test)]
    pub(crate) fn gateway_address(&self) -> Option<std::net::SocketAddr> {
        self.snapshot.as_ref().map(|s| s.gateway.address())
    }
    #[cfg(test)]
    pub(crate) fn gateway_stats(&self) -> Option<super::Stats> {
        self.snapshot.as_ref().map(|s| s.gateway.stats())
    }
    fn active_count(&self) -> usize {
        self.sessions.len() + self.claude.len()
    }
    pub(crate) fn signal_stop(&self) {
        for session in self.claude.values() {
            session.control.stop();
        }
        for session in self.sessions.values() {
            session.control.stop();
        }
    }
    pub(crate) async fn shutdown(&mut self) {
        self.closed = true;
        self.signal_stop();
        let mut tasks = tokio::task::JoinSet::new();
        for (_, session) in self.sessions.drain() {
            tasks.spawn(session.stop());
        }
        for (_, session) in self.claude.drain() {
            tasks.spawn(session.stop());
        }
        while tasks.join_next().await.is_some() {}
        if let Some(snapshot) = self.snapshot.take()
            && let Ok(gateway) = Arc::try_unwrap(snapshot.gateway)
        {
            gateway.shutdown().await;
        }
    }
    async fn prune(&mut self) {
        let closed: Vec<_> = self
            .claude
            .iter()
            .filter(|(_, s)| s.control.is_closed() && s.product.is_none())
            .map(|(id, _)| *id)
            .collect();
        for id in closed {
            if let Some(session) = self.claude.remove(&id) {
                session.stop().await;
            }
        }
        let done: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| {
                s.task
                    .as_ref()
                    .is_none_or(tokio::task::JoinHandle::is_finished)
            })
            .map(|(key, _)| *key)
            .collect();
        for key in done {
            if let Some(session) = self.sessions.remove(&key) {
                session.stop().await;
            }
        }
    }
}
fn same_endpoints(
    left: &HashMap<vibe_model_router::RouteId, super::ResolvedRoute>,
    right: &HashMap<vibe_model_router::RouteId, super::ResolvedRoute>,
) -> bool {
    left.len() == right.len()
        && left.iter().all(|(id, old)| {
            right.get(id).is_some_and(|new| {
                old.route == new.route
                    && old.connection.base_url() == new.connection.base_url()
                    && old.connection.api_key() == new.connection.api_key()
                    && old.connection.auth() == new.connection.auth()
                    && old.connection.api() == new.connection.api()
            })
        })
}

fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "managed model routing is unavailable",
        false,
    )
}
fn changed() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "close routed terminals before replacing the active model routing snapshot",
        false,
    )
}

impl ServiceServer {
    /// Starts a new routed Host, never enrolling an existing process or default native home.
    /// # Errors
    /// Refuses stale snapshots, duplicate/unknown operations and any native/Host preflight failure.
    pub async fn start_managed_codex(
        &self,
        request: ManagedCodexRequest,
    ) -> Result<TerminalCreateResult, ApiError> {
        Box::pin(self.state.start_managed_codex(request)).await
    }
    /// # Errors
    /// Requires an exact registered terminal/Host generation; busy turns reject switches.
    pub async fn switch_managed_codex(
        &self,
        terminal: TerminalId,
        generation: HostGeneration,
        routing: TurnRequest,
    ) -> Result<(), ApiError> {
        self.state
            .switch_managed_codex(terminal, generation, routing)
            .await
    }
    pub async fn managed_codex_status(
        &self,
        terminal: TerminalId,
        generation: HostGeneration,
    ) -> Option<CodexTuiStatus> {
        self.state
            .managed_routing
            .lock()
            .await
            .sessions
            .get(&(terminal, generation))
            .map(|s| s.control.status())
    }
}

impl ServiceState {
    pub(crate) async fn start_managed_codex(
        &self,
        request: ManagedCodexRequest,
    ) -> Result<TerminalCreateResult, ApiError> {
        let operation = request.create.operation_id;
        if !request.trust_directory {
            return Err(crate::invalid_request(
                "explicit directory trust is required for managed routing",
            ));
        }
        crate::validate_size(&request.create.initial_size)?;
        if request
            .create
            .display_name
            .as_deref()
            .is_some_and(|name| name.trim().is_empty() || name.len() > 160)
            || request.routing.api != vibe_model_router::WireApi::Responses
        {
            return Err(crate::invalid_request(
                "managed launch parameters are invalid",
            ));
        }
        if operation != request.native.operation
            || request.create.working_directory.as_ref() != Some(&request.native.working_directory)
        {
            return Err(crate::invalid_request(
                "managed launch identity is inconsistent",
            ));
        }
        let digest_input = serde_json::json!({
            "create":request.create, "gateway":format!("{:?}", request.gateway),
            "limits":format!("{:?}", request.limits), "routing":format!("{:?}", request.routing),
            "catalog":request.native.catalog.encoded(), "model":request.native.model,
            "executable":request.native.executable, "directory":request.native.working_directory,
            "user_home":request.native.user_home, "trust_directory":request.trust_directory,
        });
        if let Some(receipt) = self.begin_or_replay(
            "workspace.routing.launch",
            "model-routing",
            None,
            operation,
            &digest_input,
        )? {
            return crate::decode_receipt(receipt);
        }
        let result = Box::pin(self.start_managed_codex_once(request)).await;
        if result.is_err() {
            let mut runtime = self.managed_routing.lock().await;
            if runtime.active_count() == 0
                && let Some(snapshot) = runtime.snapshot.take()
                && let Ok(gateway) = Arc::try_unwrap(snapshot.gateway)
            {
                gateway.shutdown().await;
            }
            drop(runtime);
            // Do not overwrite an unknown/succeeded Host receipt after a late persistence error.
            if let Ok(database) = self.database.lock() {
                let repository = vibe_storage::ReceiptRepository::new(&database);
                if let Ok(receipt) = repository.get(operation)
                    && receipt.state == vibe_storage::ReceiptState::Pending
                {
                    let _ = repository.resolve(
                        operation,
                        receipt.revision,
                        &vibe_storage::ReceiptResolution::Failed {
                            error_code: "capability_unavailable".into(),
                        },
                    );
                }
            }
        }
        result
    }
    async fn start_managed_codex_once(
        &self,
        request: ManagedCodexRequest,
    ) -> Result<TerminalCreateResult, ApiError> {
        let mut runtime = self.managed_routing.lock().await;
        if runtime.closed || *self.managed_routing_stop.borrow() {
            return Err(unavailable());
        }
        runtime.prune().await;
        if runtime.active_count() >= 16 {
            return Err(unavailable());
        }
        let gateway = runtime
            .gateway(self, request.gateway, request.limits)
            .await?;
        // Trusted policy is checked before launching; native history checks still run per turn.
        drop(
            gateway
                .shared
                .routing
                .begin(&request.routing)
                .map_err(|_| unavailable())?,
        );
        let (session, frontend) = Box::pin(self.prepare_managed_codex_session(
            &gateway,
            request.native,
            request.routing,
            request.trust_directory,
        ))
        .await?;
        let created = self
            .spawn_terminal_routed(request.create, frontend.plan(), Some(&frontend))
            .await;
        match created {
            Ok(result) => {
                runtime.sessions.insert(
                    (result.terminal.terminal_id, result.terminal.host_generation),
                    session,
                );
                Ok(result)
            }
            Err(error) => {
                session.stop().await;
                Err(error)
            }
        }
    }
    async fn prepare_managed_codex_session(
        &self,
        gateway: &RunningGateway,
        spec: CodexLaunchSpec,
        routing: TurnRequest,
        trust_directory: bool,
    ) -> Result<(Session, Frontend), ApiError> {
        let native = gateway
            .prepare_codex_launch_with_trust(self.model_config_files.clone(), spec, trust_directory)
            .await
            .map_err(|_| unavailable())?;
        let mut command = native.frontend_command();
        command.env("TERM", "xterm-256color");
        let home = native.home().to_owned();
        let cwd = command
            .as_std()
            .get_current_dir()
            .ok_or_else(unavailable)?
            .to_owned();
        command.arg("--cd").arg(cwd);
        let path = self
            .database
            .lock()
            .map_err(|_| crate::internal_error())?
            .path()
            .ok_or_else(unavailable)?
            .to_owned();
        let checkpoint_path = path.clone();
        let database = tokio::task::spawn_blocking(move || vibe_storage::Database::open(path))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;
        let native = native
            .spawn_journaled(database)
            .await
            .map_err(|_| unavailable())?;
        let (bridge, control) = CodexTuiBridge::new(native, routing).map_err(|_| unavailable())?;
        let bridge = bridge.with_owner_stop(self.managed_routing_stop.subscribe());
        command.args(["--remote", &bridge.url(), "--no-alt-screen"]);
        bridge.configure_command(&mut command);
        let frontend = match Frontend::from_command(&command, home) {
            Ok(frontend) => frontend,
            Err(error) => {
                control.stop();
                let _ = bridge.run().await;
                return Err(error);
            }
        };
        let session = Session {
            policy: None,
            control,
            task: Some(tokio::spawn(async move {
                match bridge.run().await? {
                    Some(stopped) => tokio::task::spawn_blocking(move || {
                        let database = vibe_storage::Database::open(checkpoint_path)
                            .map_err(|_| CodexTuiError::Runtime)?;
                        stopped
                            .persist(&database)
                            .map(Some)
                            .map_err(|_| CodexTuiError::Runtime)
                    })
                    .await
                    .map_err(|_| CodexTuiError::Runtime)?,
                    None => Ok(None),
                }
            })),
        };
        Ok((session, frontend))
    }

    pub(crate) async fn switch_managed_codex(
        &self,
        terminal: TerminalId,
        generation: HostGeneration,
        routing: TurnRequest,
    ) -> Result<(), ApiError> {
        self.running_terminal(terminal, generation)?;
        if routing.api != vibe_model_router::WireApi::Responses {
            return Err(unavailable());
        }
        let runtime = self.managed_routing.lock().await;
        let session = runtime
            .sessions
            .get(&(terminal, generation))
            .ok_or_else(unavailable)?;
        let gateway = &runtime.snapshot.as_ref().ok_or_else(unavailable)?.gateway;
        drop(
            gateway
                .shared
                .routing
                .begin(&routing)
                .map_err(|_| unavailable())?,
        );
        session
            .control
            .switch(routing)
            .await
            .map_err(|_| unavailable())
    }
    pub(crate) async fn stop_managed_codex(
        &self,
        terminal: TerminalId,
        generation: HostGeneration,
    ) {
        let mut runtime = self.managed_routing.lock().await;
        if let Some(session) = runtime.sessions.remove(&(terminal, generation)) {
            session.stop().await;
        }
        let claude_id = runtime
            .claude
            .iter()
            .find(|(_, s)| {
                s.product
                    .as_ref()
                    .is_some_and(|p| p.matches(terminal, generation))
            })
            .map(|(id, _)| *id);
        if let Some(id) = claude_id
            && let Some(session) = runtime.claude.remove(&id)
        {
            session.stop().await;
        }
        if runtime.active_count() == 0
            && let Some(snapshot) = runtime.snapshot.take()
            && let Ok(gateway) = Arc::try_unwrap(snapshot.gateway)
        {
            gateway.shutdown().await;
        }
    }
}

impl ManagedRuntime {
    async fn gateway(
        &mut self,
        state: &ServiceState,
        spec: GatewaySpec,
        limits: Limits,
    ) -> Result<Arc<RunningGateway>, ApiError> {
        // Resolve again even when reusing a snapshot: saved config deletion/revision drift must
        // not silently enroll another terminal using old credentials.
        let prepared = state
            .prepare_model_gateway(spec.clone(), limits)
            .await
            .map_err(|_| unavailable())?;
        let same = self.snapshot.as_ref().is_some_and(|s| {
            s.spec == spec
                && s.limits == limits
                && same_endpoints(&s.gateway.shared.endpoints, &prepared.endpoints)
        });
        if !same {
            if self.active_count() != 0 {
                return Err(changed());
            }
            if let Some(old) = self.snapshot.take()
                && let Ok(gateway) = Arc::try_unwrap(old.gateway)
            {
                gateway.shutdown().await;
            }
            self.snapshot = Some(Snapshot {
                spec,
                limits,
                gateway: Arc::new(prepared.start().await.map_err(|_| unavailable())?),
            });
        }
        let gateway = self
            .snapshot
            .as_ref()
            .ok_or_else(unavailable)?
            .gateway
            .clone();
        Ok(gateway)
    }
}
