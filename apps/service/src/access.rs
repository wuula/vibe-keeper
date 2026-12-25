//! Remote gateway composition and access lifecycle.
use super::{
    AccessBindScope, AccessConfigureRequest, AccessConfigureResult, AccessDeviceState,
    AccessDeviceSummary, AccessDevicesResult, AccessPairResult, AccessPairStatusRequest,
    AccessPairStatusResult, AccessRevokeRequest, AccessRevokeResult, AccessStatusResult, ApiError,
    Arc, BeginOperation, BeginResult, ConversationListResult, ConversationReadRequest,
    ConversationReadResult, ConversationSendRequest, ConversationSendResult, CredentialStore,
    Database, DeviceRepository, DeviceState, Duration, ErrorCode, Hello, HostInputRequest,
    HostProcessClient, InputDisposition, LocalEndpoint, LocalTransport, Method, Mutex,
    ProcessIdentity, ReceiptRepository, ReceiptResolution, ReceiptState, RemoteAccessRepository,
    RemoteAccessSettings, RemoteBindScope, RemoteConversationError, RemoteConversationSource,
    RemoteGateway, RemotePolicy, RemoteTerminalError, RemoteTerminalSession, RemoteTerminalSource,
    Request, RequestDigest, Response, ServiceError, ServiceState, StorageError, SystemClock,
    TerminalHostClientError, TerminalHostIdentity, TerminalInputRequest, TerminalInputResult,
    TerminalRepository, TerminalState, Value, Weak, access_scope, decode_params, decode_receipt,
    host_authentication_key, internal_error, invalid_request, lan, platform_api_error,
    require_business_client, require_empty_params, serialize_result, storage_api_error,
    unix_time_millis, web_assets,
};

#[derive(Default)]
pub(super) struct RemoteRuntime {
    pub(super) gateway: Option<RemoteGateway>,
    // Retains only shared authentication state across a failed base listener replacement.
    shared_gateway: Option<RemoteGateway>,
    pub(super) task: Option<tokio::task::JoinHandle<()>>,
    pub(super) proxy_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) proxy_gateway: Option<RemoteGateway>,
    pub(super) tailscale_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) tailscale_status: Arc<Mutex<super::tailscale::Status>>,
    pub(super) tailscale_configuration: Option<super::tailscale::Configuration>,
    pub(super) proxy_address: Option<std::net::SocketAddr>,
    pub(super) address: Option<std::net::SocketAddr>,
    pub(super) certificate: Option<vibe_protocol::AccessCertificate>,
    pub(super) error: Option<ApiError>,
    /// ADR0385 outbound Cloudflare relay route (a branch of the primary gateway).
    pub(super) relay: super::relay::RelayRuntime,
}

impl Drop for RemoteRuntime {
    fn drop(&mut self) {
        if let Some(gateway) = self.gateway.take() {
            gateway.shutdown();
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if let Some(task) = self.proxy_task.take() {
            task.abort();
        }
        if let Some(gateway) = self.proxy_gateway.take() {
            gateway.shutdown();
        }
        if let Some(task) = self.tailscale_task.take() {
            task.abort();
        }
    }
}

impl RemoteRuntime {
    pub(super) async fn clear_tailscale(&mut self) {
        if let Some(task) = self.tailscale_task.take() {
            task.abort();
            let _ = task.await;
        }
        self.tailscale_status = Arc::new(Mutex::new(super::tailscale::Status::default()));
        self.tailscale_configuration = None;
    }

    async fn clear(&mut self) {
        self.clear_tailscale().await;
        self.clear_base().await;
        self.shared_gateway = None;
    }

    async fn clear_base(&mut self) {
        if let Some(gateway) = self.gateway.take() {
            gateway.shutdown();
        }
        if let Some(gateway) = self.proxy_gateway.take() {
            gateway.shutdown();
        }
        for task in [&mut self.task, &mut self.proxy_task] {
            if let Some(task) = task.take() {
                task.abort();
                let _ = task.await;
            }
        }
        self.relay.clear().await;
        self.address = None;
        self.proxy_address = None;
        self.certificate = None;
        self.error = None;
    }
}

pub(super) struct ServiceRemoteTerminalSource {
    pub(super) input_gates: Arc<super::codex_owner::OwnerOperations>,
    pub(super) database: Arc<Mutex<Database>>,
    pub(super) transport: Arc<dyn LocalTransport>,
    pub(super) credentials: Arc<dyn CredentialStore>,
}

/// Serves paired browsers from the same in-process session logic the Desktop RPC uses.
///
/// The weak reference keeps the gateway from extending the Service lifetime; an upgraded
/// Service still owns native tool access, `SQLite` writes, and operation receipts.
pub(super) struct ServiceRemoteConversationSource {
    pub(super) state: Weak<ServiceState>,
}

impl ServiceRemoteConversationSource {
    fn state(&self) -> Result<Arc<ServiceState>, RemoteConversationError> {
        self.state
            .upgrade()
            .ok_or(RemoteConversationError::Unavailable)
    }
}

/// ADR0491: `~` and `~/…` name the current user's home; other paths arrive absolute.
fn remote_file_path(path: &str) -> Option<std::path::PathBuf> {
    let Some(rest) = path.strip_prefix('~') else {
        return Some(std::path::PathBuf::from(path));
    };
    let home = std::env::home_dir().filter(|home| home.is_absolute())?;
    match rest.strip_prefix(['/', '\\']) {
        Some(rest) => Some(home.join(rest)),
        None if rest.is_empty() => Some(home),
        None => None,
    }
}

pub(super) fn remote_conversation_error(error: &ApiError) -> RemoteConversationError {
    match error.code {
        ErrorCode::Unauthorized | ErrorCode::Forbidden => RemoteConversationError::Unauthorized,
        ErrorCode::CapabilityUnavailable => RemoteConversationError::Unsupported,
        ErrorCode::NotFound => RemoteConversationError::NotFound,
        ErrorCode::StaleTarget => RemoteConversationError::StaleRequest,
        ErrorCode::InvalidRequest => RemoteConversationError::InvalidRequest,
        ErrorCode::OutcomeUnknown => RemoteConversationError::OutcomeUnknown,
        _ => RemoteConversationError::Unavailable,
    }
}

#[async_trait::async_trait]
impl RemoteConversationSource for ServiceRemoteConversationSource {
    fn events(&self) -> Result<Arc<vibe_remote::RemoteEventJournal>, RemoteConversationError> {
        Ok(Arc::clone(&self.state()?.remote_events))
    }

