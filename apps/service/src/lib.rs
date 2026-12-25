// Several fixtures only run on macOS, which leaves their helpers unused in other test builds.
#![cfg_attr(all(test, not(target_os = "macos")), allow(dead_code))]

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, Weak},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, watch};
use vibe_core::{
    GuardConfig, GuardCoordinator, GuardError, GuardExecutorKind, GuardPauseReason, GuardSnapshot,
    GuardState, ManagedTerminalTarget,
};
use vibe_integrations::{
    ClaudeAdapter, ClaudeError, ClaudeHookEvent, ClaudeHookEventName, ClaudeHookRegistry,
    ClaudeSessionDiscoveryCache, CodexAdapter, CodexError, CodexSessionDiscoveryCache,
    CodexSessionSummary, CodexTurn, CodexTurnStatus, SystemProcessPlatform,
};
use vibe_platform::{
    CredentialStore, LocalConnection, LocalEndpoint, LocalListener, LocalTransport, PlatformError,
    PlatformErrorCode, ProcessIdentity, ProcessPlatform, TerminalHostIdentity, WindowCapabilities,
    WindowPlatform,
};
use vibe_protocol::{
    AccessBindScope, AccessConfigureRequest, AccessConfigureResult, AccessDeviceState,
    AccessDeviceSummary, AccessDevicesResult, AccessPairResult, AccessPairStatusRequest,
    AccessPairStatusResult, AccessRevokeRequest, AccessRevokeResult, AccessStatusResult, ApiError,
    Capability, CapabilityId, CapabilityReason, CapabilitySet, ComponentKind, ConversationActions,
    ConversationForkRequest, ConversationForkResult, ConversationListResult,
    ConversationProcessIdentity, ConversationReadRequest, ConversationReadResult,
    ConversationRuntimeStatus, ConversationSendRequest, ConversationSendResult,
    ConversationStopRequest, ConversationStopResult, ConversationSummary,
    ConversationTerminalReplyRequest, ConversationTerminalReplyResult,
    ConversationTerminatePreviewRequest, ConversationTerminatePreviewResult,
    ConversationTerminateRequest, ConversationTerminateResult, ErrorCode, GuardConfigureRequest,
    GuardConfigureResult, GuardFailureRequest, GuardListResult, GuardReviewRequest,
    GuardRuntimePauseReason, GuardRuntimeState, GuardSummary, Hello, HostInputRequest,
    HostResizeRequest, InputDisposition, Method, PROTOCOL_VERSION, ProtocolRange, Request,
    Response, ServiceRuntimeStatus, SuccessResponse, SystemHelloResult, SystemShutdownResult,
    SystemStateResult, TerminalCreateRequest, TerminalCreateResult, TerminalEndRequest,
    TerminalEndResult, TerminalInputRequest, TerminalInputResult, TerminalListResult,
    TerminalOutputRequest, TerminalOutputResult, TerminalResizeRequest, TerminalResizeResult,
    TerminalRuntimeState, TerminalSummary,
};
use vibe_remote::{
    RemoteConversationError, RemoteConversationSource, RemoteTerminalError, RemoteTerminalSession,
    RemoteTerminalSource,
};
use vibe_remote::{RemoteGateway, RemotePolicy, SystemClock};
use vibe_storage::{
    BeginOperation, BeginResult, ConversationGuardRecord, ConversationGuardRepository, Database,
    DeviceRepository, DeviceState, NewTerminal, ProfileRepository, ReceiptRepository,
    ReceiptResolution, ReceiptState, RemoteAccessRepository, RemoteAccessSettings, RemoteBindScope,
    RequestDigest, StorageError, TerminalBackend, TerminalRecord, TerminalRepository,
    TerminalState, WorkspaceTerminalRecord,
};

mod access;
mod automation;
mod automation_tools;
mod continuation;
mod push;
mod relay;
mod tailscale;
mod title_hints;
mod tool_slot;
use access::{RemoteRuntime, dispatch_access};

mod agy_integration;
mod claude_bridge;
mod claude_integration;
mod claude_onboarding;
mod claude_stop;
mod codex_embedded_empty;
mod codex_owner;
mod codex_send;
mod codex_stop;
mod codex_trust;
mod compaction;
mod completion;
mod conversation_close;
mod conversation_status;
mod conversation_switch;
mod conversations;
mod history_pages;
mod image_messages;
mod interactions;
mod pi_integration;
mod post_prompt;
use conversations::{
    claude_adapter, claude_api_error, codex_adapter, codex_api_error, dispatch_claude_hook,
    dispatch_conversation, find_codex_session, session_tool,
};

mod terminal_reply;
use terminal_reply::{TerminalReplyRegistry, confirmed_message_id};

mod guard_defaults;
mod guards;
use guards::{dispatch_guard, error_code_text, guard_storage_api_error};

mod branching;
mod config_files;
mod model_configs;
pub mod model_gateway;
mod past_sessions;
mod projects;
mod receipts;
mod terminal_input;
mod text_translate;
use terminal_input::{InputBegin, InputOperationWindow};
mod git;
mod workspace;
use receipts::decode_receipt;

mod lan;
mod reads;
mod storage_cleanup;
mod web_assets {
    include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));
}
mod private_profile;
mod terminal_host;

use private_profile::PrivateProfileStore;

pub use terminal_host::{
    HostLaunchConfig, HostProcessClient, HostProcessIdentity, TerminalHostClientError,
    generate_host_authentication, host_authentication_key, installed_terminal_host_executable,
    versioned_terminal_host_filename,
};

#[cfg(target_os = "macos")]
const SERVICE_ENDPOINT_NAME: &str = "service-v1.sock";
#[cfg(target_os = "windows")]
const WINDOWS_SERVICE_ENDPOINT: &str = r"\\.\pipe\vibe-keeper-service-v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    codex_post_prompt_trial: bool,
    shell_login_env_warmup: bool,
    /// ADR0567: look for newly installed tools; off when tool programs are given explicitly.
    tool_detection: bool,
    state_root: PathBuf,
    endpoint: LocalEndpoint,
    terminal_host_executable: PathBuf,
    terminal_executable: PathBuf,
    terminal_arguments: Vec<String>,
    terminal_working_directory: PathBuf,
    codex: Option<ToolRuntimeConfig>,
    claude: Option<ToolRuntimeConfig>,
    /// ADR0387: launch-only tools resolved from `PATH` with their native configuration home.
    antigravity: Option<ToolRuntimeConfig>,
    pi: Option<ToolRuntimeConfig>,
    #[cfg(target_os = "macos")]
    ipc_root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolRuntimeConfig {
    executable: PathBuf,
    home: PathBuf,
}

impl ServiceConfig {
    /// Development admission only; production remains off until complete native validation.
    #[must_use]
    pub fn with_codex_post_prompt_trial(mut self, enabled: bool) -> Self {
        self.codex_post_prompt_trial = enabled;
        self
    }

    /// Enables or disables background login-shell environment snapshots for AI fast-start (ADR0416).
    #[must_use]
    pub fn with_shell_login_env_warmup(mut self, enabled: bool) -> Self {
        self.shell_login_env_warmup = enabled;
        self
    }
    fn claude_hook_executable(&self) -> PathBuf {
        self.terminal_host_executable
            .parent()
            .unwrap_or(Path::new("."))
            .join(vibe_platform::bundled_hook_name())
    }

    /// Resolves the current user's production state and IPC locations.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform-specific current-user data root is unavailable.
    pub fn for_current_user() -> Result<Self, ServiceError> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var_os("HOME").ok_or(ServiceError::MissingUserDataRoot)?;
            let state_root =
                PathBuf::from(&home).join("Library/Application Support/local.vibe-keeper.desktop");
            let ipc_root = state_root.join("ipc");
            let endpoint = LocalEndpoint::parse(
                ipc_root
                    .join(SERVICE_ENDPOINT_NAME)
                    .to_string_lossy()
                    .into_owned(),
            )?;
            let inherited_path = std::env::var_os("PATH");
            Ok(Self {
                codex_post_prompt_trial: false,
                shell_login_env_warmup: true,
                tool_detection: true,
                state_root,
                endpoint,
                ipc_root,
                terminal_host_executable: installed_terminal_host_executable()?,
                terminal_executable: PathBuf::from("/bin/zsh"),
                terminal_arguments: Vec::new(),
                terminal_working_directory: PathBuf::from(&home),
                codex: default_tool_runtime(
                    vibe_protocol::ToolKind::Codex,
                    Path::new(&home),
                    inherited_path.as_deref(),
                ),
                claude: default_tool_runtime(
                    vibe_protocol::ToolKind::Claude,
                    Path::new(&home),
                    inherited_path.as_deref(),
                ),
                antigravity: default_tool_runtime(
                    vibe_protocol::ToolKind::Antigravity,
                    Path::new(&home),
                    inherited_path.as_deref(),
                ),
                pi: default_tool_runtime(
                    vibe_protocol::ToolKind::Pi,
                    Path::new(&home),
                    inherited_path.as_deref(),
                ),
            })
        }
        #[cfg(target_os = "windows")]
        {
            let local_app_data =
                std::env::var_os("LOCALAPPDATA").ok_or(ServiceError::MissingUserDataRoot)?;
            let user_profile = std::env::var_os("USERPROFILE")
                .map_or_else(|| PathBuf::from(&local_app_data), PathBuf::from);
            let inherited_path = std::env::var_os("PATH");
            Ok(Self {
                codex_post_prompt_trial: false,
                shell_login_env_warmup: true,
                tool_detection: true,
                state_root: PathBuf::from(&local_app_data).join("local.vibe-keeper.desktop"),
                endpoint: LocalEndpoint::parse(WINDOWS_SERVICE_ENDPOINT)?,
                terminal_host_executable: installed_terminal_host_executable()?,
                terminal_executable: PathBuf::from(
                    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                ),
                terminal_arguments: vec!["-NoLogo".to_owned()],
                terminal_working_directory: user_profile.clone(),
                codex: default_tool_runtime(
                    vibe_protocol::ToolKind::Codex,
                    &user_profile,
                    inherited_path.as_deref(),
                ),
                claude: default_tool_runtime(
                    vibe_protocol::ToolKind::Claude,
                    &user_profile,
                    inherited_path.as_deref(),
                ),
                antigravity: default_tool_runtime(
                    vibe_protocol::ToolKind::Antigravity,
                    &user_profile,
                    inherited_path.as_deref(),
                ),
                pi: default_tool_runtime(
                    vibe_protocol::ToolKind::Pi,
                    &user_profile,
                    inherited_path.as_deref(),
                ),
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        compile_error!("Vibe Keeper Service currently supports only macOS and Windows");
    }

    #[must_use]
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    #[must_use]
    pub fn database_path(&self) -> PathBuf {
        self.state_root.join("state.sqlite3")
    }

    #[must_use]
    pub const fn endpoint(&self) -> &LocalEndpoint {
        &self.endpoint
    }

    /// Replaces the installed Host and default terminal program for an isolated composition.
    ///
    /// This is used by process-level tests and development harnesses; production uses the
    /// versioned Host beside the running Service and the platform default shell.
    #[must_use]
    pub fn with_terminal_program(
        mut self,
        host_executable: PathBuf,
        executable: PathBuf,
        arguments: Vec<String>,
        working_directory: PathBuf,
    ) -> Self {
        self.terminal_host_executable = host_executable;
        self.terminal_executable = executable;
        self.terminal_arguments = arguments;
        self.terminal_working_directory = working_directory;
        self
    }

    #[must_use]
    pub fn with_tool_programs(
        mut self,
        codex: Option<(PathBuf, PathBuf)>,
        claude: Option<(PathBuf, PathBuf)>,
    ) -> Self {
        self.tool_detection = false;
        self.codex = codex.map(|(executable, home)| ToolRuntimeConfig { executable, home });
        self.claude = claude.map(|(executable, home)| ToolRuntimeConfig { executable, home });
        self
    }

    /// ADR0387/ADR0388: configures the launch-only Antigravity CLI and pi programs explicitly.
    #[must_use]
    pub fn with_launch_only_programs(
        mut self,
        antigravity: Option<(PathBuf, PathBuf)>,
        pi: Option<(PathBuf, PathBuf)>,
    ) -> Self {
        self.tool_detection = false;
        self.antigravity =
            antigravity.map(|(executable, home)| ToolRuntimeConfig { executable, home });
        self.pi = pi.map(|(executable, home)| ToolRuntimeConfig { executable, home });
        self
    }

    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn ipc_root(&self) -> &Path {
        &self.ipc_root
    }

    #[must_use]
    pub fn isolated(state_root: PathBuf, endpoint: LocalEndpoint) -> Self {
        #[cfg(target_os = "macos")]
        let ipc_root = state_root.join("ipc");
        Self {
            codex_post_prompt_trial: false,
            shell_login_env_warmup: false,
            tool_detection: false,
            state_root,
            endpoint,
            terminal_host_executable: PathBuf::from(versioned_terminal_host_filename()),
            #[cfg(target_os = "macos")]
            terminal_executable: PathBuf::from("/bin/zsh"),
            #[cfg(target_os = "windows")]
            terminal_executable: PathBuf::from(
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            ),
            terminal_arguments: Vec::new(),
            terminal_working_directory: std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from(".")),
            codex: None,
            claude: None,
            antigravity: None,
            pi: None,
            #[cfg(target_os = "macos")]
            ipc_root,
        }
    }
}

const OUTPUT_ACK_PERSIST_INTERVAL: Duration = Duration::from_secs(5);

struct CachedHostSession {
    read: Arc<HostProcessClient>,
    control: Arc<HostProcessClient>,
    acknowledged_sequence: u64,
    delivered_sequence: u64,
    persisted_sequence: u64,
    last_persisted_at: Instant,
}

/// In-memory activity evidence for shell-first idle reclamation.
///
/// Activity is intentionally not persisted: after a Service restart the ADR-0191
/// grace period restarts at 24 hours, so old timestamps must never shorten it.
#[derive(Debug, Clone, Copy)]
struct TerminalActivity {
    last_client_contact: Instant,
    last_io: Instant,
    /// Set when an automatic reclamation attempt returned an unconfirmed tree outcome.
    /// That generation is never auto-retried; an explicit user end remains available.
    reclaim_unknown: bool,
}

/// Read-only snapshot of the idle evidence for one exact terminal generation.
#[derive(Debug, Clone, Copy)]
struct TerminalActivitySnapshot {
    client_idle: Duration,
    io_idle: Duration,
    reclaim_unknown: bool,
}

pub struct ServiceServer {
    listener: Box<dyn LocalListener>,
    state: Arc<ServiceState>,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
}

/// Private command-level environment for one replacement process (never persisted).
pub(crate) struct SpawnConfig {
    pub environment: Vec<(String, String)>,
    pub selected: Option<vibe_protocol::ModelConfigSummary>,
}

