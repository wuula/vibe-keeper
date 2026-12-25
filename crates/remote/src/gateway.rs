use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod files;

use async_trait::async_trait;
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use uuid::Uuid;
use vibe_protocol::{
    ConversationListResult, ConversationReadResult, ConversationSendRequest,
    ConversationSendResult, HostGeneration, HostInputAck, HostInputKind, HostOutputChunk,
    OperationId, Revision, TerminalId, ToolSessionId,
};
use vibe_storage::{
    CredentialDigest, Database, DeviceRepository, DeviceState, PairedDeviceRecord, StorageError,
};

use crate::{
    FlowError, PairDeviceRequest, PairDeviceResponse, PairingCode, PairingError, RemoteBindScope,
    RemoteClientMessage, RemoteDeviceResponse, RemoteDeviceState, RemoteFlowController,
    RemoteInputAcknowledgement, RemoteInputAcknowledgementKind, RemoteReadyKind, RemoteSocketReady,
    RemoteStatusResponse, RevokeDeviceRequest,
    pairing::{PairingAuthority, credential_digest},
};

pub const DEVICE_COOKIE: &str = "vibe_device";
const PAIRING_ATTEMPTS: u8 = 5;
const PAIRING_TTL_MS: i64 = 5 * 60 * 1000;
const DEVICE_TTL_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// ADR0385: devices paired over a plaintext HTTP entry (LAN, self-hosted HTTP) expire sooner.
const PLAINTEXT_DEVICE_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_WEBSOCKET_MESSAGE: usize = 16 * 1024;
const MAX_WEBSOCKET_MESSAGE_U32: u32 = 16 * 1024;
const WEBSOCKET_AUTH_RECHECK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindScope {
    Loopback,
    LocalNetwork,
}

#[derive(Debug, Clone)]
pub struct RemotePolicy {
    pub enabled: bool,
    pub bind_scope: BindScope,
    pub allowed_hosts: BTreeSet<String>,
    pub allowed_origins: BTreeSet<String>,
    pub secure_cookies: bool,
    pub secure_cookie_hosts: BTreeSet<String>,
    /// Hosts reached over plaintext HTTP across a network; new pairings there get a 7-day TTL.
    pub plaintext_hosts: BTreeSet<String>,
    pub max_request_bytes: usize,
}

impl RemotePolicy {
    #[must_use]
    pub fn loopback(host: impl Into<String>, origin: impl Into<String>) -> Self {
        Self {
            enabled: false,
            bind_scope: BindScope::Loopback,
            allowed_hosts: BTreeSet::from([host.into()]),
            allowed_origins: BTreeSet::from([origin.into()]),
            secure_cookies: false,
            secure_cookie_hosts: BTreeSet::new(),
            plaintext_hosts: BTreeSet::new(),
            max_request_bytes: 16 * 1024,
        }
    }

    /// Validates the remote listener and browser security policy.
    ///
    /// # Errors
    ///
    /// Rejects empty allowlists, unsafe origins, oversized limits, or insecure non-loopback use.
    pub fn validate(&self) -> Result<(), GatewayError> {
        let valid_host = |value: &String| {
            !value.is_empty()
                && value.len() <= 255
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-:[]".contains(&byte))
        };
        if self.allowed_hosts.is_empty()
            || self.allowed_origins.is_empty()
            || !self.allowed_hosts.iter().all(valid_host)
            || self.max_request_bytes == 0
            || self.max_request_bytes > 1024 * 1024
        {
            return Err(GatewayError::InvalidPolicy);
        }
        for origin in &self.allowed_origins {
            let allowed_scheme = origin.starts_with("https://") || origin.starts_with("http://");
            if !allowed_scheme || origin.len() > 512 || origin.ends_with('/') {
                return Err(GatewayError::InvalidPolicy);
            }
        }
        if !self.secure_cookie_hosts.is_subset(&self.allowed_hosts)
            || !self.plaintext_hosts.is_subset(&self.allowed_hosts)
            || !self.plaintext_hosts.is_disjoint(&self.secure_cookie_hosts)
            || self
                .secure_cookie_hosts
                .iter()
                .any(|host| !self.allowed_origins.contains(&format!("https://{host}")))
        {
            return Err(GatewayError::InvalidPolicy);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GatewayError {
    #[error("invalid remote policy")]
    InvalidPolicy,
    #[error("remote state lock failed")]
    StateUnavailable,
    #[error("remote listener scope is invalid")]
    InvalidListener,
    #[error("remote server failed")]
    Serve,
}

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_millis()).ok())
            .unwrap_or(i64::MAX)
    }
}

#[derive(Debug, Clone)]
pub struct ManualClock(Arc<AtomicI64>);

impl ManualClock {
    #[must_use]
    pub fn new(now_ms: i64) -> Self {
        Self(Arc::new(AtomicI64::new(now_ms)))
    }