    fn supports_images(&self) -> bool {
        true
    }
    async fn send_images(
        &self,
        device: uuid::Uuid,
        session: vibe_protocol::ToolSessionId,
        request: vibe_remote::RemoteImageMessageRequest,
    ) -> Result<ConversationSendResult, RemoteConversationError> {
        self.state()?
            .send_image_message(session, request, device)
            .await
            .map_err(|e| remote_conversation_error(&e))
    }
    async fn read_file(
        &self,
        path: String,
    ) -> Result<vibe_remote::RemoteFileView, RemoteConversationError> {
        // ADR0491: no thumbnails or prefetch, so two concurrent reads cover one phone.
        static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        self.state()?;
        let path = remote_file_path(&path).ok_or(RemoteConversationError::InvalidRequest)?;
        let _permit = READS
            .acquire()
            .await
            .map_err(|_| RemoteConversationError::Unavailable)?;
        tokio::task::spawn_blocking(move || crate::workspace::read_remote_file(&path))
            .await
            .map_err(|_| RemoteConversationError::Unavailable)
    }
    async fn locate_file(
        &self,
        candidates: Vec<String>,
    ) -> Result<Option<String>, RemoteConversationError> {
        self.state()?;
        tokio::task::spawn_blocking(move || {
            crate::workspace::locate_remote_file(candidates.iter().filter_map(|candidate| {
                remote_file_path(candidate).map(|path| (candidate.as_str(), path))
            }))
        })
        .await
        .map_err(|_| RemoteConversationError::Unavailable)
    }
    async fn read_media(
        &self,
        path: String,
        offset: u64,
        length: u64,
    ) -> Result<vibe_remote::RemoteMediaBytes, RemoteConversationError> {
        // ADR0504: a playing video asks for a few ranges at once; at most 4 MiB each.
        static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
        self.state()?;
        let path = remote_file_path(&path).ok_or(RemoteConversationError::InvalidRequest)?;
        let _permit = READS
            .acquire()
            .await
            .map_err(|_| RemoteConversationError::Unavailable)?;
        tokio::task::spawn_blocking(move || {
            crate::workspace::read_remote_media(&path, offset, length)
        })
        .await
        .map_err(|_| RemoteConversationError::Unavailable)?
        .ok_or(RemoteConversationError::NotFound)
    }
    async fn history(
        &self,
        session_id: vibe_protocol::ToolSessionId,
        before: Option<String>,
    ) -> Result<vibe_protocol::ConversationHistoryPage, RemoteConversationError> {
        self.state()?
            .conversation_history_page(session_id, before)
            .await
            .map_err(|e| remote_conversation_error(&e))
    }
    async fn projects(
        &self,
        device_id: uuid::Uuid,
    ) -> Result<vibe_protocol::ProjectListResult, RemoteConversationError> {
        self.state()?
            .list_projects(Some(device_id))
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn open_terminal(
        &self,
        device_id: uuid::Uuid,
        request: vibe_protocol::ConversationOpenTerminalRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        self.state()?
            .open_directory_terminal(request, device_id)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn launch(
        &self,
        device_id: uuid::Uuid,
        request: vibe_protocol::ConversationLaunchRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        self.state()?
            .launch_conversation(request, device_id)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn launch_status(
        &self,
        device_id: uuid::Uuid,
        operation_id: vibe_protocol::OperationId,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        self.state()?
            .launch_status(operation_id, device_id)
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn past_sessions(
        &self,
        query: vibe_remote::RemotePastSessionQuery,
    ) -> Result<vibe_remote::RemotePastSessionList, RemoteConversationError> {
        self.state()?
            .past_sessions(query)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn read_past_session(
        &self,
        session_id: vibe_protocol::ToolSessionId,
    ) -> Result<vibe_remote::RemotePastSessionRead, RemoteConversationError> {
        self.state()?
            .read_past_session(session_id)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn resume_past_session(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
        request: vibe_remote::RemotePastSessionResumeRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        self.state()?
            .resume_past_session(session_id, request.operation_id, device_id)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn branch_session(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
        request: vibe_remote::RemoteSessionBranchRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        self.state()?
            .branch_conversation(
                session_id,
                request.message_id,
                request.operation_id,
                device_id,
            )
            .await
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn model_configs(
        &self,
    ) -> Result<vibe_protocol::ModelConfigList, RemoteConversationError> {
        self.state()?
            .list_model_configs()
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn preview_model_config(
        &self,
        request: vibe_protocol::ModelConfigPreviewRequest,
    ) -> Result<vibe_protocol::ModelConfigContent, RemoteConversationError> {
        self.state()?;
        crate::model_configs::preview(&request).map_err(|error| remote_conversation_error(&error))
    }
    async fn read_model_config(
        &self,
        config_id: uuid::Uuid,
    ) -> Result<vibe_protocol::ModelConfigDetail, RemoteConversationError> {
        self.state()?
            .read_model_config(config_id)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn save_model_config(
        &self,
        request: vibe_protocol::ModelConfigSaveRequest,
    ) -> Result<vibe_protocol::ModelConfigDetail, RemoteConversationError> {
        self.state()?
            .save_model_config(request)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn remove_model_config(
        &self,
        config_id: uuid::Uuid,
        request: vibe_remote::RemoteModelConfigTarget,
    ) -> Result<vibe_protocol::ModelConfigList, RemoteConversationError> {
        self.state()?
            .remove_model_config(vibe_protocol::ModelConfigRemoveRequest {
                config_id,
                expected_revision: request.expected_revision,
            })
            .await
            .map_err(|error| remote_conversation_error(&error))
    }
    async fn diagnose_model_config(
        &self,
        config_id: uuid::Uuid,
        request: vibe_remote::RemoteModelConfigTarget,
    ) -> Result<vibe_protocol::ModelConfigDiagnosticResult, RemoteConversationError> {
        self.state()?
            .diagnose_model_config(vibe_protocol::ModelConfigDiagnosticRequest {
                config_id,
                expected_revision: request.expected_revision,
                network: vibe_protocol::DiagnosticNetwork::Direct {},
            })
            .await
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn stop(
        &self,
        device_id: uuid::Uuid,
        request: vibe_protocol::ConversationStopRequest,
    ) -> Result<vibe_protocol::ConversationStopResult, RemoteConversationError> {
        self.state()?
            .stop_conversation_owned(request, Some(device_id))
            .await
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn switch_to_built_in(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
        request: vibe_remote::RemoteSessionSwitchRequest,
    ) -> Result<vibe_protocol::ConversationLaunchStatus, RemoteConversationError> {
        self.state()?
            .switch_conversation_to_built_in(session_id, request, device_id)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn configure_guard(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
        request: vibe_remote::RemoteSessionGuardRequest,
    ) -> Result<vibe_remote::RemoteSessionGuardResult, RemoteConversationError> {
        self.state()?
            .configure_remote_guard(session_id, request, device_id)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn compact(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
        request: vibe_remote::RemoteSessionCompactRequest,
    ) -> Result<vibe_remote::RemoteSessionCompactResult, RemoteConversationError> {
        self.state()?
            .compact_conversation(session_id, request.operation_id, device_id)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn compact_status(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
        operation_id: vibe_protocol::OperationId,
    ) -> Result<vibe_remote::RemoteSessionCompactResult, RemoteConversationError> {
        self.state()?
            .compact_status(&session_id, operation_id, device_id)
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn close_session(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
        request: vibe_remote::RemoteSessionCloseRequest,
    ) -> Result<vibe_remote::RemoteSessionCloseResult, RemoteConversationError> {
        self.state()?
            .close_remote_session(session_id, request, device_id)
            .await
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn pending(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
    ) -> Result<vibe_protocol::InteractionSnapshot, RemoteConversationError> {
        let state = self.state()?;
        let snapshot = state
            .pending_interactions(session_id.clone())
            .await
            .map_err(|e| remote_conversation_error(&e))?;
        state
            .note_interaction_view(&session_id, device_id)
            .await
            .map_err(|e| remote_conversation_error(&e))?;
        Ok(snapshot)
    }

    async fn respond(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
        request: vibe_protocol::InteractionRespondRequest,
    ) -> Result<vibe_protocol::InteractionRespondResult, RemoteConversationError> {
        self.state()?
            .respond_interaction(session_id, device_id, request)
            .await
            .map_err(|e| remote_conversation_error(&e))
    }
    async fn list(&self) -> Result<ConversationListResult, RemoteConversationError> {
        let state = self.state()?;
        let mut result = state
            .list_conversations()
            .await
            .map_err(|error| remote_conversation_error(&error))?;
        super::conversations::retain_client_listed_conversations(&mut result);
        if let Ok(unstarted) = state.unstarted_built_in_agy_conversations().await {
            result.conversations.extend(unstarted);
        }
        result
            .conversations
            .retain(|c| !result.hidden_session_ids.contains(&c.session_id));
        Ok(result)
    }

    async fn read(
        &self,
        session_id: vibe_protocol::ToolSessionId,
    ) -> Result<ConversationReadResult, RemoteConversationError> {
        let state = self.state()?;
        match state
            .read_conversation(ConversationReadRequest {
                session_id: session_id.clone(),
            })
            .await
        {
            Ok(result) => Ok(result),
            Err(error) if error.code == vibe_protocol::ErrorCode::NotFound => {
                if let Some(unstarted) = state
                    .read_unstarted_built_in_agy(&session_id)
                    .await
                    .map_err(|err| remote_conversation_error(&err))?
                {
                    return Ok(unstarted);
                }
                Err(remote_conversation_error(&error))
            }
            Err(error) => Err(remote_conversation_error(&error)),
        }
    }

    async fn send(
        &self,
        device_id: uuid::Uuid,
        request: ConversationSendRequest,
    ) -> Result<ConversationSendResult, RemoteConversationError> {
        self.state()?
            .send_conversation_owned(request, Some(device_id))
            .await
            .map_err(|error| remote_conversation_error(&error))
    }

    async fn send_status(
        &self,
        device_id: uuid::Uuid,
        session_id: vibe_protocol::ToolSessionId,
        operation_id: vibe_protocol::OperationId,
    ) -> Result<vibe_protocol::ConversationSendStatus, RemoteConversationError> {
        use vibe_protocol::{ConversationSendState as State, ConversationSendStatus};
        let state = self.state()?;
        let database = state
            .database
            .lock()
            .map_err(|_| RemoteConversationError::Unavailable)?;
        let now = i64::try_from(
            super::unix_time_millis().map_err(|_| RemoteConversationError::Unavailable)?,
        )
        .map_err(|_| RemoteConversationError::Unavailable)?;
        let receipt = vibe_storage::ReceiptRepository::new(&database)
            .remote_send(operation_id, device_id, session_id.as_str(), now)
            .map_err(|_| RemoteConversationError::Unavailable)?;
        let mut result = ConversationSendStatus {
            operation_id,
            state: State::NotFound,
            native_action_id: None,
            session_id: None,
        };
        if let Some(receipt) = receipt {
            result.state = match receipt.state {
                vibe_storage::ReceiptState::Pending => State::Pending,
                vibe_storage::ReceiptState::Failed => State::Failed,
                vibe_storage::ReceiptState::OutcomeUnknown => State::OutcomeUnknown,
                vibe_storage::ReceiptState::Succeeded => {
                    let confirmed: ConversationSendResult = serde_json::from_value(
                        receipt.result.ok_or(RemoteConversationError::Unavailable)?,
                    )
                    .map_err(|_| RemoteConversationError::Unavailable)?;
                    if !confirmed.accepted || confirmed.native_action_id.is_empty() {
                        return Err(RemoteConversationError::Unavailable);
                    }
                    result.native_action_id = Some(confirmed.native_action_id);
                    result.session_id = confirmed.session_id;
                    State::Succeeded
                }
            };
        }
        Ok(result)
    }
}

pub(super) struct ServiceRemoteTerminalSession {
    pub(super) input_gates: Arc<super::codex_owner::OwnerOperations>,
    pub(super) database: Arc<Mutex<Database>>,
    pub(super) transport: Arc<dyn LocalTransport>,
    pub(super) credentials: Arc<dyn CredentialStore>,
    pub(super) host: TerminalHostIdentity,
    pub(super) client: HostProcessClient,
    pub(super) terminal_id: vibe_protocol::TerminalId,
    pub(super) generation: vibe_protocol::HostGeneration,
}

const REMOTE_HOST_RETRY_ATTEMPTS: usize = 6;
const REMOTE_HOST_RETRY_DELAY: Duration = Duration::from_millis(50);

pub(super) fn retryable_remote_host_error(error: &TerminalHostClientError) -> bool {
    match error {
        TerminalHostClientError::Timeout => true,
        TerminalHostClientError::Platform(error) => error.retryable,
        TerminalHostClientError::Remote(error) => error.retryable,
        _ => false,
    }
}

pub(super) async fn connect_remote_host(
    transport: &dyn LocalTransport,
    credentials: &dyn CredentialStore,
    host: &TerminalHostIdentity,
    from_sequence: u64,
) -> Result<HostProcessClient, RemoteTerminalError> {
    let key = host_authentication_key(host.host_generation)
        .map_err(|_| RemoteTerminalError::Unavailable)?;
    for attempt in 0..REMOTE_HOST_RETRY_ATTEMPTS {
        let authentication = match credentials.load(&key).await {
            Ok(authentication) => authentication,
            Err(error) if error.retryable && attempt + 1 < REMOTE_HOST_RETRY_ATTEMPTS => {
                tokio::time::sleep(REMOTE_HOST_RETRY_DELAY).await;
                continue;
            }
            Err(_) => return Err(RemoteTerminalError::Unavailable),
        };
        match HostProcessClient::reconnect(transport, host.clone(), &authentication, from_sequence)
            .await
        {
            Ok(client) => return Ok(client),
            Err(error)
                if retryable_remote_host_error(&error)
                    && attempt + 1 < REMOTE_HOST_RETRY_ATTEMPTS =>
            {
                tokio::time::sleep(REMOTE_HOST_RETRY_DELAY).await;
            }
            Err(error) => return Err(remote_host_error(error)),
        }
    }
    Err(RemoteTerminalError::Unavailable)
}

#[async_trait::async_trait]
impl RemoteTerminalSource for ServiceRemoteTerminalSource {
    async fn connect(
        &self,
        terminal_id: vibe_protocol::TerminalId,
        from_sequence: u64,
    ) -> Result<Box<dyn RemoteTerminalSession>, RemoteTerminalError> {
        let record = {
            let database = self
                .database
                .lock()
                .map_err(|_| RemoteTerminalError::Unavailable)?;
            TerminalRepository::new(&database)
                .get(terminal_id)
                .map_err(remote_storage_error)?
        };
        if record.state != TerminalState::Running {
            return Err(RemoteTerminalError::StaleTarget);
        }
        let process = ProcessIdentity {
            process_id: record.process_id.ok_or(RemoteTerminalError::StaleTarget)?,
            started_at: record
                .process_started_at
                .ok_or(RemoteTerminalError::StaleTarget)?,
        };
        let endpoint =
            LocalEndpoint::parse(record.endpoint).map_err(|_| RemoteTerminalError::Unavailable)?;
        let host = TerminalHostIdentity {
            terminal_id,
            host_generation: record.host_generation,
            process,
            endpoint,
        };
        let client = connect_remote_host(
            self.transport.as_ref(),
            self.credentials.as_ref(),
            &host,
            from_sequence,
        )
        .await?;
        Ok(Box::new(ServiceRemoteTerminalSession {
            input_gates: Arc::clone(&self.input_gates),
            database: Arc::clone(&self.database),
            transport: Arc::clone(&self.transport),
            credentials: Arc::clone(&self.credentials),
            host,
            client,
            terminal_id,
            generation: record.host_generation,
        }))
    }
}

impl ServiceRemoteTerminalSession {
    fn confirmed_output_sequence(&self) -> Result<u64, RemoteTerminalError> {
        let database = self
            .database
            .lock()
            .map_err(|_| RemoteTerminalError::Unavailable)?;
        let record = TerminalRepository::new(&database)
            .get(self.terminal_id)
            .map_err(remote_storage_error)?;
        if record.host_generation != self.generation || record.state != TerminalState::Running {
            return Err(RemoteTerminalError::StaleTarget);
        }
        Ok(record.output_sequence)
    }

    async fn reconnect(&mut self, from_sequence: u64) -> Result<(), RemoteTerminalError> {
        self.client = connect_remote_host(
            self.transport.as_ref(),
            self.credentials.as_ref(),
            &self.host,
            from_sequence,
        )
        .await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl RemoteTerminalSession for ServiceRemoteTerminalSession {
    fn generation(&self) -> vibe_protocol::HostGeneration {
        self.generation
    }

    async fn read_output(
        &mut self,
        max_bytes: u32,
    ) -> Result<vibe_protocol::HostOutputChunk, RemoteTerminalError> {
        for attempt in 0..REMOTE_HOST_RETRY_ATTEMPTS {
            match self.client.read_output(max_bytes, 0).await {
                Ok(output) => return Ok(output),
                Err(error)
                    if retryable_remote_host_error(&error)
                        && attempt + 1 < REMOTE_HOST_RETRY_ATTEMPTS =>
                {
                    let from_sequence = self.confirmed_output_sequence()?;
                    self.reconnect(from_sequence).await?;
                }
                Err(error) => return Err(remote_host_error(error)),
            }
        }
        Err(RemoteTerminalError::Unavailable)
    }

    async fn acknowledge(&mut self, sequence: u64) -> Result<(), RemoteTerminalError> {
        for attempt in 0..REMOTE_HOST_RETRY_ATTEMPTS {
            match self.client.acknowledge(sequence).await {
                Ok(_) => break,
                Err(error)
                    if retryable_remote_host_error(&error)
                        && attempt + 1 < REMOTE_HOST_RETRY_ATTEMPTS =>
                {
                    let from_sequence = self.confirmed_output_sequence()?;
                    self.reconnect(from_sequence).await?;
                }
                Err(error) => return Err(remote_host_error(error)),
            }
        }
        let database = self
            .database
            .lock()
            .map_err(|_| RemoteTerminalError::Unavailable)?;
        TerminalRepository::new(&database)
            .merge_output_acknowledgement(self.terminal_id, self.generation, sequence)
            .map_err(remote_storage_error)
    }

    #[allow(clippy::too_many_lines)]
    async fn input(
        &mut self,
        operation_id: vibe_protocol::OperationId,
        input: vibe_protocol::HostInputKind,
    ) -> Result<vibe_protocol::HostInputAck, RemoteTerminalError> {
        let _input = self
            .input_gates
            .lock(self.terminal_id, self.generation)
            .await;
        let request = TerminalInputRequest {
            terminal_id: self.terminal_id,
            host_generation: self.generation,
            operation_id,
            input,
        };
        let payload = serde_json::to_vec(&request).map_err(|_| RemoteTerminalError::Unavailable)?;
        let now = i64::try_from(unix_time_millis().map_err(|_| RemoteTerminalError::Unavailable)?)
            .map_err(|_| RemoteTerminalError::Unavailable)?;
        let record = {
            let database = self
                .database
                .lock()
                .map_err(|_| RemoteTerminalError::Unavailable)?;
            let terminal = TerminalRepository::new(&database)
                .get(self.terminal_id)
                .map_err(remote_storage_error)?;
            if terminal.host_generation != self.generation
                || terminal.state != TerminalState::Running
            {
                return Err(RemoteTerminalError::StaleTarget);
            }
            let receipts = ReceiptRepository::new(&database);
            let expires_at_ms = match receipts.get(operation_id) {
                Ok(receipt) => receipt.expires_at_ms,
                Err(StorageError::NotFound) => now.saturating_add(7 * 24 * 60 * 60 * 1000),
                Err(error) => return Err(remote_storage_error(error)),
            };
            match receipts
                .begin(&BeginOperation {
                    operation_id,
                    method: Method::parse("terminal.input")
                        .map_err(|_| RemoteTerminalError::Unavailable)?,
                    target_id: self.terminal_id.to_string(),
                    target_generation: Some(self.generation),
                    request_digest: RequestDigest::sha256(&payload),
                    expires_at_ms,
                })
                .map_err(remote_storage_error)?
            {
                BeginResult::Acquired(_) => terminal,
                BeginResult::Replay(receipt) => {
                    return remote_input_receipt(receipt);
                }
            }
        };
        let Ok(acknowledgement) = self
            .client
            .submit_input(HostInputRequest {
                operation_id,
                sequence: record.input_sequence,
                input: request.input,
            })
            .await
        else {
            resolve_remote_receipt(
                &self.database,
                operation_id,
                &ReceiptResolution::OutcomeUnknown,
            )?;
            return Err(RemoteTerminalError::OutcomeUnknown);
        };
        if acknowledgement.disposition == InputDisposition::OutcomeUnknown {
            resolve_remote_receipt(
                &self.database,
                operation_id,
                &ReceiptResolution::OutcomeUnknown,
            )?;
            return Err(RemoteTerminalError::OutcomeUnknown);
        }
        {
            let database = self
                .database
                .lock()
                .map_err(|_| RemoteTerminalError::OutcomeUnknown)?;
            if TerminalRepository::new(&database)
                .advance_input_sequence(self.terminal_id, self.generation, record.input_sequence)
                .is_err()
            {
                drop(database);
                resolve_remote_receipt(
                    &self.database,
                    operation_id,
                    &ReceiptResolution::OutcomeUnknown,
                )?;
                return Err(RemoteTerminalError::OutcomeUnknown);
            }
        }
        let value = serde_json::to_value(TerminalInputResult {
            acknowledgement: acknowledgement.clone(),
        })
        .map_err(|_| RemoteTerminalError::OutcomeUnknown)?;
        resolve_remote_receipt(
            &self.database,
            operation_id,
            &ReceiptResolution::Succeeded(value),
        )?;
        Ok(acknowledgement)
    }
}

#[allow(clippy::too_many_lines)]
impl ServiceState {
    /// ADR0554: toggles auto-continue guard for a paired phone using the computer's saved
    /// retry settings and per-session continuation phrase.
    pub(super) async fn configure_remote_guard(
        &self,
        session_id: vibe_protocol::ToolSessionId,
        request: vibe_remote::RemoteSessionGuardRequest,
        device_id: uuid::Uuid,
    ) -> Result<vibe_remote::RemoteSessionGuardResult, ApiError> {
        self.check_interaction_device(device_id)?;
        let preferences = self.workspace_preferences()?;
        let existing_policy = self
            .guard_record(&session_id)
            .ok()
            .and_then(|record| Self::guard_summary(&record).ok())
            .and_then(|summary| summary.retry_policy);
        let continuation = preferences
            .guard_continuations
            .get(session_id.as_str())
            .cloned()
            .or_else(|| request.enabled.then(|| "继续".to_owned()));
        let configured = self
            .configure_guard(vibe_protocol::GuardConfigureRequest {
                operation_id: request.operation_id,
                session_id,
                enabled: request.enabled,
                managed_terminal: None,
                continuation,
                retry_delay_ms: preferences.retry_delay_ms,
                max_attempts: preferences.max_attempts,
                retry_policy: existing_policy,
            })
            .await?;
        self.discovery_reads.invalidate();
        Ok(vibe_remote::RemoteSessionGuardResult {
            enabled: configured.guard.is_some_and(|guard| guard.enabled),
        })
    }

    /// ADR0554: ends a verified running built-in terminal owning `session_id`, or closes /
    /// terminates a verified external session without guessing targets.
    pub(super) async fn close_remote_session(
        &self,
        session_id: vibe_protocol::ToolSessionId,
        request: vibe_remote::RemoteSessionCloseRequest,
        device_id: uuid::Uuid,
    ) -> Result<vibe_remote::RemoteSessionCloseResult, ApiError> {
        self.check_interaction_device(device_id)?;
        let embedded_target = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let workspaces = vibe_storage::WorkspaceRepository::new(&database)
                .list()
                .map_err(super::storage_api_error)?;
            let terminals = vibe_storage::TerminalRepository::new(&database);
            let unstarted_agy_tid = self
                .agy_native_id(&session_id)
                .ok()
                .map(|(_, id)| vibe_protocol::TerminalId::from_uuid(id));
            workspaces.into_iter().find_map(|record| {
                let matches = record.active_session_id.as_ref() == Some(&session_id)
                    || (record.active_session_id.is_none()
                        && record.linked_session_id.as_ref() == Some(&session_id))
                    || (record.active_session_id.is_none()
                        && unstarted_agy_tid == Some(record.terminal_id));
                if !matches {
                    return None;
                }
                let terminal = terminals.get(record.terminal_id).ok()?;
                if terminal.state == vibe_storage::TerminalState::Ended
                    || terminal.host_generation != record.host_generation
                {
                    return None;
                }
                Some((terminal.terminal_id, terminal.host_generation))
            })
        };
        if let Some((terminal_id, host_generation)) = embedded_target {
            let guard_operation = self.guard_operations.lock().await;
            self.disable_guard_locked(&session_id)?;
            self.disable_session_automations_locked(&session_id).await?;
            drop(guard_operation);
            let ended = self
                .end_terminal(vibe_protocol::TerminalEndRequest {
                    operation_id: request.operation_id,
                    terminal_id,
                    host_generation,
                })
                .await?;
            self.discovery_reads.invalidate();
            return Ok(vibe_remote::RemoteSessionCloseResult {
                accepted: ended.accepted,
            });
        }
        let accepted = if super::session_tool(&session_id)? == vibe_protocol::ToolKind::Codex {
            self.close_conversation(vibe_protocol::ConversationCloseRequest {
                session_id,
                operation_id: request.operation_id,
            })
            .await?
            .accepted
        } else {
            let process = self.conversation_process(session_id.clone()).await?;
            self.terminate_conversation(vibe_protocol::ConversationTerminateRequest {
                session_id,
                operation_id: request.operation_id,
                expected_process: vibe_protocol::ConversationProcessIdentity {
                    process_id: process.process_id,
                    started_at: process.started_at.to_string(),
                },
            })
            .await?
            .accepted
        };
        self.discovery_reads.invalidate();
        Ok(vibe_remote::RemoteSessionCloseResult { accepted })
    }
}

#[allow(clippy::too_many_lines)]
pub(super) async fn dispatch_access(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_business_client(peer, "manage remote access") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "access.network" => require_empty_params(request)
            .and_then(|()| {
                vibe_platform::local_network_addresses()
                    .map(|addresses| vibe_protocol::AccessNetworkResult {
                        addresses: addresses.into_iter().map(|ip| ip.to_string()).collect(),
                    })
                    .map_err(platform_api_error)
            })
            .and_then(serialize_result),
        "access.lan.configure" => {
            match decode_params::<vibe_protocol::AccessLanConfigureRequest>(request) {
                Ok(params) => state.configure_lan(params).await.and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "access.external.configure" => {
            match decode_params::<vibe_protocol::AccessExternalConfigureRequest>(request) {
                Ok(params) => state
                    .configure_external(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "access.tailscale.configure" => {
            match decode_params::<vibe_protocol::AccessTailscaleConfigureRequest>(request) {
                Ok(params) => state
                    .configure_tailscale(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "access.relay.deploy" => {
            match decode_params::<vibe_protocol::AccessRelayDeployRequest>(request) {
                Ok(params) => state.deploy_relay(params).await.and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "access.push.notify" => {
            match decode_params::<vibe_protocol::AccessPushNotifyRequest>(request) {
                Ok(params) => state.notify_push(params).await.and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "access.relay.configure" => {
            match decode_params::<vibe_protocol::AccessRelayConfigureRequest>(request) {
                Ok(params) => state
                    .configure_relay(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "access.status" => match require_empty_params(request) {
            Ok(()) => state.access_status().await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "access.configure" => match decode_params::<AccessConfigureRequest>(request) {
            Ok(params) => state
                .configure_access(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "access.pair" => match require_empty_params(request) {
            Ok(()) => state
                .issue_access_pairing()
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "access.pair.status" => match decode_params::<AccessPairStatusRequest>(request) {
            Ok(params) => state
                .access_pair_status(params.pairing_id)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "access.devices" => match require_empty_params(request) {
            Ok(()) => state.list_access_devices().and_then(serialize_result),
            Err(error) => Err(error),
        },
        "access.revoke" => match decode_params::<AccessRevokeRequest>(request) {
            Ok(params) => state
                .revoke_access_device(params)
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        _ => Err(invalid_request("unknown RPC method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

impl ServiceState {
    pub(super) async fn start_remote_listener(
        &self,
        settings: RemoteAccessSettings,
    ) -> Result<(), ServiceError> {
        if *self.remote_shutdown.borrow() {
            return Err(ServiceError::RemoteConfiguration);
        }
        let ip = if settings.bind_scope == RemoteBindScope::LocalNetwork {
            let ip = {
                let database = self
                    .database
                    .lock()
                    .map_err(|_| ServiceError::RemoteConfiguration)?;
                RemoteAccessRepository::new(&database)
                    .lan_address()?
                    .ok_or(ServiceError::RemoteConfiguration)?
            };
            if !vibe_platform::local_network_addresses()?.contains(&ip) {
                return Err(ServiceError::RemoteConfiguration);
            }
            ip
        } else {
            std::net::Ipv4Addr::LOCALHOST
        };
        self.bind_remote_listener(settings.port, ip).await
    }

    pub(super) async fn refresh_remote_routes(&self) -> Result<(), ServiceError> {
        let (settings, external, tailscale, relay, lan_http_confirmed) = {
            let database = self
                .database
                .lock()
                .map_err(|_| ServiceError::RemoteConfiguration)?;
            let repository = RemoteAccessRepository::new(&database);
            (
                repository.get()?,
                repository.active_external_origin()?,
                repository.tailscale_enabled()?,
                repository.relay()?.enabled,
                repository.lan_http_confirmed()?,
            )
        };
        if settings.enabled
            && settings.bind_scope == RemoteBindScope::LocalNetwork
            && !lan_http_confirmed
        {
            if external.is_some() || tailscale || relay {
                self.start_remote_listener(RemoteAccessSettings {
                    enabled: true,
                    bind_scope: RemoteBindScope::Loopback,
                    port: 0,
                    ..settings
                })
                .await?;
            } else {
                self.stop_remote_listener().await;
            }
            self.remote.lock().await.error = Some(lan::unavailable());
            return Ok(());
        }
        if settings.enabled {
            match self.start_remote_listener(settings).await {
                Ok(()) => Ok(()),
                Err(_) if external.is_some() || tailscale || relay => {
                    self.start_remote_listener(RemoteAccessSettings {
                        enabled: true,
                        bind_scope: RemoteBindScope::Loopback,
                        port: 0,
                        ..settings
                    })
                    .await?;
                    self.remote.lock().await.error = Some(lan::unavailable());
                    Ok(())
                }
                Err(error) => Err(error),
            }
        } else if external.is_some() || tailscale || relay {
            self.start_remote_listener(RemoteAccessSettings {
                enabled: true,
                bind_scope: RemoteBindScope::Loopback,
                port: 0,
                ..settings
            })
            .await
        } else {
            self.stop_remote_listener().await;
            Ok(())
        }
    }

    pub(super) async fn refresh_tailscale_route(&self) -> Result<(), ServiceError> {
        let (settings, external, enabled, relay, lan_http_confirmed) = {
            let database = self
                .database
                .lock()
                .map_err(|_| ServiceError::RemoteConfiguration)?;
            let repository = RemoteAccessRepository::new(&database);
            (
                repository.get()?,
                repository.active_external_origin()?,
                repository.tailscale_enabled()?,
                repository.relay()?.enabled,
                repository.lan_http_confirmed()?,
            )
        };
        let other_route = (settings.enabled
            && (settings.bind_scope == RemoteBindScope::Loopback || lan_http_confirmed))
            || external.is_some()
            || relay;
        if self.remote.lock().await.gateway.is_none() || (!enabled && !other_route) {
            return self.refresh_remote_routes().await;
        }
        let mut remote = self.remote.lock().await;
        remote.clear_tailscale().await;
        self.start_tailscale_route(&mut remote, enabled).await
    }

    pub(super) async fn external_proxy_listener(
        &self,
        policy: &mut RemotePolicy,
        ip: std::net::Ipv4Addr,
        port: u16,
        origin: Option<String>,
    ) -> Result<(bool, Option<tokio::net::TcpListener>), ServiceError> {
        let Some(origin) = origin else {
            return Ok((false, None));
        };
        if lan::normalize_external_origin(Some(&origin))
            .ok()
            .flatten()
            .as_deref()
            != Some(origin.as_str())
        {
            // Existing HTTPS settings remain stored but inactive until explicitly replaced.
            return Ok((false, None));
        }
        let parsed = url::Url::parse(&origin).map_err(|_| ServiceError::RemoteConfiguration)?;
        let host = parsed.host_str().ok_or(ServiceError::RemoteConfiguration)?;
        let host = parsed
            .port()
            .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
        if parsed.scheme() == "https" {
            // ADR0385: the user's server terminates TLS, so this Host gets a Secure cookie.
            policy.secure_cookie_hosts.insert(host.clone());
        } else {
            // ADR0385: plaintext public HTTP pairings get a shorter device lifetime.
            policy.plaintext_hosts.insert(host.clone());
        }
        policy.allowed_hosts.insert(host);
        policy.allowed_origins.insert(origin);
        let listener = Some(
            tokio::net::TcpListener::bind((
                std::net::Ipv4Addr::LOCALHOST,
                if ip == std::net::Ipv4Addr::LOCALHOST {
                    0
                } else {
                    port
                },
            ))
            .await
            .map_err(|_| ServiceError::RemoteConfiguration)?,
        );
        Ok((true, listener))
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn bind_remote_listener(
        &self,
        port: u16,
        ip: std::net::Ipv4Addr,
    ) -> Result<(), ServiceError> {
        if *self.remote_shutdown.borrow() {
            return Err(ServiceError::RemoteConfiguration);
        }
        let (external_origin, tailscale_enabled) = {
            let database = self
                .database
                .lock()
                .map_err(|_| ServiceError::RemoteConfiguration)?;
            let repository = RemoteAccessRepository::new(&database);
            (
                repository.active_external_origin()?,
                repository.tailscale_enabled()?,
            )
        };
        let mut remote = self.remote.lock().await;
        // Retain the pairing authority and independent Tailscale lease across LAN changes.
        let previous_gateway = remote.shared_gateway.clone();
        remote.clear_base().await;
        let listener = tokio::net::TcpListener::bind((ip, port))
            .await
            .map_err(|_| ServiceError::RemoteConfiguration)?;
        let address = listener
            .local_addr()
            .map_err(|_| ServiceError::RemoteConfiguration)?;
        let host = address.to_string();
        let mut policy = RemotePolicy::loopback(host.clone(), format!("http://{host}"));
        policy.enabled = true;
        if ip != std::net::Ipv4Addr::LOCALHOST {
            policy.bind_scope = vibe_remote::BindScope::LocalNetwork;
            // ADR0385: LAN HTTP is plaintext on the network; new pairings there last 7 days.
            policy.plaintext_hosts.insert(host.clone());
        }
        let primary_policy = policy.clone();
        let (_has_external, proxy_listener) = self
            .external_proxy_listener(&mut policy, ip, address.port(), external_origin)
            .await?;
        let terminal_source: Arc<dyn RemoteTerminalSource> =
            Arc::new(ServiceRemoteTerminalSource {
                input_gates: Arc::clone(&self.terminal_input_gates),
                database: Arc::clone(&self.database),
                transport: Arc::clone(&self.transport),
                credentials: Arc::clone(&self.credentials),
            });
        let conversation_source: Arc<dyn RemoteConversationSource> =
            Arc::new(ServiceRemoteConversationSource {
                state: self.self_weak.clone(),
            });
        // M10-T114: a missing VAPID key only disables push; other entries keep working.
        let _ = self.ensure_vapid().await;
        let gateway = if let Some(previous) = previous_gateway {
            previous.fork_with_policy(primary_policy)
        } else {
            RemoteGateway::new_shared_with_sources(
                Arc::clone(&self.database),
                primary_policy,
                Arc::new(SystemClock),
                Some(terminal_source),
                Some(conversation_source),
            )
            .map(|mut gateway| {
                gateway.set_push_source(Arc::new(super::push::ServicePushSource {
                    state: self.self_weak.clone(),
                }));
                gateway
            })
        }
        .map_err(|_| ServiceError::RemoteConfiguration)?;
        let serving = gateway.clone();
        let proxy_address = proxy_listener
            .as_ref()
            .and_then(|listener| listener.local_addr().ok());
        if let Some(proxy_listener) = proxy_listener {
            self.start_proxy_route(&mut remote, &gateway, policy, &host, proxy_listener)?;
        }
        let mut shutdown = self.remote_shutdown.subscribe();
        remote.certificate = None;
        let task = tokio::spawn(async move {
            if *shutdown.borrow() {
                return;
            }
            let serving_future = async move {
                let _ = serving
                    .serve_with_web(listener, web_assets::WEB_ASSETS)
                    .await;
            };
            tokio::select! { () = serving_future => {}, _ = shutdown.changed() => {} }
        });
        remote.shared_gateway = Some(gateway.clone());
        let gateway_for_relay = gateway.clone();
        remote.gateway = Some(gateway);
        remote.task = Some(task);
        remote.address = Some(address);
        remote.proxy_address = proxy_address;
        self.start_tailscale_route(&mut remote, tailscale_enabled)
            .await?;
        // A relay credential failure leaves only the relay off; other entries keep serving.
        if self
            .start_relay_route(&mut remote, &gateway_for_relay)
            .await
            .is_err()
        {
            remote.relay.clear().await;
        }
        Ok(())
    }

    pub(super) fn start_proxy_route(
        &self,
        remote: &mut RemoteRuntime,
        gateway: &RemoteGateway,
        mut policy: RemotePolicy,
        primary_host: &str,
        listener: tokio::net::TcpListener,
    ) -> Result<(), ServiceError> {
        policy.allowed_hosts.remove(primary_host);
        policy.plaintext_hosts.remove(primary_host);
        policy
            .allowed_origins
            .remove(&format!("http://{primary_host}"));
        policy.bind_scope = vibe_remote::BindScope::Loopback;
        let serving = gateway
            .fork_with_policy(policy)
            .map_err(|_| ServiceError::RemoteConfiguration)?;
        remote.proxy_gateway = Some(serving.clone());
        let mut shutdown = self.remote_shutdown.subscribe();
        remote.proxy_task = Some(tokio::spawn(async move {
            let router = serving.router_with_web(web_assets::WEB_ASSETS);
            tokio::select! { _ = axum::serve(listener, router) => {}, _ = shutdown.changed() => {} }
        }));
        Ok(())
    }

    pub(super) async fn start_tailscale_route(
        &self,
        remote: &mut RemoteRuntime,
        enabled: bool,
    ) -> Result<(), ServiceError> {
        if !enabled {
            remote.clear_tailscale().await;
            return Ok(());
        }
        let (configuration, confirmed) = {
            let database = self
                .database
                .lock()
                .map_err(|_| ServiceError::RemoteConfiguration)?;
            let repository = RemoteAccessRepository::new(&database);
            let mode = repository.tailscale_mode()?;
            (
                super::tailscale::Configuration {
                    mode,
                    revision: repository.tailscale_revision()?,
                },
                mode == vibe_protocol::AccessTailscaleMode::Http
                    || repository.tailscale_https_confirmed()?,
            )
        };
        if !confirmed {
            remote.clear_tailscale().await;
            remote.tailscale_configuration = Some(configuration);
            *remote
                .tailscale_status
                .lock()
                .map_err(|_| ServiceError::RemoteConfiguration)? = super::tailscale::Status::new(
                vibe_protocol::AccessTailscaleHttpsState::MigrationRequired,
                super::tailscale::Message::MigrationPending,
            );
            return Ok(());
        }
        if remote
            .tailscale_task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
            && remote.tailscale_configuration == Some(configuration)
        {
            return Ok(());
        }
        remote.clear_tailscale().await;
        remote.tailscale_configuration = Some(configuration);
        *remote
            .tailscale_status
            .lock()
            .map_err(|_| ServiceError::RemoteConfiguration)? = super::tailscale::Status::new(
            vibe_protocol::AccessTailscaleHttpsState::Starting,
            super::tailscale::Message::Connecting(configuration.mode),
        );
        let gateway = remote
            .gateway
            .clone()
            .ok_or(ServiceError::RemoteConfiguration)?;
        remote.tailscale_task = Some(super::tailscale::launch(
            configuration,
            Arc::clone(&self.database),
            Arc::clone(&self.tailscale_https),
            gateway,
            Arc::clone(&remote.tailscale_status),
            self.remote_shutdown.subscribe(),
        ));
        Ok(())
    }

    pub(super) async fn stop_remote_listener(&self) {
        let mut remote = self.remote.lock().await;
        remote.clear().await;
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn access_status(&self) -> Result<AccessStatusResult, ApiError> {
        let locale = self.locale();
        let (settings, external_origin, tailscale_enabled, configuration, relay_settings) = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let repository = RemoteAccessRepository::new(&database);
            (
                repository.get().map_err(storage_api_error)?,
                repository.external_origin().map_err(storage_api_error)?,
                repository.tailscale_enabled().map_err(storage_api_error)?,
                super::tailscale::Configuration {
                    mode: repository.tailscale_mode().map_err(storage_api_error)?,
                    revision: repository.tailscale_revision().map_err(storage_api_error)?,
                },
                super::relay::relay_settings(&database)?,
            )
        };
        let remote = self.remote.lock().await;
        let live = remote.gateway.is_some()
            && remote.task.as_ref().is_some_and(|task| !task.is_finished());
        let proxy_live = live
            && (remote
                .proxy_task
                .as_ref()
                .is_some_and(|task| !task.is_finished())
                || remote
                    .proxy_address
                    .is_some_and(|address| Some(address) == remote.address));
        let tailscale_task_live = remote
            .tailscale_task
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        let tailscale_status = if !tailscale_enabled {
            super::tailscale::Status::default()
        } else if remote.tailscale_configuration != Some(configuration) {
            super::tailscale::Status::new(
                vibe_protocol::AccessTailscaleState::Starting,
                super::tailscale::Message::UpdatingMode,
            )
        } else {
            remote
                .tailscale_status
                .lock()
                .map_err(|_| internal_error())?
                .snapshot(tailscale_task_live)
        };
        let tailscale_live = tailscale_task_live && tailscale_status.url.is_some();
        let tailscale_value = tailscale_status.rendered(locale);
        let lan_live = settings.enabled
            && settings.bind_scope == RemoteBindScope::LocalNetwork
            && live
            && remote
                .address
                .is_some_and(|address| !address.ip().is_loopback());
        let visible_live = lan_live
            || proxy_live
            || tailscale_live
            || (live && remote.relay.connected())
            || (settings.enabled && settings.bind_scope == RemoteBindScope::Loopback && live);
        Ok(AccessStatusResult {
            revision: settings.revision,
            lan_url: remote
                .address
                .filter(|_| lan_live)
                .map(|address| format!("http://{address}")),
            tailscale_url: tailscale_status.url.clone().filter(|_| tailscale_live),
            tailscale_enabled,
            tailscale_mode: Some(configuration.mode),
            tailscale_status: Some(tailscale_value.clone()),
            tailscale_https: Some(
                if configuration.mode == vibe_protocol::AccessTailscaleMode::Https {
                    tailscale_value
                } else {
                    super::tailscale::Status::default().rendered(locale)
                },
            ),
            external_origin,
            external_upstream: remote
                .proxy_address
                .filter(|_| proxy_live)
                .map(|address| format!("http://{address}")),
            url: remote.address.filter(|_| live).map(|address| {
                format!(
                    "{}://{address}",
                    if remote.certificate.is_some() {
                        "https"
                    } else {
                        "http"
                    }
                )
            }),
            certificate: remote.certificate.clone(),
            error: remote
                .error
                .clone()
                .or_else(|| (settings.enabled && !live).then(lan::unavailable)),
            enabled: visible_live,
            scope: access_scope(settings.bind_scope),
            address: remote.address.map(|address| address.to_string()),
            pairing_available: visible_live,
            relay: Some(remote.relay.status(&relay_settings)),
        })
    }

    pub(super) async fn configure_access(
        &self,
        request: AccessConfigureRequest,
    ) -> Result<AccessConfigureResult, ApiError> {
        let _operation = self.remote_operations.lock().await;
        if let Some(result) = self.begin_or_replay(
            "access.configure",
            "remote_access",
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let operation_id = request.operation_id;
        let outcome = async {
            if request.scope == AccessBindScope::LocalNetwork {
                return Err(ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "local-network access requires access.lan.configure",
                    false,
                ));
            }
            let current = {
                let database = self.database.lock().map_err(|_| internal_error())?;
                RemoteAccessRepository::new(&database)
                    .get()
                    .map_err(storage_api_error)?
            };
            if request.enabled {
                let desired = RemoteAccessSettings {
                    enabled: true,
                    bind_scope: RemoteBindScope::Loopback,
                    port: request.port,
                    revision: current.revision,
                    updated_at_ms: current.updated_at_ms,
                };
                if self.start_remote_listener(desired).await.is_err() {
                    let _ = self.refresh_remote_routes().await;
                    return Err(ApiError::new(
                        ErrorCode::CapabilityUnavailable,
                        "remote listener could not be started",
                        true,
                    ));
                }
                let port = self
                    .remote
                    .lock()
                    .await
                    .address
                    .map(|address| address.port())
                    .ok_or_else(internal_error)?;
                let persisted = {
                    let database = self.database.lock().map_err(|_| internal_error())?;
                    RemoteAccessRepository::new(&database).update(
                        current.revision,
                        true,
                        RemoteBindScope::Loopback,
                        port,
                    )
                };
                if let Err(error) = persisted {
                    let _ = self.refresh_remote_routes().await;
                    return Err(storage_api_error(error));
                }
            } else {
                let persisted = {
                    let database = self.database.lock().map_err(|_| internal_error())?;
                    RemoteAccessRepository::new(&database).update(
                        current.revision,
                        false,
                        RemoteBindScope::Loopback,
                        request.port,
                    )
                };
                if let Err(error) = persisted {
                    return Err(storage_api_error(error));
                }
                self.refresh_remote_routes()
                    .await
                    .map_err(|_| lan::unavailable())?;
            }
            Ok(AccessConfigureResult {
                status: self.access_status().await?,
            })
        }
        .await;
        self.finish_conversation_action(operation_id, outcome)
    }

    pub(super) async fn issue_access_pairing(&self) -> Result<AccessPairResult, ApiError> {
        if !self.access_status().await?.pairing_available {
            return Err(ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "remote access is disabled",
                false,
            ));
        }
        let gateway = self.remote.lock().await.gateway.clone().ok_or_else(|| {
            ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "remote access is disabled",
                false,
            )
        })?;
        let code = gateway.issue_pairing_code().map_err(|_| {
            ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "remote pairing is unavailable",
                false,
            )
        })?;
        Ok(AccessPairResult {
            code: code.expose_secret().to_owned(),
            expires_in_seconds: 5 * 60,
            pairing_id: Some(code.id()),
        })
    }

    pub(super) async fn access_pair_status(
        &self,
        pairing_id: uuid::Uuid,
    ) -> Result<AccessPairStatusResult, ApiError> {
        if !self.access_status().await?.pairing_available {
            return Ok(AccessPairStatusResult::unavailable(pairing_id));
        }
        let remote = self.remote.lock().await;
        let Some(gateway) = remote.gateway.as_ref().or(remote.shared_gateway.as_ref()) else {
            return Ok(AccessPairStatusResult::unavailable(pairing_id));
        };
        gateway
            .pairing_status(pairing_id)
            .map_err(|_| internal_error())
    }

    pub(super) fn list_access_devices(&self) -> Result<AccessDevicesResult, ApiError> {
        let now = i64::try_from(unix_time_millis().map_err(|_| internal_error())?)
            .map_err(|_| internal_error())?;
        let database = self.database.lock().map_err(|_| internal_error())?;
        let devices = DeviceRepository::new(&database)
            .list(now)
            .map_err(storage_api_error)?
            .into_iter()
            .map(access_device_summary)
            .collect();
        Ok(AccessDevicesResult { devices })
    }

    #[allow(clippy::needless_pass_by_value)]
    pub(super) fn revoke_access_device(
        &self,
        request: AccessRevokeRequest,
    ) -> Result<AccessRevokeResult, ApiError> {
        if let Some(result) = self.begin_or_replay(
            "access.revoke",
            &request.device_id.to_string(),
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let outcome = (|| {
            let now = i64::try_from(unix_time_millis().map_err(|_| internal_error())?)
                .map_err(|_| internal_error())?;
            let database = self.database.lock().map_err(|_| internal_error())?;
            let device = DeviceRepository::new(&database)
                .revoke(request.device_id, request.expected_revision, now)
                .map_err(storage_api_error)?;
            Ok(AccessRevokeResult {
                device: access_device_summary(device),
            })
        })();
        self.finish_conversation_action(request.operation_id, outcome)
    }
}

pub(super) fn access_device_summary(
    record: vibe_storage::PairedDeviceRecord,
) -> AccessDeviceSummary {
    AccessDeviceSummary {
        device_id: record.device_id,
        display_name: record.display_name,
        paired_at_ms: record.paired_at_ms,
        expires_at_ms: record.expires_at_ms,
        revoked_at_ms: record.revoked_at_ms,
        revision: record.revision,
        state: match record.state {
            DeviceState::Active => AccessDeviceState::Active,
            DeviceState::Expired => AccessDeviceState::Expired,
            DeviceState::Revoked => AccessDeviceState::Revoked,
        },
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn remote_storage_error(error: StorageError) -> RemoteTerminalError {
    match error {
        StorageError::NotFound => RemoteTerminalError::NotFound,
        StorageError::StaleRevision | StorageError::OperationConflict => {
            RemoteTerminalError::StaleTarget
        }
        _ => RemoteTerminalError::Unavailable,
    }
}

pub(super) fn remote_host_error(error: TerminalHostClientError) -> RemoteTerminalError {
    match error {
        TerminalHostClientError::IdentityMismatch
        | TerminalHostClientError::ProtocolMismatch
        | TerminalHostClientError::VersionMismatch => RemoteTerminalError::StaleTarget,
        TerminalHostClientError::Remote(error) if error.code == ErrorCode::NotFound => {
            RemoteTerminalError::NotFound
        }
        TerminalHostClientError::Remote(error) if error.code == ErrorCode::OutcomeUnknown => {
            RemoteTerminalError::OutcomeUnknown
        }
        _ => RemoteTerminalError::Unavailable,
    }
}

pub(super) fn resolve_remote_receipt(
    database: &Arc<Mutex<Database>>,
    operation_id: vibe_protocol::OperationId,
    resolution: &ReceiptResolution,
) -> Result<(), RemoteTerminalError> {
    let database = database
        .lock()
        .map_err(|_| RemoteTerminalError::Unavailable)?;
    let repository = ReceiptRepository::new(&database);
    let receipt = repository.get(operation_id).map_err(remote_storage_error)?;
    repository
        .resolve(operation_id, receipt.revision, resolution)
        .map_err(remote_storage_error)?;
    Ok(())
}

pub(super) fn remote_input_receipt(
    receipt: vibe_storage::OperationReceipt,
) -> Result<vibe_protocol::HostInputAck, RemoteTerminalError> {
    match receipt.state {
        ReceiptState::Succeeded => {
            let result: TerminalInputResult =
                serde_json::from_value(receipt.result.ok_or(RemoteTerminalError::Unavailable)?)
                    .map_err(|_| RemoteTerminalError::Unavailable)?;
            Ok(result.acknowledgement)
        }
        ReceiptState::Pending | ReceiptState::OutcomeUnknown => {
            Err(RemoteTerminalError::OutcomeUnknown)
        }
        ReceiptState::Failed => Err(RemoteTerminalError::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::remote_file_path;

    #[test]
    fn remote_file_paths_expand_only_a_leading_home_segment() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(remote_file_path("~"), Some(home.clone()));
        assert_eq!(
            remote_file_path("~/out/a.png"),
            Some(home.join("out/a.png"))
        );
        assert_eq!(remote_file_path("~other/a.png"), None);
        assert_eq!(
            remote_file_path("/tmp/~/a.png"),
            Some(std::path::PathBuf::from("/tmp/~/a.png"))
        );
    }
}