struct ServiceState {
    continuations: AsyncMutex<continuation::Plans>,
    /// ADR0358 in-memory context-source hints keyed by exact Host generation; never persisted.
    title_hints: std::sync::Mutex<
        HashMap<
            (vibe_protocol::TerminalId, vibe_protocol::HostGeneration),
            vibe_protocol::ToolSessionId,
        >,
    >,
    terminal_input_gates: Arc<codex_owner::OwnerOperations>,
    terminal_output_gates: Arc<codex_owner::OwnerOperations>,
    post_prompt: Arc<post_prompt::ObservationRuntime>,
    git: git::GitRuntime,
    codex_owner_operations: codex_owner::OwnerOperations,
    codex_post_prompt_trial: bool,
    managed_routing: AsyncMutex<model_gateway::managed::ManagedRuntime>,
    managed_routing_stop: watch::Sender<bool>,
    conversation_observations: AsyncMutex<()>,
    remote_events: Arc<vibe_remote::RemoteEventJournal>,
    conversation_reads: reads::ReadFlight<ConversationListResult>,
    completions: Mutex<completion::CompletionRuntime>,
    tailscale_https: Arc<dyn vibe_platform::TailscaleHttps>,
    self_weak: Weak<ServiceState>,
    /// Test-only record of built-in terminal launch plans. It replaces the retired system
    /// launcher fake (ADR0532) so tests can check arguments, homes and directories without a Host.
    #[cfg(test)]
    spawn_log: std::sync::Mutex<Vec<workspace::RecordedSpawn>>,
    project_operations: AsyncMutex<()>,
    native_discovery: Arc<NativeDiscoveryCaches>,
    discovery_reads: reads::ReadPool<Vec<ConversationSummary>>,
    /// ADR0517: the last display lock-owner scan, reused briefly while nothing changed.
    lock_probe: Mutex<Option<conversations::LockProbeSnapshot>>,
    /// ADR0517: bumped by agy/pi Hooks so the next list rescans lock owners at once.
    lock_events: std::sync::atomic::AtomicU64,
    detail_reads: reads::ReadPool<ConversationReadResult>,
    config_file_reads: reads::ReadPool<config_files::ConfigFileObservation>,
    database: Arc<Mutex<Database>>,
    started_at_ms: u64,
    started_at: Instant,
    transport: Arc<dyn LocalTransport>,
    credentials: Arc<dyn CredentialStore>,
    terminal_host_executable: PathBuf,
    terminal_executable: PathBuf,
    terminal_arguments: Vec<String>,
    terminal_working_directory: PathBuf,
    shell_login_env_warmup: bool,
    tool_detection: bool,
    shell_login_env: Arc<vibe_platform::ShellLoginEnvironmentCache>,
    shell_login_env_refreshing: Arc<std::sync::atomic::AtomicBool>,
    codex: tool_slot::ToolSlot,
    claude: tool_slot::ToolSlot,
    antigravity: tool_slot::ToolSlot,
    pi: tool_slot::ToolSlot,
    state_root: PathBuf,
    claude_hook_executable: PathBuf,
    claude_hook_endpoint: String,
    claude_integration: AsyncMutex<claude_integration::IntegrationRuntime>,
    /// Written once per Service process; read without waiting on Home maintenance (ADR0381).
    claude_launch_settings: std::sync::OnceLock<PathBuf>,
    /// ADR0389: live pi sessions reported by the per-launch extension.
    compactions: compaction::Jobs,
    past_sessions: past_sessions::Runtime,
    pi_sessions: Mutex<pi_integration::PiRuntime>,
    pi_launch_extension: std::sync::OnceLock<PathBuf>,
    /// ADR0418: serializes global pi extension reads, refreshes, and toggles.
    pi_global_integration: AsyncMutex<()>,
    /// ADR0401: live agy conversations reported by the per-launch private Hook.
    agy_sessions: Mutex<agy_integration::AgyRuntime>,
    /// Written once per Service process so shell launches avoid repeated hook staging (ADR0417).
    agy_launch_hooks_dir: std::sync::OnceLock<PathBuf>,
    /// ADR0418: serializes global agy plugin reads, refreshes, and toggles.
    agy_global_integration: AsyncMutex<()>,
    profiles: PrivateProfileStore,
    model_config_files: vibe_platform::ModelConfigFiles,
    remote: AsyncMutex<RemoteRuntime>,
    remote_operations: AsyncMutex<()>,
    /// M10-T114 VAPID key cached after the first load from the credential store.
    vapid: Mutex<Option<vibe_remote::push::VapidKey>>,
    remote_shutdown: watch::Sender<bool>,
    guard_operations: AsyncMutex<()>,
    terminal_association_operations: AsyncMutex<()>,
    automations: AsyncMutex<automation::AutomationRuntime>,
    conversation_operations: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    terminal_replies: Mutex<TerminalReplyRegistry>,
    host_sessions: Mutex<
        HashMap<(vibe_protocol::TerminalId, vibe_protocol::HostGeneration), CachedHostSession>,
    >,
    terminal_activity: Mutex<
        HashMap<(vibe_protocol::TerminalId, vibe_protocol::HostGeneration), TerminalActivity>,
    >,
    input_operations: Mutex<InputOperationWindow>,
    file_snapshots: Arc<Mutex<workspace::FileSnapshotCache>>,
    file_reads: Arc<Mutex<workspace::FileReadCache>>,
    claude_hooks: AsyncMutex<HashMap<PathBuf, ClaudeHookRegistry>>,
    claude_bridges: AsyncMutex<claude_bridge::Runtime>,
    interactions: AsyncMutex<interactions::InteractionRuntime>,
    codex_interactions: AsyncMutex<interactions::CodexInteractionConnections>,
    hook_processes: SystemProcessPlatform,
    window: Arc<dyn WindowPlatform>,
    window_capabilities: RwLock<WindowCapabilities>,
}

#[derive(Default)]
struct NativeDiscoveryCaches {
    empty_codex: Mutex<HashMap<PathBuf, Arc<vibe_integrations::EmptyCodexObserver>>>,
    codex: Mutex<HashMap<PathBuf, Arc<Mutex<CodexSessionDiscoveryCache>>>>,
    claude: Mutex<HashMap<PathBuf, Arc<Mutex<ClaudeSessionDiscoveryCache>>>>,
    agy: Mutex<vibe_integrations::AgyTranscriptCache>,
    pi: Mutex<vibe_integrations::PiSessionCache>,
}

impl NativeDiscoveryCaches {
    fn read_agy_transcript(
        &self,
        file: &vibe_integrations::AgyTranscriptFile,
    ) -> Result<vibe_integrations::AgyTranscript, vibe_integrations::AgyError> {
        let Ok(mut cache) = self.agy.lock() else {
            return vibe_integrations::read_agy_transcript(file);
        };
        vibe_integrations::read_agy_transcript_cached(file, &mut cache)
    }

    fn read_pi_session(
        &self,
        file: &vibe_integrations::PiSessionFile,
    ) -> Result<vibe_integrations::PiTranscript, vibe_integrations::PiError> {
        let Ok(mut cache) = self.pi.lock() else {
            return vibe_integrations::read_pi_session(file);
        };
        vibe_integrations::read_pi_session_cached(file, &mut cache)
    }
    fn empty_codex(
        &self,
        home: &Path,
    ) -> Result<Arc<vibe_integrations::EmptyCodexObserver>, ApiError> {
        let mut caches = self.empty_codex.lock().map_err(|_| internal_error())?;
        if !caches.contains_key(home) && caches.len() >= 64 {
            caches.retain(|_, observer| Arc::strong_count(observer) > 1);
            if caches.len() >= 64 {
                return Err(internal_error());
            }
        }
        Ok(Arc::clone(caches.entry(home.to_owned()).or_default()))
    }
    fn codex(&self, home: &Path) -> Result<Arc<Mutex<CodexSessionDiscoveryCache>>, ApiError> {
        discovery_cache(&self.codex, home)
    }

    fn claude(&self, home: &Path) -> Result<Arc<Mutex<ClaudeSessionDiscoveryCache>>, ApiError> {
        discovery_cache(&self.claude, home)
    }

    fn invalidate_claude_empty_agents(&self, home: &Path) {
        if let Ok(caches) = self.claude.lock()
            && let Some(cache) = caches.get(home)
            && let Ok(mut cache) = cache.lock()
        {
            cache.clear_empty_agents();
        }
    }
}

fn discovery_cache<T: Default>(
    caches: &Mutex<HashMap<PathBuf, Arc<Mutex<T>>>>,
    home: &Path,
) -> Result<Arc<Mutex<T>>, ApiError> {
    let mut caches = caches.lock().map_err(|_| internal_error())?;
    if let Some(cache) = caches.get(home) {
        return Ok(Arc::clone(cache));
    }
    if caches.len() >= 256 {
        caches.retain(|_, cache| Arc::strong_count(cache) > 1);
        if caches.len() >= 256 {
            caches.clear();
        }
    }
    let cache = Arc::new(Mutex::new(T::default()));
    caches.insert(home.to_path_buf(), Arc::clone(&cache));
    Ok(cache)
}

impl ServiceServer {
    /// Claims the current-user endpoint before opening `SQLite`.
    ///
    /// This ordering makes the endpoint the single-instance lease: a second Service cannot open or
    /// migrate the database after it loses the bind race.
    ///
    /// # Errors
    ///
    /// Returns a safe platform, filesystem, clock, or storage error.
    pub async fn bind(
        transport: Arc<dyn LocalTransport>,
        config: &ServiceConfig,
    ) -> Result<Self, ServiceError> {
        #[cfg(target_os = "macos")]
        let window: Arc<dyn WindowPlatform> =
            Arc::new(vibe_platform::macos::MacOsWindowPlatform::default());
        #[cfg(target_os = "windows")]
        let window: Arc<dyn WindowPlatform> =
            Arc::new(vibe_platform::windows::WindowsWindowPlatform::default());
        Self::bind_with_window_platform(transport, config, window).await
    }

    /// Binds a Service with an injected window adapter for isolated composition tests.
    ///
    /// # Errors
    ///
    /// Returns endpoint, state-root, credential, storage, or remote-listener setup errors.
    pub async fn bind_with_window_platform(
        transport: Arc<dyn LocalTransport>,
        config: &ServiceConfig,
        window: Arc<dyn WindowPlatform>,
    ) -> Result<Self, ServiceError> {
        Self::bind_with_platforms(transport, config, window).await
    }

    /// Binds with an injected window adapter.
    /// # Errors
    /// Returns endpoint, state-root, credential, storage, or listener setup errors.
    pub async fn bind_with_platforms(
        transport: Arc<dyn LocalTransport>,
        config: &ServiceConfig,
        window: Arc<dyn WindowPlatform>,
    ) -> Result<Self, ServiceError> {
        Self::bind_with_remote_platform(
            transport,
            config,
            window,
            Arc::new(vibe_platform::SystemTailscaleHttps::new(
                std::env::current_exe().map_err(|_| ServiceError::StateRootIo)?,
            )),
        )
        .await
    }

