use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use thiserror::Error;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::Mutex,
    time::timeout,
};
use uuid::Uuid;
use vibe_platform::{
    CredentialKey, LocalConnection, LocalEndpoint, LocalTransport, PlatformError, SecretBytes,
    TerminalHostIdentity, configure_background_tokio_command,
};
use vibe_protocol::{
    ApiError, HostAcknowledgeRequest, HostAcknowledgeResult, HostAttachHandshake,
    HostAttachRequest, HostAttachResult, HostGeneration, HostInputAck, HostInputRequest,
    HostObserveToolRequest, HostObserveToolResult, HostOutputChunk, HostReadRequest, HostReady,
    HostResizeRequest, HostResizeResult, HostStartupConfig, HostStatus, HostTerminateResult,
    PROTOCOL_VERSION, ProtocolRange, Request, Response, SuccessResponse, TerminalId,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const RPC_TIMEOUT: Duration = Duration::from_secs(35);
const MAX_READY_BYTES: usize = 64 * 1024;
const DEFAULT_OUTPUT_CAPACITY: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HomeVariable {
    Set,
    Keep,
    Remove,
}

/// ADR0564: Claude Code treats any `CLAUDE_CONFIG_DIR`, even its own default directory, as a
/// separate profile with its own login and `.claude.json`. The default home is therefore selected
/// by leaving the variable out, unless the user's own environment already names that directory.
fn home_variable(
    tool: vibe_protocol::ToolKind,
    home: &Path,
    inherited: impl Fn(&str) -> Option<OsString>,
) -> HomeVariable {
    let same = |path: PathBuf| path.canonicalize().is_ok_and(|path| path == home);
    let user_home = || inherited("HOME").or_else(|| inherited("USERPROFILE"));
    if tool != vibe_protocol::ToolKind::Claude
        || !user_home().is_some_and(|root| same(PathBuf::from(root).join(".claude")))
    {
        return HomeVariable::Set;
    }
    if inherited("CLAUDE_CONFIG_DIR").is_some_and(|value| same(value.into())) {
        HomeVariable::Keep
    } else {
        HomeVariable::Remove
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct HostLaunchConfig {
    pub codex_runtime: Option<vibe_protocol::HostCodexRuntimeLaunch>,
    pub tool_home: Option<(vibe_protocol::ToolKind, PathBuf)>,
    pub host_executable: PathBuf,
    pub endpoint: LocalEndpoint,
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
    pub initial_size: HostResizeRequest,
    pub output_capacity: usize,
    /// Extra environment variables for the Host process; its PTY child inherits them.
    pub environment: Vec<(String, String)>,
    /// Pre-captured login shell environment snapshot (ADR0416). When `Some` and
    /// `inherit_environment && shell_first && !shell_only`, applied strictly below `tool_home`
    /// and `environment`, and sets `HostStartupConfig.defer_shell_profile = true`.
    pub deferred_login_environment: Option<Vec<(String, String)>>,
    /// False for private managed runtimes; only `environment` and tool home reach the Host.
    pub inherit_environment: bool,
    /// Whether the PTY root is a user shell (shell-first lifecycle).
    pub shell_first: bool,
    /// When true the shell-first helper authenticates and exits without starting an AI tool.
    pub shell_only: bool,
    /// User shell executable for a shell-first launch.
    pub shell: Option<PathBuf>,
    /// Private endpoint the bootstrap helper uses for foreground events.
    pub bootstrap_endpoint: Option<String>,
}

impl std::fmt::Debug for HostLaunchConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostLaunchConfig")
            .field("terminal_id", &self.terminal_id)
            .field("host_generation", &self.host_generation)
            .field("launch", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl HostLaunchConfig {
    #[must_use]
    pub fn with_default_output_capacity(
        host_executable: PathBuf,
        endpoint: LocalEndpoint,
        executable: PathBuf,
        working_directory: PathBuf,
        initial_size: HostResizeRequest,
    ) -> Self {
        Self {
            codex_runtime: None,
            tool_home: None,
            host_executable,
            endpoint,
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
            executable,
            arguments: Vec::new(),
            working_directory,
            initial_size,
            output_capacity: DEFAULT_OUTPUT_CAPACITY,
            environment: Vec::new(),
            deferred_login_environment: None,
            inherit_environment: true,
            shell_first: false,
            shell_only: false,
            shell: None,
            bootstrap_endpoint: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProcessIdentity {
    pub host: TerminalHostIdentity,
    pub child_process_id: u32,
    pub component_version: String,
    pub protocols: ProtocolRange,
}

pub struct HostProcessClient {
    connection: Mutex<Box<dyn LocalConnection>>,
    identity: HostProcessIdentity,
}

impl HostProcessClient {
    /// Starts the installed, versioned Host binary and verifies its ready and attach identities.
    ///
    /// The authentication material is sent only through the child's one-shot stdin and the
    /// dedicated attach handshake. It is never placed in argv or retained by this client.
    ///
    /// # Errors
    ///
    /// Returns a safe error and kills only the newly spawned, exactly held child when startup or
    /// verification fails.
    pub async fn launch(
        transport: &dyn LocalTransport,
        config: &HostLaunchConfig,
        authentication: &SecretBytes,
    ) -> Result<Self, TerminalHostClientError> {
        validate_host_executable(&config.host_executable)?;
        let mut command = Command::new(&config.host_executable);
        if config.inherit_environment {
            if let Some(login_env) = &config.deferred_login_environment {
                for (key, value) in login_env {
                    command.env(key, value);
                }
            }
        } else {
            command.env_clear();
        }
        if let Some((key, value)) = config
            .tool_home
            .as_ref()
            .and_then(|(tool, home)| tool.home_environment(home))
        {
            let inherited = |name: &str| {
                config
                    .deferred_login_environment
                    .iter()
                    .flatten()
                    .rev()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.into())
                    .or_else(|| std::env::var_os(name))
            };
            match config
                .tool_home
                .as_ref()
                .filter(|_| config.inherit_environment)
                .map_or(HomeVariable::Set, |(tool, home)| {
                    home_variable(*tool, home, inherited)
                }) {
                HomeVariable::Set => command.env(key, value),
                HomeVariable::Keep => &mut command,
                HomeVariable::Remove => command.env_remove(key),
            };
        }
        for (key, value) in &config.environment {
            command.env(key, value);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(false);
        configure_background_tokio_command(&mut command);
        let mut child = command
            .spawn()
            .map_err(|_| TerminalHostClientError::Launch)?;
        let result = Self::finish_launch(transport, config, authentication, &mut child).await;
        if result.is_err() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        result
    }

    async fn finish_launch(
        transport: &dyn LocalTransport,
        config: &HostLaunchConfig,
        authentication: &SecretBytes,
        child: &mut Child,
    ) -> Result<Self, TerminalHostClientError> {
        let spawned_process_id = child.id().ok_or(TerminalHostClientError::Launch)?;
        let mut startup = HostStartupConfig {
            codex_runtime: config.codex_runtime.clone(),
            protocol: if config.codex_runtime.is_some() {
                vibe_protocol::OWNED_CODEX_STARTUP_VERSION
            } else {
                PROTOCOL_VERSION
            },
            terminal_id: config.terminal_id,
            host_generation: config.host_generation,
            endpoint: config.endpoint.as_str().to_owned(),
            executable: config.executable.clone(),
            arguments: config.arguments.clone(),
            working_directory: config.working_directory.clone(),
            initial_size: config.initial_size.clone(),
            output_capacity: config.output_capacity,
            shell_first: config.shell_first,
            shell: config.shell.clone(),
            shell_only: config.shell_only,
            defer_shell_profile: config.inherit_environment
                && config.shell_first
                && !config.shell_only
                && config.deferred_login_environment.is_some(),
            bootstrap_endpoint: config.bootstrap_endpoint.clone(),
            authentication: authentication.expose_secret().to_vec(),
        };
        let mut startup_bytes = serde_json::to_vec(&startup)?;
        startup.authentication.fill(0);
        let mut stdin = child.stdin.take().ok_or(TerminalHostClientError::Launch)?;
        let write_result = timeout(STARTUP_TIMEOUT, async {
            stdin.write_all(&startup_bytes).await?;
            stdin.shutdown().await
        })
        .await;
        startup_bytes.fill(0);
        write_result
            .map_err(|_| TerminalHostClientError::Timeout)?
            .map_err(|_| TerminalHostClientError::Launch)?;
        drop(stdin);

        let mut stdout = child.stdout.take().ok_or(TerminalHostClientError::Launch)?;
        let ready_bytes = timeout(STARTUP_TIMEOUT, read_ready_line(&mut stdout))
            .await
            .map_err(|_| TerminalHostClientError::Timeout)??;
        drop(stdout);
        let ready: HostReady = serde_json::from_slice(&ready_bytes)?;
        validate_ready(config, spawned_process_id, &ready)?;
        let process = vibe_platform::process_identity(spawned_process_id).await?;
        let host = TerminalHostIdentity {
            terminal_id: config.terminal_id,
            host_generation: config.host_generation,
            process,
            endpoint: config.endpoint.clone(),
        };
        let client = Self::reconnect(transport, host, authentication, 0).await?;
        if client.identity.child_process_id != ready.child_process_id
            || client.identity.component_version != ready.component_version
            || client.identity.protocols != ready.protocols
        {
            return Err(TerminalHostClientError::IdentityMismatch);
        }
        if config.codex_runtime.is_some() {
            let runtime = client.codex_runtime().await?;
            if runtime != ready.codex_runtime {
                return Err(TerminalHostClientError::IdentityMismatch);
            }
            let runtime = runtime.ok_or(TerminalHostClientError::IdentityMismatch)?;
            let process = vibe_platform::NativeProcessIdentity {
                process_id: runtime.process_id,
                started_at_us: runtime.started_at,
            };
            let host_process = client.identity.host.process;
            let precise_host =
                vibe_platform::native_process_snapshot(host_process.process_id)?.identity;
            if vibe_platform::process_identity(host_process.process_id).await? != host_process
                || !vibe_platform::native_process_is_descendant(process, precise_host)?
            {
                return Err(TerminalHostClientError::IdentityMismatch);
            }
            vibe_platform::validate_owned_codex_endpoint(&runtime)?;
        }
        Ok(client)
    }

    /// Reconnects to a surviving Host after revalidating its full process identity.
    ///
    /// # Errors
    ///
    /// Returns before sending the attach secret when the PID start identity changed. A rejected
    /// protocol, terminal identity, generation, or authentication never reaches a Host RPC method.
    pub async fn reconnect(
        transport: &dyn LocalTransport,
        host: TerminalHostIdentity,
        authentication: &SecretBytes,
        resume_from: u64,
    ) -> Result<Self, TerminalHostClientError> {
        let observed = vibe_platform::process_identity(host.process.process_id).await?;
        if observed != host.process {
            return Err(TerminalHostClientError::IdentityMismatch);
        }
        let connection = transport.connect(&host.endpoint).await?;
        let mut handshake = HostAttachHandshake {
            protocol: PROTOCOL_VERSION,
            request_id: vibe_protocol::RequestId::new(),
            attach: HostAttachRequest {
                terminal_id: host.terminal_id,
                host_generation: host.host_generation,
                resume_from,
            },
            authentication: authentication.expose_secret().to_vec(),
        };
        let mut bytes = serde_json::to_vec(&handshake)?;
        handshake.authentication.fill(0);
        let send_result = connection.send(&bytes).await;
        bytes.fill(0);
        send_result?;
        let response_bytes = timeout(STARTUP_TIMEOUT, connection.receive())
            .await
            .map_err(|_| TerminalHostClientError::Timeout)??;
        let response: Response<HostAttachResult> = serde_json::from_slice(&response_bytes)?;
        let attached = success_result(response, handshake.request_id)?;
        validate_attached(&host, &attached, resume_from)?;
        let identity = HostProcessIdentity {
            host,
            child_process_id: attached.child_process_id,
            component_version: attached.component_version,
            protocols: attached.protocols,
        };
        Ok(Self {
            connection: Mutex::new(connection),
            identity,
        })
    }

    #[must_use]
    pub const fn identity(&self) -> &HostProcessIdentity {
        &self.identity
    }

    /// Reads an output chunk beginning at this connection's confirmed sequence.
    ///
    /// # Errors
    ///
    /// Returns a transport, timeout, protocol, or Host validation error.
    pub async fn read_output(
        &self,
        max_bytes: u32,
        timeout_ms: u32,
    ) -> Result<HostOutputChunk, TerminalHostClientError> {
        self.exchange(
            "host.output",
            HostReadRequest {
                max_bytes,
                timeout_ms,
            },
        )
        .await
    }

    /// Confirms durable consumption through an output sequence.
    ///
    /// # Errors
    ///
    /// Returns a transport, timeout, protocol, or sequence validation error.
    pub async fn acknowledge(
        &self,
        sequence: u64,
    ) -> Result<HostAcknowledgeResult, TerminalHostClientError> {
        self.exchange("host.acknowledge", HostAcknowledgeRequest { sequence })
            .await
    }

    /// Submits one idempotent terminal input operation.
    ///
    /// # Errors
    ///
    /// Returns a transport, timeout, protocol, conflict, or unknown-outcome error.
    pub async fn submit_input(
        &self,
        input: HostInputRequest,
    ) -> Result<HostInputAck, TerminalHostClientError> {
        self.exchange("host.input", input).await
    }

    /// Applies the latest terminal dimensions.
    ///
    /// # Errors
    ///
    /// Returns a transport, timeout, protocol, or size validation error.
    pub async fn resize(
        &self,
        resize: HostResizeRequest,
    ) -> Result<HostResizeResult, TerminalHostClientError> {
        self.exchange("host.resize", resize).await
    }

    /// Ends the PTY child owned by this exact Host generation.
    ///
    /// # Errors
    ///
    /// Returns a transport, timeout, protocol, or Host operation error.
    pub async fn terminate(&self) -> Result<HostTerminateResult, TerminalHostClientError> {
        self.exchange("host.terminate", serde_json::json!({})).await
    }

    /// Reads the Host-authoritative foreground state.
    ///
    /// # Errors
    ///
    /// Returns a transport, timeout, protocol, or Host operation error.
    pub async fn status(&self) -> Result<HostStatus, TerminalHostClientError> {
        self.exchange("host.status", serde_json::json!({})).await
    }

    /// Reads the private engine identity through the authenticated exact-generation Host.
    /// # Errors
    /// Returns a transport/identity failure; never resolves a different Home daemon.
    pub async fn codex_runtime(
        &self,
    ) -> Result<Option<vibe_protocol::HostCodexRuntimeIdentity>, TerminalHostClientError> {
        self.exchange("host.codex_runtime", serde_json::json!({}))
            .await
    }

    /// Drains only bounded, authenticated native metadata; never sends an action to the engine.
    /// # Errors
    /// Returns an unavailable/stale runtime instead of guessing a current session.
    pub async fn codex_observations(
        &self,
    ) -> Result<vibe_protocol::HostCodexObservationBatch, TerminalHostClientError> {
        self.exchange("host.codex_observations", serde_json::json!({}))
            .await
    }

    /// Reads the passive terminal-title thread-id prefix (ADR0358).
    ///
    /// # Errors
    /// Returns a transport, timeout, protocol, or Host operation error; older Hosts reject it.
    pub async fn title_hint(
        &self,
    ) -> Result<vibe_protocol::HostTitleHint, TerminalHostClientError> {
        self.exchange("host.title_hint", serde_json::json!({}))
            .await
    }

    /// Asks the authenticated Host to verify one exact native tool candidate.
    ///
    /// # Errors
    /// Returns a safe protocol, transport or Host validation error.
    pub async fn observe_tool(
        &self,
        candidate: HostObserveToolRequest,
    ) -> Result<HostObserveToolResult, TerminalHostClientError> {
        self.exchange("host.observe_tool", candidate).await
    }

    /// Types one text or Enter stage into the Host's exact verified foreground tool (ADR0377).
    ///
    /// # Errors
    /// Returns a safe protocol, transport or Host validation error. An older Host answers
    /// `host.tool_input` with a remote invalid-request error, meaning nothing was written.
    pub async fn tool_input(
        &self,
        request: vibe_protocol::HostToolInputRequest,
    ) -> Result<vibe_protocol::HostToolInputResult, TerminalHostClientError> {
        self.exchange("host.tool_input", request).await
    }

    /// Asks the authenticated Host to send one Escape to its exact verified foreground tool.
    ///
    /// # Errors
    /// Returns a safe protocol, transport or Host validation error. An older Host answers
    /// `host.interrupt_tool` with a remote invalid-request error, meaning nothing was written.
    pub async fn interrupt_tool(
        &self,
        candidate: vibe_protocol::HostInterruptToolRequest,
    ) -> Result<vibe_protocol::HostInterruptToolResult, TerminalHostClientError> {
        self.exchange("host.interrupt_tool", candidate).await
    }

    async fn exchange<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
    ) -> Result<R, TerminalHostClientError> {
        let request = Request::new(
            method,
            serde_json::to_value(params).map_err(TerminalHostClientError::Json)?,
        )
        .map_err(|_| TerminalHostClientError::InvalidRequest)?;
        let connection = self.connection.lock().await;
        connection.send(&serde_json::to_vec(&request)?).await?;
        let bytes = timeout(RPC_TIMEOUT, connection.receive())
            .await
            .map_err(|_| TerminalHostClientError::Timeout)??;
        let response: Response<Value> = serde_json::from_slice(&bytes)?;
        let value = success_result(response, request.request_id)?;
        serde_json::from_value(value).map_err(TerminalHostClientError::Json)
    }
}

/// Generates 256 bits of per-generation Host authentication material.
///
/// # Errors
///
/// Returns a platform validation error if the generated non-empty value cannot be wrapped.
pub fn generate_host_authentication() -> Result<SecretBytes, PlatformError> {
    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    SecretBytes::new(bytes)
}

/// Derives the opaque credential-store key for one immutable Host generation.
///
/// # Errors
///
/// Returns a platform validation error only if the stable key format becomes invalid.
pub fn host_authentication_key(
    host_generation: HostGeneration,
) -> Result<CredentialKey, PlatformError> {
    CredentialKey::parse(format!("terminal-host.{host_generation}"))
}

#[must_use]
pub fn versioned_terminal_host_filename() -> String {
    #[cfg(target_os = "windows")]
    return format!("vibe-terminal-host-{}.exe", env!("CARGO_PKG_VERSION"));
    #[cfg(not(target_os = "windows"))]
    format!("vibe-terminal-host-{}", env!("CARGO_PKG_VERSION"))
}

/// Resolves the versioned Host installed beside the running Service executable.
///
/// # Errors
///
/// Returns a safe error when the current executable has no containing installation directory.
pub fn installed_terminal_host_executable() -> Result<PathBuf, TerminalHostClientError> {
    let service =
        std::env::current_exe().map_err(|_| TerminalHostClientError::InvalidHostExecutable)?;
    let directory = service
        .parent()
        .ok_or(TerminalHostClientError::InvalidHostExecutable)?;
    Ok(directory.join(versioned_terminal_host_filename()))
}

fn validate_host_executable(path: &std::path::Path) -> Result<(), TerminalHostClientError> {
    if path.file_name().and_then(std::ffi::OsStr::to_str)
        != Some(versioned_terminal_host_filename().as_str())
    {
        return Err(TerminalHostClientError::UnversionedHost);
    }
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| TerminalHostClientError::InvalidHostExecutable)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(TerminalHostClientError::InvalidHostExecutable);
    }
    Ok(())
}

fn validate_ready(
    config: &HostLaunchConfig,
    spawned_process_id: u32,
    ready: &HostReady,
) -> Result<(), TerminalHostClientError> {
    if config.codex_runtime.as_ref().map(|r| r.runtime_generation)
        != ready.codex_runtime.as_ref().map(|r| r.runtime_generation)
        || ready.codex_runtime.as_ref().is_some_and(|r| {
            r.process_id == 0
                || r.started_at == 0
                || !r.endpoint.starts_with("unix://")
                || r.endpoint_identity.is_none()
        })
    {
        return Err(TerminalHostClientError::IdentityMismatch);
    }
    if ready.terminal_id != config.terminal_id
        || ready.host_generation != config.host_generation
        || ready.host_process_id != spawned_process_id
        || ready.child_process_id == 0
        || ready.endpoint != config.endpoint.as_str()
    {
        return Err(TerminalHostClientError::IdentityMismatch);
    }
    if ready.component_version != env!("CARGO_PKG_VERSION") {
        return Err(TerminalHostClientError::VersionMismatch);
    }
    ProtocolRange::CURRENT
        .negotiate(ready.protocols)
        .map_err(|_| TerminalHostClientError::ProtocolMismatch)?;
    Ok(())
}

fn validate_attached(
    host: &TerminalHostIdentity,
    attached: &HostAttachResult,
    resume_from: u64,
) -> Result<(), TerminalHostClientError> {
    if attached.terminal_id != host.terminal_id
        || attached.host_generation != host.host_generation
        || attached.host_process_id != host.process.process_id
        || attached.child_process_id == 0
        || attached.component_version.is_empty()
        || attached.next_output_sequence < resume_from
    {
        return Err(TerminalHostClientError::IdentityMismatch);
    }
    ProtocolRange::CURRENT
        .negotiate(attached.protocols)
        .map_err(|_| TerminalHostClientError::ProtocolMismatch)?;
    Ok(())
}

fn success_result<T>(
    response: Response<T>,
    expected_request_id: vibe_protocol::RequestId,
) -> Result<T, TerminalHostClientError> {
    match response {
        Response::Success(SuccessResponse {
            request_id, result, ..
        }) if request_id == expected_request_id => Ok(result),
        Response::Success(_) => Err(TerminalHostClientError::IdentityMismatch),
        Response::Failure(failure) => Err(TerminalHostClientError::Remote(failure.error)),
    }
}

async fn read_ready_line(
    stdout: &mut tokio::process::ChildStdout,
) -> Result<Vec<u8>, TerminalHostClientError> {
    let mut bytes = Vec::new();
    while bytes.len() <= MAX_READY_BYTES {
        let byte = stdout
            .read_u8()
            .await
            .map_err(|_| TerminalHostClientError::Launch)?;
        if byte == b'\n' {
            return Ok(bytes);
        }
        bytes.push(byte);
    }
    Err(TerminalHostClientError::InvalidReady)
}

#[derive(Debug, Error)]
pub enum TerminalHostClientError {
    #[error("installed Terminal Host filename is not versioned")]
    UnversionedHost,
    #[error("installed Terminal Host executable is invalid")]
    InvalidHostExecutable,
    #[error("Terminal Host process could not be launched")]
    Launch,
    #[error("Terminal Host startup or RPC timed out")]
    Timeout,
    #[error("Terminal Host ready message is invalid")]
    InvalidReady,
    #[error("Terminal Host identity does not match")]
    IdentityMismatch,
    #[error("Terminal Host version does not match")]
    VersionMismatch,
    #[error("Terminal Host protocol is incompatible")]
    ProtocolMismatch,
    #[error("Terminal Host request is invalid")]
    InvalidRequest,
    #[error("local IPC operation failed")]
    Platform(#[from] PlatformError),
    #[error("Terminal Host payload is invalid")]
    Json(#[from] serde_json::Error),
    #[error("Terminal Host rejected the request: {0:?}")]
    Remote(ApiError),
}

#[cfg(test)]
mod routing_environment_tests {
    use super::*;
    #[test]
    fn default_claude_home_leaves_the_config_variable_out_so_the_native_login_is_used() {
        use vibe_protocol::ToolKind;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let (home, other) = (root.join(".claude"), root.join("saved"));
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&other).unwrap();
        let choose = |tool, target: &Path, configured: Option<&Path>| {
            home_variable(tool, target, |name| match name {
                "HOME" => Some(root.clone().into_os_string()),
                "CLAUDE_CONFIG_DIR" => configured.map(|path| path.as_os_str().to_owned()),
                _ => None,
            })
        };
        let claude = ToolKind::Claude;
        assert_eq!(choose(claude, &home, None), HomeVariable::Remove);
        assert_eq!(choose(claude, &home, Some(&other)), HomeVariable::Remove);
        assert_eq!(choose(claude, &home, Some(&home)), HomeVariable::Keep);
        assert_eq!(choose(claude, &other, None), HomeVariable::Set);
        assert_eq!(choose(claude, &other, Some(&other)), HomeVariable::Set);
        assert_eq!(choose(ToolKind::Codex, &home, None), HomeVariable::Set);
        assert_eq!(home_variable(claude, &home, |_| None), HomeVariable::Set);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn launched_host_receives_the_claude_home_only_when_it_is_not_the_default() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let host = root.join(versioned_terminal_host_filename());
        let seen = root.join("seen");
        // Records what a Host would inherit, then exits before the handshake.
        std::fs::write(
            &host,
            format!(
                "#!/bin/sh\nprintf '%s' \"${{CLAUDE_CONFIG_DIR-unset}}\" > '{}'\ncat > /dev/null\n",
                seen.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o700)).unwrap();
        let saved = root.join("saved");
        let default = root.join(".claude");
        for (home, expected) in [
            (&default, "unset".to_owned()),
            (&saved, saved.display().to_string()),
        ] {
            std::fs::create_dir(home).unwrap();
            let mut config = HostLaunchConfig::with_default_output_capacity(
                host.clone(),
                LocalEndpoint::parse("synthetic-host").unwrap(),
                PathBuf::from("/usr/bin/true"),
                root.clone(),
                HostResizeRequest {
                    rows: 24,
                    columns: 80,
                    pixel_width: 0,
                    pixel_height: 0,
                },
            );
            config.inherit_environment = true;
            config.tool_home = Some((vibe_protocol::ToolKind::Claude, home.clone()));
            config.deferred_login_environment = Some(vec![
                ("HOME".into(), root.display().to_string()),
                ("CLAUDE_CONFIG_DIR".into(), "/synthetic/other".into()),
            ]);
            let launched = HostProcessClient::launch(
                &vibe_platform::testing::FakePlatform::new(),
                &config,
                &SecretBytes::new(vec![7; 32]).unwrap(),
            )
            .await;
            assert!(launched.is_err());
            assert_eq!(std::fs::read_to_string(&seen).unwrap(), expected);
        }
    }

    #[test]
    fn host_launch_debug_never_exposes_transport_authentication_or_private_command() {
        let mut config = HostLaunchConfig::with_default_output_capacity(
            PathBuf::from("/synthetic/host"),
            LocalEndpoint::parse("synthetic-host").unwrap(),
            PathBuf::from("/synthetic/private-command"),
            PathBuf::from("/synthetic/private-directory"),
            HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
        );
        config.arguments.push("synthetic-private-argument".into());
        config
            .environment
            .push(("SYNTHETIC_TOKEN".into(), "synthetic-private-secret".into()));
        config.deferred_login_environment = Some(vec![(
            "SYNTHETIC_LOGIN_KEY".into(),
            "synthetic-login-secret".into(),
        )]);
        let debug = format!("{config:?}");
        for private in [
            "private-command",
            "private-directory",
            "private-argument",
            "SYNTHETIC_TOKEN",
            "private-secret",
            "SYNTHETIC_LOGIN_KEY",
            "synthetic-login-secret",
        ] {
            assert!(!debug.contains(private));
        }
        assert!(debug.contains("REDACTED"));
    }
}