    pub fn set(&self, now_ms: i64) {
        self.0.store(now_ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct GatewayState {
    database: Arc<Mutex<Database>>,
    pairing: Arc<Mutex<PairingAuthority>>,
    policy: RemotePolicy,
    clock: Arc<dyn Clock>,
    terminal_source: Option<Arc<dyn RemoteTerminalSource>>,
    conversation_source: Option<Arc<dyn RemoteConversationSource>>,
    push_source: Option<Arc<dyn RemotePushSource>>,
    shutdown: tokio::sync::watch::Sender<bool>,
    socket_slots: Arc<tokio::sync::Semaphore>,
    event_slots: Arc<tokio::sync::Semaphore>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RemoteTerminalError {
    #[error("terminal was not found")]
    NotFound,
    #[error("terminal identity changed")]
    StaleTarget,
    #[error("terminal operation is unavailable")]
    Unavailable,
    #[error("terminal operation outcome is unknown")]
    OutcomeUnknown,
}

#[async_trait]
pub trait RemoteTerminalSession: Send {
    fn generation(&self) -> HostGeneration;
    async fn read_output(
        &mut self,
        max_bytes: u32,
    ) -> Result<vibe_protocol::HostOutputChunk, RemoteTerminalError>;
    async fn acknowledge(&mut self, sequence: u64) -> Result<(), RemoteTerminalError>;
    async fn input(
        &mut self,
        operation_id: OperationId,
        input: HostInputKind,
    ) -> Result<HostInputAck, RemoteTerminalError>;
}

#[async_trait]
pub trait RemoteTerminalSource: Send + Sync {
    async fn connect(
        &self,
        terminal_id: TerminalId,
        from_sequence: u64,
    ) -> Result<Box<dyn RemoteTerminalSession>, RemoteTerminalError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RemoteConversationError {
    #[error("device authentication is no longer valid")]
    Unauthorized,
    #[error("conversation action is not supported")]
    Unsupported,
    #[error("conversation was not found")]
    NotFound,
    #[error("conversation request is invalid")]
    InvalidRequest,
    #[error("conversation is unavailable")]
    Unavailable,
    #[error("native request is no longer pending")]
    StaleRequest,
    #[error("conversation operation outcome is unknown")]
    OutcomeUnknown,
}

/// ADR0504: one part of a video file the phone plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMediaBytes {
    /// Size of the whole file.
    pub size: u64,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

/// Authenticated bridge to the Service-owned AI session operations.
///
/// Web Push subscriptions per paired device (ADR0385, M10-T114). The Service stores them and
/// sends notifications; the gateway only validates and forwards authenticated requests.
#[async_trait]
pub trait RemotePushSource: Send + Sync {
    /// The VAPID `applicationServerKey`, or `None` while push is unavailable.
    fn public_key(&self) -> Option<String>;
    fn subscribed(&self, device_id: Uuid) -> bool;
    async fn subscribe(
        &self,
        device_id: Uuid,
        subscription: crate::push::PushSubscription,
    ) -> Result<(), RemoteConversationError>;
    async fn unsubscribe(&self, device_id: Uuid) -> Result<(), RemoteConversationError>;
}

/// Implementations run inside the Service process; the gateway never reads native tool files
/// itself. `list` must only return sessions the Service confirmed as still active.
#[async_trait]
pub trait RemoteConversationSource: Send + Sync {
    /// Returns the shared metadata invalidation journal without scanning native sources.
    /// # Errors
    /// Returns unsupported on older sources or unavailable when the Service has stopped.
    fn events(&self) -> Result<Arc<crate::RemoteEventJournal>, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    fn supports_images(&self) -> bool {
        false
    }
    async fn send_images(
        &self,
        _device: Uuid,
        _session: ToolSessionId,
        _request: crate::RemoteImageMessageRequest,
    ) -> Result<ConversationSendResult, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn history(
        &self,
        _session_id: ToolSessionId,
        _before: Option<String>,
    ) -> Result<vibe_protocol::ConversationHistoryPage, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn projects(
        &self,
        _device_id: Uuid,
    ) -> Result<vibe_protocol::ProjectListResult, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn open_terminal(
        &self,
        _device_id: Uuid,
        _request: vibe_protocol::ConversationOpenTerminalRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn launch(
        &self,
        _device_id: Uuid,
        _request: vibe_protocol::ConversationLaunchRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn launch_status(
        &self,
        _device_id: Uuid,
        _operation_id: OperationId,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    // ADR0579: model configurations live on the computer; a paired phone edits them like the
    // computer does, including native content and saved keys.
    async fn preview_model_config(
        &self,
        _request: vibe_protocol::ModelConfigPreviewRequest,
    ) -> Result<vibe_protocol::ModelConfigContent, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn model_configs(
        &self,
    ) -> Result<vibe_protocol::ModelConfigList, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn read_model_config(
        &self,
        _config_id: Uuid,
    ) -> Result<vibe_protocol::ModelConfigDetail, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn save_model_config(
        &self,
        _request: vibe_protocol::ModelConfigSaveRequest,
    ) -> Result<vibe_protocol::ModelConfigDetail, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn remove_model_config(
        &self,
        _config_id: Uuid,
        _request: crate::RemoteModelConfigTarget,
    ) -> Result<vibe_protocol::ModelConfigList, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }
    async fn diagnose_model_config(
        &self,
        _config_id: Uuid,
        _request: crate::RemoteModelConfigTarget,
    ) -> Result<vibe_protocol::ModelConfigDiagnosticResult, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    async fn stop(
        &self,
        _device_id: Uuid,
        _request: vibe_protocol::ConversationStopRequest,
    ) -> Result<vibe_protocol::ConversationStopResult, RemoteConversationError> {
        Err(RemoteConversationError::Unavailable)
    }

    /// ADR0491: reads one local file the paired phone opened from a reply. `path` is absolute
    /// or starts with `~`; any regular file the user can read is allowed.
    async fn read_file(
        &self,
        _path: String,
    ) -> Result<crate::RemoteFileView, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0504: the first candidate (absolute or `~`) that is a readable regular file.
    async fn locate_file(
        &self,
        _candidates: Vec<String>,
    ) -> Result<Option<String>, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0504: up to `length` bytes of a video from `offset`. `NotFound` when the path is not
    /// a readable regular file with a video extension.
    async fn read_media(
        &self,
        _path: String,
        _offset: u64,
        _length: u64,
    ) -> Result<RemoteMediaBytes, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0488: ends an idle external agy/Claude and reopens the same conversation in a
    /// built-in terminal. The result is queried through `launch_status`.
    async fn switch_to_built_in(
        &self,
        _device_id: Uuid,
        _session_id: ToolSessionId,
        _request: crate::RemoteSessionSwitchRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0581: finished conversations of all four tools, newest first.
    async fn past_sessions(
        &self,
        _query: crate::RemotePastSessionQuery,
    ) -> Result<crate::RemotePastSessionList, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0581: reads one past conversation and whether it can be continued; changes nothing.
    async fn read_past_session(
        &self,
        _session_id: ToolSessionId,
    ) -> Result<crate::RemotePastSessionRead, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0581: reopens a past conversation in a built-in terminal. The result is queried
    /// through `launch_status`.
    async fn resume_past_session(
        &self,
        _device_id: Uuid,
        _session_id: ToolSessionId,
        _request: crate::RemotePastSessionResumeRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0582: opens a new conversation that ends with the chosen reply. The result is queried
    /// through `launch_status`.
    async fn branch_session(
        &self,
        _device_id: Uuid,
        _session_id: ToolSessionId,
        _request: crate::RemoteSessionBranchRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0554: toggles auto-continue guard for a verified session from the phone list.
    async fn configure_guard(
        &self,
        _device_id: Uuid,
        _session_id: ToolSessionId,
        _request: crate::RemoteSessionGuardRequest,
    ) -> Result<crate::RemoteSessionGuardResult, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0577: asks an idle verified session to compact its context once.
    async fn compact(
        &self,
        _device_id: Uuid,
        _session_id: ToolSessionId,
        _request: crate::RemoteSessionCompactRequest,
    ) -> Result<crate::RemoteSessionCompactResult, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0577: progress of a compaction this device requested; never starts one.
    async fn compact_status(
        &self,
        _device_id: Uuid,
        _session_id: ToolSessionId,
        _operation_id: OperationId,
    ) -> Result<crate::RemoteSessionCompactResult, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    /// ADR0554: ends a verified built-in terminal or closes/terminates a verified external session.
    async fn close_session(
        &self,
        _device_id: Uuid,
        _session_id: ToolSessionId,
        _request: crate::RemoteSessionCloseRequest,
    ) -> Result<crate::RemoteSessionCloseResult, RemoteConversationError> {
        Err(RemoteConversationError::Unsupported)
    }

    async fn pending(
        &self,
        _device_id: Uuid,
        _session_id: ToolSessionId,
    ) -> Result<vibe_protocol::InteractionSnapshot, RemoteConversationError> {
        Err(RemoteConversationError::Unavailable)
    }
    async fn respond(
        &self,
        _device_id: Uuid,
        _session_id: ToolSessionId,
        _request: vibe_protocol::InteractionRespondRequest,
    ) -> Result<vibe_protocol::InteractionRespondResult, RemoteConversationError> {
        Err(RemoteConversationError::Unavailable)
    }
    async fn list(&self) -> Result<ConversationListResult, RemoteConversationError>;
    async fn read(
        &self,
        session_id: ToolSessionId,
    ) -> Result<ConversationReadResult, RemoteConversationError>;
    async fn send(
        &self,
        device_id: Uuid,
        request: ConversationSendRequest,
    ) -> Result<ConversationSendResult, RemoteConversationError>;
    async fn send_status(
        &self,
        device_id: Uuid,
        session_id: ToolSessionId,
        operation_id: OperationId,
    ) -> Result<vibe_protocol::ConversationSendStatus, RemoteConversationError>;
}

#[derive(Clone)]
pub struct RemoteGateway {
    state: Arc<GatewayState>,
}

impl std::fmt::Debug for RemoteGateway {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteGateway")
            .field("policy", &self.state.policy)
            .finish_non_exhaustive()
    }
}

impl RemoteGateway {
    /// Creates a gateway around the Service-owned database.
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError::InvalidPolicy`] for an unsafe listener/browser policy.
    pub fn new(
        database: Database,
        policy: RemotePolicy,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, GatewayError> {
        Self::new_shared(Arc::new(Mutex::new(database)), policy, clock)
    }

    /// Creates a gateway using the Service-owned database lock.
    ///
    /// This keeps all `SQLite` writes inside the production Service process while allowing the
    /// local RPC and HTTP gateway to share one live connection safely.
    ///
    /// # Errors
    ///
    /// Returns an error when the remote security policy is invalid.
    pub fn new_shared(
        database: Arc<Mutex<Database>>,
        policy: RemotePolicy,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, GatewayError> {
        Self::new_shared_with_terminal_source(database, policy, clock, None)
    }

    /// Creates a shared gateway with an optional authenticated terminal source.
    ///
    /// # Errors
    ///
    /// Returns an error when the remote security policy is invalid.
    pub fn new_shared_with_terminal_source(
        database: Arc<Mutex<Database>>,
        policy: RemotePolicy,
        clock: Arc<dyn Clock>,
        terminal_source: Option<Arc<dyn RemoteTerminalSource>>,
    ) -> Result<Self, GatewayError> {
        Self::new_shared_with_sources(database, policy, clock, terminal_source, None)
    }

    /// Creates a shared gateway with optional authenticated terminal and conversation sources.
    ///
    /// # Errors
    ///
    /// Returns an error when the remote security policy is invalid.
    pub fn new_shared_with_sources(
        database: Arc<Mutex<Database>>,
        policy: RemotePolicy,
        clock: Arc<dyn Clock>,
        terminal_source: Option<Arc<dyn RemoteTerminalSource>>,
        conversation_source: Option<Arc<dyn RemoteConversationSource>>,
    ) -> Result<Self, GatewayError> {
        policy.validate()?;
        Ok(Self {
            state: Arc::new(GatewayState {
                database,
                pairing: Arc::new(Mutex::new(PairingAuthority::default())),
                policy,
                clock,
                terminal_source,
                conversation_source,
                push_source: None,
                shutdown: tokio::sync::watch::channel(false).0,
                socket_slots: Arc::new(tokio::sync::Semaphore::new(64)),
                event_slots: Arc::new(tokio::sync::Semaphore::new(64)),
            }),
        })
    }

    /// Issues one short-lived, attempt-bounded pairing code for display on the trusted desktop.
    ///
    /// # Errors
    ///
    /// Returns an error if remote access is disabled or state is unavailable.
    pub fn issue_pairing_code(&self) -> Result<PairingCode, PairingError> {
        if !self.state.policy.enabled || *self.state.shutdown.borrow() {
            return Err(PairingError::Unavailable);
        }
        lock(&self.state.pairing)
            .map_err(|_| PairingError::Unavailable)?
            .issue(self.state.clock.now_ms(), PAIRING_TTL_MS, PAIRING_ATTEMPTS)
    }

    /// Reads the outcome of one pairing identity for the authenticated local Service only.
    /// This is deliberately not exposed by the public HTTP status endpoint.
    ///
    /// # Errors
    /// Returns an error if the shared pairing state is unavailable.
    pub fn pairing_status(
        &self,
        pairing_id: uuid::Uuid,
    ) -> Result<vibe_protocol::AccessPairStatusResult, PairingError> {
        Ok(lock(&self.state.pairing)
            .map_err(|_| PairingError::Unavailable)?
            .status(pairing_id, self.state.clock.now_ms()))
    }

    /// Installs the Web Push source before the gateway is shared or forked.
    /// Returns false when the gateway is already shared.
    pub fn set_push_source(&mut self, source: Arc<dyn RemotePushSource>) -> bool {
        Arc::get_mut(&mut self.state).is_some_and(|state| {
            state.push_source = Some(source);
            true
        })
    }

    #[must_use]
    pub fn policy(&self) -> &RemotePolicy {
        &self.state.policy
    }

    /// Creates an independently stoppable listener with the same pairing authority and devices.
    /// # Errors
    /// Rejects an invalid route policy.
    pub fn fork_with_policy(&self, policy: RemotePolicy) -> Result<Self, GatewayError> {
        policy.validate()?;
        Ok(Self {
            state: Arc::new(GatewayState {
                database: Arc::clone(&self.state.database),
                pairing: Arc::clone(&self.state.pairing),
                policy,
                clock: Arc::clone(&self.state.clock),
                terminal_source: self.state.terminal_source.clone(),
                conversation_source: self.state.conversation_source.clone(),
                push_source: self.state.push_source.clone(),
                shutdown: tokio::sync::watch::channel(false).0,
                socket_slots: Arc::clone(&self.state.socket_slots),
                event_slots: Arc::clone(&self.state.event_slots),
            }),
        })
    }

    #[must_use]
    pub fn bind_address(&self, port: u16) -> SocketAddr {
        let ip = match self.state.policy.bind_scope {
            BindScope::Loopback => IpAddr::V4(Ipv4Addr::LOCALHOST),
            BindScope::LocalNetwork => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        };
        SocketAddr::new(ip, port)
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/v1/status", get(status))
            .route("/v1/pair", post(pair))
            .route("/v1/devices", get(devices))
            .route("/v1/terminals", get(terminals))
            .route("/v1/sessions", get(sessions).post(session_launch))
            .route("/v1/events", get(events))
            .route("/v1/projects", get(projects))
            .route(
                "/v1/model-configs",
                get(model_configs).post(model_config_save),
            )
            .route("/v1/model-configs/preview", post(model_config_preview))
            .route("/v1/model-configs/{config_id}", get(model_config_read))
            .route(
                "/v1/model-configs/{config_id}/remove",
                post(model_config_remove),
            )
            .route(
                "/v1/model-configs/{config_id}/diagnose",
                post(model_config_diagnose),
            )
            .route("/v1/past-sessions", get(past_sessions))
            .route("/v1/sessions/{session_id}/branch", post(session_branch))
            .route("/v1/past-sessions/{session_id}", get(past_session_read))
            .route(
                "/v1/past-sessions/{session_id}/resume",
                post(past_session_resume),
            )
            .route("/v1/files", get(file_read))
            .route("/v1/files/locate", post(files::locate))
            .route("/v1/files/stream", get(files::stream))
            .route("/v1/files/chunk", get(files::chunk))
            .route("/v1/directory-terminals", post(directory_terminal))
            .route(
                "/v1/session-launches/{operation_id}",
                get(session_launch_status),
            )
            .route("/v1/sessions/{session_id}", get(session_read))
            .route("/v1/sessions/{session_id}/history", get(session_history))
            .route("/v1/sessions/{session_id}/messages", post(session_message))
            .route(
                "/v1/sessions/{session_id}/image-messages",
                post(session_image_message),
            )
            .route("/v1/sessions/{session_id}/stop", post(session_stop))
            .route(
                "/v1/sessions/{session_id}/switch-to-built-in",
                post(session_switch),
            )
            .route("/v1/sessions/{session_id}/guard", post(session_guard))
            .route("/v1/sessions/{session_id}/close", post(session_close))
            .route("/v1/sessions/{session_id}/compact", post(session_compact))
            .route(
                "/v1/sessions/{session_id}/compact/{operation_id}",
                get(session_compact_status),
            )
            .route(
                "/v1/sessions/{session_id}/interactions",
                get(session_pending),
            )
            .route(
                "/v1/sessions/{session_id}/interactions/respond",
                post(session_respond),
            )
            .route(
                "/v1/sessions/{session_id}/operations/{operation_id}",
                get(session_send_status),
            )
            .route("/v1/logout", post(logout))
            .route("/v1/push", get(push_status))
            .route("/v1/push/subscribe", post(push_subscribe))
            .route("/v1/push/unsubscribe", post(push_unsubscribe))
            .route("/v1/devices/{device_id}/revoke", post(revoke))
            .route("/v1/terminals/{terminal_id}/stream", get(terminal_stream))
            .layer(DefaultBodyLimit::max(self.state.policy.max_request_bytes))
            .with_state(Arc::clone(&self.state))
            .layer(axum::middleware::map_response(secure_response))
    }

    /// Revokes this listener lifetime, including already-upgraded `WebSockets`.
    pub fn shutdown(&self) {
        self.state.shutdown.send_replace(true);
    }

    pub fn router_with_web(&self, assets: &'static [WebAsset]) -> Router {
        let state = Arc::clone(&self.state);
        self.router()
            .fallback(get(move |uri: axum::http::Uri, headers: HeaderMap| {
                let state = Arc::clone(&state);
                async move {
                    validate_request(&state, &headers, false, false)?;
                    if uri.path() == "/" {
                        return Ok(axum::response::Redirect::temporary("/remote").into_response());
                    }
                    let path = match uri.path() {
                        "/" | "/remote" | "/remote/" => "/index.html",
                        path => path,
                    };
                    let asset = assets
                        .iter()
                        .find(|asset| asset.path == path)
                        .ok_or_else(|| ApiError::not_found("web_resource_unavailable"))?;
                    let (body, gzip) = asset
                        .body(accepts_gzip(&headers))
                        .ok_or_else(|| ApiError::not_found("web_resource_unavailable"))?;
                    let mut response = secure_response(
                        (
                            [(header::CONTENT_TYPE, asset.content_type)],
                            body.into_owned(),
                        )
                            .into_response(),
                    )
                    .await;
                    let response_headers = response.headers_mut();
                    if gzip {
                        response_headers
                            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                    }
                    if asset.gzip {
                        response_headers
                            .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
                    }
                    if asset.immutable {
                        response_headers.insert(
                            header::CACHE_CONTROL,
                            HeaderValue::from_static(IMMUTABLE_ASSET_CACHE),
                        );
                    }
                    Ok::<_, ApiError>(response)
                }
            }))
    }

    /// Serves the gateway on an already-bound listener after checking its scope.
    ///
    /// # Errors
    ///
    /// Rejects a non-loopback listener under loopback policy or an unspecified bind address.
    /// LAN and Tailscale HTTP listeners must bind an explicit, locally verified interface.
    pub async fn serve(self, listener: TcpListener) -> Result<(), GatewayError> {
        self.serve_with_web(listener, &[]).await
    }

    /// Serves the same authenticated API with immutable, compile-time web assets.
    /// # Errors
    /// Rejects unsafe listeners and reports server errors.
    pub async fn serve_with_web(
        self,
        listener: TcpListener,
        assets: &'static [WebAsset],
    ) -> Result<(), GatewayError> {
        let address = listener
            .local_addr()
            .map_err(|_| GatewayError::InvalidListener)?;
        if (self.state.policy.bind_scope == BindScope::Loopback && !address.ip().is_loopback())
            || address.ip().is_unspecified()
        {
            return Err(GatewayError::InvalidListener);
        }
        axum::serve(listener, self.router_with_web(assets))
            .await
            .map_err(|_| GatewayError::Serve)
    }
}

/// Only release-build assets are served; no runtime paths are opened.
#[derive(Clone, Copy)]
pub struct WebAsset {
    pub path: &'static str,
    pub bytes: &'static [u8],
    pub content_type: &'static str,
    /// ADR0520: `bytes` are gzip-compressed at build time.
    pub gzip: bool,
    /// ADR0520: a content-hashed build file whose bytes never change under this path.
    pub immutable: bool,
}

/// ADR0520: content-hashed build files may be cached; pages, metadata and APIs stay `no-store`.
pub const IMMUTABLE_ASSET_CACHE: &str = "private, max-age=31536000, immutable";

impl WebAsset {
    /// The bytes to send and whether they are gzip-encoded. A client that does not accept gzip
    /// receives the decompressed original; a corrupt embedded body is reported as unavailable.
    #[must_use]
    pub fn body(&self, accepts_gzip: bool) -> Option<(std::borrow::Cow<'static, [u8]>, bool)> {
        if !self.gzip {
            return Some((std::borrow::Cow::Borrowed(self.bytes), false));
        }
        if accepts_gzip {
            return Some((std::borrow::Cow::Borrowed(self.bytes), true));
        }
        let mut plain = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(self.bytes), &mut plain)
            .ok()?;
        Some((std::borrow::Cow::Owned(plain), false))
    }
}

/// Whether an `Accept-Encoding` header admits gzip (a `q=0` weight refuses it).
#[must_use]
pub fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| {
            let mut parts = coding.split(';').map(str::trim);
            let name = parts.next().unwrap_or_default();
            let refused = parts.any(|parameter| {
                parameter
                    .strip_prefix("q=")
                    .and_then(|weight| weight.parse::<f32>().ok())
                    .is_some_and(|weight| weight <= 0.0)
            });
            (name.eq_ignore_ascii_case("gzip") || name == "*") && !refused
        })
}

async fn secure_response(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; media-src 'self' blob:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"));
    response
}

async fn terminals(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<crate::RemoteTerminalSummary>>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    authenticate(&state, &headers)?;
    let database = lock(&state.database)?;
    let preferences = vibe_storage::WorkspacePreferencesRepository::new(&database)
        .get()
        .map_err(|_| ApiError::internal())?;
    let records = vibe_storage::TerminalRepository::new(&database)
        .list()
        .map_err(|_| ApiError::internal())?;
    Ok(Json(
        records
            .into_iter()
            .take(1024)
            .map(|record| crate::RemoteTerminalSummary {
                terminal_id: record.terminal_id,
                generation: record.host_generation,
                name: preferences
                    .terminal_names
                    .get(&record.terminal_id.to_string())
                    .cloned()
                    .unwrap_or(record.display_name),
                command: record.command,
                running: record.state == vibe_storage::TerminalState::Running,
            })
            .collect(),
    ))
}

/// Push is offered only on HTTPS entries (Secure-cookie hosts, including the relay); browsers do
/// not allow it on plain HTTP pages anyway.
async fn push_status(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let key = state
        .push_source
        .as_ref()
        .filter(|_| secure_cookie(&state, &headers))
        .and_then(|source| source.public_key());
    let subscribed = state
        .push_source
        .as_ref()
        .is_some_and(|source| source.subscribed(device.device_id));
    Ok(Json(
        json!({ "available": key.is_some(), "public_key": key, "subscribed": subscribed }),
    ))
}

async fn push_subscribe(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(subscription): Json<crate::push::PushSubscription>,
) -> Result<StatusCode, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    if !secure_cookie(&state, &headers) {
        return Err(ApiError::forbidden("push_requires_https"));
    }
    if !subscription.valid() {
        return Err(ApiError::bad_request("invalid_push_subscription"));
    }
    let source = state
        .push_source
        .as_ref()
        .ok_or_else(|| ApiError::unavailable("push_unavailable"))?;
    source
        .subscribe(device.device_id, subscription)
        .await
        .map_err(map_remote_conversation_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn push_unsubscribe(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(_body): Json<serde_json::Value>,
) -> Result<StatusCode, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    if let Some(source) = state.push_source.as_ref() {
        source
            .unsubscribe(device.device_id)
            .await
            .map_err(map_remote_conversation_error)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn logout(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(_body): Json<serde_json::Value>,
) -> Result<Response, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let digest = authenticate(&state, &headers)?;
    let device = authenticate_digest(&state, digest)?;
    let database = lock(&state.database)?;
    DeviceRepository::new(&database)
        .revoke(device.device_id, device.revision, state.clock.now_ms())
        .map_err(|error| map_storage_error(&error))?;
    let secure = if secure_cookie(&state, &headers) {
        "; Secure"
    } else {
        ""
    };
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{DEVICE_COOKIE}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{secure}"
        ))
        .map_err(|_| ApiError::internal())?,
    );
    Ok(response)
}

async fn status(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Result<Json<RemoteStatusResponse>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    Ok(Json(RemoteStatusResponse {
        enabled: state.policy.enabled,
        scope: match state.policy.bind_scope {
            BindScope::Loopback => RemoteBindScope::Loopback,
            BindScope::LocalNetwork => RemoteBindScope::LocalNetwork,
        },
        pairing_available: state.policy.enabled,
    }))
}

async fn pair(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(request): Json<PairDeviceRequest>,
) -> Result<Response, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let now = state.clock.now_ms();
    let ttl_ms = if header_text(&headers, header::HOST)
        .is_some_and(|host| state.policy.plaintext_hosts.contains(host))
    {
        PLAINTEXT_DEVICE_TTL_MS
    } else {
        DEVICE_TTL_MS
    };
    let database = lock(&state.database)?;
    let paired = lock(&state.pairing)?
        .consume(&database, &request.code, &request.display_name, now, ttl_ms)
        .map_err(|_| ApiError::unauthorized("pairing_failed"))?;
    let expires_at_ms = paired.record.expires_at_ms.ok_or_else(ApiError::internal)?;
    let max_age = ttl_ms / 1000;
    let secure = if secure_cookie(&state, &headers) {
        "; Secure"
    } else {
        ""
    };
    let cookie = format!(
        "{DEVICE_COOKIE}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}",
        paired.token
    );
    let mut response = Json(PairDeviceResponse {
        device_id: paired.record.device_id,
        display_name: paired.record.display_name,
        expires_at_ms,
    })
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(|_| ApiError::internal())?,
    );
    Ok(response)
}

async fn devices(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<RemoteDeviceResponse>>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    authenticate(&state, &headers)?;
    let now = state.clock.now_ms();
    let database = lock(&state.database)?;
    let records = DeviceRepository::new(&database)
        .list(now)
        .map_err(|_| ApiError::internal())?;
    Ok(Json(records.into_iter().map(device_response).collect()))
}

async fn projects(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Result<Json<vibe_protocol::ProjectListResult>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    conversation_source(&state)?
        .projects(device.device_id)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

/// ADR0579: every model configuration route needs a live paired device, like session actions.
async fn model_configs(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Result<Json<vibe_protocol::ModelConfigList>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    authenticate_digest(&state, authenticate(&state, &headers)?)?;
    conversation_source(&state)?
        .model_configs()
        .await
        .map(Json)
        .map_err(map_model_config_error)
}

async fn model_config_read(
    State(state): State<Arc<GatewayState>>,
    Path(config_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<vibe_protocol::ModelConfigDetail>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    authenticate_digest(&state, authenticate(&state, &headers)?)?;
    conversation_source(&state)?
        .read_model_config(parse_config_id(&config_id)?)
        .await
        .map(Json)
        .map_err(map_model_config_error)
}

/// Authenticates before buffering: a configuration may exceed the ordinary request limit.
async fn model_config_body<T: serde::de::DeserializeOwned>(
    state: &GatewayState,
    request: axum::extract::Request,
) -> Result<T, ApiError> {
    validate_request(state, request.headers(), true, true)?;
    authenticate_digest(state, authenticate(state, request.headers())?)?;
    // JSON escaping can roughly double the 256 KiB a configuration may hold.
    let body = axum::body::to_bytes(
        request.into_body(),
        4 * vibe_protocol::MAX_MODEL_CONFIG_BYTES,
    )
    .await
    .map_err(|_| ApiError::bad_request("invalid_model_config"))?;
    serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("invalid_model_config"))
}

async fn model_config_preview(
    State(state): State<Arc<GatewayState>>,
    request: axum::extract::Request,
) -> Result<Json<vibe_protocol::ModelConfigContent>, ApiError> {
    let request = model_config_body(&state, request).await?;
    conversation_source(&state)?
        .preview_model_config(request)
        .await
        .map(Json)
        .map_err(map_model_config_error)
}

async fn model_config_save(
    State(state): State<Arc<GatewayState>>,
    request: axum::extract::Request,
) -> Result<Json<vibe_protocol::ModelConfigDetail>, ApiError> {
    let request = model_config_body(&state, request).await?;
    conversation_source(&state)?
        .save_model_config(request)
        .await
        .map(Json)
        .map_err(map_model_config_error)
}

async fn model_config_remove(
    State(state): State<Arc<GatewayState>>,
    Path(config_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteModelConfigTarget>,
) -> Result<Json<vibe_protocol::ModelConfigList>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    authenticate_digest(&state, authenticate(&state, &headers)?)?;
    conversation_source(&state)?
        .remove_model_config(parse_config_id(&config_id)?, request)
        .await
        .map(Json)
        .map_err(map_model_config_error)
}

async fn model_config_diagnose(
    State(state): State<Arc<GatewayState>>,
    Path(config_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteModelConfigTarget>,
) -> Result<Json<vibe_protocol::ModelConfigDiagnosticResult>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    authenticate_digest(&state, authenticate(&state, &headers)?)?;
    conversation_source(&state)?
        .diagnose_model_config(parse_config_id(&config_id)?, request)
        .await
        .map(Json)
        .map_err(map_model_config_error)
}

fn parse_config_id(value: &str) -> Result<Uuid, ApiError> {
    value
        .parse()
        .map_err(|_| ApiError::bad_request("invalid_model_config"))
}

const fn map_model_config_error(error: RemoteConversationError) -> ApiError {
    match error {
        RemoteConversationError::NotFound => ApiError::not_found("model_config_not_found"),
        RemoteConversationError::StaleRequest => ApiError::conflict("model_config_stale"),
        RemoteConversationError::InvalidRequest => ApiError::bad_request("invalid_model_config"),
        RemoteConversationError::Unsupported => ApiError {
            status: StatusCode::NOT_IMPLEMENTED,
            code: "model_config_unsupported",
        },
        other => map_remote_conversation_error(other),
    }
}

async fn directory_terminal(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(request): Json<vibe_protocol::ConversationOpenTerminalRequest>,
) -> Result<Json<vibe_protocol::ConversationLaunchStatus>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    conversation_source(&state)?
        .open_terminal(device.device_id, request)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_launch(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(request): Json<vibe_protocol::ConversationLaunchRequest>,
) -> Result<Json<vibe_protocol::ConversationLaunchStatus>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    conversation_source(&state)?
        .launch(device.device_id, request)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_launch_status(
    State(state): State<Arc<GatewayState>>,
    Path(operation_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<vibe_protocol::ConversationLaunchStatus>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let operation_id = operation_id
        .parse()
        .map_err(|_| ApiError::bad_request("invalid_operation"))?;
    conversation_source(&state)?
        .launch_status(device.device_id, operation_id)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn events(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(cursor): Query<crate::RemoteEventsCursor>,
) -> Result<Json<crate::RemoteEvents>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    let digest = authenticate(&state, &headers)?;
    if cursor.after.is_some_and(|value| value >= 1_u64 << 53) {
        return Err(ApiError::bad_request("invalid_cursor"));
    }
    let journal = conversation_source(&state)?
        .events()
        .map_err(map_remote_conversation_error)?;
    let _permit = state.event_slots.try_acquire().map_err(|_| ApiError {
        status: StatusCode::TOO_MANY_REQUESTS,
        code: "too_many_event_waits",
    })?;
    let mut shutdown = state.shutdown.subscribe();
    let wait = journal.wait(&cursor);
    tokio::pin!(wait);
    let deadline = tokio::time::sleep(Duration::from_secs(15));
    tokio::pin!(deadline);
    let mut recheck = tokio::time::interval(Duration::from_secs(1));
    let result = loop {
        tokio::select! {
            result = &mut wait => break result,
            () = &mut deadline => break journal.snapshot(&cursor),
            _ = recheck.tick() => { authenticate_digest(&state, digest)?; }
            _ = shutdown.changed() => { return Err(ApiError::unavailable("remote_disabled")); }
        }
    };
    validate_request(&state, &headers, false, false)?;
    authenticate_digest(&state, digest)?;
    Ok(Json(result))
}

async fn sessions(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    validate_request(&state, &headers, false, false)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    conversation_source(&state)?
        .list()
        .await
        .map(|mut result| {
            for conversation in &mut result.conversations {
                conversation.actions.fork = false;
            }
            (
                [("x-vibe-device-scope", device.device_id.to_string())],
                Json(result),
            )
                .into_response()
        })
        .map_err(map_remote_conversation_error)
}

async fn session_read(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<crate::RemoteConversationRead>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    authenticate(&state, &headers)?;
    let session_id = parse_session_id(&session_id)?;
    let image_support = conversation_source(&state)?.supports_images();
    conversation_source(&state)?
        .read(session_id)
        .await
        .map(|mut result| {
            result.conversation.actions.fork = false;
            let mut next_cursor = None;
            let mut source_truncated = false;
            if let Some(history) = &mut result.history {
                let from = history.messages.len().saturating_sub(50);
                source_truncated = history.truncated && from == 0;
                history.messages.drain(..from);
                if from > 0 {
                    next_cursor = history.messages.first().map(|m| m.id.clone());
                }
                history.truncated |= next_cursor.is_some();
            }
            let image_send = image_support
                && matches!(
                    result.conversation.tool,
                    vibe_protocol::ToolKind::Codex | vibe_protocol::ToolKind::Pi
                )
                && result.conversation.actions.send;
            Json(crate::RemoteConversationRead {
                result,
                next_cursor,
                source_truncated,
                image_send,
            })
        })
        .map_err(map_remote_conversation_error)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryQuery {
    before: Option<String>,
}

async fn session_history(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<vibe_protocol::ConversationHistoryPage>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    authenticate(&state, &headers)?;
    let session = parse_session_id(&id)?;
    if query.before.as_ref().is_some_and(|s| {
        s.len() > 128
            || !s.starts_with("message-")
            || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    }) {
        return Err(ApiError::bad_request("invalid_cursor"));
    }
    conversation_source(&state)?
        .history(session, query.before)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileQuery {
    path: String,
}

const MAX_FILE_PATH_BYTES: usize = 4096;

/// ADR0491: absolute or `~` paths only; the phone resolves session-relative paths itself.
fn valid_file_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_FILE_PATH_BYTES
        && !path.chars().any(char::is_control)
        && (path == "~"
            || path.starts_with("~/")
            || path.starts_with("~\\")
            || std::path::Path::new(path).is_absolute())
}

async fn file_read(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(query): Query<FileQuery>,
) -> Result<Json<crate::RemoteFileView>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    authenticate(&state, &headers)?;
    if !valid_file_path(&query.path) {
        return Err(ApiError::bad_request("invalid_path"));
    }
    conversation_source(&state)?
        .read_file(query.path)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_stop(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteSessionStopRequest>,
) -> Result<Json<vibe_protocol::ConversationStopResult>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    if request.native_turn_id.trim().is_empty()
        || request.native_turn_id.len() > 128
        || request.native_turn_id.chars().any(char::is_control)
    {
        return Err(ApiError::bad_request("invalid_turn"));
    }
    conversation_source(&state)?
        .stop(
            device.device_id,
            vibe_protocol::ConversationStopRequest {
                session_id,
                operation_id: request.operation_id,
                native_turn_id: request.native_turn_id,
            },
        )
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_switch(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteSessionSwitchRequest>,
) -> Result<Json<vibe_protocol::ConversationLaunchStatus>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    if request
        .expected_latest_message_id
        .as_deref()
        .is_some_and(|id| id.is_empty() || id.len() > 256 || id.chars().any(char::is_control))
    {
        return Err(ApiError::bad_request("invalid_message"));
    }
    conversation_source(&state)?
        .switch_to_built_in(device.device_id, session_id, request)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

/// ADR0581: bounded search text, one absolute directory and an opaque `<ms>.<id>` cursor.
fn valid_past_session_query(query: &crate::RemotePastSessionQuery) -> bool {
    let printable = |text: &str| !text.chars().any(char::is_control);
    query
        .q
        .as_deref()
        .is_none_or(|text| text.chars().count() <= 200 && printable(text))
        && query.directory.as_deref().is_none_or(|path| {
            path.len() <= MAX_FILE_PATH_BYTES
                && printable(path)
                && std::path::Path::new(path).is_absolute()
        })
        && query.before.as_deref().is_none_or(|cursor| {
            cursor.len() <= 64
                && cursor.split_once('.').is_some_and(|(at, id)| {
                    at.bytes().all(|byte| byte.is_ascii_digit())
                        && at.parse::<u64>().is_ok()
                        && Uuid::parse_str(id).is_ok()
                })
        })
}

async fn past_sessions(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(query): Query<crate::RemotePastSessionQuery>,
) -> Result<Json<crate::RemotePastSessionList>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    authenticate(&state, &headers)?;
    if !valid_past_session_query(&query) {
        return Err(ApiError::bad_request("invalid_query"));
    }
    conversation_source(&state)?
        .past_sessions(query)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn past_session_read(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<crate::RemotePastSessionRead>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    authenticate(&state, &headers)?;
    let session_id = parse_session_id(&session_id)?;
    conversation_source(&state)?
        .read_past_session(session_id)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn past_session_resume(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemotePastSessionResumeRequest>,
) -> Result<Json<vibe_protocol::ConversationLaunchStatus>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    conversation_source(&state)?
        .resume_past_session(device.device_id, session_id, request)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_branch(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteSessionBranchRequest>,
) -> Result<Json<vibe_protocol::ConversationLaunchStatus>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    // Message identities of all four tools are short printable words.
    if request.message_id.is_empty()
        || request.message_id.len() > 128
        || !request.message_id.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(ApiError::bad_request("invalid_message"));
    }
    conversation_source(&state)?
        .branch_session(device.device_id, session_id, request)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_guard(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteSessionGuardRequest>,
) -> Result<Json<crate::RemoteSessionGuardResult>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    conversation_source(&state)?
        .configure_guard(device.device_id, session_id, request)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_compact(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteSessionCompactRequest>,
) -> Result<Json<crate::RemoteSessionCompactResult>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    conversation_source(&state)?
        .compact(device.device_id, session_id, request)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_compact_status(
    State(state): State<Arc<GatewayState>>,
    Path((session_id, operation_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<crate::RemoteSessionCompactResult>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    let operation_id = operation_id
        .parse()
        .map_err(|_| ApiError::bad_request("invalid_operation"))?;
    conversation_source(&state)?
        .compact_status(device.device_id, session_id, operation_id)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_close(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteSessionCloseRequest>,
) -> Result<Json<crate::RemoteSessionCloseResult>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    conversation_source(&state)?
        .close_session(device.device_id, session_id, request)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_message(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteSessionMessageRequest>,
) -> Result<Json<ConversationSendResult>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    if request.text.trim().is_empty() || request.text.len() > 8192 {
        return Err(ApiError::bad_request("invalid_message"));
    }
    conversation_source(&state)?
        .send(
            device.device_id,
            ConversationSendRequest {
                session_id,
                operation_id: request.operation_id,
                text: request.text,
            },
        )
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_image_message(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Result<Json<ConversationSendResult>, ApiError> {
    validate_request(&state, request.headers(), true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, request.headers())?)?;
    let session = parse_session_id(&id)?;
    // Authenticate before allocating/decoding an image body. Text routes retain their old limit.
    let body = axum::body::to_bytes(request.into_body(), 6 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("image_body_too_large"))?;
    let message: crate::RemoteImageMessageRequest = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("invalid_image_message"))?;
    if message.images.is_empty() || message.images.len() > 4 || message.text.len() > 8192 {
        return Err(ApiError::bad_request("invalid_image_message"));
    }
    conversation_source(&state)?
        .send_images(device.device_id, session, message)
        .await
        .map(Json)
        .map_err(map_remote_conversation_error)
}

async fn session_pending(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<vibe_protocol::InteractionSnapshot>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let result = conversation_source(&state)?
        .pending(device.device_id, parse_session_id(&session_id)?)
        .await
        .map_err(map_remote_conversation_error)?;
    authenticate(&state, &headers)?;
    Ok(Json(result))
}

async fn session_respond(
    State(state): State<Arc<GatewayState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<vibe_protocol::InteractionRespondRequest>,
) -> Result<Json<vibe_protocol::InteractionRespondResult>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    if serde_json::to_vec(&request)
        .map_err(|_| ApiError::bad_request("invalid_answer"))?
        .len()
        > 16384
    {
        return Err(ApiError::bad_request("invalid_answer"));
    }
    let result = conversation_source(&state)?
        .respond(device.device_id, parse_session_id(&session_id)?, request)
        .await
        .map_err(map_remote_conversation_error)?;
    authenticate(&state, &headers)?;
    Ok(Json(result))
}

async fn session_send_status(
    State(state): State<Arc<GatewayState>>,
    Path((session_id, operation_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<vibe_protocol::ConversationSendStatus>, ApiError> {
    validate_request(&state, &headers, false, false)?;
    let device = authenticate_digest(&state, authenticate(&state, &headers)?)?;
    let session_id = parse_session_id(&session_id)?;
    let operation_id = operation_id
        .parse::<OperationId>()
        .map_err(|_| ApiError::bad_request("invalid_operation"))?;
    let result = conversation_source(&state)?
        .send_status(device.device_id, session_id, operation_id)
        .await
        .map_err(map_remote_conversation_error)?;
    authenticate(&state, &headers)?;
    Ok(Json(result))
}

fn parse_session_id(session_id: &str) -> Result<ToolSessionId, ApiError> {
    if session_id.len() > 256 {
        return Err(ApiError::bad_request("invalid_session"));
    }
    session_id
        .parse::<ToolSessionId>()
        .map_err(|_| ApiError::bad_request("invalid_session"))
}

fn conversation_source(
    state: &GatewayState,
) -> Result<Arc<dyn RemoteConversationSource>, ApiError> {
    state
        .conversation_source
        .clone()
        .ok_or_else(|| ApiError::unavailable("conversation_unavailable"))
}

async fn revoke(
    State(state): State<Arc<GatewayState>>,
    Path(device_id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<RevokeDeviceRequest>,
) -> Result<Json<RemoteDeviceResponse>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    authenticate(&state, &headers)?;
    let database = lock(&state.database)?;
    let record = DeviceRepository::new(&database)
        .revoke(
            device_id,
            Revision::new(request.expected_revision),
            state.clock.now_ms(),
        )
        .map_err(|error| map_storage_error(&error))?;
    Ok(Json(device_response(record)))
}

async fn terminal_stream(
    State(state): State<Arc<GatewayState>>,
    Path(terminal_id): Path<String>,
    headers: HeaderMap,
    websocket: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    validate_request(&state, &headers, true, false)?;
    let credential = authenticate(&state, &headers)?;
    let permit = Arc::clone(&state.socket_slots)
        .try_acquire_owned()
        .map_err(|_| ApiError::unavailable("connection_limit"))?;
    if terminal_id.is_empty()
        || terminal_id.len() > 128
        || !terminal_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ApiError::bad_request("invalid_terminal"));
    }
    let terminal_session = if let Some(source) = state.terminal_source.as_ref() {
        let terminal_id = terminal_id
            .parse::<TerminalId>()
            .map_err(|_| ApiError::bad_request("invalid_terminal"))?;
        Some(
            source
                .connect(terminal_id, 0)
                .await
                .map_err(map_remote_terminal_error)?,
        )
    } else {
        None
    };
    Ok(websocket
        .max_message_size(MAX_WEBSOCKET_MESSAGE)
        .max_frame_size(MAX_WEBSOCKET_MESSAGE)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            websocket_session(socket, terminal_id, state, credential, terminal_session).await;
        }))
}

fn unsent_output(
    mut chunk: HostOutputChunk,
    next_sequence: u64,
) -> Result<Option<HostOutputChunk>, FlowError> {
    let text_length = u64::try_from(chunk.text.len()).map_err(|_| FlowError::InvalidSequence)?;
    if chunk
        .to_sequence
        .checked_sub(chunk.from_sequence)
        .filter(|length| *length == text_length)
        .is_none()
    {
        return Err(FlowError::InvalidSequence);
    }
    if chunk.to_sequence <= next_sequence {
        return Ok(None);
    }
    if chunk.from_sequence < next_sequence {
        let overlap = usize::try_from(next_sequence - chunk.from_sequence)
            .map_err(|_| FlowError::InvalidSequence)?;
        if !chunk.text.is_char_boundary(overlap) {
            return Err(FlowError::InvalidSequence);
        }
        chunk.text = chunk.text.split_off(overlap);
        chunk.from_sequence = next_sequence;
        chunk.gap_before = false;
        chunk.restore.clear();
    }
    Ok(Some(chunk))
}

#[allow(clippy::too_many_lines)]
async fn websocket_session(
    mut socket: WebSocket,
    terminal_id: String,
    state: Arc<GatewayState>,
    credential: CredentialDigest,
    mut terminal_session: Option<Box<dyn RemoteTerminalSession>>,
) {
    let generation = terminal_session
        .as_ref()
        .map(|session| session.generation());
    let ready = RemoteSocketReady {
        message_type: RemoteReadyKind::Ready,
        terminal_id,
        generation,
        max_unacknowledged_bytes: 64 * 1024,
    };
    if socket
        .send(Message::Text(
            serde_json::to_string(&ready)
                .expect("remote ready response is serializable")
                .into(),
        ))
        .await
        .is_err()
    {
        return;
    }
    let mut shutdown = state.shutdown.subscribe();
    if *shutdown.borrow() {
        let _ = socket.close().await;
        return;
    }
    let mut auth_check = tokio::time::interval(WEBSOCKET_AUTH_RECHECK);
    auth_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut output_check = tokio::time::interval(Duration::from_millis(100));
    output_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut flow =
        generation.and_then(|generation| RemoteFlowController::new(generation, 0, 64 * 1024).ok());
    let mut next_sequence = 0;
    loop {
        tokio::select! {
            _ = shutdown.changed() => { break; }
            _ = auth_check.tick() => {
                if authenticate_digest(&state, credential).is_err() {
                    break;
                }
            }
            _ = output_check.tick(), if terminal_session.is_some() => {
                let Some(session) = terminal_session.as_mut() else {
                    break;
                };
                let Ok(chunk) = session.read_output(MAX_WEBSOCKET_MESSAGE_U32).await else {
                    break;
                };
                let chunk = match unsent_output(chunk, next_sequence) {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => continue,
                    Err(_) => break,
                };
                if chunk.text.is_empty() {
                    continue;
                }
                let Some(flow) = flow.as_mut() else {
                    break;
                };
                if (chunk.from_sequence != next_sequence || chunk.gap_before)
                    && flow
                        .resume(
                            session.generation(),
                            next_sequence.min(chunk.to_sequence),
                            chunk.from_sequence,
                            chunk.to_sequence,
                        )
                        .is_err()
                {
                    break;
                }
                let Ok(frame) = flow.push(chunk.from_sequence, chunk.text) else {
                    break;
                };
                next_sequence = frame.to_sequence;
                let Ok(encoded) = serde_json::to_string(&frame) else {
                    break;
                };
                if socket.send(Message::Text(encoded.into())).await.is_err() {
                    break;
                }
            }
            message = socket.next() => {
                let Some(Ok(message)) = message else {
                    break;
                };
                if authenticate_digest(&state, credential).is_err() {
                    break;
                }
                match message {
                    Message::Text(text) if text.len() <= MAX_WEBSOCKET_MESSAGE => {
                        let Ok(message) = serde_json::from_str::<RemoteClientMessage>(&text) else {
                            break;
                        };
                        match message {
                            RemoteClientMessage::Ping => {
                                if socket
                                    .send(Message::Text(json!({"type":"pong"}).to_string().into()))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            RemoteClientMessage::Ack { generation, sequence } => {
                                let (Some(flow), Some(session)) =
                                    (flow.as_mut(), terminal_session.as_mut())
                                else {
                                    break;
                                };
                                if flow.acknowledge(generation, sequence).is_err()
                                    || session.acknowledge(sequence).await.is_err()
                                {
                                    break;
                                }
                            }
                            RemoteClientMessage::Input {
                                generation,
                                operation_id,
                                input,
                            } => {
                                let Some(session) = terminal_session.as_mut() else {
                                    break;
                                };
                                if generation != session.generation() {
                                    break;
                                }
                                let Ok(acknowledgement) = session.input(operation_id, input).await else {
                                    break;
                                };
                                let response = RemoteInputAcknowledgement {
                                    message_type: RemoteInputAcknowledgementKind::InputAck,
                                    operation_id,
                                    acknowledgement,
                                };
                                let Ok(encoded) = serde_json::to_string(&response) else {
                                    break;
                                };
                                if socket.send(Message::Text(encoded.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Message::Ping(bytes) => {
                        if socket.send(Message::Pong(bytes)).await.is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
    }
    let _ = socket.close().await;
}

const fn map_remote_terminal_error(error: RemoteTerminalError) -> ApiError {
    match error {
        RemoteTerminalError::NotFound => ApiError::not_found("terminal_not_found"),
        RemoteTerminalError::StaleTarget => ApiError::conflict("stale_terminal"),
        RemoteTerminalError::Unavailable | RemoteTerminalError::OutcomeUnknown => {
            ApiError::unavailable("terminal_unavailable")
        }
    }
}

const fn map_remote_conversation_error(error: RemoteConversationError) -> ApiError {
    match error {
        RemoteConversationError::Unauthorized => ApiError::unauthorized("authentication_required"),
        RemoteConversationError::Unsupported => ApiError {
            status: StatusCode::NOT_IMPLEMENTED,
            code: "conversation_capability_unavailable",
        },
        RemoteConversationError::NotFound => ApiError::not_found("conversation_not_found"),
        RemoteConversationError::StaleRequest => ApiError::conflict("interaction_stale"),
        RemoteConversationError::InvalidRequest => ApiError::bad_request("invalid_session"),
        RemoteConversationError::Unavailable => ApiError::unavailable("conversation_unavailable"),
        RemoteConversationError::OutcomeUnknown => {
            ApiError::unavailable("conversation_outcome_unknown")
        }
    }
}

fn validate_request(
    state: &GatewayState,
    headers: &HeaderMap,
    require_origin: bool,
    require_json: bool,
) -> Result<(), ApiError> {
    if !state.policy.enabled || *state.shutdown.borrow() {
        return Err(ApiError::unavailable("remote_disabled"));
    }
    let host =
        header_text(headers, header::HOST).ok_or_else(|| ApiError::forbidden("invalid_host"))?;
    if !state.policy.allowed_hosts.contains(host) {
        return Err(ApiError::forbidden("invalid_host"));
    }
    if require_origin || headers.contains_key(header::ORIGIN) {
        let origin = header_text(headers, header::ORIGIN)
            .ok_or_else(|| ApiError::forbidden("invalid_origin"))?;
        if !state.policy.allowed_origins.contains(origin)
            || (origin != format!("http://{host}") && origin != format!("https://{host}"))
        {
            return Err(ApiError::forbidden("invalid_origin"));
        }
    }
    if require_json {
        let content_type =
            header_text(headers, header::CONTENT_TYPE).ok_or_else(ApiError::unsupported_media)?;
        if content_type != "application/json" && !content_type.starts_with("application/json;") {
            return Err(ApiError::unsupported_media());
        }
    }
    Ok(())
}

fn secure_cookie(state: &GatewayState, headers: &HeaderMap) -> bool {
    state.policy.secure_cookies
        || header_text(headers, header::HOST)
            .is_some_and(|host| state.policy.secure_cookie_hosts.contains(host))
}

fn authenticate(state: &GatewayState, headers: &HeaderMap) -> Result<CredentialDigest, ApiError> {
    let cookie = header_text(headers, header::COOKIE)
        .and_then(|value| {
            value.split(';').find_map(|part| {
                let (name, token) = part.trim().split_once('=')?;
                (name == DEVICE_COOKIE && !token.is_empty()).then_some(token)
            })
        })
        .ok_or_else(|| ApiError::unauthorized("authentication_required"))?;
    let digest = credential_digest(cookie);
    authenticate_digest(state, digest)?;
    Ok(digest)
}

fn authenticate_digest(
    state: &GatewayState,
    digest: CredentialDigest,
) -> Result<PairedDeviceRecord, ApiError> {
    if *state.shutdown.borrow() {
        return Err(ApiError::unauthorized("authentication_required"));
    }
    let database = lock(&state.database)?;
    DeviceRepository::new(&database)
        .authenticate(digest, state.clock.now_ms())
        .map_err(|_| ApiError::unauthorized("authentication_required"))
}

fn header_text(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

fn device_response(record: PairedDeviceRecord) -> RemoteDeviceResponse {
    RemoteDeviceResponse {
        device_id: record.device_id,
        display_name: record.display_name,
        paired_at_ms: record.paired_at_ms,
        expires_at_ms: record.expires_at_ms,
        revoked_at_ms: record.revoked_at_ms,
        revision: record.revision.get(),
        state: match record.state {
            DeviceState::Active => RemoteDeviceState::Active,
            DeviceState::Expired => RemoteDeviceState::Expired,
            DeviceState::Revoked => RemoteDeviceState::Revoked,
        },
    }
}

fn map_storage_error(error: &StorageError) -> ApiError {
    match error {
        StorageError::NotFound => ApiError::not_found("device_not_found"),
        StorageError::StaleRevision => ApiError::conflict("stale_revision"),
        _ => ApiError::internal(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, ApiError> {
    mutex.lock().map_err(|_| ApiError::internal())
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    code: &'static str,
}

impl ApiError {
    const fn bad_request(code: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code,
        }
    }
    const fn unauthorized(code: &'static str) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code,
        }
    }
    const fn forbidden(code: &'static str) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code,
        }
    }
    const fn not_found(code: &'static str) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code,
        }
    }
    const fn conflict(code: &'static str) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code,
        }
    }
    const fn unsupported_media() -> Self {
        Self {
            status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
            code: "unsupported_media_type",
        }
    }
    const fn unavailable(code: &'static str) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code,
        }
    }
    const fn internal() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal_error",
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": { "code": self.code } }))).into_response()
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{
            Error as WebSocketError, Message as ClientMessage, client::IntoClientRequest,
            http::HeaderValue as WebSocketHeaderValue,
        },
    };
    use tower::ServiceExt;
    use vibe_protocol::{HostOutputChunk, InputDisposition};

    use super::*;

    const HOST: &str = "127.0.0.1:4567";
    const ORIGIN: &str = "http://127.0.0.1:4567";

    #[test]
    fn repeated_host_output_only_forwards_the_unsent_suffix() {
        let chunk = HostOutputChunk {
            from_sequence: 0,
            to_sequence: 5,
            text: "hello".to_owned(),
            gap_before: false,
            restore: String::new(),
            grid: None,
            ended: false,
        };
        assert_eq!(unsent_output(chunk.clone(), 5), Ok(None));

        let suffix = unsent_output(chunk, 2)
            .expect("valid overlap")
            .expect("unsent suffix");
        assert_eq!(suffix.from_sequence, 2);
        assert_eq!(suffix.to_sequence, 5);
        assert_eq!(suffix.text, "llo");
        assert!(!suffix.gap_before);

        let utf8 = HostOutputChunk {
            from_sequence: 0,
            to_sequence: 6,
            text: "你好".to_owned(),
            gap_before: false,
            restore: String::new(),
            grid: None,
            ended: false,
        };
        assert_eq!(
            unsent_output(utf8.clone(), 1),
            Err(FlowError::InvalidSequence)
        );
        let suffix = unsent_output(utf8.clone(), 3)
            .expect("UTF-8 boundary")
            .expect("remaining character");
        assert_eq!(suffix.text, "好");
        assert_eq!((suffix.from_sequence, suffix.to_sequence), (3, 6));
        assert_eq!(unsent_output(utf8.clone(), 10), Ok(None));

        let mut invalid = utf8.clone();
        invalid.to_sequence = 5;
        assert_eq!(unsent_output(invalid, 10), Err(FlowError::InvalidSequence));
        let mut invalid = utf8.clone();
        invalid.from_sequence = 7;
        assert_eq!(unsent_output(invalid, 10), Err(FlowError::InvalidSequence));

        let gap = HostOutputChunk {
            from_sequence: 20,
            to_sequence: 26,
            gap_before: true,
            ..utf8
        };
        assert_eq!(unsent_output(gap.clone(), 10), Ok(Some(gap.clone())));
        let suffix = unsent_output(gap, 23).expect("overlap").expect("suffix");
        assert_eq!(suffix.text, "好");
        assert!(!suffix.gap_before);
    }

    #[derive(Debug, Default)]
    struct FakeTerminalCalls {
        connections: Vec<(TerminalId, u64)>,
        acknowledgements: Vec<u64>,
        inputs: Vec<(OperationId, HostInputKind)>,
    }

    #[derive(Debug)]
    struct FakeTerminalSource {
        generation: HostGeneration,
        calls: Arc<Mutex<FakeTerminalCalls>>,
    }

    #[derive(Debug)]
    struct FakeTerminalSession {
        generation: HostGeneration,
        calls: Arc<Mutex<FakeTerminalCalls>>,
        output_sent: bool,
    }

    #[async_trait]
    impl RemoteTerminalSource for FakeTerminalSource {
        async fn connect(
            &self,
            terminal_id: TerminalId,
            from_sequence: u64,
        ) -> Result<Box<dyn RemoteTerminalSession>, RemoteTerminalError> {
            lock(&self.calls)
                .expect("terminal calls")
                .connections
                .push((terminal_id, from_sequence));
            Ok(Box::new(FakeTerminalSession {
                generation: self.generation,
                calls: Arc::clone(&self.calls),
                output_sent: false,
            }))
        }
    }

    #[async_trait]
    impl RemoteTerminalSession for FakeTerminalSession {
        fn generation(&self) -> HostGeneration {
            self.generation
        }

        async fn read_output(
            &mut self,
            _max_bytes: u32,
        ) -> Result<HostOutputChunk, RemoteTerminalError> {
            if self.output_sent {
                return Ok(HostOutputChunk {
                    from_sequence: 5,
                    to_sequence: 5,
                    text: String::new(),
                    gap_before: false,
                    restore: String::new(),
                    grid: None,
                    ended: false,
                });
            }
            self.output_sent = true;
            Ok(HostOutputChunk {
                from_sequence: 0,
                to_sequence: 5,
                text: "hello".to_owned(),
                gap_before: false,
                restore: String::new(),
                grid: None,
                ended: false,
            })
        }

        async fn acknowledge(&mut self, sequence: u64) -> Result<(), RemoteTerminalError> {
            lock(&self.calls)
                .expect("terminal calls")
                .acknowledgements
                .push(sequence);
            Ok(())
        }

        async fn input(
            &mut self,
            operation_id: OperationId,
            input: HostInputKind,
        ) -> Result<HostInputAck, RemoteTerminalError> {
            lock(&self.calls)
                .expect("terminal calls")
                .inputs
                .push((operation_id, input));
            Ok(HostInputAck {
                operation_id,
                sequence: 0,
                disposition: InputDisposition::Confirmed,
            })
        }
    }

    const SESSION_ID: &str = "codex:012345abcdef:00000000-0000-4000-8000-000000000001";

    #[derive(Debug, Default)]
    struct FakeConversationCalls {
        past_queries: Vec<crate::RemotePastSessionQuery>,
        resumes: Vec<(Uuid, String)>,
        branches: Vec<(String, String)>,
        events: Arc<crate::RemoteEventJournal>,
        launches: Vec<(Uuid, vibe_protocol::ConversationLaunchRequest)>,
        terminal_launches: Vec<(Uuid, vibe_protocol::ConversationOpenTerminalRequest)>,
        stops: Vec<(Uuid, String, String)>,
        switches: Vec<(Uuid, String, Option<String>)>,
        guards: Vec<(Uuid, String, bool)>,
        compacts: Vec<(Uuid, String)>,
        config_saves: Vec<vibe_protocol::ModelConfigSaveRequest>,
        config_actions: Vec<Uuid>,
        closes: Vec<(Uuid, String)>,
        reads: Vec<String>,
        sends: Vec<(String, String)>,
        images: Vec<(Uuid, String, usize)>,
        interactions: Vec<(Uuid, String, OperationId)>,
        files: Vec<String>,
    }

    #[derive(Debug)]
    struct FakeConversationSource {
        calls: Arc<Mutex<FakeConversationCalls>>,
    }

    fn fake_summary(
        status: vibe_protocol::ConversationRuntimeStatus,
    ) -> vibe_protocol::ConversationSummary {
        vibe_protocol::ConversationSummary {
            completion_pending: false,
            not_started: false,
            embedded_terminal: false,
            guard_enabled: false,
            config_file_state: Some(vibe_protocol::ConversationConfigFileState::Changed),
            session_config: Some(vibe_protocol::ConversationSessionConfig::External {
                switched_after_creation: true,
            }),
            launch_config: Some(vibe_protocol::ConversationLaunchConfig::Saved {
                config_id: Uuid::from_u128(2),
                revision: vibe_protocol::Revision::new(3),
                name: "启动时配置".into(),
            }),
            display_name: None,
            latest_message_id: None,
            session_id: SESSION_ID.parse().expect("session id"),
            tool: vibe_protocol::ToolKind::Codex,
            working_directory: std::path::PathBuf::from("/private/work"),
            created_at: Some("2026-09-29T00:00:00Z".to_owned()),
            updated_at: None,
            preview: "reviewing the remote contract".to_owned(),
            status,
            actions: vibe_protocol::ConversationActions {
                send_unavailable_reason: None,
                send: true,
                stop: true,
                fork: true,
                guard: true,
            },
            native_turn_id: Some("turn-1".to_owned()),
        }
    }

    #[async_trait]
    impl RemoteConversationSource for FakeConversationSource {
        fn events(&self) -> Result<Arc<crate::RemoteEventJournal>, RemoteConversationError> {
            Ok(self.calls.lock().unwrap().events.clone())
        }

        fn supports_images(&self) -> bool {
            true
        }
        async fn read_file(
            &self,
            path: String,
        ) -> Result<crate::RemoteFileView, RemoteConversationError> {
            self.calls.lock().unwrap().files.push(path);
            Ok(crate::RemoteFileView {
                name: "a.md".into(),
                size: 2,
                kind: crate::RemoteFileKind::Text,
                mime: None,
                data: None,
                text: Some("hi".into()),
                truncated: false,
            })
        }
        async fn locate_file(
            &self,
            candidates: Vec<String>,
        ) -> Result<Option<String>, RemoteConversationError> {
            Ok(candidates.into_iter().find(|path| path.contains("hit")))
        }
        async fn read_media(
            &self,
            path: String,
            offset: u64,
            length: u64,
        ) -> Result<RemoteMediaBytes, RemoteConversationError> {
            const VIDEO: &[u8] = b"0123456789";
            if std::path::Path::new(&path)
                .extension()
                .is_none_or(|extension| extension != "mp4")
            {
                return Err(RemoteConversationError::NotFound);
            }
            let start = usize::try_from(offset).unwrap().min(VIDEO.len());
            let end = start
                .saturating_add(usize::try_from(length).unwrap())
                .min(VIDEO.len());
            Ok(RemoteMediaBytes {
                size: VIDEO.len() as u64,
                mime: "video/mp4",
                bytes: VIDEO[start..end].to_vec(),
            })
        }
        async fn send_images(
            &self,
            device: Uuid,
            session: ToolSessionId,
            request: crate::RemoteImageMessageRequest,
        ) -> Result<ConversationSendResult, RemoteConversationError> {
            self.calls.lock().unwrap().images.push((
                device,
                session.to_string(),
                request.images.len(),
            ));
            Ok(ConversationSendResult {
                accepted: true,
                native_action_id: request.operation_id.to_string(),
                session_id: None,
            })
        }

        async fn open_terminal(
            &self,
            device: Uuid,
            request: vibe_protocol::ConversationOpenTerminalRequest,
        ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
            let id = request.operation_id;
            self.calls
                .lock()
                .unwrap()
                .terminal_launches
                .push((device, request));
            Ok(vibe_protocol::ConversationLaunchStatus {
                operation_id: id,
                state: vibe_protocol::ConversationLaunchState::Opened,
                error: None,
                terminal_id: None,
                session_id: None,
            })
        }

        async fn projects(
            &self,
            _device: Uuid,
        ) -> Result<vibe_protocol::ProjectListResult, RemoteConversationError> {
            Ok(vibe_protocol::ProjectListResult {
                recent_only: true,
                revision: vibe_protocol::Revision::INITIAL,
                projects: vec![],
                workspace_roots: vec![],
                tools: vec![],
                model_configs: vec![],
            })
        }
        async fn launch(
            &self,
            device: Uuid,
            request: vibe_protocol::ConversationLaunchRequest,
        ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
            let operation_id = request.operation_id;
            self.calls.lock().unwrap().launches.push((device, request));
            Ok(vibe_protocol::ConversationLaunchStatus {
                operation_id,
                state: vibe_protocol::ConversationLaunchState::Opened,
                error: None,
                terminal_id: None,
                session_id: None,
            })
        }
        async fn launch_status(
            &self,
            _device: Uuid,
            operation_id: OperationId,
        ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
            Ok(vibe_protocol::ConversationLaunchStatus {
                operation_id,
                state: vibe_protocol::ConversationLaunchState::NotFound,
                error: None,
                terminal_id: None,
                session_id: None,
            })
        }

        async fn stop(
            &self,
            device: Uuid,
            request: vibe_protocol::ConversationStopRequest,
        ) -> Result<vibe_protocol::ConversationStopResult, RemoteConversationError> {
            self.calls.lock().unwrap().stops.push((
                device,
                request.session_id.to_string(),
                request.native_turn_id,
            ));
            Ok(vibe_protocol::ConversationStopResult { accepted: true })
        }

        async fn switch_to_built_in(
            &self,
            device: Uuid,
            session: ToolSessionId,
            request: crate::RemoteSessionSwitchRequest,
        ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
            self.calls.lock().unwrap().switches.push((
                device,
                session.to_string(),
                request.expected_latest_message_id,
            ));
            Ok(vibe_protocol::ConversationLaunchStatus {
                operation_id: request.operation_id,
                state: vibe_protocol::ConversationLaunchState::Opened,
                error: None,
                terminal_id: None,
                session_id: None,
            })
        }

        async fn past_sessions(
            &self,
            query: crate::RemotePastSessionQuery,
        ) -> Result<crate::RemotePastSessionList, RemoteConversationError> {
            self.calls.lock().unwrap().past_queries.push(query);
            Ok(crate::RemotePastSessionList {
                sessions: Vec::new(),
                next_cursor: None,
            })
        }

        async fn resume_past_session(
            &self,
            device: Uuid,
            session: ToolSessionId,
            request: crate::RemotePastSessionResumeRequest,
        ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
            self.calls
                .lock()
                .unwrap()
                .resumes
                .push((device, session.to_string()));
            Ok(vibe_protocol::ConversationLaunchStatus {
                operation_id: request.operation_id,
                state: vibe_protocol::ConversationLaunchState::Opened,
                error: None,
                terminal_id: None,
                session_id: Some(session),
            })
        }

        async fn branch_session(
            &self,
            _device: Uuid,
            session: ToolSessionId,
            request: crate::RemoteSessionBranchRequest,
        ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
            self.calls
                .lock()
                .unwrap()
                .branches
                .push((session.to_string(), request.message_id));
            Ok(vibe_protocol::ConversationLaunchStatus {
                operation_id: request.operation_id,
                state: vibe_protocol::ConversationLaunchState::Opened,
                error: None,
                terminal_id: None,
                session_id: None,
            })
        }

        async fn configure_guard(
            &self,
            device: Uuid,
            session: ToolSessionId,
            request: crate::RemoteSessionGuardRequest,
        ) -> Result<crate::RemoteSessionGuardResult, RemoteConversationError> {
            self.calls
                .lock()
                .unwrap()
                .guards
                .push((device, session.to_string(), request.enabled));
            Ok(crate::RemoteSessionGuardResult {
                enabled: request.enabled,
            })
        }

        async fn compact(
            &self,
            device: Uuid,
            session: ToolSessionId,
            _request: crate::RemoteSessionCompactRequest,
        ) -> Result<crate::RemoteSessionCompactResult, RemoteConversationError> {
            self.calls
                .lock()
                .unwrap()
                .compacts
                .push((device, session.to_string()));
            Ok(crate::RemoteSessionCompactResult {
                state: crate::RemoteCompactState::Running,
            })
        }

        async fn compact_status(
            &self,
            _device: Uuid,
            _session: ToolSessionId,
            _operation: OperationId,
        ) -> Result<crate::RemoteSessionCompactResult, RemoteConversationError> {
            Ok(crate::RemoteSessionCompactResult {
                state: crate::RemoteCompactState::Completed,
            })
        }

        async fn model_configs(
            &self,
        ) -> Result<vibe_protocol::ModelConfigList, RemoteConversationError> {
            Ok(vibe_protocol::ModelConfigList::default())
        }

        async fn save_model_config(
            &self,
            request: vibe_protocol::ModelConfigSaveRequest,
        ) -> Result<vibe_protocol::ModelConfigDetail, RemoteConversationError> {
            self.calls.lock().unwrap().config_saves.push(request);
            Err(RemoteConversationError::StaleRequest)
        }

        async fn remove_model_config(
            &self,
            config_id: Uuid,
            _request: crate::RemoteModelConfigTarget,
        ) -> Result<vibe_protocol::ModelConfigList, RemoteConversationError> {
            self.calls.lock().unwrap().config_actions.push(config_id);
            Ok(vibe_protocol::ModelConfigList::default())
        }

        async fn close_session(
            &self,
            device: Uuid,
            session: ToolSessionId,
            _request: crate::RemoteSessionCloseRequest,
        ) -> Result<crate::RemoteSessionCloseResult, RemoteConversationError> {
            self.calls
                .lock()
                .unwrap()
                .closes
                .push((device, session.to_string()));
            Ok(crate::RemoteSessionCloseResult { accepted: true })
        }

        async fn pending(
            &self,
            _device_id: Uuid,
            _session: ToolSessionId,
        ) -> Result<vibe_protocol::InteractionSnapshot, RemoteConversationError> {
            Ok(vibe_protocol::InteractionSnapshot {
                available: true,
                unavailable_reason: None,
                requests: Vec::new(),
            })
        }

        async fn respond(
            &self,
            device: Uuid,
            session: ToolSessionId,
            answer: vibe_protocol::InteractionRespondRequest,
        ) -> Result<vibe_protocol::InteractionRespondResult, RemoteConversationError> {
            lock(&self.calls).unwrap().interactions.push((
                device,
                session.to_string(),
                answer.operation_id,
            ));
            Ok(vibe_protocol::InteractionRespondResult {
                operation_id: answer.operation_id,
                state: vibe_protocol::InteractionOutcome::Submitted,
            })
        }

        async fn list(&self) -> Result<ConversationListResult, RemoteConversationError> {
            Ok(ConversationListResult {
                hidden_session_ids: Vec::new(),
                sources: Vec::new(),
                conversations: vec![fake_summary(vibe_protocol::ConversationRuntimeStatus::Idle)],
            })
        }

        async fn read(
            &self,
            session_id: ToolSessionId,
        ) -> Result<ConversationReadResult, RemoteConversationError> {
            lock(&self.calls)
                .expect("conversation calls")
                .reads
                .push(session_id.to_string());
            Ok(ConversationReadResult {
                record_too_large: false,
                error_detail: None,
                conversation: fake_summary(vibe_protocol::ConversationRuntimeStatus::Idle),
                history: Some(vibe_protocol::ConversationHistory {
                    messages: vec![vibe_protocol::ConversationMessage {
                        id: "m1".to_owned(),
                        role: vibe_protocol::ConversationRole::Assistant,
                        text: "remote-visible-answer".to_owned(),
                        recorded_at: Some("2026-10-06T05:12:34.567Z".to_owned()),
                        native_turn_id: Some("turn-message-1".to_owned()),
                    }],
                    diagnostics: Vec::new(),
                    truncated: false,
                }),
            })
        }

        async fn send(
            &self,
            _device_id: Uuid,
            request: ConversationSendRequest,
        ) -> Result<ConversationSendResult, RemoteConversationError> {
            lock(&self.calls)
                .expect("conversation calls")
                .sends
                .push((request.session_id.to_string(), request.text));
            Ok(ConversationSendResult {
                accepted: true,
                native_action_id: request.operation_id.to_string(),
                session_id: None,
            })
        }

        async fn send_status(
            &self,
            _device_id: Uuid,
            _session_id: ToolSessionId,
            operation_id: OperationId,
        ) -> Result<vibe_protocol::ConversationSendStatus, RemoteConversationError> {
            Ok(vibe_protocol::ConversationSendStatus {
                operation_id,
                state: vibe_protocol::ConversationSendState::Pending,
                native_action_id: None,
                session_id: None,
            })
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn native_interactions_require_device_origin_host_and_bounded_typed_answers() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: calls.clone(),
            }),
        );
        let uri = format!("/v1/sessions/{SESSION_ID}/interactions");
        let submit = format!("{uri}/respond");
        let body = json!({"operation_id":OperationId::new(),"request_id":Uuid::new_v4(),"expected_revision":1,"decision_id":"0","answers":[]});
        for (method, path) in [(Method::GET, uri.as_str()), (Method::POST, submit.as_str())] {
            assert_eq!(
                gateway
                    .router()
                    .oneshot(request(method, path, &body.to_string()))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let cookie = pair_device(&gateway, HOST, ORIGIN, "Phone").await;
        for header in [header::HOST, header::ORIGIN] {
            let mut forged =
                authenticated_request(Method::POST, &submit, &body.to_string(), &cookie);
            forged.headers_mut().insert(
                header,
                HeaderValue::from_static("https://untrusted.example"),
            );
            assert_eq!(
                gateway.router().oneshot(forged).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        let mut forged = body.clone();
        forged["native_payload"] = json!({"decision":"accept"});
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    &submit,
                    &forged.to_string(),
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let oversized = "x".repeat(16385);
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    &submit,
                    &oversized,
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert!(lock(&calls).unwrap().interactions.is_empty());
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(Method::GET, &uri, "", &cookie))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    &submit,
                    &body.to_string(),
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let device = {
            let database = lock(&gateway.state.database).unwrap();
            let device = DeviceRepository::new(&database)
                .list(1000)
                .unwrap()
                .remove(0);
            DeviceRepository::new(&database)
                .revoke(device.device_id, device.revision, 1001)
                .unwrap();
            device.device_id
        };
        assert_eq!(lock(&calls).unwrap().interactions[0].0, device);
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    &submit,
                    &body.to_string(),
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(lock(&calls).unwrap().interactions.len(), 1);
    }

    #[tokio::test]
    async fn history_route_requires_auth_and_rejects_path_like_cursors_before_source() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: calls.clone(),
            }),
        );
        let uri = format!("/v1/sessions/{SESSION_ID}/history?before=message-test");
        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::GET, &uri, ""))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "history phone").await;
        let invalid = format!("/v1/sessions/{SESSION_ID}/history?before=../../file");
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(Method::GET, &invalid, "", &cookie))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(Method::GET, &uri, "", &cookie))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_IMPLEMENTED
        );
        assert!(calls.lock().unwrap().sends.is_empty());
        assert!(calls.lock().unwrap().reads.is_empty());
    }

    /// An absolute path on the current platform.
    fn native_path(path: &str) -> String {
        format!("{}{path}", if cfg!(windows) { "C:" } else { "" })
    }

    fn native_uri(uri: &str) -> String {
        uri.replace("path=", if cfg!(windows) { "path=C%3A" } else { "path=" })
    }

    #[tokio::test]
    async fn file_route_requires_auth_and_absolute_or_home_paths() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: calls.clone(),
            }),
        );
        let status = |response: Response| response.status();
        assert_eq!(
            status(
                gateway
                    .router()
                    .oneshot(request(
                        Method::GET,
                        &native_uri("/v1/files?path=%2Ftmp%2Fa.md"),
                        ""
                    ))
                    .await
                    .unwrap()
            ),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "file phone").await;
        for invalid in [
            "/v1/files?path=a.md",
            "/v1/files?path=..%2Fa.md",
            "/v1/files?path=",
            "/v1/files?path=%2Ftmp%2Fa%0A.md",
            "/v1/files",
        ] {
            assert_eq!(
                status(
                    gateway
                        .router()
                        .oneshot(authenticated_request(Method::GET, invalid, "", &cookie))
                        .await
                        .unwrap()
                ),
                StatusCode::BAD_REQUEST,
                "{invalid}"
            );
        }
        assert!(calls.lock().unwrap().files.is_empty());
        let response = gateway
            .router()
            .oneshot(authenticated_request(
                Method::GET,
                &native_uri("/v1/files?path=%2Ftmp%2Fa.md"),
                "",
                &cookie,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(view["kind"], "text");
        assert_eq!(view["text"], "hi");
        assert!(view.get("data").is_none());
        let home = gateway
            .router()
            .oneshot(authenticated_request(
                Method::GET,
                "/v1/files?path=~%2Fout%2Fa.png",
                "",
                &cookie,
            ))
            .await
            .unwrap();
        assert_eq!(home.status(), StatusCode::OK);
        assert_eq!(
            calls.lock().unwrap().files,
            [native_path("/tmp/a.md").as_str(), "~/out/a.png"]
        );
    }

    #[tokio::test]
    async fn media_stream_route_serves_single_byte_ranges() {
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::new(Mutex::new(FakeConversationCalls::default())),
            }),
        );
        let stream = |range: Option<&str>, cookie: Option<&str>| {
            let mut req = request(
                Method::GET,
                &native_uri("/v1/files/stream?path=%2Ftmp%2Fa.mp4"),
                "",
            );
            req.headers_mut().remove(header::ORIGIN);
            if let Some(cookie) = cookie {
                req.headers_mut()
                    .insert(header::COOKIE, cookie.parse().unwrap());
            }
            if let Some(range) = range {
                req.headers_mut()
                    .insert(header::RANGE, range.parse().unwrap());
            }
            gateway.router().oneshot(req)
        };
        assert_eq!(
            stream(Some("bytes=0-1"), None).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "media phone").await;
        let body = |response: Response| async move {
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
        };
        for (range, status, content_range, bytes) in [
            (
                Some("bytes=0-1"),
                StatusCode::PARTIAL_CONTENT,
                Some("bytes 0-1/10"),
                "01",
            ),
            (
                Some("bytes=7-"),
                StatusCode::PARTIAL_CONTENT,
                Some("bytes 7-9/10"),
                "789",
            ),
            (
                Some("bytes=-3"),
                StatusCode::PARTIAL_CONTENT,
                Some("bytes 7-9/10"),
                "789",
            ),
            (
                Some("bytes=10-"),
                StatusCode::RANGE_NOT_SATISFIABLE,
                Some("bytes */10"),
                "",
            ),
            (None, StatusCode::OK, None, "0123456789"),
            (Some("bytes=0-1,3-4"), StatusCode::OK, None, "0123456789"),
        ] {
            let response = stream(range, Some(&cookie)).await.unwrap();
            assert_eq!(response.status(), status, "{range:?}");
            assert_eq!(
                response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .map(|value| value.to_str().unwrap()),
                content_range
            );
            if status != StatusCode::RANGE_NOT_SATISFIABLE {
                assert_eq!(response.headers()[header::CONTENT_TYPE], "video/mp4");
                assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
            }
            assert_eq!(&body(response).await[..], bytes.as_bytes(), "{range:?}");
        }
    }

    #[tokio::test]
    async fn media_chunk_and_locate_routes_check_paths_and_candidates() {
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::new(Mutex::new(FakeConversationCalls::default())),
            }),
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "media phone").await;
        let body = |response: Response| async move {
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
        };
        let not_video = gateway
            .router()
            .oneshot(authenticated_request(
                Method::GET,
                &native_uri("/v1/files/stream?path=%2Ftmp%2Fa.html"),
                "",
                &cookie,
            ))
            .await
            .unwrap();
        assert_eq!(not_video.status(), StatusCode::NOT_FOUND);
        let chunk = gateway
            .router()
            .oneshot(authenticated_request(
                Method::GET,
                &native_uri("/v1/files/chunk?path=%2Ftmp%2Fa.mp4&offset=8"),
                "",
                &cookie,
            ))
            .await
            .unwrap();
        assert_eq!(chunk.status(), StatusCode::OK);
        let chunk: serde_json::Value = serde_json::from_slice(&body(chunk).await).unwrap();
        assert_eq!(chunk, json!({"size": 10, "offset": 8, "data": "ODk="}));
        let locate = |body: serde_json::Value| {
            gateway.router().oneshot(authenticated_request(
                Method::POST,
                "/v1/files/locate",
                &body.to_string(),
                &cookie,
            ))
        };
        let found = locate(json!({"candidates": [native_path("/a/miss.jpg"), "~/hit.jpg", native_path("/hit2.jpg")]}))
            .await
            .unwrap();
        assert_eq!(found.status(), StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body(found).await).unwrap(),
            json!({"path": "~/hit.jpg"})
        );
        let missing = locate(json!({"candidates": [native_path("/a/miss.jpg")]}))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body(missing).await).unwrap(),
            json!({})
        );
        let many: Vec<String> = (0..17).map(|index| format!("/{index}.jpg")).collect();
        for invalid in [
            json!({"candidates": []}),
            json!({"candidates": ["relative.jpg"]}),
            json!({"candidates": many}),
        ] {
            assert_eq!(
                locate(invalid).await.unwrap().status(),
                StatusCode::BAD_REQUEST
            );
        }
    }

    #[tokio::test]
    async fn image_route_authenticates_before_body_and_preserves_text_body_limit() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: calls.clone(),
            }),
        );
        let uri = format!("/v1/sessions/{SESSION_ID}/image-messages");
        let body =
            json!({"operation_id":OperationId::new(),"text":"","images":["a".repeat(20_000)]})
                .to_string();
        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::POST, &uri, &body))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "image phone").await;
        let mut wrong = authenticated_request(Method::POST, &uri, &body, &cookie);
        wrong
            .headers_mut()
            .insert(header::ORIGIN, "https://evil.test".parse().unwrap());
        assert_eq!(
            gateway.router().oneshot(wrong).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        for invalid in [
            json!({"operation_id":OperationId::new(),"text":"","images":[],"path":"/tmp/a"})
                .to_string(),
            json!({"operation_id":OperationId::new(),"text":"","images":["a","b","c","d","e"]})
                .to_string(),
            " ".repeat(6 * 1024 * 1024 + 1),
        ] {
            assert_eq!(
                gateway
                    .router()
                    .oneshot(authenticated_request(Method::POST, &uri, &invalid, &cookie))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert!(calls.lock().unwrap().images.is_empty());
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(Method::POST, &uri, &body, &cookie))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(calls.lock().unwrap().images.len(), 1);
        let text_uri = format!("/v1/sessions/{SESSION_ID}/messages");
        let oversized =
            json!({"operation_id":OperationId::new(),"text":"a".repeat(20_000)}).to_string();
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    &text_uri,
                    &oversized,
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert!(calls.lock().unwrap().sends.is_empty());
    }

    fn gateway(clock: ManualClock) -> RemoteGateway {
        let mut policy = RemotePolicy::loopback(HOST, ORIGIN);
        policy.enabled = true;
        RemoteGateway::new(
            Database::open_in_memory().expect("database"),
            policy,
            Arc::new(clock),
        )
        .expect("gateway")
    }

    fn gateway_with_conversations(
        clock: ManualClock,
        source: Arc<dyn RemoteConversationSource>,
    ) -> RemoteGateway {
        let mut policy = RemotePolicy::loopback(HOST, ORIGIN);
        policy.enabled = true;
        RemoteGateway::new_shared_with_sources(
            Arc::new(Mutex::new(Database::open_in_memory().expect("database"))),
            policy,
            Arc::new(clock),
            None,
            Some(source),
        )
        .expect("gateway")
    }

    fn authenticated_request(method: Method, uri: &str, body: &str, cookie: &str) -> Request<Body> {
        let mut req = request(method, uri, body);
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().expect("cookie"));
        req
    }

    #[tokio::test]
    async fn pairing_attempts_and_single_consumption_are_shared_across_routes() {
        let first = gateway(ManualClock::new(100));
        let second = first
            .fork_with_policy(first.policy().clone())
            .expect("second route");
        let code = first.issue_pairing_code().expect("code");
        for index in 0..5 {
            let route = if index % 2 == 0 { &first } else { &second };
            let response = route
                .router()
                .oneshot(request(
                    Method::POST,
                    "/v1/pair",
                    r#"{"code":"wrong","display_name":"Phone"}"#,
                ))
                .await
                .expect("wrong pair");
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        assert_eq!(
            first.pairing_status(code.id()).expect("exhausted").state,
            vibe_protocol::AccessPairState::Exhausted
        );
        assert_eq!(
            second
                .pairing_status(code.id())
                .expect("shared state")
                .state,
            vibe_protocol::AccessPairState::Exhausted
        );
        let body = json!({"code": code.expose_secret(), "display_name": "Phone"}).to_string();
        assert_eq!(
            second
                .router()
                .oneshot(request(Method::POST, "/v1/pair", &body))
                .await
                .expect("exhausted code")
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let fresh = first.issue_pairing_code().expect("fresh code");
        let body = json!({"code": fresh.expose_secret(), "display_name": "Phone"}).to_string();
        let (a, b) = tokio::join!(
            first
                .router()
                .oneshot(request(Method::POST, "/v1/pair", &body)),
            second
                .router()
                .oneshot(request(Method::POST, "/v1/pair", &body)),
        );
        let statuses = [
            a.expect("first response").status(),
            b.expect("second response").status(),
        ];
        assert_eq!(
            statuses
                .iter()
                .filter(|status| **status == StatusCode::OK)
                .count(),
            1
        );
        assert_eq!(
            statuses
                .iter()
                .filter(|status| **status == StatusCode::UNAUTHORIZED)
                .count(),
            1
        );
        let status = first.pairing_status(fresh.id()).expect("paired");
        assert_eq!(status.state, vibe_protocol::AccessPairState::Paired);
        assert!(status.device_id.is_some());
        assert_eq!(
            second.pairing_status(fresh.id()).expect("shared success"),
            status
        );
        let response = first
            .router()
            .oneshot(request(Method::GET, "/v1/status", ""))
            .await
            .expect("public status");
        let json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 4096)
                .await
                .expect("body"),
        )
        .expect("JSON");
        assert_eq!(json.as_object().expect("status object").len(), 3);
        assert!(json.get("pairing_id").is_none() && json.get("code").is_none());
    }

    fn request(method: Method, uri: &str, body: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_owned()))
            .expect("request")
    }

    async fn pair_device(
        gateway: &RemoteGateway,
        host: &str,
        origin: &str,
        display_name: &str,
    ) -> String {
        let code = gateway.issue_pairing_code().expect("pairing code");
        let pairing_request = Request::builder()
            .method(Method::POST)
            .uri("/v1/pair")
            .header(header::HOST, host)
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"code": code.expose_secret(), "display_name": display_name}).to_string(),
            ))
            .expect("pairing request");
        gateway
            .router()
            .oneshot(pairing_request)
            .await
            .expect("pair response")
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .expect("device cookie")
            .to_owned()
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn event_wait_is_authenticated_bounded_and_revoked_while_waiting() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let journal = calls.lock().unwrap().events.clone();
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource { calls }),
        );
        let response = gateway
            .router()
            .oneshot(request(Method::GET, "/v1/events", ""))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let cookie = pair_device(&gateway, HOST, ORIGIN, "Phone").await;
        let mut invalid = authenticated_request(Method::GET, "/v1/events", "", &cookie);
        invalid.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert_eq!(
            gateway.router().oneshot(invalid).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let initial = gateway
            .router()
            .oneshot(authenticated_request(
                Method::GET,
                "/v1/events",
                "",
                &cookie,
            ))
            .await
            .unwrap();
        assert_eq!(initial.status(), StatusCode::OK);
        let batch: crate::RemoteEvents = serde_json::from_slice(
            &axum::body::to_bytes(initial.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(batch.gap);
        let uri = format!(
            "/v1/events?generation={}&after={}",
            batch.generation, batch.to_sequence
        );
        let all_slots = gateway.state.event_slots.acquire_many(64).await.unwrap();
        let fork = gateway.fork_with_policy(gateway.policy().clone()).unwrap();
        assert_eq!(
            fork.router()
                .oneshot(authenticated_request(Method::GET, &uri, "", &cookie))
                .await
                .unwrap()
                .status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        drop(all_slots);
        let wait = gateway
            .router()
            .oneshot(authenticated_request(Method::GET, &uri, "", &cookie));
        tokio::pin!(wait);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut wait)
                .await
                .is_err()
        );
        journal.observe([1; 32]);
        let response = wait.await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let batch: crate::RemoteEvents = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(batch.events.len(), 1);
        let uri = format!(
            "/v1/events?generation={}&after={}",
            batch.generation, batch.to_sequence
        );
        let wait = gateway
            .router()
            .oneshot(authenticated_request(Method::GET, &uri, "", &cookie));
        tokio::pin!(wait);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut wait)
                .await
                .is_err()
        );
        let device = {
            let database = gateway.state.database.lock().unwrap();
            DeviceRepository::new(&database).list(1000).unwrap()[0].device_id
        };
        let revoke = authenticated_request(
            Method::POST,
            &format!("/v1/devices/{device}/revoke"),
            r#"{"expected_revision":0}"#,
            &cookie,
        );
        assert_eq!(
            fork.router().oneshot(revoke).await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), wait)
                .await
                .unwrap()
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(gateway.state.event_slots.available_permits(), 64);
    }

    #[tokio::test]
    async fn event_wait_ends_on_listener_shutdown() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let journal = calls.lock().unwrap().events.clone();
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource { calls }),
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "Phone").await;
        let batch = journal.snapshot(&crate::RemoteEventsCursor::default());
        let uri = format!("/v1/events?generation={}&after=0", batch.generation);
        let wait = gateway
            .router()
            .oneshot(authenticated_request(Method::GET, &uri, "", &cookie));
        tokio::pin!(wait);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut wait)
                .await
                .is_err()
        );
        gateway.shutdown();
        assert_ne!(wait.await.unwrap().status(), StatusCode::OK);
        assert_eq!(gateway.state.event_slots.available_permits(), 64);
    }

    fn websocket_request(
        url: &str,
        cookie: &str,
        origin: &str,
    ) -> tokio_tungstenite::tungstenite::http::Request<()> {
        let mut request = url.into_client_request().expect("WebSocket request");
        request.headers_mut().insert(
            header::ORIGIN,
            WebSocketHeaderValue::from_str(origin).expect("origin header"),
        );
        request.headers_mut().insert(
            header::COOKIE,
            WebSocketHeaderValue::from_str(cookie).expect("cookie header"),
        );
        request
    }

    /// ADR0520: hashed build files are cached and gzip-encoded when the browser accepts it;
    /// the page itself stays `no-store`.
    #[tokio::test]
    async fn hashed_assets_are_cacheable_and_compressed_while_the_page_is_not() {
        static ASSETS: &[WebAsset] = &[
            WebAsset {
                path: "/index.html",
                bytes: b"<!doctype html>",
                content_type: "text/html; charset=utf-8",
                gzip: false,
                immutable: false,
            },
            WebAsset {
                path: "/assets/index-Ab12Cd34.css",
                bytes: b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff\x4b\xca\x4f\xa9\xac\x4e\xce\xcf\xc9\x2f\xb2\x2a\x4a\x4d\xa9\x05\x00\xbd\xa4\x4c\x03\x0f\x00\x00\x00",
                content_type: "text/css; charset=utf-8",
                gzip: true,
                immutable: true,
            },
        ];
        let gateway = gateway(ManualClock::new(1000));
        let get = |path: &'static str, encoding: Option<&'static str>| {
            let mut request = request(Method::GET, path, "");
            if let Some(encoding) = encoding {
                request
                    .headers_mut()
                    .insert(header::ACCEPT_ENCODING, HeaderValue::from_static(encoding));
            }
            gateway.router_with_web(ASSETS).oneshot(request)
        };
        let page = get("/remote", Some("gzip")).await.expect("page");
        assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
        assert!(page.headers().get(header::CONTENT_ENCODING).is_none());

        let compressed = get("/assets/index-Ab12Cd34.css", Some("br, gzip;q=0.8"))
            .await
            .expect("compressed");
        assert_eq!(
            compressed.headers()[header::CACHE_CONTROL],
            IMMUTABLE_ASSET_CACHE
        );
        assert_eq!(compressed.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(compressed.headers()[header::VARY], "Accept-Encoding");
        assert_eq!(
            compressed.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        let body = axum::body::to_bytes(compressed.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(&body[..], ASSETS[1].bytes);

        for refused in [None, Some("gzip;q=0"), Some("identity")] {
            let plain = get("/assets/index-Ab12Cd34.css", refused)
                .await
                .expect("plain");
            assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
            assert_eq!(
                plain.headers()[header::CACHE_CONTROL],
                IMMUTABLE_ASSET_CACHE
            );
            let body = axum::body::to_bytes(plain.into_body(), usize::MAX)
                .await
                .expect("body");
            assert_eq!(&body[..], b"body{color:red}");
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn browser_assets_and_terminal_metadata_respect_auth_and_logout() {
        static ASSETS: &[WebAsset] = &[WebAsset {
            path: "/index.html",
            bytes: b"<!doctype html><main>Workspace</main>",
            content_type: "text/html; charset=utf-8",
            gzip: false,
            immutable: false,
        }];
        let gateway = gateway(ManualClock::new(1000));
        let terminal_id = TerminalId::new();
        {
            let database = lock(&gateway.state.database).expect("database");
            vibe_storage::TerminalRepository::new(&database)
                .create_with_host(&vibe_storage::NewTerminal {
                    terminal_id,
                    host_generation: HostGeneration::new(),
                    backend: vibe_storage::TerminalBackend::ManagedHost,
                    endpoint: "PRIVATE-ENDPOINT".into(),
                    process_id: Some(42),
                    process_started_at: Some(1000),
                    display_name: "My terminal".into(),
                    working_directory: "PRIVATE-DIRECTORY".into(),
                    command: "zsh".into(),
                })
                .expect("terminal");
        }
        let response = gateway
            .router_with_web(ASSETS)
            .oneshot(request(Method::GET, "/remote", ""))
            .await
            .expect("page");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert!(
            response.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .expect("csp")
                .contains("frame-ancestors 'none'")
        );
        let mut hostile = request(Method::GET, "/remote", "");
        hostile
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("attacker.test"));
        assert_eq!(
            gateway
                .router_with_web(ASSETS)
                .oneshot(hostile)
                .await
                .expect("host")
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            gateway
                .router_with_web(ASSETS)
                .oneshot(request(Method::GET, "/../private", ""))
                .await
                .expect("path")
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::GET, "/v1/terminals", ""))
                .await
                .expect("unauth")
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "Browser").await;
        let authenticated = |method, path, body| {
            let mut req = request(method, path, body);
            req.headers_mut()
                .insert(header::COOKIE, cookie.parse().expect("cookie"));
            req
        };
        let response = gateway
            .router()
            .oneshot(authenticated(Method::GET, "/v1/terminals", ""))
            .await
            .expect("list");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .expect("body");
        let text = std::str::from_utf8(&body).expect("text");
        assert!(text.contains("My terminal") && text.contains(&terminal_id.to_string()));
        assert!(!text.contains("PRIVATE") && !text.contains("process_id"));
        let mut hostile = authenticated(Method::GET, "/v1/terminals", "");
        hostile.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://attacker.test"),
        );
        assert_eq!(
            gateway
                .router()
                .oneshot(hostile)
                .await
                .expect("origin")
                .status(),
            StatusCode::FORBIDDEN
        );
        let response = gateway
            .router()
            .oneshot(authenticated(Method::POST, "/v1/logout", "{}"))
            .await
            .expect("logout");
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(
            response.headers()[header::SET_COOKIE]
                .to_str()
                .expect("clear")
                .contains("Max-Age=0")
        );
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated(Method::GET, "/v1/terminals", ""))
                .await
                .expect("revoked")
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn directory_terminal_route_checks_device_origin_and_rejects_commands() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: calls.clone(),
            }),
        );
        let uri = "/v1/directory-terminals";
        let body = serde_json::json!({"operation_id":OperationId::new(), "session_id":SESSION_ID, "expected_directory":"/private/work"});
        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::POST, uri, &body.to_string()))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "terminal phone").await;
        let mut wrong = authenticated_request(Method::POST, uri, &body.to_string(), &cookie);
        wrong.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("http://other.invalid"),
        );
        assert_eq!(
            gateway.router().oneshot(wrong).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let mut arbitrary = body.clone();
        arbitrary["command"] = serde_json::json!("evil");
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    uri,
                    &arbitrary.to_string(),
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(calls.lock().unwrap().terminal_launches.is_empty());
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    uri,
                    &body.to_string(),
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let records = &calls.lock().unwrap().terminal_launches;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].1.session_id.as_str(), SESSION_ID);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn project_launch_routes_require_auth_origin_and_only_accept_project_ids() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: calls.clone(),
            }),
        );
        let operation_id = OperationId::new();
        let body = serde_json::json!({"operation_id": operation_id, "project_id": Uuid::new_v4(), "tool": "codex"});
        let status_uri = format!("/v1/session-launches/{operation_id}");
        for uri in ["/v1/projects", &status_uri] {
            assert_eq!(
                gateway
                    .router()
                    .oneshot(request(Method::GET, uri, ""))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::POST, "/v1/sessions", &body.to_string()))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "launch phone").await;
        for uri in ["/v1/projects", &status_uri] {
            assert_eq!(
                gateway
                    .router()
                    .oneshot(authenticated_request(Method::GET, uri, "", &cookie))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::OK
            );
        }
        let mut wrong_origin =
            authenticated_request(Method::POST, "/v1/sessions", &body.to_string(), &cookie);
        wrong_origin.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("http://other.invalid"),
        );
        assert_eq!(
            gateway
                .router()
                .oneshot(wrong_origin)
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let mut arbitrary = body.clone();
        arbitrary["path"] = serde_json::json!("/arbitrary");
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    "/v1/sessions",
                    &arbitrary.to_string(),
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    "/v1/projects",
                    "{}",
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert!(calls.lock().unwrap().launches.is_empty());
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    "/v1/sessions",
                    &body.to_string(),
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(calls.lock().unwrap().launches.len(), 1);
        assert_eq!(
            calls.lock().unwrap().launches[0].1.operation_id,
            operation_id
        );
        gateway
            .router()
            .oneshot(authenticated_request(
                Method::POST,
                "/v1/logout",
                "{}",
                &cookie,
            ))
            .await
            .unwrap();
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    "/v1/sessions",
                    &body.to_string(),
                    &cookie
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(calls.lock().unwrap().launches.len(), 1);
    }

    #[tokio::test]
    async fn send_lookup_requires_live_auth_and_never_calls_send() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::clone(&calls),
            }),
        );
        let uri = format!(
            "/v1/sessions/{SESSION_ID}/operations/{}",
            OperationId::new()
        );
        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::GET, &uri, ""))
                .await
                .expect("unauth")
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "query device").await;
        for _ in 0..2 {
            let response = gateway
                .router()
                .oneshot(authenticated_request(Method::GET, &uri, "", &cookie))
                .await
                .expect("query");
            assert_eq!(response.status(), StatusCode::OK);
        }
        assert!(calls.lock().expect("calls").sends.is_empty());
        gateway
            .router()
            .oneshot(authenticated_request(
                Method::POST,
                "/v1/logout",
                "{}",
                &cookie,
            ))
            .await
            .expect("logout");
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(Method::GET, &uri, "", &cookie))
                .await
                .expect("revoked")
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    /// ADR0488: the switch route needs a live device and origin, a bounded message ID and no
    /// unknown fields before it reaches the Service.
    #[tokio::test]
    async fn switch_requires_live_device_origin_and_bounded_message_before_dispatch() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::clone(&calls),
            }),
        );
        let uri = format!("/v1/sessions/{SESSION_ID}/switch-to-built-in");
        let body = json!({"operation_id":OperationId::new(),"expected_latest_message_id":"m-1"})
            .to_string();
        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::POST, &uri, &body))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "switch phone").await;
        let mut hostile = authenticated_request(Method::POST, &uri, &body, &cookie);
        hostile.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://attacker.test"),
        );
        assert_eq!(
            gateway.router().oneshot(hostile).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        for message in [String::new(), "x".repeat(257), "bad\nid".to_owned()] {
            let invalid =
                json!({"operation_id":OperationId::new(),"expected_latest_message_id":message})
                    .to_string();
            assert_eq!(
                gateway
                    .router()
                    .oneshot(authenticated_request(Method::POST, &uri, &invalid, &cookie))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_REQUEST
            );
        }
        let unknown = json!({"operation_id":OperationId::new(),"process_id":1}).to_string();
        assert!(
            gateway
                .router()
                .oneshot(authenticated_request(Method::POST, &uri, &unknown, &cookie))
                .await
                .unwrap()
                .status()
                .is_client_error()
        );
        assert!(calls.lock().unwrap().switches.is_empty());
        let response = gateway
            .router()
            .oneshot(authenticated_request(Method::POST, &uri, &body, &cookie))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let empty = json!({"operation_id":OperationId::new()}).to_string();
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(Method::POST, &uri, &empty, &cookie))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let switches = calls.lock().unwrap().switches.clone();
        assert_eq!(switches.len(), 2);
        assert_eq!(switches[0].1, SESSION_ID);
        assert_eq!(switches[0].2.as_deref(), Some("m-1"));
        assert_eq!(switches[1].2, None);
    }

    #[tokio::test]
    async fn model_config_routes_authenticate_first_and_accept_bounded_native_content() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::clone(&calls),
            }),
        );
        let status = |request: Request<Body>| async {
            gateway.router().oneshot(request).await.unwrap().status()
        };
        let list = "/v1/model-configs";
        let id = Uuid::new_v4();
        let remove = format!("{list}/{id}/remove");
        let diagnose = format!("{list}/{id}/diagnose");
        let target = json!({"expected_revision": 0}).to_string();
        let preview = format!("{list}/preview");
        // Larger than the ordinary 16 KiB request limit.
        let config = format!("# {}\nmodel = \"private-key\"", "x".repeat(40 * 1024));
        let content = json!({"tool": "codex", "config": config, "simple": null});
        let save = json!({"config_id": id, "expected_revision": null, "name": "phone",
            "mode": "advanced", "content": content});
        for (method, uri, body) in [
            (Method::GET, list, String::new()),
            (Method::GET, &format!("{list}/{id}"), String::new()),
            (Method::POST, list, save.to_string()),
            (Method::POST, &preview, content.to_string()),
            (Method::POST, &remove, target.clone()),
            (Method::POST, &diagnose, target.clone()),
        ] {
            assert_eq!(
                status(request(method, uri, &body)).await,
                StatusCode::UNAUTHORIZED
            );
        }
        let cookie = pair_device(&gateway, HOST, ORIGIN, "config phone").await;
        let send =
            |method, uri: &str, body: &str| authenticated_request(method, uri, body, &cookie);
        assert_eq!(status(send(Method::GET, list, "")).await, StatusCode::OK);
        assert_eq!(
            status(send(Method::GET, &format!("{list}/not-an-id"), "")).await,
            StatusCode::BAD_REQUEST
        );
        let mut extra = save.clone();
        extra["command"] = json!("sh");
        let mut huge = save.clone();
        huge["content"]["config"] = json!("x".repeat(2 * 1024 * 1024));
        for body in [extra, huge] {
            assert_eq!(
                status(send(Method::POST, list, &body.to_string())).await,
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            status(send(Method::POST, &preview, &content.to_string())).await,
            StatusCode::NOT_IMPLEMENTED
        );
        let mut foreign = send(Method::POST, list, &save.to_string());
        foreign.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert_eq!(status(foreign).await, StatusCode::FORBIDDEN);
        assert!(calls.lock().unwrap().config_saves.is_empty());
        assert!(calls.lock().unwrap().config_actions.is_empty());

        assert_eq!(
            status(send(Method::POST, list, &save.to_string())).await,
            StatusCode::CONFLICT
        );
        let saved = calls.lock().unwrap().config_saves.remove(0);
        assert!(saved.content.config.contains("private-key"));
        assert!(!format!("{saved:?}").contains("private-key"));
        assert_eq!(
            status(send(Method::POST, &remove, &target)).await,
            StatusCode::OK
        );
        assert_eq!(calls.lock().unwrap().config_actions, vec![id]);
    }

    #[tokio::test]
    async fn past_session_routes_authenticate_first_and_bound_their_input() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::clone(&calls),
            }),
        );
        let status = |request: Request<Body>| async {
            gateway.router().oneshot(request).await.unwrap().status()
        };
        let list = "/v1/past-sessions";
        let read = format!("{list}/{SESSION_ID}");
        let resume = format!("{read}/resume");
        let body = json!({"operation_id": OperationId::new()}).to_string();
        for (method, uri, body) in [
            (Method::GET, list, ""),
            (Method::GET, &read, ""),
            (Method::POST, &resume, body.as_str()),
        ] {
            assert_eq!(
                status(request(method, uri, body)).await,
                StatusCode::UNAUTHORIZED
            );
        }
        let cookie = pair_device(&gateway, HOST, ORIGIN, "history phone").await;
        let send =
            |method, uri: &str, body: &str| authenticated_request(method, uri, body, &cookie);
        for query in [
            format!("q={}", "x".repeat(201)),
            "directory=relative".into(),
            "before=1.not-an-id".into(),
            format!("before=-1.{}", Uuid::nil()),
            "limit=9".into(),
        ] {
            assert_eq!(
                status(send(Method::GET, &format!("{list}?{query}"), "")).await,
                StatusCode::BAD_REQUEST,
                "{query}"
            );
        }
        assert!(calls.lock().unwrap().past_queries.is_empty());
        let before = format!("17.{}", Uuid::nil());
        assert_eq!(
            status(send(
                Method::GET,
                &format!("{list}?q=%E7%99%BB%E5%BD%95&before={before}"),
                ""
            ))
            .await,
            StatusCode::OK
        );
        assert_eq!(
            calls.lock().unwrap().past_queries,
            vec![crate::RemotePastSessionQuery {
                q: Some("登录".into()),
                directory: None,
                before: Some(before),
            }]
        );
        assert_eq!(
            status(send(Method::GET, &read, "")).await,
            StatusCode::NOT_IMPLEMENTED
        );
        let mut foreign = send(Method::POST, &resume, &body);
        foreign.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert_eq!(status(foreign).await, StatusCode::FORBIDDEN);
        assert!(calls.lock().unwrap().resumes.is_empty());
        assert_eq!(
            status(send(Method::POST, &resume, &body)).await,
            StatusCode::OK
        );
        assert_eq!(calls.lock().unwrap().resumes.len(), 1);
    }

    #[tokio::test]
    async fn branching_requires_a_paired_same_origin_phone_and_one_message() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::clone(&calls),
            }),
        );
        let status = |request: Request<Body>| async {
            gateway.router().oneshot(request).await.unwrap().status()
        };
        let uri = format!("/v1/sessions/{SESSION_ID}/branch");
        let body = |message: &str| {
            json!({"operation_id": OperationId::new(), "message_id": message}).to_string()
        };
        assert_eq!(
            status(request(Method::POST, &uri, &body("agy-3"))).await,
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "branch phone").await;
        let send = |body: &str| authenticated_request(Method::POST, &uri, body, &cookie);
        for message in ["", "two words", "行", &"x".repeat(129)] {
            assert_eq!(status(send(&body(message))).await, StatusCode::BAD_REQUEST);
        }
        let mut foreign = send(&body("agy-3"));
        foreign.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert_eq!(status(foreign).await, StatusCode::FORBIDDEN);
        assert!(calls.lock().unwrap().branches.is_empty());
        assert_eq!(status(send(&body("agy-3"))).await, StatusCode::OK);
        assert_eq!(
            calls.lock().unwrap().branches,
            vec![(SESSION_ID.to_owned(), "agy-3".to_owned())]
        );
    }

    #[tokio::test]
    async fn session_compact_requires_auth_and_status_never_starts_one() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::clone(&calls),
            }),
        );
        let uri = format!("/v1/sessions/{SESSION_ID}/compact");
        let operation = OperationId::new();
        let status_uri = format!("{uri}/{operation}");
        let body = json!({"operation_id": operation}).to_string();
        let status = |request: Request<Body>| async {
            gateway.router().oneshot(request).await.unwrap().status()
        };
        assert_eq!(
            status(request(Method::POST, &uri, &body)).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(request(Method::GET, &status_uri, "")).await,
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "compact phone").await;
        let get = |uri: &str| authenticated_request(Method::GET, uri, "", &cookie);
        assert_eq!(status(get(&status_uri)).await, StatusCode::OK);
        assert_eq!(
            status(get(&format!("{uri}/not-an-operation"))).await,
            StatusCode::BAD_REQUEST
        );
        assert!(calls.lock().unwrap().compacts.is_empty());
        let extra = json!({"operation_id": operation, "text": "/clear"}).to_string();
        assert_eq!(
            status(authenticated_request(Method::POST, &uri, &extra, &cookie)).await,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            status(authenticated_request(Method::POST, &uri, &body, &cookie)).await,
            StatusCode::OK
        );
        assert_eq!(calls.lock().unwrap().compacts.len(), 1);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn session_guard_and_close_require_auth_origin_and_valid_body() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::clone(&calls),
            }),
        );
        let guard_uri = format!("/v1/sessions/{SESSION_ID}/guard");
        let close_uri = format!("/v1/sessions/{SESSION_ID}/close");
        let guard_body = json!({"operation_id": OperationId::new(), "enabled": true}).to_string();
        let close_body = json!({"operation_id": OperationId::new()}).to_string();

        for (uri, body) in [(&guard_uri, &guard_body), (&close_uri, &close_body)] {
            assert_eq!(
                gateway
                    .router()
                    .oneshot(request(Method::POST, uri, body))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }

        let cookie = pair_device(&gateway, HOST, ORIGIN, "list actions phone").await;

        for (uri, body) in [(&guard_uri, &guard_body), (&close_uri, &close_body)] {
            let mut hostile = authenticated_request(Method::POST, uri, body, &cookie);
            hostile.headers_mut().insert(
                header::ORIGIN,
                HeaderValue::from_static("https://attacker.test"),
            );
            assert_eq!(
                gateway.router().oneshot(hostile).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }

        let bad_guard =
            json!({"operation_id": OperationId::new(), "enabled": true, "extra": 1}).to_string();
        assert!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    &guard_uri,
                    &bad_guard,
                    &cookie
                ))
                .await
                .unwrap()
                .status()
                .is_client_error()
        );
        let bad_close = json!({"operation_id": OperationId::new(), "pid": 42}).to_string();
        assert!(
            gateway
                .router()
                .oneshot(authenticated_request(
                    Method::POST,
                    &close_uri,
                    &bad_close,
                    &cookie
                ))
                .await
                .unwrap()
                .status()
                .is_client_error()
        );

        let guard_res = gateway
            .router()
            .oneshot(authenticated_request(
                Method::POST,
                &guard_uri,
                &guard_body,
                &cookie,
            ))
            .await
            .unwrap();
        assert_eq!(guard_res.status(), StatusCode::OK);
        let guard_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(guard_res.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(guard_json["enabled"], true);

        let close_res = gateway
            .router()
            .oneshot(authenticated_request(
                Method::POST,
                &close_uri,
                &close_body,
                &cookie,
            ))
            .await
            .unwrap();
        assert_eq!(close_res.status(), StatusCode::OK);
        let close_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(close_res.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(close_json["accepted"], true);

        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.guards.len(), 1);
        assert!(recorded.guards[0].2);
        assert_eq!(recorded.closes.len(), 1);
    }

    #[tokio::test]
    async fn stop_requires_live_device_origin_and_bounded_turn_before_dispatch() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let gateway = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::clone(&calls),
            }),
        );
        let uri = format!("/v1/sessions/{SESSION_ID}/stop");
        let body = json!({"operation_id":OperationId::new(),"native_turn_id":"turn-1"}).to_string();
        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::POST, &uri, &body))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&gateway, HOST, ORIGIN, "stop phone").await;
        let mut hostile = authenticated_request(Method::POST, &uri, &body, &cookie);
        hostile.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://attacker.test"),
        );
        assert_eq!(
            gateway.router().oneshot(hostile).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        for turn in [String::new(), "x".repeat(129), "bad\nturn".to_owned()] {
            let invalid =
                json!({"operation_id":OperationId::new(),"native_turn_id":turn}).to_string();
            assert_eq!(
                gateway
                    .router()
                    .oneshot(authenticated_request(Method::POST, &uri, &invalid, &cookie))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert!(calls.lock().unwrap().stops.is_empty());
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(Method::POST, &uri, &body, &cookie))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(calls.lock().unwrap().stops.len(), 1);
        gateway
            .router()
            .oneshot(authenticated_request(
                Method::POST,
                "/v1/logout",
                "{}",
                &cookie,
            ))
            .await
            .unwrap();
        assert_eq!(
            gateway
                .router()
                .oneshot(authenticated_request(Method::POST, &uri, &body, &cookie))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(calls.lock().unwrap().stops.len(), 1);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn paired_browsers_read_and_operate_confirmed_sessions_only() {
        let calls = Arc::new(Mutex::new(FakeConversationCalls::default()));
        let sessions = gateway_with_conversations(
            ManualClock::new(1000),
            Arc::new(FakeConversationSource {
                calls: Arc::clone(&calls),
            }),
        );
        assert_eq!(
            sessions
                .router()
                .oneshot(request(Method::GET, "/v1/sessions", ""))
                .await
                .expect("unauthenticated list")
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = pair_device(&sessions, HOST, ORIGIN, "Phone").await;
        let authenticated = |method: Method, path: &str, body: &str| {
            authenticated_request(method, path, body, &cookie)
        };
        let response = sessions
            .router()
            .oneshot(authenticated(Method::GET, "/v1/sessions", ""))
            .await
            .expect("list");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            Uuid::parse_str(response.headers()["x-vibe-device-scope"].to_str().unwrap()).is_ok()
        );
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .expect("body");
        let text = std::str::from_utf8(&body).expect("text");
        assert!(text.contains(SESSION_ID));
        let launch_config = json!({
            "source": "saved", "config_id": Uuid::from_u128(2),
            "revision": 3, "name": "启动时配置"
        });
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["conversations"][0]["config_file_state"],
            "changed"
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["conversations"][0]["launch_config"],
            launch_config
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["conversations"][0]["session_config"],
            json!({"source":"external", "switched_after_creation":true})
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["conversations"][0]["actions"]
                ["fork"],
            false
        );
        assert!(text.contains("reviewing the remote contract"));
        assert!(text.contains("\"native_turn_id\":\"turn-1\""));
        let response = sessions
            .router()
            .oneshot(authenticated(
                Method::GET,
                &format!("/v1/sessions/{SESSION_ID}"),
                "",
            ))
            .await
            .expect("read");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .expect("body");
        assert!(
            std::str::from_utf8(&body)
                .expect("text")
                .contains("remote-visible-answer")
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["history"]["messages"][0]["recorded_at"],
            "2026-10-06T05:12:34.567Z"
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["conversation"]["actions"]
                ["fork"],
            false
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["conversation"]["launch_config"],
            launch_config
        );
        // Shared native turn metadata remains readable without exposing a remote fork action.
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["conversation"]["config_file_state"],
            "changed"
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["conversation"]["session_config"],
            json!({"source":"external", "switched_after_creation":true})
        );
        assert!(
            std::str::from_utf8(&body)
                .expect("text")
                .contains("\"native_turn_id\":\"turn-message-1\"")
        );
        assert_eq!(
            lock(&calls).expect("calls").reads,
            vec![SESSION_ID.to_owned()]
        );
        assert_eq!(
            sessions
                .router()
                .oneshot(authenticated(Method::GET, "/v1/sessions/not-a-session", ""))
                .await
                .expect("invalid session")
                .status(),
            StatusCode::BAD_REQUEST
        );
        let message_uri = format!("/v1/sessions/{SESSION_ID}/messages");
        let operation_id = OperationId::new();
        let message_body =
            json!({ "operation_id": operation_id, "text": " please continue " }).to_string();
        let response = sessions
            .router()
            .oneshot(authenticated(Method::POST, &message_uri, &message_body))
            .await
            .expect("send");
        assert_eq!(response.status(), StatusCode::OK);
        let sent = lock(&calls).expect("calls").sends.clone();
        assert_eq!(
            sent,
            vec![(SESSION_ID.to_owned(), " please continue ".to_owned())]
        );
        let empty_message =
            json!({ "operation_id": OperationId::new(), "text": "   " }).to_string();
        assert_eq!(
            sessions
                .router()
                .oneshot(authenticated(Method::POST, &message_uri, &empty_message))
                .await
                .expect("empty message")
                .status(),
            StatusCode::BAD_REQUEST
        );
        let fork_uri = format!("/v1/sessions/{SESSION_ID}/fork");
        let fork_body = json!({
            "operation_id": OperationId::new(),
            "native_turn_id": "turn-message-1",
            "before": true
        })
        .to_string();
        let response = sessions
            .router()
            .oneshot(authenticated(Method::POST, &fork_uri, &fork_body))
            .await
            .expect("fork");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            sessions
                .router()
                .oneshot(authenticated(
                    Method::POST,
                    &format!("/v1/sessions/{SESSION_ID}/stop"),
                    &json!({ "operation_id": OperationId::new(), "native_turn_id": "turn-1" })
                        .to_string(),
                ))
                .await
                .expect("authenticated stop route")
                .status(),
            StatusCode::OK
        );
        let hostile_body = json!({ "operation_id": OperationId::new(), "text": "hi" }).to_string();
        let mut hostile = authenticated(Method::POST, &message_uri, &hostile_body);
        hostile.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://attacker.test"),
        );
        assert_eq!(
            sessions
                .router()
                .oneshot(hostile)
                .await
                .expect("origin")
                .status(),
            StatusCode::FORBIDDEN
        );
        let unauthenticated_body =
            json!({ "operation_id": OperationId::new(), "text": "hi" }).to_string();
        assert_eq!(
            sessions
                .router()
                .oneshot(request(Method::POST, &message_uri, &unauthenticated_body))
                .await
                .expect("no cookie")
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let plain = gateway(ManualClock::new(1000));
        let cookie = pair_device(&plain, HOST, ORIGIN, "Phone").await;
        let mut req = request(Method::GET, "/v1/sessions", "");
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().expect("cookie"));
        let response = plain.router().oneshot(req).await.expect("no source");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .expect("body");
        assert!(
            std::str::from_utf8(&body)
                .expect("text")
                .contains("conversation_unavailable")
        );
    }

    #[tokio::test]
    async fn disabled_gateway_closes_existing_websocket_and_refuses_new_requests() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let host = listener.local_addr().expect("address").to_string();
        let origin = format!("http://{host}");
        let mut policy = RemotePolicy::loopback(&host, &origin);
        policy.enabled = true;
        let gateway = RemoteGateway::new(
            Database::open_in_memory().expect("db"),
            policy,
            Arc::new(ManualClock::new(1000)),
        )
        .expect("gateway");
        let cookie = pair_device(&gateway, &host, &origin, "Browser").await;
        let server = tokio::spawn(gateway.clone().serve(listener));
        let (mut socket, _) = connect_async(websocket_request(
            &format!("ws://{host}/v1/terminals/test/stream"),
            &cookie,
            &origin,
        ))
        .await
        .expect("socket");
        socket.next().await.expect("ready").expect("message");
        gateway.shutdown();
        let closed = tokio::time::timeout(Duration::from_secs(1), socket.next())
            .await
            .expect("immediate close");
        assert!(
            closed.is_none()
                || matches!(
                    closed,
                    Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
                )
        );
        assert!(gateway.issue_pairing_code().is_err());
        server.abort();
    }

    #[tokio::test]
    async fn pairing_authentication_listing_and_revocation_use_http_contract() {
        let clock = ManualClock::new(1_000);
        let gateway = gateway(clock);
        let code = gateway.issue_pairing_code().expect("pairing code");
        let payload = json!({
            "code": code.expose_secret(),
            "display_name": "Test phone"
        });
        let response = gateway
            .router()
            .oneshot(request(Method::POST, "/v1/pair", &payload.to_string()))
            .await
            .expect("pair response");
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .expect("device cookie");
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(!cookie.contains("Secure"));
        let auth_cookie = cookie.split(';').next().expect("cookie pair").to_owned();

        let list_request = Request::builder()
            .uri("/v1/devices")
            .header(header::HOST, HOST)
            .header(header::COOKIE, &auth_cookie)
            .body(Body::empty())
            .expect("list request");
        let response = gateway
            .router()
            .oneshot(list_request)
            .await
            .expect("device list");
        assert_eq!(response.status(), StatusCode::OK);

        let device_id = {
            let database = lock(&gateway.state.database).expect("database lock");
            DeviceRepository::new(&database).list(1_000).expect("list")[0].device_id
        };
        let mut revoke_request = request(
            Method::POST,
            &format!("/v1/devices/{device_id}/revoke"),
            r#"{"expected_revision":0}"#,
        );
        revoke_request.headers_mut().insert(
            header::COOKIE,
            HeaderValue::from_str(&auth_cookie).expect("cookie header"),
        );
        let response = gateway
            .router()
            .oneshot(revoke_request)
            .await
            .expect("revoke response");
        assert_eq!(response.status(), StatusCode::OK);

        let request = Request::builder()
            .uri("/v1/devices")
            .header(header::HOST, HOST)
            .header(header::COOKIE, auth_cookie)
            .body(Body::empty())
            .expect("list request");
        let response = gateway
            .router()
            .oneshot(request)
            .await
            .expect("revoked auth");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn host_origin_content_type_and_body_limits_fail_before_pairing() {
        let gateway = gateway(ManualClock::new(1_000));
        let code = gateway.issue_pairing_code().expect("code");
        let body = json!({"code": code.expose_secret(), "display_name": "phone"}).to_string();

        let mut bad_origin = request(Method::POST, "/v1/pair", &body);
        bad_origin.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert_eq!(
            gateway
                .router()
                .oneshot(bad_origin)
                .await
                .expect("origin")
                .status(),
            StatusCode::FORBIDDEN
        );

        let mut bad_host = request(Method::POST, "/v1/pair", &body);
        bad_host
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("evil.example"));
        assert_eq!(
            gateway
                .router()
                .oneshot(bad_host)
                .await
                .expect("host")
                .status(),
            StatusCode::FORBIDDEN
        );

        let mut bad_type = request(Method::POST, "/v1/pair", &body);
        bad_type
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert_eq!(
            gateway
                .router()
                .oneshot(bad_type)
                .await
                .expect("content type")
                .status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let missing_origin = Request::builder()
            .method(Method::POST)
            .uri("/v1/pair")
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.clone()))
            .expect("request without origin");
        assert_eq!(
            gateway
                .router()
                .oneshot(missing_origin)
                .await
                .expect("missing origin")
                .status(),
            StatusCode::FORBIDDEN
        );

        let oversized = json!({
            "code": code.expose_secret(),
            "display_name": "x".repeat(20 * 1024)
        });
        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::POST, "/v1/pair", &oversized.to_string(),))
                .await
                .expect("oversized body")
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );

        assert_eq!(
            gateway
                .router()
                .oneshot(request(Method::PUT, "/v1/pair", &body))
                .await
                .expect("unsupported method")
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );

        let response = gateway
            .router()
            .oneshot(request(Method::POST, "/v1/pair", &body))
            .await
            .expect("valid pair");
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn unknown_and_expired_device_cookies_are_indistinguishable() {
        let clock = ManualClock::new(1_000);
        let gateway = gateway(clock.clone());
        let code = gateway.issue_pairing_code().expect("code");
        let payload = json!({
            "code": code.expose_secret(),
            "display_name": "Expiring phone"
        });
        let response = gateway
            .router()
            .oneshot(request(Method::POST, "/v1/pair", &payload.to_string()))
            .await
            .expect("pair response");
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .expect("device cookie")
            .to_owned();

        let authenticated_request = |cookie: &str| {
            Request::builder()
                .uri("/v1/devices")
                .header(header::HOST, HOST)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .expect("authenticated request")
        };
        let unknown_status = gateway
            .router()
            .oneshot(authenticated_request("vibe_device=unknown"))
            .await
            .expect("unknown credential")
            .status();
        clock.set(1_000 + DEVICE_TTL_MS);
        let expired_status = gateway
            .router()
            .oneshot(authenticated_request(&cookie))
            .await
            .expect("expired credential")
            .status();
        assert_eq!(unknown_status, StatusCode::UNAUTHORIZED);
        assert_eq!(expired_status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn gateway_serves_an_actual_loopback_listener() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let host = address.to_string();
        let origin = format!("http://{host}");
        let mut policy = RemotePolicy::loopback(host.clone(), origin);
        policy.enabled = true;
        let gateway = RemoteGateway::new(
            Database::open_in_memory().expect("database"),
            policy,
            Arc::new(ManualClock::new(1_000)),
        )
        .expect("gateway");
        let server = tokio::spawn(gateway.clone().serve(listener));

        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect listener");
        stream
            .write_all(
                format!("GET /v1/status HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .expect("write request");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .await
            .expect("read response");
        let response = String::from_utf8(response).expect("UTF-8 response");
        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(response.contains("\"scope\":\"loopback\""));

        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn websocket_requires_device_authentication_and_allowed_origin() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let host = address.to_string();
        let origin = format!("http://{host}");
        let mut policy = RemotePolicy::loopback(host.clone(), origin.clone());
        policy.enabled = true;
        let gateway = RemoteGateway::new(
            Database::open_in_memory().expect("database"),
            policy,
            Arc::new(ManualClock::new(1_000)),
        )
        .expect("gateway");
        let cookie = pair_device(&gateway, &host, &origin, "WebSocket phone").await;
        let server = tokio::spawn(gateway.clone().serve(listener));
        let websocket_url = format!("ws://{address}/v1/terminals/terminal-1/stream");

        let unauthorized = connect_async(websocket_request(
            &websocket_url,
            "vibe_device=unknown",
            &origin,
        ))
        .await
        .expect_err("unknown device must fail");
        let WebSocketError::Http(unauthorized) = unauthorized else {
            panic!("expected HTTP authentication rejection");
        };
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let forbidden = connect_async(websocket_request(
            &websocket_url,
            &cookie,
            "https://evil.example",
        ))
        .await
        .expect_err("foreign origin must fail");
        let WebSocketError::Http(forbidden) = forbidden else {
            panic!("expected HTTP origin rejection");
        };
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

        let (mut socket, response) =
            connect_async(websocket_request(&websocket_url, &cookie, &origin))
                .await
                .expect("authenticated WebSocket");
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        let ready = socket
            .next()
            .await
            .expect("ready message")
            .expect("valid ready message");
        let ready: serde_json::Value =
            serde_json::from_str(ready.to_text().expect("ready text")).expect("ready JSON");
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["terminal_id"], "terminal-1");
        socket
            .send(ClientMessage::Text(
                json!({"type":"ping"}).to_string().into(),
            ))
            .await
            .expect("ping");
        let pong = socket
            .next()
            .await
            .expect("pong message")
            .expect("valid pong message");
        assert_eq!(pong.to_text().expect("pong text"), r#"{"type":"pong"}"#);

        {
            let database = lock(&gateway.state.database).expect("database lock");
            let device = DeviceRepository::new(&database)
                .list(1_000)
                .expect("device list")
                .into_iter()
                .next()
                .expect("paired device");
            DeviceRepository::new(&database)
                .revoke(device.device_id, device.revision, 1_001)
                .expect("revoke active socket device");
        }
        socket
            .send(ClientMessage::Text(
                json!({"type":"ping"}).to_string().into(),
            ))
            .await
            .expect("post-revocation ping");
        let after_revoke = tokio::time::timeout(Duration::from_secs(1), socket.next())
            .await
            .expect("revocation closes promptly");
        assert!(!matches!(
            after_revoke,
            Some(Ok(ClientMessage::Text(text))) if text == r#"{"type":"pong"}"#
        ));

        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn websocket_bridges_terminal_output_acknowledgement_and_input() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let host = address.to_string();
        let origin = format!("http://{host}");
        let mut policy = RemotePolicy::loopback(host.clone(), origin.clone());
        policy.enabled = true;
        let generation = HostGeneration::new();
        let calls = Arc::new(Mutex::new(FakeTerminalCalls::default()));
        let source = Arc::new(FakeTerminalSource {
            generation,
            calls: Arc::clone(&calls),
        });
        let gateway = RemoteGateway::new_shared_with_terminal_source(
            Arc::new(Mutex::new(Database::open_in_memory().expect("database"))),
            policy,
            Arc::new(ManualClock::new(1_000)),
            Some(source),
        )
        .expect("gateway");
        let cookie = pair_device(&gateway, &host, &origin, "Terminal phone").await;
        let server = tokio::spawn(gateway.clone().serve(listener));
        let terminal_id = TerminalId::new();
        let websocket_url = format!("ws://{address}/v1/terminals/{terminal_id}/stream");
        let (mut socket, _) = connect_async(websocket_request(&websocket_url, &cookie, &origin))
            .await
            .expect("authenticated terminal WebSocket");

        let ready: RemoteSocketReady = serde_json::from_str(
            socket
                .next()
                .await
                .expect("ready message")
                .expect("valid ready message")
                .to_text()
                .expect("ready text"),
        )
        .expect("ready JSON");
        assert_eq!(ready.terminal_id, terminal_id.to_string());
        assert_eq!(ready.generation, Some(generation));

        let frame: crate::OutputFrame = serde_json::from_str(
            socket
                .next()
                .await
                .expect("output message")
                .expect("valid output message")
                .to_text()
                .expect("output text"),
        )
        .expect("output JSON");
        assert_eq!(frame.generation, generation);
        assert_eq!(frame.from_sequence, 0);
        assert_eq!(frame.to_sequence, 5);
        assert_eq!(frame.text, "hello");

        socket
            .send(ClientMessage::Text(
                serde_json::to_string(&RemoteClientMessage::Ack {
                    generation,
                    sequence: frame.to_sequence,
                })
                .expect("ack JSON")
                .into(),
            ))
            .await
            .expect("send acknowledgement");
        let operation_id = OperationId::new();
        socket
            .send(ClientMessage::Text(
                serde_json::to_string(&RemoteClientMessage::Input {
                    generation,
                    operation_id,
                    input: HostInputKind::Enter,
                })
                .expect("input JSON")
                .into(),
            ))
            .await
            .expect("send input");
        let input_ack: RemoteInputAcknowledgement = serde_json::from_str(
            socket
                .next()
                .await
                .expect("input acknowledgement")
                .expect("valid input acknowledgement")
                .to_text()
                .expect("input acknowledgement text"),
        )
        .expect("input acknowledgement JSON");
        assert_eq!(input_ack.operation_id, operation_id);
        assert_eq!(input_ack.acknowledgement.operation_id, operation_id);
        assert_eq!(
            input_ack.acknowledgement.disposition,
            InputDisposition::Confirmed
        );

        {
            let calls = lock(&calls).expect("terminal calls");
            assert_eq!(calls.connections, vec![(terminal_id, 0)]);
            assert_eq!(calls.acknowledgements, vec![5]);
            assert_eq!(calls.inputs, vec![(operation_id, HostInputKind::Enter)]);
        }

        socket.close(None).await.expect("close client socket");
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn websocket_rejects_stale_input_generation_before_terminal_side_effect() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let host = address.to_string();
        let origin = format!("http://{host}");
        let mut policy = RemotePolicy::loopback(host.clone(), origin.clone());
        policy.enabled = true;
        let calls = Arc::new(Mutex::new(FakeTerminalCalls::default()));
        let source = Arc::new(FakeTerminalSource {
            generation: HostGeneration::new(),
            calls: Arc::clone(&calls),
        });
        let gateway = RemoteGateway::new_shared_with_terminal_source(
            Arc::new(Mutex::new(Database::open_in_memory().expect("database"))),
            policy,
            Arc::new(ManualClock::new(1_000)),
            Some(source),
        )
        .expect("gateway");
        let cookie = pair_device(&gateway, &host, &origin, "Stale phone").await;
        let server = tokio::spawn(gateway.clone().serve(listener));
        let terminal_id = TerminalId::new();
        let websocket_url = format!("ws://{address}/v1/terminals/{terminal_id}/stream");
        let (mut socket, _) = connect_async(websocket_request(&websocket_url, &cookie, &origin))
            .await
            .expect("authenticated terminal WebSocket");
        socket.next().await.expect("ready message").expect("ready");
        socket
            .send(ClientMessage::Text(
                serde_json::to_string(&RemoteClientMessage::Input {
                    generation: HostGeneration::new(),
                    operation_id: OperationId::new(),
                    input: HostInputKind::Text {
                        text: "must-not-send".to_owned(),
                    },
                })
                .expect("stale input JSON")
                .into(),
            ))
            .await
            .expect("send stale input");
        let closed = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                match socket.next().await {
                    Some(Ok(ClientMessage::Text(_))) => {}
                    other => break other,
                }
            }
        })
        .await
        .expect("stale generation closes promptly");
        assert!(!matches!(closed, Some(Ok(ClientMessage::Text(_)))));
        assert!(lock(&calls).expect("terminal calls").inputs.is_empty());

        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn listener_defaults_to_loopback_and_lan_http_keeps_cookie_private() {
        let clock = Arc::new(ManualClock::new(0));
        let policy = RemotePolicy::loopback(HOST, ORIGIN);
        let gateway = RemoteGateway::new(
            Database::open_in_memory().expect("database"),
            policy,
            clock.clone(),
        )
        .expect("loopback gateway");
        assert!(gateway.bind_address(0).ip().is_loopback());

        let mut lan_policy = RemotePolicy::loopback("vibe.local", "http://vibe.local");
        lan_policy.bind_scope = BindScope::LocalNetwork;
        lan_policy.enabled = true;
        lan_policy.plaintext_hosts.insert("vibe.local".to_owned());
        assert!(lan_policy.validate().is_ok());
        let mut unknown = lan_policy.clone();
        unknown.plaintext_hosts.insert("other.local".to_owned());
        assert_eq!(unknown.validate(), Err(GatewayError::InvalidPolicy));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("test listener");
        let lan_gateway = RemoteGateway::new(
            Database::open_in_memory().expect("database"),
            lan_policy,
            clock,
        )
        .expect("LAN gateway policy");
        let code = lan_gateway.issue_pairing_code().expect("pairing code");
        let pair_request = Request::builder()
            .method(Method::POST)
            .uri("/v1/pair")
            .header(header::HOST, "vibe.local")
            .header(header::ORIGIN, "http://vibe.local")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"code": code.expose_secret(), "display_name": "HTTP phone"}).to_string(),
            ))
            .expect("pair request");
        let pair_response = lan_gateway
            .router()
            .oneshot(pair_request)
            .await
            .expect("pair response");
        let cookie = pair_response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .expect("device cookie");
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(!cookie.contains("; Secure"));
        // ADR0385: a plaintext HTTP entry issues a 7-day device credential.
        assert!(cookie.contains("Max-Age=604800"), "{cookie}");
        let body = axum::body::to_bytes(pair_response.into_body(), 4096)
            .await
            .expect("pair body");
        let paired: serde_json::Value = serde_json::from_slice(&body).expect("pair json");
        assert_eq!(paired["expires_at_ms"], json!(PLAINTEXT_DEVICE_TTL_MS));
        let task = tokio::spawn(lan_gateway.serve(listener));
        task.abort();
    }

    #[tokio::test]
    async fn external_alias_requires_matching_origin_and_sets_secure_cookie() {
        let mut policy = RemotePolicy::loopback("127.0.0.1:42831", "http://127.0.0.1:42831");
        policy.enabled = true;
        policy.allowed_hosts.insert("vibe.example.com".to_owned());
        policy
            .allowed_origins
            .insert("https://vibe.example.com".to_owned());
        policy
            .secure_cookie_hosts
            .insert("vibe.example.com".to_owned());
        let gateway = RemoteGateway::new(
            Database::open_in_memory().expect("database"),
            policy,
            Arc::new(ManualClock::new(0)),
        )
        .expect("gateway");
        let code = gateway.issue_pairing_code().expect("code");
        let make_request = |origin: &'static str| {
            Request::builder()
                .method(Method::POST)
                .uri("/v1/pair")
                .header(header::HOST, "vibe.example.com")
                .header(header::ORIGIN, origin)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"code": code.expose_secret(), "display_name": "Phone"}).to_string(),
                ))
                .expect("request")
        };
        let mismatch = gateway
            .router()
            .oneshot(make_request("http://127.0.0.1:42831"))
            .await
            .expect("mismatch");
        assert_eq!(mismatch.status(), StatusCode::FORBIDDEN);
        let paired = gateway
            .router()
            .oneshot(make_request("https://vibe.example.com"))
            .await
            .expect("paired");
        assert_eq!(paired.status(), StatusCode::OK);
        let cookie = paired.headers()[header::SET_COOKIE]
            .to_str()
            .expect("cookie");
        assert!(cookie.contains("; Secure"));
        assert!(cookie.contains("Max-Age=7776000"), "{cookie}");
    }

    /// ADR0385 M10-T114: push is offered and accepted only on HTTPS hosts with a valid subscription.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn push_routes_require_https_device_auth_and_valid_vendor_endpoints() {
        #[derive(Default)]
        struct FakePush(std::sync::Mutex<std::collections::BTreeMap<Uuid, String>>);
        #[async_trait]
        impl RemotePushSource for FakePush {
            fn public_key(&self) -> Option<String> {
                Some("BPUBLIC".into())
            }
            fn subscribed(&self, device_id: Uuid) -> bool {
                self.0.lock().unwrap().contains_key(&device_id)
            }
            async fn subscribe(
                &self,
                device_id: Uuid,
                subscription: crate::push::PushSubscription,
            ) -> Result<(), RemoteConversationError> {
                self.0
                    .lock()
                    .unwrap()
                    .insert(device_id, subscription.endpoint);
                Ok(())
            }
            async fn unsubscribe(&self, device_id: Uuid) -> Result<(), RemoteConversationError> {
                self.0.lock().unwrap().remove(&device_id);
                Ok(())
            }
        }
        let mut policy = RemotePolicy::loopback(HOST, ORIGIN);
        policy.enabled = true;
        policy.allowed_hosts.insert("vibe.example.com".into());
        policy
            .allowed_origins
            .insert("https://vibe.example.com".into());
        policy.secure_cookie_hosts.insert("vibe.example.com".into());
        let mut gateway = RemoteGateway::new(
            Database::open_in_memory().expect("database"),
            policy,
            Arc::new(ManualClock::new(0)),
        )
        .expect("gateway");
        let push = Arc::new(FakePush::default());
        assert!(gateway.set_push_source(push.clone()));
        let send = |host: &'static str,
                    origin: &'static str,
                    method: Method,
                    uri: &'static str,
                    body: String,
                    cookie: String| {
            let router = gateway.router();
            async move {
                let mut builder = Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(header::HOST, host)
                    .header(header::COOKIE, cookie);
                if !body.is_empty() {
                    builder = builder
                        .header(header::ORIGIN, origin)
                        .header(header::CONTENT_TYPE, "application/json");
                }
                let response = router
                    .oneshot(builder.body(Body::from(body)).unwrap())
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default(),
                )
            }
        };
        let secure_cookie = pair_device(
            &gateway,
            "vibe.example.com",
            "https://vibe.example.com",
            "Phone",
        )
        .await;
        let plain_cookie = pair_device(&gateway, HOST, ORIGIN, "Laptop").await;
        let (status, body) = send(
            HOST,
            ORIGIN,
            Method::GET,
            "/v1/push",
            String::new(),
            plain_cookie.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["available"], false);
        let subscription = json!({
            "endpoint": "https://fcm.googleapis.com/fcm/send/abc",
            "keys": {
                "p256dh": "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
                "auth": "BTBZMqHH6r4Tts7J_aSIgg"
            }
        });
        let (status, _) = send(
            HOST,
            ORIGIN,
            Method::POST,
            "/v1/push/subscribe",
            subscription.to_string(),
            plain_cookie,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = send(
            "vibe.example.com",
            "https://vibe.example.com",
            Method::GET,
            "/v1/push",
            String::new(),
            secure_cookie.clone(),
        )
        .await;
        assert_eq!(
            (
                status,
                body["available"].clone(),
                body["public_key"].clone()
            ),
            (StatusCode::OK, json!(true), json!("BPUBLIC"))
        );
        let mut evil = subscription.clone();
        evil["endpoint"] = json!("https://evil.example.com/push");
        let (status, _) = send(
            "vibe.example.com",
            "https://vibe.example.com",
            Method::POST,
            "/v1/push/subscribe",
            evil.to_string(),
            secure_cookie.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(
            "vibe.example.com",
            "https://vibe.example.com",
            Method::POST,
            "/v1/push/subscribe",
            subscription.to_string(),
            secure_cookie.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) = send(
            "vibe.example.com",
            "https://vibe.example.com",
            Method::GET,
            "/v1/push",
            String::new(),
            secure_cookie.clone(),
        )
        .await;
        assert_eq!(body["subscribed"], true);
        let (status, _) = send(
            "vibe.example.com",
            "https://vibe.example.com",
            Method::POST,
            "/v1/push/unsubscribe",
            "{}".into(),
            secure_cookie.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(push.0.lock().unwrap().is_empty());
        let (status, _) = send(
            "vibe.example.com",
            "https://vibe.example.com",
            Method::GET,
            "/v1/push",
            String::new(),
            "vibe_device=unknown".into(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}