    /// Binds with an explicit Tailscale adapter for isolated lifecycle verification.
    /// # Errors
    /// Returns the same setup errors as `bind_with_platforms`.
    #[allow(
        clippy::too_many_lines,
        reason = "Composition root constructs one complete Service state before publishing it"
    )]
    pub async fn bind_with_remote_platform(
        transport: Arc<dyn LocalTransport>,
        config: &ServiceConfig,
        window: Arc<dyn WindowPlatform>,
        tailscale_https: Arc<dyn vibe_platform::TailscaleHttps>,
    ) -> Result<Self, ServiceError> {
        let listener = transport.bind(config.endpoint()).await?;
        prepare_state_root(config.state_root())?;
        #[cfg(target_os = "macos")]
        let credentials: Arc<dyn CredentialStore> =
            Arc::new(vibe_platform::macos::MacOsPrivateFileCredentialStore::new(
                config.state_root().join("host-credentials"),
            )?);
        #[cfg(target_os = "windows")]
        let credentials: Arc<dyn CredentialStore> =
            Arc::new(vibe_platform::windows::WindowsCredentialStore);
        let database = Database::open(config.database_path())?;
        // ADR0465: the retired pre-save local history kept copies of file contents; drop them.
        workspace::remove_retired_file_history(config.state_root());
        // ADR0467: interactive rebase was removed; drop its stale private files.
        git::remove_retired_rebase_files(config.state_root());
        // ADR0518: ADR0357 removed the Codex terminal integration; drop its private leftovers.
        storage_cleanup::remove_retired_codex_integration(config.state_root());
        let started_at = Instant::now();
        let started_at_ms = unix_time_millis()?;
        let preferences = vibe_storage::WorkspacePreferencesRepository::new(&database).get()?;
        // A persisted active projection is never evidence for a new Service generation.
        for record in vibe_storage::WorkspaceRepository::new(&database).list()? {
            if record.shell_first && record.active_session_id.is_some() {
                vibe_storage::WorkspaceRepository::new(&database).record_session_association(
                    record.terminal_id,
                    record.host_generation,
                    None,
                    &[],
                )?;
            }
        }
        let window_capabilities =
            window_capabilities_for_policy(window.as_ref(), preferences.enhanced_guard_enabled)
                .await;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let automations = automation::AutomationRuntime::load(&database, started_at_ms)?;
        let completions = completion::CompletionRuntime::load(&database);
        let state = Arc::new_cyclic(|self_weak| ServiceState {
            post_prompt: Arc::new(post_prompt::ObservationRuntime::default()),
            git: git::GitRuntime::default(),
            codex_owner_operations: codex_owner::OwnerOperations::default(),
            codex_post_prompt_trial: config.codex_post_prompt_trial,
            managed_routing: AsyncMutex::new(model_gateway::managed::ManagedRuntime::default()),
            managed_routing_stop: watch::channel(false).0,
            conversation_observations: AsyncMutex::new(()),
            remote_events: Arc::new(vibe_remote::RemoteEventJournal::default()),
            conversation_reads: reads::ReadFlight::new(),
            completions: Mutex::new(completions),
            tailscale_https,
            continuations: AsyncMutex::new(continuation::Plans::default()),
            title_hints: std::sync::Mutex::new(HashMap::new()),
            terminal_input_gates: Arc::new(codex_owner::OwnerOperations::default()),
            terminal_output_gates: Arc::new(codex_owner::OwnerOperations::default()),
            self_weak: self_weak.clone(),
            #[cfg(test)]
            spawn_log: std::sync::Mutex::default(),
            project_operations: AsyncMutex::new(()),
            native_discovery: Arc::new(NativeDiscoveryCaches::default()),
            discovery_reads: reads::ReadPool::new(Duration::from_millis(750))
                .with_run_timeout(conversations::CONVERSATION_SOURCE_DISCOVERY_TIMEOUT),
            lock_probe: Mutex::new(None),
            lock_events: std::sync::atomic::AtomicU64::new(0),
            detail_reads: reads::ReadPool::new(Duration::ZERO),
            config_file_reads: reads::ReadPool::new(Duration::ZERO),
            database: Arc::new(Mutex::new(database)),
            started_at_ms,
            started_at,
            transport,
            credentials,
            terminal_host_executable: config.terminal_host_executable.clone(),
            terminal_executable: config.terminal_executable.clone(),
            terminal_arguments: config.terminal_arguments.clone(),
            terminal_working_directory: config.terminal_working_directory.clone(),
            shell_login_env_warmup: config.shell_login_env_warmup,
            tool_detection: config.tool_detection,
            shell_login_env: Arc::new(vibe_platform::ShellLoginEnvironmentCache::new()),
            shell_login_env_refreshing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            codex: config.codex.clone().into(),
            claude: config.claude.clone().into(),
            antigravity: config.antigravity.clone().into(),
            pi: config.pi.clone().into(),
            state_root: config.state_root.clone(),
            claude_hook_executable: config.claude_hook_executable(),
            claude_hook_endpoint: config.endpoint.as_str().to_owned(),
            claude_integration: AsyncMutex::new(claude_integration::IntegrationRuntime::default()),
            claude_launch_settings: std::sync::OnceLock::new(),
            compactions: compaction::Jobs::default(),
            past_sessions: past_sessions::Runtime::default(),
            pi_sessions: Mutex::new(pi_integration::PiRuntime::default()),
            pi_launch_extension: std::sync::OnceLock::new(),
            pi_global_integration: AsyncMutex::new(()),
            agy_sessions: Mutex::new(agy_integration::AgyRuntime::default()),
            agy_launch_hooks_dir: std::sync::OnceLock::new(),
            agy_global_integration: AsyncMutex::new(()),
            profiles: PrivateProfileStore::new(config.state_root.join("profiles")),
            model_config_files: vibe_platform::ModelConfigFiles::new(
                config.state_root.join("model-configs"),
            ),
            remote: AsyncMutex::new(RemoteRuntime::default()),
            remote_operations: AsyncMutex::new(()),
            vapid: Mutex::new(None),
            remote_shutdown: watch::channel(false).0,
            guard_operations: AsyncMutex::new(()),
            terminal_association_operations: AsyncMutex::new(()),
            automations: AsyncMutex::new(automations),
            conversation_operations: Mutex::new(HashMap::new()),
            terminal_replies: Mutex::new(TerminalReplyRegistry::default()),
            host_sessions: Mutex::new(HashMap::new()),
            terminal_activity: Mutex::new(HashMap::new()),
            input_operations: Mutex::new(InputOperationWindow::default()),
            file_snapshots: Arc::new(Mutex::new(workspace::FileSnapshotCache::default())),
            file_reads: Arc::new(Mutex::new(workspace::FileReadCache::default())),
            claude_hooks: AsyncMutex::new(HashMap::new()),
            claude_bridges: AsyncMutex::new(claude_bridge::Runtime::default()),
            interactions: AsyncMutex::new(interactions::InteractionRuntime::default()),
            codex_interactions: AsyncMutex::new(
                interactions::CodexInteractionConnections::default(),
            ),
            hook_processes: SystemProcessPlatform,
            window,
            window_capabilities: RwLock::new(window_capabilities),
        });
        if state.refresh_remote_routes().await.is_err() {
            state.remote.lock().await.error = Some(lan::unavailable());
        }
        Ok(Self {
            listener,
            state,
            shutdown_tx,
            shutdown_rx,
        })
    }

    /// Serves authenticated local connections until an authorized client requests shutdown.
    ///
    /// # Errors
    ///
    /// Returns an error if the listener can no longer accept connections.
    pub async fn run(mut self) -> Result<(), ServiceError> {
        let observation_state = Arc::clone(&self.state);
        let _post_prompt_worker = GuardWorker(tokio::spawn(async move {
            observation_state.run_post_prompt_observations().await;
        }));
        let _shell_env_worker = self.state.shell_login_env_warmup.then(|| {
            let state = Arc::clone(&self.state);
            let shell = state.terminal_executable.clone();
            GuardWorker(tokio::spawn(async move {
                tokio::join!(
                    state.refresh_shell_login_environment(shell),
                    state.prewarm_shell_launch_assets(),
                );
            }))
        });
        let integration_state = Arc::clone(&self.state);
        let _integration_worker = GuardWorker(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                integration_state.reconcile_pi_integration().await;
                integration_state.reconcile_agy_integration().await;
                integration_state.reconcile_claude_integrations().await;
            }
        }));
        let automation_state = Arc::clone(&self.state);
        let _automation_worker = GuardWorker(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                automation_state.tick_automations().await;
            }
        }));
        let _storage_worker = GuardWorker(storage_cleanup::spawn_worker(Arc::clone(&self.state)));
        let reclaim_state = Arc::clone(&self.state);
        let _reclaim_worker = GuardWorker(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(10 * 60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                reclaim_state.sweep_idle_shell_first_terminals().await;
            }
        }));
        let guard_state = Arc::clone(&self.state);
        let _guard_worker = GuardWorker(tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut next_observation = tokio::time::Instant::now();
            let mut active_guard_sessions = HashSet::new();
            loop {
                tick.tick().await;
                if tokio::time::Instant::now() >= next_observation {
                    match guard_state.list_conversations().await {
                        Ok(discovered) => {
                            active_guard_sessions = discovered
                                .conversations
                                .iter()
                                .filter(|conversation| !conversation.not_started)
                                .map(|conversation| conversation.session_id.to_string())
                                .collect();
                            guard_state
                                .reconcile_and_observe_native_guards(&discovered)
                                .await;
                        }
                        Err(_) => active_guard_sessions.clear(),
                    }
                    next_observation =
                        tokio::time::Instant::now() + std::time::Duration::from_secs(2);
                }
                guard_state.tick_active_guards(&active_guard_sessions).await;
            }
        }));
        loop {
            tokio::select! {
                changed = self.shutdown_rx.changed() => {
                    if changed.is_err() || *self.shutdown_rx.borrow() {
                        break;
                    }
                }
                connection = self.listener.accept() => {
                    let connection = connection?;
                    let state = Arc::clone(&self.state);
                    let shutdown = self.shutdown_tx.clone();
                    tokio::spawn(async move {
                        let _ = serve_connection(connection, state, shutdown).await;
                    });
                }
            }
        }
        self.state.managed_routing_stop.send_replace(true);
        self.state.managed_routing.lock().await.shutdown().await;
        self.state.stop_remote_listener().await;
        Ok(())
    }
}

impl Drop for ServiceServer {
    fn drop(&mut self) {
        self.state.remote_shutdown.send_replace(true);
        self.state.managed_routing_stop.send_replace(true);
        if let Ok(runtime) = self.state.managed_routing.try_lock() {
            runtime.signal_stop();
        }
    }
}

struct GuardWorker(tokio::task::JoinHandle<()>);
impl Drop for GuardWorker {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct ServiceClient {
    connection: AsyncMutex<Box<dyn LocalConnection>>,
    hello: SystemHelloResult,
}

#[allow(clippy::missing_errors_doc)]
impl ServiceClient {
    /// Connects to the production current-user Service and authenticates as a component.
    ///
    /// # Errors
    ///
    /// Returns a safe configuration, transport, protocol, or Service error.
    pub async fn connect_current_user(
        component: ComponentKind,
    ) -> Result<Self, ServiceClientError> {
        let config = ServiceConfig::for_current_user()?;
        #[cfg(target_os = "macos")]
        let transport = vibe_platform::macos::MacOsLocalTransport::new(config.ipc_root())?;
        #[cfg(target_os = "windows")]
        let transport = vibe_platform::windows::WindowsLocalTransport::for_current_user()?;
        Self::connect(&transport, config.endpoint(), component).await
    }

    /// Connects to an explicit private endpoint and completes `system.hello`.
    ///
    /// # Errors
    ///
    /// Returns a safe transport, protocol, or remote Service error.
    pub async fn connect(
        transport: &dyn LocalTransport,
        endpoint: &LocalEndpoint,
        component: ComponentKind,
    ) -> Result<Self, ServiceClientError> {
        let connection = transport.connect(endpoint).await?;
        let request = Request::new(
            "system.hello",
            serde_json::to_value(Hello {
                component,
                component_version: env!("CARGO_PKG_VERSION").to_owned(),
                protocols: ProtocolRange::CURRENT,
                capabilities: CapabilitySet::new(if component == ComponentKind::Desktop {
                    vec![Capability::available(CapabilityId::CodexPostPromptV1)]
                } else {
                    Vec::new()
                })
                .map_err(|_| ServiceClientError::InvalidRequest)?,
            })?,
        )
        .map_err(|_| ServiceClientError::InvalidRequest)?;
        let response = exchange_connection(connection.as_ref(), &request).await?;
        let hello: SystemHelloResult = decode_client_response(response, request.request_id)?;
        if hello.service.component != ComponentKind::Service
            || hello.negotiated.version != PROTOCOL_VERSION
        {
            return Err(ServiceClientError::IdentityMismatch);
        }
        Ok(Self {
            connection: AsyncMutex::new(connection),
            hello,
        })
    }

    #[must_use]
    pub const fn hello(&self) -> &SystemHelloResult {
        &self.hello
    }

    /// Calls a typed Service RPC on the authenticated connection.
    ///
    /// # Errors
    ///
    /// Returns a safe serialization, transport, identity, or remote error.
    pub async fn call<P: serde::Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
    ) -> Result<R, ServiceClientError> {
        let request = Request::new(method, serde_json::to_value(params)?)
            .map_err(|_| ServiceClientError::InvalidRequest)?;
        let connection = self.connection.lock().await;
        let response = exchange_connection(connection.as_ref(), &request).await?;
        decode_client_response(response, request.request_id)
    }

    /// Reads the live Service status.
    ///
    /// # Errors
    ///
    /// Returns a safe transport, serialization, identity, or remote Service error.
    pub async fn system_state(&self) -> Result<SystemStateResult, ServiceClientError> {
        self.call("system.state", serde_json::json!({})).await
    }

    /// Requests an orderly Service shutdown. The Service only accepts this from Desktop/CLI
    /// clients after the hello handshake has completed.
    pub async fn system_shutdown(&self) -> Result<SystemShutdownResult, ServiceClientError> {
        self.call("system.shutdown", serde_json::json!({})).await
    }

    /// Stops the Service so an update can replace its files (ADR0585). Unlike
    /// [`Self::system_shutdown`] the exit strategy is not applied: guards stay on and
    /// built-in terminals keep running in their own Hosts.
    pub async fn stop_for_update(&self) -> Result<SystemShutdownResult, ServiceClientError> {
        self.call("system.stop_for_update", serde_json::json!({}))
            .await
    }

    /// Lists persisted terminal summaries.
    ///
    /// # Errors
    ///
    /// Returns a safe transport, serialization, identity, or remote Service error.
    pub async fn terminal_list(&self) -> Result<TerminalListResult, ServiceClientError> {
        self.call("terminal.list", serde_json::json!({})).await
    }

    /// Creates a managed terminal through the Service.
    ///
    /// # Errors
    ///
    /// Returns a safe transport, serialization, identity, or remote Service error.
    pub async fn terminal_create(
        &self,
        request: TerminalCreateRequest,
    ) -> Result<TerminalCreateResult, ServiceClientError> {
        self.call("terminal.create", request).await
    }

    /// Reads an authenticated bounded terminal output chunk.
    ///
    /// # Errors
    ///
    /// Returns a safe transport, serialization, identity, or remote Service error.
    pub async fn terminal_output(
        &self,
        request: TerminalOutputRequest,
    ) -> Result<TerminalOutputResult, ServiceClientError> {
        self.call("terminal.output", request).await
    }

    /// Confirms the caller's consumed cursor, then reads the next bounded chunk.
    ///
    /// # Errors
    /// Returns a transport, identity, future-cursor, or remote Service error.
    pub async fn terminal_output_consumed(
        &self,
        request: TerminalOutputRequest,
    ) -> Result<TerminalOutputResult, ServiceClientError> {
        self.call("terminal.output_consumed", request).await
    }

    /// Submits one idempotent input stage.
    ///
    /// # Errors
    ///
    /// Returns a safe transport, serialization, identity, outcome, or remote Service error.
    pub async fn terminal_input(
        &self,
        request: TerminalInputRequest,
    ) -> Result<TerminalInputResult, ServiceClientError> {
        self.call("terminal.input", request).await
    }

    /// Applies a terminal size through the Service.
    ///
    /// # Errors
    ///
    /// Returns a safe transport, serialization, identity, outcome, or remote Service error.
    pub async fn terminal_resize(
        &self,
        request: TerminalResizeRequest,
    ) -> Result<TerminalResizeResult, ServiceClientError> {
        self.call("terminal.resize", request).await
    }

    /// Ends the exact terminal Host generation.
    ///
    /// # Errors
    ///
    /// Returns a safe transport, serialization, identity, outcome, or remote Service error.
    pub async fn terminal_end(
        &self,
        request: TerminalEndRequest,
    ) -> Result<TerminalEndResult, ServiceClientError> {
        self.call("terminal.end", request).await
    }

    pub async fn completion_clear(
        &self,
        targets: Vec<(String, String)>,
    ) -> Result<usize, ServiceClientError> {
        self.call("conversation.completion.clear", targets).await
    }

    pub async fn conversation_list(&self) -> Result<ConversationListResult, ServiceClientError> {
        self.call("conversation.list", serde_json::json!({})).await
    }

    pub async fn conversation_read(
        &self,
        request: ConversationReadRequest,
    ) -> Result<ConversationReadResult, ServiceClientError> {
        self.call("conversation.read", request).await
    }

    /// Reads the bounded final assistant for one terminal turn.
    ///
    /// # Errors
    ///
    /// Returns a safe transport, serialization, identity, or remote Service error.
    pub async fn conversation_terminal_reply(
        &self,
        request: ConversationTerminalReplyRequest,
    ) -> Result<ConversationTerminalReplyResult, ServiceClientError> {
        self.call("conversation.terminal_reply.read", request).await
    }

    pub async fn conversation_send(
        &self,
        request: ConversationSendRequest,
    ) -> Result<ConversationSendResult, ServiceClientError> {
        self.call("conversation.send", request).await
    }

    pub async fn conversation_stop(
        &self,
        request: ConversationStopRequest,
    ) -> Result<ConversationStopResult, ServiceClientError> {
        self.call("conversation.stop", request).await
    }

    pub async fn conversation_terminate(
        &self,
        request: ConversationTerminateRequest,
    ) -> Result<ConversationTerminateResult, ServiceClientError> {
        self.call("conversation.terminate", request).await
    }

    pub async fn conversation_close(
        &self,
        request: vibe_protocol::ConversationCloseRequest,
    ) -> Result<vibe_protocol::ConversationCloseResult, ServiceClientError> {
        self.call("conversation.close", request).await
    }

    pub async fn conversation_terminate_preview(
        &self,
        request: ConversationTerminatePreviewRequest,
    ) -> Result<ConversationTerminatePreviewResult, ServiceClientError> {
        self.call("conversation.terminate.preview", request).await
    }

    pub async fn conversation_fork(
        &self,
        request: ConversationForkRequest,
    ) -> Result<ConversationForkResult, ServiceClientError> {
        self.call("conversation.fork", request).await
    }

    pub async fn access_status(&self) -> Result<AccessStatusResult, ServiceClientError> {
        self.call("access.status", serde_json::json!({})).await
    }

    pub async fn access_configure(
        &self,
        request: AccessConfigureRequest,
    ) -> Result<AccessConfigureResult, ServiceClientError> {
        self.call("access.configure", request).await
    }

    pub async fn access_pair(&self) -> Result<AccessPairResult, ServiceClientError> {
        self.call("access.pair", serde_json::json!({})).await
    }

    pub async fn access_pair_status(
        &self,
        pairing_id: uuid::Uuid,
    ) -> Result<AccessPairStatusResult, ServiceClientError> {
        self.call("access.pair.status", AccessPairStatusRequest { pairing_id })
            .await
    }

    pub async fn access_devices(&self) -> Result<AccessDevicesResult, ServiceClientError> {
        self.call("access.devices", serde_json::json!({})).await
    }

    pub async fn access_revoke(
        &self,
        request: AccessRevokeRequest,
    ) -> Result<AccessRevokeResult, ServiceClientError> {
        self.call("access.revoke", request).await
    }

    pub async fn guard_list(&self) -> Result<GuardListResult, ServiceClientError> {
        self.call("guard.list", serde_json::json!({})).await
    }

    pub async fn guard_configure(
        &self,
        request: GuardConfigureRequest,
    ) -> Result<GuardConfigureResult, ServiceClientError> {
        self.call("guard.configure", request).await
    }

    pub async fn guard_failure(
        &self,
        request: GuardFailureRequest,
    ) -> Result<GuardConfigureResult, ServiceClientError> {
        self.call("guard.failure", request).await
    }

    pub async fn guard_review(
        &self,
        request: GuardReviewRequest,
    ) -> Result<GuardConfigureResult, ServiceClientError> {
        self.call("guard.review", request).await
    }
}

fn client_response_timeout(method: &str) -> Option<Duration> {
    // The Git helper waits for the user; the Service bounds that wait (ADR0457).
    if matches!(method, "workspace.open_file_with" | "git.helper.askpass") {
        None
    } else if method == "text.translate" {
        Some(text_translate::CLIENT_TIMEOUT)
    } else {
        Some(Duration::from_secs(35))
    }
}

async fn exchange_connection(
    connection: &dyn LocalConnection,
    request: &Request<Value>,
) -> Result<Response<Value>, ServiceClientError> {
    connection.send(&serde_json::to_vec(request)?).await?;
    let bytes = if let Some(budget) = client_response_timeout(request.method.as_str()) {
        tokio::time::timeout(budget, connection.receive())
            .await
            .map_err(|_| ServiceClientError::Timeout)??
    } else {
        connection.receive().await?
    };
    Ok(serde_json::from_slice(&bytes)?)
}

fn decode_client_response<R: DeserializeOwned>(
    response: Response<Value>,
    expected_request_id: vibe_protocol::RequestId,
) -> Result<R, ServiceClientError> {
    match response {
        Response::Success(SuccessResponse {
            request_id, result, ..
        }) if request_id == expected_request_id => Ok(serde_json::from_value(result)?),
        Response::Success(_) => Err(ServiceClientError::IdentityMismatch),
        Response::Failure(failure) => Err(ServiceClientError::Remote(failure.error)),
    }
}

async fn serve_connection(
    connection: Box<dyn LocalConnection>,
    state: Arc<ServiceState>,
    shutdown: watch::Sender<bool>,
) -> Result<(), ServiceError> {
    let mut peer: Option<Hello> = None;
    loop {
        let Ok(bytes) = connection.receive().await else {
            return Ok(());
        };
        let request: Request<Value> = serde_json::from_slice(&bytes)?;
        let (response, stop) = dispatch(&request, &mut peer, &state).await;
        if vibe_platform::stderr_logging_enabled()
            && let Response::Failure(failure) = &response
        {
            vibe_platform::log_stderr_event(
                "vibe-service",
                "rpc_error",
                &format!("method={} code={:?}", request.method, failure.error.code),
            );
        }
        connection.send(&serde_json::to_vec(&response)?).await?;
        if stop {
            let _ = shutdown.send(true);
            return Ok(());
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn dispatch(
    request: &Request<Value>,
    peer: &mut Option<Hello>,
    state: &ServiceState,
) -> (Response<Value>, bool) {
    if request.protocol != PROTOCOL_VERSION {
        return (
            failure(
                request,
                ErrorCode::ProtocolMismatch,
                "request protocol is not supported",
            ),
            false,
        );
    }

    if request.method.as_str().starts_with("pi.integration.") {
        return (
            pi_integration::global::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }
    if request.method.as_str().starts_with("agy.integration.") {
        return (
            agy_integration::global::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }
    if request.method.as_str().starts_with("claude.integration.") {
        return (
            claude_integration::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }
    if peer.is_some() && request.method.as_str().starts_with("codex.title_config.") {
        return (
            title_hints::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }

    if peer.is_some() && request.method.as_str().starts_with("terminal.") {
        return (
            dispatch_terminal(request, peer.as_ref(), state).await,
            false,
        );
    }

    if peer.is_some()
        && request
            .method
            .as_str()
            .starts_with("workspace.preferences.")
    {
        return (
            dispatch_workspace(request, peer.as_ref(), state).await,
            false,
        );
    }

    if request.method.as_str().starts_with("continuation.") {
        return (
            continuation::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }

    if request.method.as_str().starts_with("model_routing.") {
        return (
            model_gateway::catalog::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }
    if request.method.as_str().starts_with("text.") {
        return (
            text_translate::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }
    if peer.is_some() && request.method.as_str().starts_with("model_config.") {
        return (
            model_configs::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }
    if peer.is_some() && request.method.as_str().starts_with("profile.") {
        return (
            Response::failure(
                request.request_id,
                ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "tool profile management has been removed",
                    false,
                ),
            ),
            false,
        );
    }

    if peer.is_some() && request.method.as_str().starts_with("automation.") {
        return (
            automation::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }
    if peer.is_some()
        && (request.method.as_str().starts_with("project.")
            || request.method.as_str() == "session.directory_forget")
    {
        return (
            projects::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }
    // ADR0453: Git workbench methods for local business clients.
    if peer.is_some() && request.method.as_str().starts_with("git.") {
        return (git::dispatch(request, peer.as_ref(), state).await, false);
    }
    // ADR0439: scratch texts share the workspace dispatcher and its local-client check.
    if peer.is_some()
        && (request.method.as_str().starts_with("workspace.")
            || request.method.as_str().starts_with("scratch."))
    {
        return (
            workspace::dispatch(request, peer.as_ref(), state).await,
            false,
        );
    }
    if peer.is_some() && request.method.as_str().starts_with("conversation.") {
        return (
            dispatch_conversation(request, peer.as_ref(), state).await,
            false,
        );
    }

    if peer.is_some()
        && matches!(
            request.method.as_str(),
            "pi.hook.event" | "pi.hook.poll" | "pi.hook.ack"
        )
    {
        return (dispatch_pi_hook(request, peer.as_ref(), state).await, false);
    }

    if peer.is_some()
        && matches!(
            request.method.as_str(),
            "agy.hook.event" | "agy.hook.guard" | "agy.hook.question"
        )
    {
        return (
            dispatch_agy_hook(request, peer.as_ref(), state).await,
            false,
        );
    }

    if peer.is_some() && request.method.as_str().starts_with("claude.hook.") {
        return (
            dispatch_claude_hook(request, peer.as_ref(), state).await,
            false,
        );
    }

    if peer.is_some() && request.method.as_str().starts_with("access.") {
        return (dispatch_access(request, peer.as_ref(), state).await, false);
    }

    if peer.is_some() && request.method.as_str().starts_with("guard.") {
        return (dispatch_guard(request, peer.as_ref(), state).await, false);
    }

    match request.method.as_str() {
        "system.hello" => match decode_params::<Hello>(request) {
            Ok(client) => match ProtocolRange::CURRENT.negotiate(client.protocols) {
                Ok(negotiated) => {
                    if let Some(existing) = peer {
                        if existing != &client {
                            return (
                                failure(
                                    request,
                                    ErrorCode::Conflict,
                                    "connection identity cannot change",
                                ),
                                false,
                            );
                        }
                    } else {
                        *peer = Some(client);
                    }
                    let result = SystemHelloResult {
                        service: service_hello(state),
                        negotiated,
                    };
                    (success(request, result), false)
                }
                Err(error) => (Response::failure(request.request_id, error), false),
            },
            Err(error) => (Response::failure(request.request_id, error), false),
        },
        _ if peer.is_none() => (
            failure(
                request,
                ErrorCode::Unauthorized,
                "system.hello is required before this method",
            ),
            false,
        ),
        "system.state" => match require_empty_params(request) {
            Ok(()) => match state.snapshot() {
                Ok(result) => (success(request, result), false),
                Err(()) => (
                    failure(request, ErrorCode::Internal, "service state is unavailable"),
                    false,
                ),
            },
            Err(error) => (Response::failure(request.request_id, error), false),
        },
        "system.stop_for_update" => {
            if !peer
                .as_ref()
                .is_some_and(|hello| hello.component == ComponentKind::Desktop)
            {
                return (
                    failure(
                        request,
                        ErrorCode::Forbidden,
                        "component cannot update the service",
                    ),
                    false,
                );
            }
            match require_empty_params(request) {
                Ok(()) => (
                    success(request, SystemShutdownResult { accepted: true }),
                    true,
                ),
                Err(error) => (Response::failure(request.request_id, error), false),
            }
        }
        "system.shutdown" => {
            let authorized = peer.as_ref().is_some_and(|hello| {
                matches!(hello.component, ComponentKind::Desktop | ComponentKind::Cli)
            });
            if !authorized {
                return (
                    failure(
                        request,
                        ErrorCode::Forbidden,
                        "component cannot shut down the service",
                    ),
                    false,
                );
            }
            match require_empty_params(request) {
                Ok(()) => {
                    if let Err(error) = state.apply_exit_strategy().await {
                        return (Response::failure(request.request_id, error), false);
                    }
                    (
                        success(request, SystemShutdownResult { accepted: true }),
                        true,
                    )
                }
                Err(error) => (Response::failure(request.request_id, error), false),
            }
        }
        _ => (
            failure(request, ErrorCode::InvalidRequest, "unknown RPC method"),
            false,
        ),
    }
}

async fn dispatch_terminal(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_terminal_client(peer) {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "terminal.create" => match decode_params::<TerminalCreateRequest>(request) {
            Ok(params) => state
                .create_terminal(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "terminal.launch" => match decode_params::<vibe_protocol::TerminalLaunchRequest>(request) {
            Ok(params) => state
                .create_terminal_planned(params.create.clone(), Some(params))
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "terminal.list" => match require_empty_params(request) {
            Ok(()) => state.list_terminals().and_then(serialize_result),
            Err(error) => Err(error),
        },
        "terminal.output" => match decode_params::<TerminalOutputRequest>(request) {
            Ok(params) => state
                .terminal_output(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "terminal.output_consumed" => match decode_params::<TerminalOutputRequest>(request) {
            Ok(params) => state
                .read_terminal_output(params, true)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "terminal.input" => match decode_params::<TerminalInputRequest>(request) {
            Ok(params) => state
                .terminal_input(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "terminal.resize" => match decode_params::<TerminalResizeRequest>(request) {
            Ok(params) => state
                .terminal_resize(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "terminal.end" => match decode_params::<TerminalEndRequest>(request) {
            Ok(params) => state.end_terminal(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        _ => Err(invalid_request("unknown RPC method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

async fn dispatch_workspace(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_business_client(peer, "manage workspace preferences") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "workspace.preferences.get" => require_empty_params(request)
            .and_then(|()| state.workspace_preferences())
            .and_then(serialize_result),
        "workspace.preferences.save" => {
            match decode_params::<vibe_protocol::WorkspacePreferencesSaveRequest>(request) {
                Ok(params) => state
                    .save_workspace_preferences(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        _ => Err(invalid_request("unknown RPC method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

fn serialize_result<T: serde::Serialize>(result: T) -> Result<Value, ApiError> {
    serde_json::to_value(result).map_err(|_| internal_error())
}

impl ServiceState {
    async fn apply_exit_strategy(&self) -> Result<(), ApiError> {
        let strategy = self.workspace_preferences()?.exit_strategy;
        if matches!(strategy, vibe_protocol::ExitStrategy::KeepRunning) {
            return Ok(());
        }
        let records = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            ConversationGuardRepository::new(&database)
                .list()
                .map_err(guard_storage_api_error)?
        };
        if matches!(
            strategy,
            vibe_protocol::ExitStrategy::StopGuards | vibe_protocol::ExitStrategy::StopAll
        ) {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let repository = ConversationGuardRepository::new(&database);
            for record in records {
                let _ = repository.disable(&record.tool_session_id, Some(record.revision));
            }
        }
        if matches!(strategy, vibe_protocol::ExitStrategy::StopAll) {
            let terminals = self.list_terminals()?.terminals;
            for terminal in terminals {
                if matches!(
                    terminal.state,
                    TerminalRuntimeState::Running | TerminalRuntimeState::Unknown
                ) {
                    let _ = self
                        .end_terminal(TerminalEndRequest {
                            terminal_id: terminal.terminal_id,
                            host_generation: terminal.host_generation,
                            operation_id: vibe_protocol::OperationId::new(),
                        })
                        .await;
                }
            }
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<SystemStateResult, ()> {
        let database = self.database.lock().map_err(|_| ())?;
        let schema_version = database.schema_version().map_err(|_| ())?;
        Ok(SystemStateResult {
            status: ServiceRuntimeStatus::Ready,
            component_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol: PROTOCOL_VERSION,
            schema_version,
            started_at_ms: self.started_at_ms,
        })
    }

    fn list_terminals(&self) -> Result<TerminalListResult, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let terminals = TerminalRepository::new(&database)
            .list()
            .map_err(storage_api_error)?
            .into_iter()
            .map(|record| terminal_summary(&record))
            .collect();
        Ok(TerminalListResult { terminals })
    }

    fn workspace_preferences(&self) -> Result<vibe_protocol::WorkspacePreferences, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        vibe_storage::WorkspacePreferencesRepository::new(&database)
            .get()
            .map_err(storage_api_error)
    }

    /// The interface language for text this Service renders on behalf of its clients.
    fn locale(&self) -> vibe_protocol::Locale {
        let preference = self.workspace_preferences().map_or_else(
            |_| vibe_protocol::LocalePreference::default(),
            |preferences| preferences.locale,
        );
        // The tests assert Simplified Chinese copy, whatever language the machine uses.
        let system = if cfg!(test) {
            Some("zh-CN".to_owned())
        } else {
            vibe_platform::system_locale()
        };
        vibe_protocol::Locale::resolve(preference, system.as_deref())
    }

    fn window_capabilities_snapshot(&self) -> WindowCapabilities {
        self.window_capabilities.read().map_or_else(
            |_| {
                WindowCapabilities::all_unavailable(
                    CapabilityReason::TemporarilyUnavailable,
                    "window capability state is unavailable",
                )
            },
            |capabilities| capabilities.clone(),
        )
    }

    async fn save_workspace_preferences(
        &self,
        request: vibe_protocol::WorkspacePreferencesSaveRequest,
    ) -> Result<vibe_protocol::WorkspacePreferences, ApiError> {
        if let Some(result) = self.begin_or_replay(
            "workspace.preferences.save",
            "workspace",
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let enhanced_guard_enabled = request.preferences.enhanced_guard_enabled;
        let mut policy_changed = false;
        let outcome = (|| {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let repository = vibe_storage::WorkspacePreferencesRepository::new(&database);
            let previous = repository.get().map_err(storage_api_error)?;
            let saved = repository
                .save(request.expected_revision, request.preferences)
                .map_err(storage_api_error)?;
            policy_changed = previous.enhanced_guard_enabled != enhanced_guard_enabled;
            Ok(saved)
        })();
        let result = self.finish_conversation_action(request.operation_id, outcome)?;
        if policy_changed {
            self.refresh_window_capabilities(enhanced_guard_enabled)
                .await;
        }
        Ok(result)
    }

    async fn refresh_window_capabilities(&self, enhanced_guard_enabled: bool) {
        let capabilities =
            window_capabilities_for_policy(self.window.as_ref(), enhanced_guard_enabled).await;
        if let Ok(mut current) = self.window_capabilities.write() {
            *current = capabilities;
        }
    }

    #[allow(clippy::type_complexity)]
    fn terminal_launch_plan(
        &self,
        selection: Option<&vibe_protocol::TerminalLaunchRequest>,
    ) -> Result<
        (
            PathBuf,
            Vec<String>,
            Option<(vibe_protocol::ToolKind, PathBuf)>,
        ),
        ApiError,
    > {
        let Some(selection) = selection else {
            return Ok((
                self.terminal_executable.clone(),
                self.terminal_arguments.clone(),
                None,
            ));
        };
        if selection.profile_id.is_some() || selection.expected_revision.is_some() {
            return Err(ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "launching with a tool profile has been removed",
                false,
            ));
        }
        let base = self.tool_runtime(selection.tool).ok_or_else(|| {
            ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "tool executable is unavailable",
                false,
            )
        })?;
        let home = base.home.clone();
        let arguments = if selection.tool == vibe_protocol::ToolKind::Codex
            && CodexAdapter::new(&base.executable, &base.home)
                .is_ok_and(|adapter| adapter.supports_no_daemon())
        {
            vec!["--no-daemon".to_owned()]
        } else {
            Vec::new()
        };
        let home = match selection.tool {
            vibe_protocol::ToolKind::Codex => CodexAdapter::new(&base.executable, home)
                .map_err(codex_api_error)?
                .home()
                .to_path_buf(),
            vibe_protocol::ToolKind::Claude => ClaudeAdapter::new(&base.executable, home)
                .map_err(claude_api_error)?
                .home()
                .to_path_buf(),
            vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => {
                return Err(crate::tool_not_integrated());
            }
        };
        Ok((
            base.executable.clone(),
            arguments,
            Some((selection.tool, home)),
        ))
    }

    async fn create_terminal(
        &self,
        request: TerminalCreateRequest,
    ) -> Result<TerminalCreateResult, ApiError> {
        self.create_terminal_planned(request, None).await
    }

    #[allow(clippy::too_many_lines)]
    async fn create_terminal_planned(
        &self,
        request: TerminalCreateRequest,
        tool_launch: Option<vibe_protocol::TerminalLaunchRequest>,
    ) -> Result<TerminalCreateResult, ApiError> {
        if let Some(name) = request.display_name.as_deref()
            && (name.trim().is_empty() || name.len() > 160)
        {
            return Err(invalid_request("terminal display name is invalid"));
        }
        validate_size(&request.initial_size)?;
        let method = if tool_launch.is_some() {
            "terminal.launch"
        } else {
            "terminal.create"
        };
        let fingerprint = tool_launch.as_ref().map_or_else(
            || serde_json::json!(&request),
            |launch| serde_json::json!(launch),
        );
        if let Some(result) =
            self.begin_or_replay(method, method, None, request.operation_id, &fingerprint)?
        {
            return decode_receipt(result);
        }

        let Ok(working_directory) = request
            .working_directory
            .as_deref()
            .unwrap_or(&self.terminal_working_directory)
            .canonicalize()
        else {
            self.resolve_failed(request.operation_id, "invalid_request")?;
            return Err(invalid_request("terminal working directory is unavailable"));
        };
        if !working_directory.is_dir() {
            self.resolve_failed(request.operation_id, "invalid_request")?;
            return Err(invalid_request("terminal working directory is unavailable"));
        }

        let (executable, arguments, tool_home) =
            match self.terminal_launch_plan(tool_launch.as_ref()) {
                Ok(plan) => plan,
                Err(error) => {
                    self.resolve_failed(request.operation_id, error_code_text(&error))?;
                    return Err(error);
                }
            };

        self.spawn_terminal(
            request,
            workspace::TerminalSpawnPlan {
                codex_runtime: None,
                executable,
                arguments,
                tool_home,
                working_directory,
                workspace: None,
                shell_first: false,
                shell_only: false,
                shell: None,
            },
        )
        .await
    }

    #[allow(clippy::too_many_lines)]
    async fn spawn_terminal(
        &self,
        request: TerminalCreateRequest,
        plan: workspace::TerminalSpawnPlan,
    ) -> Result<TerminalCreateResult, ApiError> {
        self.spawn_terminal_routed(request, plan, None).await
    }

    fn resolve_shell_fast_start(
        &self,
        shell_first: bool,
        shell_only: bool,
        inherit_environment: bool,
        shell: Option<&Path>,
    ) -> Option<Vec<(String, String)>> {
        if !shell_first || shell_only || !inherit_environment || !self.shell_login_env_warmup {
            return None;
        }
        let shell = shell?;
        if let Some(hit) = self.shell_login_env.lookup_if_valid(shell) {
            if hit.needs_refresh {
                self.trigger_shell_login_environment_refresh(shell.to_path_buf());
            }
            return Some(hit.environment.entries().to_vec());
        }
        self.trigger_shell_login_environment_refresh(shell.to_path_buf());
        None
    }

    async fn prewarm_shell_launch_assets(&self) {
        let _ = self.claude_launch_settings().await;
        let _ = self.pi_shell_environment().await;
        let _ = self.agy_shell_environment().await;
    }

    fn trigger_shell_login_environment_refresh(&self, shell: PathBuf) {
        if let Some(state) = self.self_weak.upgrade() {
            tokio::spawn(async move {
                state.refresh_shell_login_environment(shell).await;
            });
        }
    }

    async fn refresh_shell_login_environment(&self, shell: PathBuf) {
        use std::sync::atomic::Ordering;
        struct ResetFlag(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for ResetFlag {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        if self
            .shell_login_env_refreshing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let _guard = ResetFlag(Arc::clone(&self.shell_login_env_refreshing));
        let cache = Arc::clone(&self.shell_login_env);
        let _ = tokio::task::spawn_blocking(move || cache.refresh_blocking(&shell)).await;
    }

    #[allow(clippy::too_many_lines)]
    async fn spawn_terminal_routed(
        &self,
        request: TerminalCreateRequest,
        plan: workspace::TerminalSpawnPlan,
        routed: Option<&model_gateway::managed::Frontend>,
    ) -> Result<TerminalCreateResult, ApiError> {
        self.spawn_terminal_prepared(request, plan, routed, None)
            .await
    }

    #[allow(clippy::too_many_lines)]
    async fn spawn_terminal_prepared(
        &self,
        request: TerminalCreateRequest,
        plan: workspace::TerminalSpawnPlan,
        routed: Option<&model_gateway::managed::Frontend>,
        private_environment: Option<SpawnConfig>,
    ) -> Result<TerminalCreateResult, ApiError> {
        let private_launch = private_environment.is_some();
        #[cfg(test)]
        if let Ok(mut log) = self.spawn_log.lock() {
            log.push(workspace::RecordedSpawn {
                arguments: plan.arguments.clone(),
                working_directory: plan.working_directory.clone(),
                tool_home: plan.tool_home.clone(),
                shell_only: plan.shell_only,
            });
        }
        let workspace::TerminalSpawnPlan {
            codex_runtime,
            executable,
            arguments,
            tool_home,
            working_directory,
            workspace,
            shell_first,
            shell_only,
            shell,
        } = plan;
        let workspace_metadata = workspace.is_some();
        let terminal_id = vibe_protocol::TerminalId::new();
        let host_generation = vibe_protocol::HostGeneration::new();
        // Tag Codex launches from this workspace so the native session is never listed as an
        // external terminal, including after the Host exits and the shared daemon keeps its lock.
        let codex_launch = match workspace.as_ref() {
            Some((tool, _)) => *tool == Some(vibe_protocol::ToolKind::Codex),
            None => tool_home
                .as_ref()
                .is_some_and(|(tool, _)| *tool == vibe_protocol::ToolKind::Codex),
        };
        let mut environment = routed.map_or_else(Vec::new, |frontend| frontend.environment.clone());
        let selected = private_environment
            .as_ref()
            .and_then(|p| p.selected.clone());
        environment.extend(private_environment.map_or_else(Vec::new, |p| p.environment));
        // The built-in shell's `claude` function injects these Hooks into manual starts.
        if shell_first && let Some(settings) = self.claude_launch_settings().await {
            environment.push((
                vibe_platform::CLAUDE_LAUNCH_SETTINGS_ENV.to_owned(),
                settings.to_string_lossy().into_owned(),
            ));
        }
        // ADR0392/ADR0414: built-in shell functions inject per-launch pi extension and agy Hooks.
        if shell_first {
            environment.extend(self.pi_shell_environment().await);
            environment.extend(self.agy_shell_environment().await);
        }
        if codex_launch {
            environment.push((
                "CODEX_INTERNAL_ORIGINATOR_OVERRIDE".to_owned(),
                vibe_integrations::embedded_terminal_originator(
                    &terminal_id.to_string(),
                    &host_generation.to_string(),
                ),
            ));
        }
        let endpoint = match self.host_endpoint(host_generation) {
            Ok(endpoint) => endpoint,
            Err(error) => {
                self.resolve_failed(
                    request.operation_id,
                    if private_launch {
                        "replacement_start_failed"
                    } else {
                        "internal"
                    },
                )?;
                return Err(error);
            }
        };
        // Shell-first terminals need a private endpoint for the bootstrap helper. Legacy
        // terminals never start a helper, so they keep the old startup shape.
        let bootstrap_endpoint = if shell_first {
            match self.host_bootstrap_endpoint(host_generation) {
                Ok(endpoint) => Some(endpoint.as_str().to_owned()),
                Err(error) => {
                    self.resolve_failed(
                        request.operation_id,
                        if private_launch {
                            "replacement_start_failed"
                        } else {
                            "internal"
                        },
                    )?;
                    return Err(error);
                }
            }
        } else {
            None
        };
        let authentication = match generate_host_authentication() {
            Ok(authentication) => authentication,
            Err(error) => {
                self.resolve_failed(
                    request.operation_id,
                    if private_launch {
                        "replacement_start_failed"
                    } else {
                        "internal"
                    },
                )?;
                return Err(platform_api_error(error));
            }
        };
        let credential_key = match host_authentication_key(host_generation) {
            Ok(key) => key,
            Err(error) => {
                self.resolve_failed(
                    request.operation_id,
                    if private_launch {
                        "replacement_start_failed"
                    } else {
                        "internal"
                    },
                )?;
                return Err(platform_api_error(error));
            }
        };
        if let Err(error) = self
            .credentials
            .store(&credential_key, &authentication)
            .await
        {
            self.resolve_failed(
                request.operation_id,
                if private_launch {
                    "replacement_start_failed"
                } else {
                    "capability_unavailable"
                },
            )?;
            return Err(platform_api_error(error));
        }
        let command = executable
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("shell")
            .to_owned();
        let display_name = request
            .display_name
            .unwrap_or_else(|| format!("Terminal {}", &terminal_id.to_string()[..8]));
        let new_terminal = NewTerminal {
            terminal_id,
            host_generation,
            backend: TerminalBackend::ManagedHost,
            endpoint: endpoint.as_str().to_owned(),
            process_id: None,
            process_started_at: None,
            display_name,
            working_directory: working_directory.to_string_lossy().into_owned(),
            command,
        };
        let creation = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            TerminalRepository::new(&database)
                .create_with_host(&new_terminal)
                .and_then(|_| {
                    if let Some((tool, context_session_id)) = workspace {
                        vibe_storage::WorkspaceRepository::new(&database).save(
                            &vibe_storage::WorkspaceTerminalRecord {
                                integration: codex_runtime.as_ref().map_or(
                                    vibe_protocol::TerminalIntegration::Legacy,
                                    |runtime| {
                                        vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
                                            runtime_generation: runtime.runtime_generation,
                                            capabilities:
                                                vibe_protocol::PostPromptCapabilities::default(),
                                            recent: None,
                                            origins: Vec::new(),
                                        }
                                    },
                                ),
                                terminal_id,
                                host_generation,
                                tool,
                                tool_home: tool_home.clone(),
                                context_session_id,
                                child_process_id: None,
                                child_process_started_at: None,
                                linked_session_id: None,
                                shell_first,
                                active_session_id: None,
                                associated_session_ids: Vec::new(),
                            },
                        )?;
                    }
                    Ok(())
                })
        };
        if let Err(error) = creation {
            let _ = self.mark_terminal_state(terminal_id, TerminalState::Ended);
            let _ = self.credentials.delete(&credential_key).await;
            self.resolve_failed(
                request.operation_id,
                if private_launch {
                    "replacement_start_failed"
                } else {
                    "internal"
                },
            )?;
            return Err(storage_api_error(error));
        }

        let inherit_environment = routed.is_none();
        let deferred_login_environment = self.resolve_shell_fast_start(
            shell_first,
            shell_only,
            inherit_environment,
            shell.as_deref(),
        );
        let launch = HostLaunchConfig {
            codex_runtime,
            host_executable: self.terminal_host_executable.clone(),
            endpoint,
            terminal_id,
            host_generation,
            executable,
            arguments,
            tool_home,
            working_directory,
            initial_size: request.initial_size,
            output_capacity: 1024 * 1024,
            environment,
            deferred_login_environment,
            inherit_environment,
            shell_first,
            shell_only,
            shell,
            bootstrap_endpoint,
        };
        let client = match HostProcessClient::launch(
            self.transport.as_ref(),
            &launch,
            &authentication,
        )
        .await
        {
            Ok(client) => client,
            Err(error) => {
                if private_launch {
                    // A failed handshake does not prove the newly launched tree is gone.
                    // Keep its record/credential and block another attempt with this source.
                    self.resolve_unknown(request.operation_id)?;
                    return Err(ApiError::outcome_unknown("replacement startup unconfirmed"));
                }
                let _ = self.credentials.delete(&credential_key).await;
                let _ = self.mark_terminal_state(terminal_id, TerminalState::Ended);
                self.resolve_failed(request.operation_id, "capability_unavailable")?;
                return Err(host_api_error(error));
            }
        };
        let identity = client.identity().host.process;
        let child_process = client.identity().child_process_id;
        let persisted = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let repository = TerminalRepository::new(&database);
            repository
                .record_host_identity(
                    terminal_id,
                    host_generation,
                    identity.process_id,
                    identity.started_at,
                )
                .and_then(|()| {
                    repository.update_state(
                        terminal_id,
                        vibe_protocol::Revision::INITIAL,
                        TerminalState::Running,
                    )
                })
        };
        if let Err(error) = persisted {
            if private_launch {
                self.resolve_unknown(request.operation_id)?;
                return Err(ApiError::outcome_unknown(
                    "replacement identity persistence unconfirmed",
                ));
            }
            let _ = client.terminate().await;
            let _ = self.credentials.delete(&credential_key).await;
            self.resolve_failed(
                request.operation_id,
                if private_launch {
                    "replacement_start_failed"
                } else {
                    "internal"
                },
            )?;
            return Err(storage_api_error(error));
        }
        if workspace_metadata
            && let Ok(child_identity) = vibe_platform::process_identity(child_process).await
        {
            let database = self.database.lock().map_err(|_| internal_error())?;
            vibe_storage::WorkspaceRepository::new(&database)
                .bind_child_process(
                    terminal_id,
                    host_generation,
                    child_identity.process_id,
                    child_identity.started_at,
                )
                .map_err(storage_api_error)?;
        }
        let record = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            TerminalRepository::new(&database)
                .get(terminal_id)
                .map_err(storage_api_error)?
        };
        let result = TerminalCreateResult {
            terminal: terminal_summary(&record),
        };
        if private_launch {
            self.resolve_succeeded(request.operation_id, &serde_json::json!({ "terminal": result.terminal, "current_model_config": selected }))?;
        } else {
            self.resolve_succeeded(request.operation_id, &result)?;
        }
        if shell_first {
            self.note_terminal_contact(terminal_id, host_generation);
        }
        Ok(result)
    }

    async fn terminal_output(
        &self,
        request: TerminalOutputRequest,
    ) -> Result<TerminalOutputResult, ApiError> {
        self.read_terminal_output(request, false).await
    }

    async fn read_terminal_output(
        &self,
        request: TerminalOutputRequest,
        consumed: bool,
    ) -> Result<TerminalOutputResult, ApiError> {
        if request.max_bytes == 0 || request.max_bytes > 64 * 1024 || request.timeout_ms > 2_000 {
            return Err(invalid_request("terminal output limits are invalid"));
        }
        let _read = self
            .terminal_output_gates
            .lock(request.terminal_id, request.host_generation)
            .await;
        let record = self.running_terminal(request.terminal_id, request.host_generation)?;
        let client = self
            .output_client(&record, request.from_sequence, consumed)
            .await?;
        if consumed {
            if let Err(error) = client.acknowledge(request.from_sequence).await {
                self.invalidate_host_session(&record);
                return Err(host_api_error(error));
            }
            self.note_output_acknowledged(&record, &client, request.from_sequence)?;
        }
        let output = match client
            .read_output(request.max_bytes, request.timeout_ms)
            .await
        {
            Ok(output) => output,
            Err(error) => {
                self.invalidate_host_session(&record);
                return Err(host_api_error(error));
            }
        };
        self.note_output_delivered(&record, &client, output.to_sequence)?;
        let acknowledged = if consumed {
            request.from_sequence
        } else {
            output.to_sequence
        };
        if !consumed {
            if let Err(error) = client.acknowledge(acknowledged).await {
                self.invalidate_host_session(&record);
                return Err(host_api_error(error));
            }
            self.note_output_acknowledged(&record, &client, acknowledged)?;
        }
        self.note_terminal_io(record.terminal_id, record.host_generation);
        if self.should_persist_output(&record, acknowledged, output.ended)? {
            let database = self.database.lock().map_err(|_| internal_error())?;
            TerminalRepository::new(&database)
                .merge_output_acknowledgement(
                    record.terminal_id,
                    record.host_generation,
                    acknowledged,
                )
                .map_err(storage_api_error)?;
            drop(database);
            self.note_output_persisted(&record, acknowledged)?;
        }
        Ok(TerminalOutputResult {
            terminal: terminal_summary(&record),
            output,
        })
    }

    async fn terminal_input(
        &self,
        request: TerminalInputRequest,
    ) -> Result<TerminalInputResult, ApiError> {
        let _input = self
            .terminal_input_gates
            .lock(request.terminal_id, request.host_generation)
            .await;
        let payload = serde_json::to_vec(&request).map_err(|_| internal_error())?;
        let digest = RequestDigest::sha256(&payload);
        let begin = {
            let mut operations = self.input_operations.lock().map_err(|_| internal_error())?;
            operations.begin(request.operation_id, digest)?
        };
        match begin {
            InputBegin::Proceed => {}
            InputBegin::Replay(result) => return Ok(result),
            InputBegin::Failed(code) => {
                return Err(ApiError::new(
                    code,
                    "terminal input previously failed",
                    false,
                ));
            }
            InputBegin::OutcomeUnknown => {
                return Err(ApiError::outcome_unknown(
                    "terminal input outcome could not be confirmed",
                ));
            }
        }
        let record = match self.running_terminal(request.terminal_id, request.host_generation) {
            Ok(record) => record,
            Err(error) => {
                self.fail_input_operation(request.operation_id, error.code)?;
                return Err(error);
            }
        };
        let client = match self.control_client(&record).await {
            Ok(client) => client,
            Err(error) => {
                self.fail_input_operation(request.operation_id, error.code)?;
                return Err(error);
            }
        };
        let acknowledgement = match client
            .submit_input(HostInputRequest {
                operation_id: request.operation_id,
                sequence: record.input_sequence,
                input: request.input,
            })
            .await
        {
            Ok(acknowledgement) => acknowledgement,
            Err(TerminalHostClientError::Remote(error)) => {
                self.fail_input_operation(request.operation_id, error.code)?;
                return Err(error);
            }
            Err(_) => {
                let _ = self.mark_terminal_state(record.terminal_id, TerminalState::Unknown);
                self.unknown_input_operation(request.operation_id)?;
                return Err(ApiError::outcome_unknown(
                    "terminal input delivery could not be confirmed",
                ));
            }
        };
        let advanced = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            TerminalRepository::new(&database).advance_input_sequence(
                record.terminal_id,
                record.host_generation,
                record.input_sequence,
            )
        };
        if advanced.is_err() {
            let _ = self.mark_terminal_state(record.terminal_id, TerminalState::Unknown);
            self.unknown_input_operation(request.operation_id)?;
            return Err(ApiError::outcome_unknown(
                "terminal input was delivered but its sequence could not be persisted",
            ));
        }
        if acknowledgement.disposition == InputDisposition::OutcomeUnknown {
            let _ = self.mark_terminal_state(record.terminal_id, TerminalState::Unknown);
            self.unknown_input_operation(request.operation_id)?;
            return Err(ApiError::outcome_unknown(
                "terminal input delivery could not be confirmed",
            ));
        }
        let result = TerminalInputResult { acknowledgement };
        self.succeed_input_operation(request.operation_id, result.clone())?;
        self.note_terminal_io(record.terminal_id, record.host_generation);
        Ok(result)
    }

    async fn terminal_resize(
        &self,
        request: TerminalResizeRequest,
    ) -> Result<TerminalResizeResult, ApiError> {
        validate_size(&request.size)?;
        if let Some(result) = self.begin_or_replay(
            "terminal.resize",
            &request.terminal_id.to_string(),
            Some(request.host_generation),
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let record = match self.running_terminal(request.terminal_id, request.host_generation) {
            Ok(record) => record,
            Err(error) => {
                self.resolve_failed(request.operation_id, "stale_target")?;
                return Err(error);
            }
        };
        let client = match self.control_client(&record).await {
            Ok(client) => client,
            Err(error) => {
                self.resolve_failed(request.operation_id, "capability_unavailable")?;
                return Err(error);
            }
        };
        let resize = match client.resize(request.size).await {
            Ok(resize) => resize,
            Err(TerminalHostClientError::Remote(error)) => {
                self.resolve_failed(request.operation_id, "host_rejected")?;
                return Err(error);
            }
            Err(_) => {
                self.resolve_unknown(request.operation_id)?;
                return Err(ApiError::outcome_unknown(
                    "terminal resize delivery could not be confirmed",
                ));
            }
        };
        let result = TerminalResizeResult { resize };
        self.resolve_succeeded(request.operation_id, &result)?;
        self.note_terminal_io(record.terminal_id, record.host_generation);
        Ok(result)
    }

    async fn end_terminal(
        &self,
        request: TerminalEndRequest,
    ) -> Result<TerminalEndResult, ApiError> {
        // Linearizes engine mutations and end. This gate is never used by keyboard input,
        // output polling or Hook queue observations. Native observer joins share this gate.
        // The receipt below persists revocation.
        let _owned_end = self
            .codex_owner_operations
            .lock(request.terminal_id, request.host_generation)
            .await;
        if let Some(result) = self.begin_or_replay(
            "terminal.end",
            &request.terminal_id.to_string(),
            Some(request.host_generation),
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let record = match self.endable_terminal(request.terminal_id, request.host_generation) {
            Ok(record) => record,
            Err(error) => {
                self.resolve_failed(request.operation_id, error_code_text(&error))?;
                return Err(error);
            }
        };
        // The AI tool may have exited on its own, which stops this exact Host before the
        // list refresh observes it. Verifying the recorded Host process identity is the same
        // evidence `workspace.list` uses, so the end is a confirmed outcome rather than an
        // unconfirmed delivery.
        let post_prompt = {
            let db = self.database.lock().map_err(|_| internal_error())?;
            vibe_storage::WorkspaceRepository::new(&db)
                .get(record.terminal_id)
                .map_err(storage_api_error)?
                .is_some_and(|m| !m.integration.is_legacy())
        };
        if post_prompt
            && record.state != TerminalState::Ended
            && host_liveness(&record).await == HostLiveness::Gone
        {
            self.resolve_unknown(request.operation_id)?;
            return Err(ApiError::outcome_unknown(
                "owned runtime cleanup could not be confirmed",
            ));
        }
        if record.state == TerminalState::Ended
            || (!post_prompt && host_liveness(&record).await == HostLiveness::Gone)
        {
            return self
                .finish_ended_terminal(request.operation_id, &record)
                .await;
        }
        let client = match self.connect_host(&record, record.output_sequence).await {
            Ok(client) => client,
            Err(error) => {
                self.resolve_failed(request.operation_id, "capability_unavailable")?;
                return Err(error);
            }
        };
        match client.terminate().await {
            Ok(result) => {
                if let Err(error) = Self::require_confirmed_tree_termination(result.outcome) {
                    self.resolve_unknown(request.operation_id)?;
                    return Err(error);
                }
            }
            Err(TerminalHostClientError::Remote(error)) => {
                self.resolve_failed(request.operation_id, "host_rejected")?;
                return Err(error);
            }
            Err(_) => {
                self.resolve_unknown(request.operation_id)?;
                return Err(ApiError::outcome_unknown(
                    "terminal end delivery could not be confirmed",
                ));
            }
        }
        self.finish_ended_terminal(request.operation_id, &record)
            .await
    }

    /// Maps a Host-reported tree termination outcome onto the Service receipt model.
    ///
    /// Only a confirmed whole-tree termination may mark the terminal ended; an unconfirmed
    /// outcome stays unknown so the caller can retry instead of losing track of a live process.
    fn require_confirmed_tree_termination(
        outcome: vibe_protocol::HostTerminateOutcome,
    ) -> Result<(), ApiError> {
        match outcome {
            vibe_protocol::HostTerminateOutcome::Confirmed => Ok(()),
            vibe_protocol::HostTerminateOutcome::OutcomeUnknown => Err(ApiError::outcome_unknown(
                "terminal tree termination could not be confirmed",
            )),
        }
    }

    async fn finish_ended_terminal(
        &self,
        operation_id: vibe_protocol::OperationId,
        record: &TerminalRecord,
    ) -> Result<TerminalEndResult, ApiError> {
        self.stop_managed_codex(record.terminal_id, record.host_generation)
            .await;
        self.invalidate_host_session(record);
        self.forget_terminal_activity(record.terminal_id, record.host_generation);
        if record.state != TerminalState::Ended
            && self
                .mark_terminal_state(record.terminal_id, TerminalState::Ended)
                .is_err()
        {
            self.resolve_unknown(operation_id)?;
            return Err(ApiError::outcome_unknown(
                "terminal ended but its state could not be persisted",
            ));
        }
        let result = TerminalEndResult { accepted: true };
        self.resolve_succeeded(operation_id, &result)?;
        let key = host_authentication_key(record.host_generation).map_err(platform_api_error)?;
        let _ = self.credentials.delete(&key).await;
        Ok(result)
    }

    /// Loads a terminal that an explicit end request may address.
    ///
    /// `Creating` remains rejected because ending would race the launch. `Running`, `Unknown`
    /// and already `Ended` targets are addressable: the last two must stay closable when the
    /// Host stopped delivering results or already disappeared.
    fn endable_terminal(
        &self,
        terminal_id: vibe_protocol::TerminalId,
        host_generation: vibe_protocol::HostGeneration,
    ) -> Result<TerminalRecord, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let record = TerminalRepository::new(&database)
            .get(terminal_id)
            .map_err(storage_api_error)?;
        if record.host_generation != host_generation {
            return Err(ApiError::new(
                ErrorCode::StaleTarget,
                "terminal generation does not match",
                false,
            ));
        }
        if record.state == TerminalState::Creating {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "terminal is still starting",
                false,
            ));
        }
        Ok(record)
    }

    fn running_terminal(
        &self,
        terminal_id: vibe_protocol::TerminalId,
        host_generation: vibe_protocol::HostGeneration,
    ) -> Result<TerminalRecord, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let record = TerminalRepository::new(&database)
            .get(terminal_id)
            .map_err(storage_api_error)?;
        if record.host_generation != host_generation {
            return Err(ApiError::new(
                ErrorCode::StaleTarget,
                "terminal generation does not match",
                false,
            ));
        }
        if record.state != TerminalState::Running {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "terminal is not running",
                false,
            ));
        }
        Ok(record)
    }

    async fn host_identity_and_authentication(
        &self,
        record: &TerminalRecord,
    ) -> Result<(TerminalHostIdentity, vibe_platform::SecretBytes), ApiError> {
        let process = ProcessIdentity {
            process_id: record.process_id.ok_or_else(|| {
                ApiError::new(
                    ErrorCode::StaleTarget,
                    "terminal Host identity is missing",
                    false,
                )
            })?,
            started_at: record.process_started_at.ok_or_else(|| {
                ApiError::new(
                    ErrorCode::StaleTarget,
                    "terminal Host identity is missing",
                    false,
                )
            })?,
        };
        let endpoint = LocalEndpoint::parse(record.endpoint.clone()).map_err(platform_api_error)?;
        let key = host_authentication_key(record.host_generation).map_err(platform_api_error)?;
        let authentication = self
            .credentials
            .load(&key)
            .await
            .map_err(platform_api_error)?;
        Ok((
            TerminalHostIdentity {
                terminal_id: record.terminal_id,
                host_generation: record.host_generation,
                process,
                endpoint,
            },
            authentication,
        ))
    }

    async fn connect_host(
        &self,
        record: &TerminalRecord,
        resume_from: u64,
    ) -> Result<HostProcessClient, ApiError> {
        let (identity, authentication) = self.host_identity_and_authentication(record).await?;
        HostProcessClient::reconnect(
            self.transport.as_ref(),
            identity,
            &authentication,
            resume_from,
        )
        .await
        .map_err(host_api_error)
    }

    async fn create_host_session(
        &self,
        record: &TerminalRecord,
        read_resume: u64,
    ) -> Result<CachedHostSession, ApiError> {
        let (identity, authentication) = self.host_identity_and_authentication(record).await?;
        // Output reads poll for up to 200 ms while holding the connection lock. A separate
        // control connection keeps keystrokes and resizes from queueing behind an idle read.
        let read = HostProcessClient::reconnect(
            self.transport.as_ref(),
            identity.clone(),
            &authentication,
            read_resume,
        )
        .await
        .map_err(host_api_error)?;
        let control = HostProcessClient::reconnect(
            self.transport.as_ref(),
            identity,
            &authentication,
            record.output_sequence,
        )
        .await
        .map_err(host_api_error)?;
        Ok(CachedHostSession {
            read: Arc::new(read),
            control: Arc::new(control),
            acknowledged_sequence: read_resume,
            delivered_sequence: read_resume,
            persisted_sequence: record.output_sequence,
            last_persisted_at: Instant::now()
                .checked_sub(OUTPUT_ACK_PERSIST_INTERVAL)
                .unwrap_or_else(Instant::now),
        })
    }

    async fn output_client(
        &self,
        record: &TerminalRecord,
        from_sequence: u64,
        consumed: bool,
    ) -> Result<Arc<HostProcessClient>, ApiError> {
        let key = (record.terminal_id, record.host_generation);
        {
            let sessions = self.host_sessions.lock().map_err(|_| internal_error())?;
            if let Some(cached) = sessions.get(&key)
                && (cached.acknowledged_sequence == from_sequence
                    || (consumed && cached.delivered_sequence == from_sequence))
            {
                return Ok(Arc::clone(&cached.read));
            }
        }
        let session = self.create_host_session(record, from_sequence).await?;
        let read = Arc::clone(&session.read);
        self.store_host_session(record, session)?;
        Ok(read)
    }

    async fn control_client(
        &self,
        record: &TerminalRecord,
    ) -> Result<Arc<HostProcessClient>, ApiError> {
        let key = (record.terminal_id, record.host_generation);
        {
            let sessions = self.host_sessions.lock().map_err(|_| internal_error())?;
            if let Some(cached) = sessions.get(&key) {
                return Ok(Arc::clone(&cached.control));
            }
        }
        let session = self
            .create_host_session(record, record.output_sequence)
            .await?;
        let control = Arc::clone(&session.control);
        self.store_host_session(record, session)?;
        Ok(control)
    }

    /// Returns whether any AI session ever associated with this shell is still live.
    ///
    /// `None` means at least one probe could not prove either state, so callers must skip
    /// reclamation. Only a fully successful probe of every association returns `Some(false)`.
    pub(crate) fn associated_ai_live(&self, record: &WorkspaceTerminalRecord) -> Option<bool> {
        // No origin/current scan can prove an exclusive engine idle. Until native activity
        // and in-flight/unknown actions are proven, retain this terminal conservatively.
        if !record.integration.is_legacy() {
            return None;
        }
        let mut sessions = record.authenticated_session_ids();
        if let Some(active) = &record.active_session_id
            && !sessions.contains(active)
        {
            sessions.push(active.clone());
        }
        if sessions.is_empty() {
            return Some(false);
        }
        for session in sessions {
            let tool = conversations::session_tool(&session).ok()?;
            let runtime = self.session_runtime(tool, &session).ok()??;
            let native = match tool {
                vibe_protocol::ToolKind::Codex => {
                    CodexAdapter::new(&runtime.executable, &runtime.home)
                        .ok()?
                        .native_session_id(&session)
                        .ok()?
                }
                vibe_protocol::ToolKind::Claude => session
                    .as_str()
                    .rsplit(':')
                    .next()
                    .and_then(|value| uuid::Uuid::parse_str(value).ok())?,
                vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => return None,
            };
            let active = match tool {
                vibe_protocol::ToolKind::Codex => {
                    CodexAdapter::new(&runtime.executable, &runtime.home)
                        .ok()?
                        .active_session_ids()
                        .ok()?
                }
                vibe_protocol::ToolKind::Claude => {
                    ClaudeAdapter::new(&runtime.executable, &runtime.home)
                        .ok()?
                        .active_session_ids()
                        .ok()?
                }
                vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => return None,
            };
            if active.contains(&native) {
                return Some(true);
            }
        }
        Some(false)
    }

    fn store_host_session(
        &self,
        record: &TerminalRecord,
        session: CachedHostSession,
    ) -> Result<(), ApiError> {
        let mut sessions = self.host_sessions.lock().map_err(|_| internal_error())?;
        if sessions.len() >= 64 {
            sessions.retain(|_, cached| {
                Arc::strong_count(&cached.read) > 1 || Arc::strong_count(&cached.control) > 1
            });
        }
        sessions.insert((record.terminal_id, record.host_generation), session);
        Ok(())
    }

    fn invalidate_host_session(&self, record: &TerminalRecord) {
        if let Ok(mut sessions) = self.host_sessions.lock() {
            sessions.remove(&(record.terminal_id, record.host_generation));
        }
    }

    /// Records an authenticated client contact without claiming terminal I/O.
    ///
    /// A first contact initializes I/O activity too, so an unobserved terminal is
    /// never reclaimed earlier than a full idle window.
    fn note_terminal_contact(
        &self,
        terminal_id: vibe_protocol::TerminalId,
        host_generation: vibe_protocol::HostGeneration,
    ) {
        let now = Instant::now();
        if let Ok(mut activity) = self.terminal_activity.lock() {
            activity
                .entry((terminal_id, host_generation))
                .and_modify(|entry| entry.last_client_contact = now)
                .or_insert(TerminalActivity {
                    last_client_contact: now,
                    last_io: now,
                    reclaim_unknown: false,
                });
        }
    }

    /// Records authenticated input, output or resize activity for a terminal.
    fn note_terminal_io(
        &self,
        terminal_id: vibe_protocol::TerminalId,
        host_generation: vibe_protocol::HostGeneration,
    ) {
        let now = Instant::now();
        if let Ok(mut activity) = self.terminal_activity.lock() {
            activity
                .entry((terminal_id, host_generation))
                .and_modify(|entry| {
                    entry.last_client_contact = now;
                    entry.last_io = now;
                })
                .or_insert(TerminalActivity {
                    last_client_contact: now,
                    last_io: now,
                    reclaim_unknown: false,
                });
        }
    }

    fn terminal_activity_snapshot(
        &self,
        terminal_id: vibe_protocol::TerminalId,
        host_generation: vibe_protocol::HostGeneration,
    ) -> Option<TerminalActivitySnapshot> {
        let activity = self.terminal_activity.lock().ok()?;
        activity
            .get(&(terminal_id, host_generation))
            .map(|entry| TerminalActivitySnapshot {
                client_idle: entry.last_client_contact.elapsed(),
                io_idle: entry.last_io.elapsed(),
                reclaim_unknown: entry.reclaim_unknown,
            })
    }

    fn mark_terminal_reclaim_unknown(
        &self,
        terminal_id: vibe_protocol::TerminalId,
        host_generation: vibe_protocol::HostGeneration,
    ) {
        let now = Instant::now();
        if let Ok(mut activity) = self.terminal_activity.lock() {
            activity
                .entry((terminal_id, host_generation))
                .and_modify(|entry| entry.reclaim_unknown = true)
                .or_insert(TerminalActivity {
                    last_client_contact: now,
                    last_io: now,
                    reclaim_unknown: true,
                });
        }
    }

    fn forget_terminal_activity(
        &self,
        terminal_id: vibe_protocol::TerminalId,
        host_generation: vibe_protocol::HostGeneration,
    ) {
        if let Ok(mut activity) = self.terminal_activity.lock() {
            activity.remove(&(terminal_id, host_generation));
        }
    }

    /// Marks an exact terminal generation ended after a confirmed whole-tree termination.
    async fn complete_tree_termination(&self, record: &TerminalRecord) -> bool {
        self.stop_managed_codex(record.terminal_id, record.host_generation)
            .await;
        self.invalidate_host_session(record);
        self.forget_terminal_activity(record.terminal_id, record.host_generation);
        if self
            .mark_terminal_state(record.terminal_id, TerminalState::Ended)
            .is_err()
        {
            return false;
        }
        if let Ok(key) = host_authentication_key(record.host_generation) {
            let _ = self.credentials.delete(&key).await;
        }
        true
    }

    fn note_output_delivered(
        &self,
        record: &TerminalRecord,
        client: &Arc<HostProcessClient>,
        sequence: u64,
    ) -> Result<(), ApiError> {
        let mut sessions = self.host_sessions.lock().map_err(|_| internal_error())?;
        if let Some(cached) = sessions.get_mut(&(record.terminal_id, record.host_generation))
            && Arc::ptr_eq(&cached.read, client)
        {
            cached.delivered_sequence = sequence;
        }
        Ok(())
    }

    fn note_output_acknowledged(
        &self,
        record: &TerminalRecord,
        client: &Arc<HostProcessClient>,
        sequence: u64,
    ) -> Result<(), ApiError> {
        let mut sessions = self.host_sessions.lock().map_err(|_| internal_error())?;
        if let Some(cached) = sessions.get_mut(&(record.terminal_id, record.host_generation))
            && Arc::ptr_eq(&cached.read, client)
        {
            cached.acknowledged_sequence = sequence;
        }
        Ok(())
    }

    fn should_persist_output(
        &self,
        record: &TerminalRecord,
        sequence: u64,
        ended: bool,
    ) -> Result<bool, ApiError> {
        let sessions = self.host_sessions.lock().map_err(|_| internal_error())?;
        let Some(cached) = sessions.get(&(record.terminal_id, record.host_generation)) else {
            return Ok(true);
        };
        Ok(sequence > cached.persisted_sequence
            && (ended || cached.last_persisted_at.elapsed() >= OUTPUT_ACK_PERSIST_INTERVAL))
    }

    fn note_output_persisted(
        &self,
        record: &TerminalRecord,
        sequence: u64,
    ) -> Result<(), ApiError> {
        let mut sessions = self.host_sessions.lock().map_err(|_| internal_error())?;
        if let Some(cached) = sessions.get_mut(&(record.terminal_id, record.host_generation)) {
            cached.persisted_sequence = cached.persisted_sequence.max(sequence);
            cached.last_persisted_at = Instant::now();
        }
        Ok(())
    }

    #[cfg_attr(target_os = "windows", allow(clippy::unused_self))]
    fn host_endpoint(
        &self,
        host_generation: vibe_protocol::HostGeneration,
    ) -> Result<LocalEndpoint, ApiError> {
        #[cfg(target_os = "macos")]
        {
            let generation = host_generation.as_uuid().simple().to_string();
            let endpoint = self
                .state_root
                .join("ipc")
                .join(format!("h-{}.sock", &generation[..8]));
            LocalEndpoint::parse(endpoint.to_string_lossy().into_owned())
                .map_err(platform_api_error)
        }
        #[cfg(target_os = "windows")]
        {
            LocalEndpoint::parse(format!(
                r"\\.\pipe\vibe-keeper-host-{}",
                host_generation.as_uuid().simple()
            ))
            .map_err(platform_api_error)
        }
    }

    #[cfg_attr(target_os = "windows", allow(clippy::unused_self))]
    fn host_bootstrap_endpoint(
        &self,
        host_generation: vibe_protocol::HostGeneration,
    ) -> Result<LocalEndpoint, ApiError> {
        #[cfg(target_os = "macos")]
        {
            let generation = host_generation.as_uuid().simple().to_string();
            let endpoint = self
                .state_root
                .join("ipc")
                .join(format!("b-{}.sock", &generation[..8]));
            LocalEndpoint::parse(endpoint.to_string_lossy().into_owned())
                .map_err(platform_api_error)
        }
        #[cfg(target_os = "windows")]
        {
            LocalEndpoint::parse(format!(
                r"\\.\pipe\vibe-keeper-bootstrap-{}",
                host_generation.as_uuid().simple()
            ))
            .map_err(platform_api_error)
        }
    }

    fn mark_terminal_state(
        &self,
        terminal_id: vibe_protocol::TerminalId,
        state: TerminalState,
    ) -> Result<(), ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let repository = TerminalRepository::new(&database);
        let record = repository.get(terminal_id).map_err(storage_api_error)?;
        repository
            .update_state(terminal_id, record.revision, state)
            .map_err(storage_api_error)?;
        Ok(())
    }
}

/// ADR0387: default native home of a launch-only tool, honoring its own override variable.
fn launch_only_home(
    tool: vibe_protocol::ToolKind,
    user_home: &Path,
    environment: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let set = |key: &str| {
        environment(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    match tool {
        // ADR0388: Antigravity CLI has no override variable; its data lives in this directory.
        vibe_protocol::ToolKind::Antigravity => {
            Some(user_home.join(".gemini").join("antigravity-cli"))
        }
        vibe_protocol::ToolKind::Pi => {
            Some(set("PI_CODING_AGENT_DIR").unwrap_or_else(|| user_home.join(".pi").join("agent")))
        }
        vibe_protocol::ToolKind::Codex | vibe_protocol::ToolKind::Claude => None,
    }
}

/// The tool found on `path` with its native home, before any saved configuration applies.
fn default_tool_runtime(
    tool: vibe_protocol::ToolKind,
    user_home: &Path,
    path: Option<&std::ffi::OsStr>,
) -> Option<ToolRuntimeConfig> {
    let environment = |key: &str| std::env::var_os(key);
    let home = match tool {
        vibe_protocol::ToolKind::Codex => user_home.join(".codex"),
        vibe_protocol::ToolKind::Claude => environment("CLAUDE_CONFIG_DIR")
            .map_or_else(|| user_home.join(".claude"), PathBuf::from),
        vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => {
            launch_only_home(tool, user_home, environment)?
        }
    };
    Some(ToolRuntimeConfig {
        executable: resolve_tool_executable_with(tool.executable_name(), path, environment)?,
        home,
    })
}

/// ADR0401: only the bundled helper (CLI) or Desktop may submit agy Hook events.
async fn dispatch_agy_hook(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if !peer
        .is_some_and(|hello| matches!(hello.component, ComponentKind::Cli | ComponentKind::Desktop))
    {
        return Response::failure(
            request.request_id,
            ApiError::new(
                ErrorCode::Forbidden,
                "component cannot submit agy hook events",
                false,
            ),
        );
    }
    let result = if request.method.as_str() == "agy.hook.guard" {
        match decode_params::<agy_integration::AgyGuardWaitRequest>(request) {
            Ok(params) => state.agy_guard_wait(params).await,
            Err(error) => Err(error),
        }
    } else if request.method.as_str() == "agy.hook.question" {
        match decode_params::<agy_integration::question::AgyQuestionEventRequest>(request) {
            Ok(params) => state.agy_question_event(params).await,
            Err(error) => Err(error),
        }
    } else {
        match decode_params::<agy_integration::AgyHookEventRequest>(request) {
            Ok(params) => state.agy_hook_event(params).await,
            Err(error) => Err(error),
        }
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

/// ADR0389: only the bundled helper (CLI) or Desktop may submit pi extension events.
async fn dispatch_pi_hook(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if !peer
        .is_some_and(|hello| matches!(hello.component, ComponentKind::Cli | ComponentKind::Desktop))
    {
        return Response::failure(
            request.request_id,
            ApiError::new(
                ErrorCode::Forbidden,
                "component cannot submit pi hook events",
                false,
            ),
        );
    }
    let result = match request.method.as_str() {
        "pi.hook.poll" => match decode_params::<pi_integration::PiControlPoll>(request) {
            Ok(params) => state.pi_control_poll(params).await,
            Err(error) => Err(error),
        },
        "pi.hook.ack" => match decode_params::<pi_integration::PiControlAck>(request) {
            Ok(params) => state.pi_control_ack(params).await.map(Value::from),
            Err(error) => Err(error),
        },
        _ => match decode_params::<pi_integration::PiHookEventRequest>(request) {
            Ok(params) => state.pi_hook_event(params).await.map(Value::from),
            Err(error) => Err(error),
        },
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

/// ADR0387/ADR0388: Antigravity CLI and pi have no native session adapter yet.
pub(crate) fn tool_not_integrated() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "tool integration is unavailable",
        false,
    )
}

fn resolve_tool_executable_with(
    name: &str,
    inherited_path: Option<&std::ffi::OsStr>,
    environment: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    tool_search_directories(inherited_path, environment)
        .into_iter()
        .find_map(|directory| {
            #[cfg(unix)]
            {
                let candidate = directory.join(name);
                candidate.is_file().then_some(candidate)
            }
            #[cfg(target_os = "windows")]
            {
                [".exe", ".cmd", ".bat", ".com"]
                    .into_iter()
                    .map(|extension| directory.join(format!("{name}{extension}")))
                    .find(|candidate| candidate.is_file())
            }
        })
}

fn tool_search_directories(
    inherited_path: Option<&std::ffi::OsStr>,
    environment: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    let directories = inherited_path
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    #[cfg(unix)]
    {
        let _ = environment;
        directories
    }
    #[cfg(target_os = "windows")]
    {
        windows_tool_search_directories(directories, environment)
    }
}

#[cfg(target_os = "windows")]
fn windows_tool_search_directories(
    mut directories: Vec<PathBuf>,
    environment: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    let value = |name: &str| environment(name).map(PathBuf::from);
    if let Some(path) = value("APPDATA") {
        directories.push(path.join("npm"));
        directories.push(path.join("nvm"));
    }
    if let Some(path) = value("USERPROFILE") {
        directories.push(path.join(".local/bin"));
        directories.push(path.join(".volta/bin"));
    }
    if let Some(path) = value("VOLTA_HOME") {
        directories.push(path.join("bin"));
    }
    if let Some(path) = value("NVM_SYMLINK") {
        directories.push(path);
    }
    let nvm_home = value("NVM_HOME");
    if let Some(path) = &nvm_home {
        directories.push(path.clone());
    }
    if let Some(path) = value("LOCALAPPDATA") {
        directories.push(path.join("Programs/nodejs"));
    }
    for name in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(path) = value(name) {
            directories.push(path.join("nodejs"));
        }
    }

    // Inactive NVM versions may contain stale tools the user no longer has installed.
    // Only PATH and the current NVM_SYMLINK participate in version selection (ADR-0165).

    let mut unique = Vec::<PathBuf>::new();
    for directory in directories {
        if !directory.is_absolute() || !directory.is_dir() {
            continue;
        }
        let display = directory.to_string_lossy();
        if unique
            .iter()
            .any(|known| known.to_string_lossy().eq_ignore_ascii_case(&display))
        {
            continue;
        }
        unique.push(directory);
    }
    unique
}

fn service_hello(state: &ServiceState) -> Hello {
    let mut capabilities = vec![
        Capability::available(CapabilityId::NativeContinuationV1),
        Capability::available(CapabilityId::TerminalManaged),
        Capability::available(CapabilityId::TerminalSharedInputV1)
            .with_limit("max_input_bytes", 16 * 1024),
        Capability::available(CapabilityId::TerminalHistoryV1)
            .with_limit("max_output_bytes", 64 * 1024),
    ];
    let window_capabilities = state.window_capabilities_snapshot();
    if vibe_platform::owned_codex_runtime_supported() {
        capabilities.push(Capability::available(CapabilityId::CodexPostPromptV1));
    }
    capabilities.extend([
        window_capabilities.discovery,
        window_capabilities.focus,
        window_capabilities.text_input,
        window_capabilities.key_input,
    ]);
    if state.codex.is_some() || state.claude.is_some() {
        capabilities.push(Capability::available(
            CapabilityId::ConversationNativeHistoryV1,
        ));
        capabilities.push(Capability::available(
            CapabilityId::ConversationTerminalReplyV1,
        ));
    }
    if state.codex.is_some() {
        capabilities.push(Capability::available(CapabilityId::ConversationCloseV1));
        capabilities.push(Capability::available(CapabilityId::ConversationStopV1));
        capabilities.push(Capability::available(CapabilityId::ConversationForkV1));
    }
    if state.codex.is_some() || state.claude.is_some() {
        capabilities.push(Capability::available(CapabilityId::ConversationTerminateV1));
    }
    capabilities.push(Capability::available(CapabilityId::RemoteAccessV1));
    Hello {
        component: ComponentKind::Service,
        component_version: env!("CARGO_PKG_VERSION").to_owned(),
        protocols: ProtocolRange::CURRENT,
        capabilities: CapabilitySet::new(capabilities).expect("service capabilities are unique"),
    }
}

fn require_terminal_client(peer: Option<&Hello>) -> Result<(), ApiError> {
    require_business_client(peer, "operate terminals")
}

fn require_business_client(peer: Option<&Hello>, action: &'static str) -> Result<(), ApiError> {
    peer.is_some_and(|hello| matches!(hello.component, ComponentKind::Desktop | ComponentKind::Cli))
        .then_some(())
        .ok_or_else(|| {
            ApiError::new(
                ErrorCode::Forbidden,
                format!("component cannot {action}"),
                false,
            )
        })
}

fn terminal_summary(record: &TerminalRecord) -> TerminalSummary {
    TerminalSummary {
        terminal_id: record.terminal_id,
        host_generation: record.host_generation,
        state: match record.state {
            TerminalState::Creating => TerminalRuntimeState::Creating,
            TerminalState::Running => TerminalRuntimeState::Running,
            TerminalState::Ended => TerminalRuntimeState::Ended,
            TerminalState::Unknown => TerminalRuntimeState::Unknown,
        },
        revision: record.revision,
        display_name: record.display_name.clone(),
        working_directory: PathBuf::from(&record.working_directory),
        command: record.command.clone(),
        connected: record.state == TerminalState::Running
            && record.process_id.is_some()
            && record.process_started_at.is_some(),
        process_id: record.process_id,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostLiveness {
    Alive,
    Gone,
    Unverified,
}

/// Checks the recorded Host process identity without treating a failed inspection as exit.
///
/// A missing process, a reused PID with a different start token, or no recorded identity (which
/// leaves the Host unaddressable) proves the Host cannot be running; permission or transient
/// platform errors stay unverified so an end never guesses success.
async fn host_liveness(record: &TerminalRecord) -> HostLiveness {
    let (Some(process_id), Some(started_at)) = (record.process_id, record.process_started_at)
    else {
        return HostLiveness::Gone;
    };
    match vibe_platform::process_identity(process_id).await {
        Ok(identity) if identity.started_at == started_at => HostLiveness::Alive,
        Ok(_) => HostLiveness::Gone,
        Err(error) if error.code == vibe_platform::PlatformErrorCode::NotFound => {
            HostLiveness::Gone
        }
        Err(_) => HostLiveness::Unverified,
    }
}

async fn window_capabilities_for_policy(
    window: &dyn WindowPlatform,
    enhanced_guard_enabled: bool,
) -> WindowCapabilities {
    if enhanced_guard_enabled {
        window.capabilities().await
    } else {
        WindowCapabilities::all_unavailable(
            CapabilityReason::PolicyDisabled,
            "enhanced window control is disabled by workspace policy",
        )
    }
}

const fn access_scope(scope: RemoteBindScope) -> AccessBindScope {
    match scope {
        RemoteBindScope::Loopback => AccessBindScope::Loopback,
        RemoteBindScope::LocalNetwork => AccessBindScope::LocalNetwork,
    }
}

fn validate_size(size: &HostResizeRequest) -> Result<(), ApiError> {
    if size.rows == 0 || size.columns == 0 {
        Err(invalid_request("terminal size is invalid"))
    } else {
        Ok(())
    }
}

fn invalid_request(message: &'static str) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message, false)
}

fn internal_error() -> ApiError {
    ApiError::new(ErrorCode::Internal, "service operation failed", false)
}

#[allow(clippy::needless_pass_by_value)]
fn storage_api_error(error: StorageError) -> ApiError {
    match error {
        StorageError::NotFound => {
            ApiError::new(ErrorCode::NotFound, "terminal was not found", false)
        }
        StorageError::StaleRevision => {
            ApiError::new(ErrorCode::StaleTarget, "terminal state changed", false)
        }
        StorageError::OperationConflict => ApiError::new(
            ErrorCode::Conflict,
            "operation identity conflicts with an existing request",
            false,
        ),
        StorageError::OperationExpired => {
            ApiError::new(ErrorCode::Conflict, "operation identity has expired", false)
        }
        StorageError::ActiveProfile => ApiError::new(
            ErrorCode::Conflict,
            "active profile cannot be removed",
            false,
        ),
        StorageError::InvalidIdentity | StorageError::InvalidEnum => {
            invalid_request("profile metadata is invalid")
        }
        _ => internal_error(),
    }
}

#[allow(clippy::needless_pass_by_value)]
fn platform_api_error(error: PlatformError) -> ApiError {
    use vibe_platform::PlatformErrorCode;
    let code = match error.code {
        PlatformErrorCode::NotFound => ErrorCode::NotFound,
        PlatformErrorCode::IdentityMismatch => ErrorCode::StaleTarget,
        PlatformErrorCode::Conflict => ErrorCode::Conflict,
        PlatformErrorCode::PermissionDenied => ErrorCode::Forbidden,
        PlatformErrorCode::InvalidInput => ErrorCode::InvalidRequest,
        PlatformErrorCode::Unavailable | PlatformErrorCode::Io => ErrorCode::CapabilityUnavailable,
    };
    ApiError::new(
        code,
        "local terminal dependency is unavailable",
        error.retryable,
    )
}

fn host_api_error(error: TerminalHostClientError) -> ApiError {
    match error {
        TerminalHostClientError::Remote(error) => error,
        TerminalHostClientError::IdentityMismatch => ApiError::new(
            ErrorCode::StaleTarget,
            "terminal Host identity changed",
            false,
        ),
        TerminalHostClientError::ProtocolMismatch | TerminalHostClientError::VersionMismatch => {
            ApiError::new(
                ErrorCode::ProtocolMismatch,
                "terminal Host is incompatible",
                false,
            )
        }
        TerminalHostClientError::UnversionedHost
        | TerminalHostClientError::InvalidHostExecutable => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "installed terminal Host is invalid",
            false,
        ),
        TerminalHostClientError::Launch => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "terminal Host could not be launched",
            false,
        ),
        TerminalHostClientError::Timeout => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "terminal Host did not become ready",
            true,
        ),
        TerminalHostClientError::InvalidReady
        | TerminalHostClientError::InvalidRequest
        | TerminalHostClientError::Json(_) => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "terminal Host response is invalid",
            false,
        ),
        TerminalHostClientError::Platform(_) => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "terminal Host local endpoint is unavailable",
            false,
        ),
    }
}

fn decode_params<T: DeserializeOwned>(request: &Request<Value>) -> Result<T, ApiError> {
    serde_json::from_value(request.params.clone()).map_err(|_| {
        ApiError::new(
            ErrorCode::InvalidRequest,
            "request parameters are invalid",
            false,
        )
    })
}

fn require_empty_params(request: &Request<Value>) -> Result<(), ApiError> {
    if request
        .params
        .as_object()
        .is_some_and(serde_json::Map::is_empty)
    {
        Ok(())
    } else {
        Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "request parameters must be an empty object",
            false,
        ))
    }
}

fn success<T: serde::Serialize>(request: &Request<Value>, result: T) -> Response<Value> {
    match serde_json::to_value(result) {
        Ok(value) => Response::success(request.request_id, value),
        Err(_) => failure(
            request,
            ErrorCode::Internal,
            "response serialization failed",
        ),
    }
}

fn failure(request: &Request<Value>, code: ErrorCode, message: &'static str) -> Response<Value> {
    Response::failure(request.request_id, ApiError::new(code, message, false))
}

fn unix_time_millis() -> Result<u64, ServiceError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ServiceError::InvalidSystemTime)?;
    u64::try_from(duration.as_millis()).map_err(|_| ServiceError::InvalidSystemTime)
}

fn prepare_state_root(path: &Path) -> Result<(), ServiceError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(ServiceError::UnsafeStateRoot);
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path).map_err(|_| ServiceError::StateRootIo)?;
        }
        Err(_) => return Err(ServiceError::StateRootIo),
    }

    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| ServiceError::StateRootIo)?;
        let metadata = std::fs::symlink_metadata(path).map_err(|_| ServiceError::StateRootIo)?;
        if metadata.uid() != nix::unistd::Uid::effective().as_raw()
            || metadata.mode() & 0o777 != 0o700
        {
            return Err(ServiceError::UnsafeStateRoot);
        }
    }
    vibe_platform::prepare_codex_state_root(path).map_err(|_| ServiceError::UnsafeStateRoot)?;
    Ok(())
}

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("current-user data root is unavailable")]
    MissingUserDataRoot,
    #[error("state root is not a private real directory")]
    UnsafeStateRoot,
    #[error("state root operation failed")]
    StateRootIo,
    #[error("system clock is invalid")]
    InvalidSystemTime,
    #[error("remote access configuration failed")]
    RemoteConfiguration,
    #[error("local IPC operation failed")]
    Platform(#[from] PlatformError),
    #[error("storage operation failed")]
    Storage(#[from] StorageError),
    #[error("local RPC payload is invalid")]
    Json(#[from] serde_json::Error),
    #[error("Terminal Host configuration failed")]
    TerminalHost(#[from] TerminalHostClientError),
}

#[derive(Debug, Error)]
pub enum ServiceClientError {
    #[error("Service configuration failed")]
    Configuration(#[from] ServiceError),
    #[error("local IPC operation failed")]
    Platform(#[from] PlatformError),
    #[error("Service RPC payload is invalid")]
    Json(#[from] serde_json::Error),
    #[error("Service request is invalid")]
    InvalidRequest,
    #[error("Service RPC timed out")]
    Timeout,
    #[error("Service response identity does not match")]
    IdentityMismatch,
    #[error("Service rejected the request: {0:?}")]
    Remote(ApiError),
}

#[cfg(test)]
mod tests;
