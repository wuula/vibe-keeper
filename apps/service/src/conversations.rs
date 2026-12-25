//! Native conversation and authenticated Claude hook operations.
use super::{
    ApiError, ClaudeAdapter, ClaudeError, ClaudeHookEvent, ClaudeHookEventName, ClaudeHookRegistry,
    CodexAdapter, CodexError, CodexSessionSummary, CodexTurnStatus, ComponentKind,
    ConversationActions, ConversationForkRequest, ConversationForkResult, ConversationListResult,
    ConversationProcessIdentity, ConversationReadRequest, ConversationReadResult,
    ConversationRuntimeStatus, ConversationSendRequest, ConversationSendResult,
    ConversationStopRequest, ConversationStopResult, ConversationSummary,
    ConversationTerminalReplyRequest, ConversationTerminatePreviewRequest,
    ConversationTerminatePreviewResult, ConversationTerminateRequest, ConversationTerminateResult,
    Deserialize, Duration, ErrorCode, Hello, Instant, NativeDiscoveryCaches, PathBuf,
    PlatformErrorCode, ProcessIdentity, ProcessPlatform, ProfileRepository, Request, Response,
    Serialize, ServiceState, ToolRuntimeConfig, Value, decode_params, decode_receipt,
    internal_error, invalid_request, json, reads, require_business_client, require_empty_params,
    serialize_result, storage_api_error,
};
use sha2::Digest;
use std::collections::HashSet;
use std::sync::Arc;

use vibe_storage::WorkspaceRepository;

pub(super) const CONVERSATION_SOURCE_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for one source including time queued behind other sources; the per-source run
/// timeout is applied by the read pool once the source actually starts.
const CONVERSATION_SOURCE_TOTAL_TIMEOUT: Duration = Duration::from_secs(20);

// Debug escaping preserves separators and non-UTF-8 path identity in the private cache key.
#[allow(clippy::unnecessary_debug_formatting)]
pub(super) fn conversation_read_key(
    tool: vibe_protocol::ToolKind,
    runtime: &ToolRuntimeConfig,
) -> String {
    let home = runtime
        .home
        .canonicalize()
        .unwrap_or_else(|_| runtime.home.clone());
    format!("{tool:?}:{home:?}:{:?}", runtime.executable)
}

/// ADR0354: client-facing lists omit Codex sessions verified only as unstarted outside an
/// embedded terminal. While the creating TUI lives, the shared native daemon keeps an abandoned
/// blank thread loaded after `/new` and exposes no signal separating it from one still on screen.
/// The same ID appears once its first message creates a rollout. Internal discovery, guard intent,
/// terminal association, detail reads and first-send verification are unchanged.
pub(super) fn retain_client_listed_conversations(result: &mut ConversationListResult) {
    result.conversations.retain(|conversation| {
        !(conversation.tool == vibe_protocol::ToolKind::Codex
            && conversation.not_started
            && !conversation.embedded_terminal)
    });
}

/// Marks discovered sessions whose IDs were already persisted as an embedded terminal link.
pub(super) fn mark_embedded_links(
    conversations: &mut [ConversationSummary],
    linked: &HashSet<vibe_protocol::ToolSessionId>,
) {
    if linked.is_empty() {
        return;
    }
    for conversation in conversations {
        if linked.contains(&conversation.session_id) {
            conversation.embedded_terminal = true;
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ClaudeHookEventRequest {
    event: String,
    event_id: uuid::Uuid,
    session_id: uuid::Uuid,
    #[serde(default)]
    claude_process: Option<ProcessIdentity>,
    hook_process: ProcessIdentity,
    home: PathBuf,
    working_directory: PathBuf,
    #[serde(default)]
    automatic_message_id: Option<String>,
    #[serde(default)]
    interaction: Option<super::interactions::ClaudeInteractionEvent>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ClaudeHookEnqueueRequest {
    session_id: uuid::Uuid,
    client_id: String,
    text: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct ClaudeHookPollRequest {
    pub session_id: uuid::Uuid,
    pub event_id: uuid::Uuid,
    pub hook_process: ProcessIdentity,
}

#[derive(Debug, Serialize)]
pub(super) struct ClaudeHookPollResult {
    client_id: String,
    text: String,
}

pub(super) fn claude_hook_event_name(value: &str) -> Result<ClaudeHookEventName, ApiError> {
    match value {
        "SessionStart" => Ok(ClaudeHookEventName::SessionStart),
        "SessionEnd" => Ok(ClaudeHookEventName::SessionEnd),
        "UserPromptSubmit" => Ok(ClaudeHookEventName::UserPromptSubmit),
        "StopFailure" => Ok(ClaudeHookEventName::StopFailure),
        "Stop" => Ok(ClaudeHookEventName::Stop),
        "PermissionRequest" => Ok(ClaudeHookEventName::PermissionRequest),
        "Notification" => Ok(ClaudeHookEventName::Notification),
        "PreToolUse" => Ok(ClaudeHookEventName::PreToolUse),
        "PostToolUse" => Ok(ClaudeHookEventName::PostToolUse),
        "PostToolUseFailure" => Ok(ClaudeHookEventName::PostToolUseFailure),
        _ => Err(invalid_request("Claude hook event is unknown")),
    }
}

#[allow(clippy::too_many_lines)]
pub(super) async fn dispatch_claude_hook(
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
                "component cannot submit Claude hook events",
                false,
            ),
        );
    }
    let result = match request.method.as_str() {
        "claude.hook.bridge.bootstrap" => {
            match decode_params::<super::claude_bridge::BootstrapRequest>(request) {
                Ok(params) => state.bootstrap_claude_bridge(params).await,
                Err(error) => Err(error),
            }
        }
        "claude.hook.bridge.register" | "claude.hook.bridge.poll" => {
            match decode_params::<super::claude_bridge::Authentication>(request) {
                Ok(params) if request.method.as_str().ends_with("register") => {
                    state.register_claude_bridge(params).await
                }
                Ok(params) => state.poll_claude_bridge(params).await,
                Err(error) => Err(error),
            }
        }
        "claude.hook.interaction.poll" => {
            match decode_params::<super::interactions::HookPoll>(request) {
                Ok(params) => state
                    .poll_interaction(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "claude.hook.event" | "claude.hook.interaction.restore" => {
            let params = match decode_params::<ClaudeHookEventRequest>(request) {
                Ok(value) => value,
                Err(error) => return Response::failure(request.request_id, error),
            };
            let claude_process = match params.claude_process {
                Some(process) => process,
                None => match state
                    .claude_hook_process(params.session_id, &params.home, params.hook_process)
                    .await
                {
                    Ok(process) => process,
                    Err(error) => return Response::failure(request.request_id, error),
                },
            };
            let event = match claude_hook_event_name(&params.event) {
                Ok(event) => ClaudeHookEvent {
                    event,
                    event_id: params.event_id,
                    session_id: params.session_id,
                    claude_process,
                    hook_process: params.hook_process,
                    home: params.home,
                    working_directory: params.working_directory,
                    automatic_message_id: params.automatic_message_id,
                },
                Err(error) => return Response::failure(request.request_id, error),
            };
            let mut registries = state.claude_hooks.lock().await;
            let registry = match registries.entry(event.home.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    match ClaudeHookRegistry::new(&event.home) {
                        Ok(registry) => entry.insert(registry),
                        Err(error) => {
                            return Response::failure(request.request_id, claude_api_error(error));
                        }
                    }
                }
            };
            let accepted = registry
                .event(&event, &state.hook_processes)
                .await
                .map_err(claude_api_error);
            drop(registries);
            if accepted
                .as_ref()
                .is_ok_and(|result| *result == vibe_integrations::ClaudeHookResult::Accepted)
            {
                let canonical_home = event
                    .home
                    .canonicalize()
                    .unwrap_or_else(|_| event.home.clone());
                state
                    .native_discovery
                    .invalidate_claude_empty_agents(&canonical_home);
                if request.method.as_str() == "claude.hook.interaction.restore" {
                    return match state.restore_interaction(&event, params.interaction).await {
                        Ok(result) => Response::success(request.request_id, result),
                        Err(error) => Response::failure(request.request_id, error),
                    };
                }
                if let Err(error) = state.observe_interaction(&event, params.interaction).await {
                    return Response::failure(request.request_id, error);
                }
            }
            accepted.and_then(serialize_result)
        }
        "claude.hook.enqueue" => {
            let params = match decode_params::<ClaudeHookEnqueueRequest>(request) {
                Ok(value) => value,
                Err(error) => return Response::failure(request.request_id, error),
            };
            let mut registries = state.claude_hooks.lock().await;
            let outcome = registries.values_mut().find_map(|registry| {
                registry
                    .enqueue(params.session_id, &params.client_id, &params.text)
                    .ok()
            });
            outcome
                .map(|()| json!({"accepted": true, "client_id": params.client_id }))
                .ok_or_else(|| {
                    ApiError::new(
                        ErrorCode::CapabilityUnavailable,
                        "Claude hook is not waiting for a confirmed continuation",
                        false,
                    )
                })
        }
        "claude.hook.poll" => {
            let params = match decode_params::<ClaudeHookPollRequest>(request) {
                Ok(value) => value,
                Err(error) => return Response::failure(request.request_id, error),
            };
            let mut registries = state.claude_hooks.lock().await;
            let mut result = None;
            for registry in registries.values_mut() {
                match registry
                    .poll(
                        params.session_id,
                        params.event_id,
                        params.hook_process,
                        &state.hook_processes,
                    )
                    .await
                {
                    Ok((client_id, text)) => {
                        result = Some(ClaudeHookPollResult { client_id, text });
                        break;
                    }
                    Err(ClaudeError::SessionNotReady) => {}
                    Err(error) => {
                        return Response::failure(request.request_id, claude_api_error(error));
                    }
                }
            }
            match result {
                Some(value) => serialize_result(value),
                None => Err(ApiError::new(
                    ErrorCode::NotFound,
                    "Claude continuation is unavailable",
                    false,
                )),
            }
        }
        _ => Err(invalid_request("unknown Claude hook method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

pub(super) async fn dispatch_conversation(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_business_client(peer, "operate conversations") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "conversation.completion.clear" => match decode_params::<Vec<(String, String)>>(request) {
            Ok(targets) => state.clear_completions(&targets).and_then(serialize_result),
            Err(error) => Err(error),
        },
        "conversation.list" => match require_empty_params(request) {
            Ok(()) => state
                .list_conversations()
                .await
                .map(|mut result| {
                    retain_client_listed_conversations(&mut result);
                    result
                })
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        method if method.starts_with("conversation.uuid_") => {
            state.dispatch_uuid_conversation(request).await
        }
        "conversation.read" => match decode_params::<ConversationReadRequest>(request) {
            Ok(params) => state
                .read_conversation(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "conversation.terminal_reply.read" => {
            match decode_params::<ConversationTerminalReplyRequest>(request) {
                Ok(params) => state
                    .read_terminal_reply(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "conversation.send" => match decode_params::<ConversationSendRequest>(request) {
            Ok(params) => state
                .send_conversation(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "conversation.stop" => match decode_params::<ConversationStopRequest>(request) {
            Ok(params) => state
                .stop_conversation(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "conversation.close" => {
            match decode_params::<vibe_protocol::ConversationCloseRequest>(request) {
                Ok(params) => state
                    .close_conversation(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "conversation.terminate" => match decode_params::<ConversationTerminateRequest>(request) {
            Ok(params) => state
                .terminate_conversation(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "conversation.terminate.preview" => {
            match decode_params::<ConversationTerminatePreviewRequest>(request) {
                Ok(params) => state
                    .terminate_preview(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "conversation.fork" => match decode_params::<ConversationForkRequest>(request) {
            Ok(params) => state
                .fork_conversation(params)
                .await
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
    pub(super) async fn claude_hook_process(
        &self,
        native_id: uuid::Uuid,
        home: &std::path::Path,
        hook: ProcessIdentity,
    ) -> Result<ProcessIdentity, ApiError> {
        let home = home
            .canonicalize()
            .map_err(|_| invalid_request("Claude home is unavailable"))?;
        let session: vibe_protocol::ToolSessionId = format!(
            "claude:{}:{native_id}",
            vibe_integrations::session_home_digest(&home)
        )
        .parse()
        .map_err(|_| invalid_request("invalid Claude session"))?;
        let runtime = self
            .session_runtime(vibe_protocol::ToolKind::Claude, &session)?
            .ok_or_else(|| invalid_request("Claude home is not registered"))?;
        // SessionStart can precede the first transcript file. Native agents still identify its process.
        let pid = tokio::task::spawn_blocking(move || {
            claude_adapter(&runtime)?
                .session_process_id(native_id)
                .map_err(claude_api_error)
        })
        .await
        .map_err(|_| internal_error())??
        .ok_or_else(|| invalid_request("Claude process is unavailable"))?;
        let process = self
            .hook_processes
            .identity(pid)
            .await
            .map_err(super::platform_api_error)?;
        if !self
            .hook_processes
            .is_descendant(hook, process)
            .await
            .map_err(super::platform_api_error)?
        {
            return Err(invalid_request(
                "Claude hook ancestry could not be verified",
            ));
        }
        Ok(process)
    }

    /// The `PATH`-resolved program and native home configured for `tool`.
    pub(super) fn tool_runtime(&self, tool: vibe_protocol::ToolKind) -> Option<&ToolRuntimeConfig> {
        match tool {
            vibe_protocol::ToolKind::Codex => self.codex.as_ref(),
            vibe_protocol::ToolKind::Claude => self.claude.as_ref(),
            vibe_protocol::ToolKind::Antigravity => self.antigravity.as_ref(),
            vibe_protocol::ToolKind::Pi => self.pi.as_ref(),
        }
    }

    pub(super) fn tool_runtimes(
        &self,
        tool: vibe_protocol::ToolKind,
    ) -> Result<Vec<ToolRuntimeConfig>, ApiError> {
        if !tool.native_integration() {
            // ADR0387: launch-only tools expose no native sessions to discover.
            return Ok(Vec::new());
        }
        let base = self.tool_runtime(tool).cloned();
        let Some(base) = base else {
            return Ok(Vec::new());
        };
        let profiles = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            ProfileRepository::new(&database)
                .list()
                .map_err(storage_api_error)?
        };
        let mut runtimes = vec![base.clone()];
        for home in self
            .model_config_files
            .homes(tool)
            .map_err(|_| internal_error())?
        {
            runtimes.push(ToolRuntimeConfig {
                executable: base.executable.clone(),
                home,
            });
        }
        for profile in profiles
            .into_iter()
            .filter(|profile| profile.tool == tool)
            .take(128)
        {
            if let Ok(homes) = self.profiles.materialized_homes(profile.profile_id) {
                for home in homes {
                    runtimes.push(ToolRuntimeConfig {
                        executable: base.executable.clone(),
                        home,
                    });
                }
            }
        }
        Ok(runtimes)
    }

    pub(super) fn session_runtime(
        &self,
        tool: vibe_protocol::ToolKind,
        session: &vibe_protocol::ToolSessionId,
    ) -> Result<Option<ToolRuntimeConfig>, ApiError> {
        // Until the exact owner resolver is available, never send a known private-runtime
        // UUID to a Home's default daemon. Historical provenance does not restore ownership.
        if self.post_prompt.contains_session(session) {
            return Err(ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "verified runtime owner is required",
                false,
            ));
        }
        {
            let db = self.database.lock().map_err(|_| internal_error())?;
            // ADR0522: shared snapshot; refreshed only after a write.
            let records = WorkspaceRepository::new(&db)
                .snapshot()
                .map_err(storage_api_error)?;
            if records.iter().any(|r| match &r.integration {
                vibe_protocol::TerminalIntegration::Legacy => false,
                vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
                    recent, origins, ..
                } => {
                    recent.as_ref().is_some_and(|o| &o.session_id == session)
                        || origins.iter().any(|o| &o.session_id == session)
                }
            }) {
                return Err(ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "verified runtime owner is required",
                    false,
                ));
            }
        }
        for runtime in self.tool_runtimes(tool)? {
            let owns = match tool {
                vibe_protocol::ToolKind::Codex => {
                    CodexAdapter::new(&runtime.executable, &runtime.home)
                        .is_ok_and(|adapter| adapter.owns_session(session))
                }
                vibe_protocol::ToolKind::Claude => {
                    ClaudeAdapter::new(&runtime.executable, &runtime.home)
                        .is_ok_and(|adapter| adapter.owns_session(session))
                }
                vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => false,
            };
            if owns {
                return Ok(Some(runtime));
            }
        }
        Ok(None)
    }

    pub(super) async fn list_conversations(&self) -> Result<ConversationListResult, ApiError> {
        let state = self.self_weak.upgrade().ok_or_else(internal_error)?;
        self.conversation_reads
            .read(async move { state.observe_conversations().await })
            .await
    }

    async fn observe_conversations(&self) -> Result<ConversationListResult, ApiError> {
        // Serialize discovery as well as projection: a slower client cannot replay an old batch
        // after a newer observation. The existing Service worker observes even without a UI.
        let _observation = self.conversation_observations.lock().await;
        match self.discover_conversations().await {
            Ok(mut result) => {
                self.project_completion_dots(&mut result);
                self.project_guard_states(&mut result.conversations);
                // Normalize ordering, retain only a digest, and reuse the existing observation.
                let mut conversations: Vec<_> = result.conversations.iter().collect();
                conversations.sort_by(|a, b| a.session_id.as_str().cmp(b.session_id.as_str()));
                let mut sources: Vec<_> = result.sources.iter().collect();
                sources.sort_by(|a, b| a.source_id.cmp(&b.source_id));
                let mut hidden: Vec<_> = result
                    .hidden_session_ids
                    .iter()
                    .map(vibe_protocol::ToolSessionId::as_str)
                    .collect();
                hidden.sort_unstable();
                if let Ok(bytes) = serde_json::to_vec(&(conversations, sources, hidden)) {
                    self.remote_events
                        .observe(sha2::Sha256::digest(bytes).into());
                }
                Ok(result)
            }
            Err(error) => {
                self.completion_disconnected();
                self.remote_events.observe([0; 32]);
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn discover_conversations(&self) -> Result<ConversationListResult, ApiError> {
        let codex = self.tool_runtimes(vibe_protocol::ToolKind::Codex)?;
        let claude = self.tool_runtimes(vibe_protocol::ToolKind::Claude)?;
        let launches = self.model_config_launches();
        let prefetched = self
            .prefetch_active_locks_reusing(
                &codex,
                self.agy_presence_dir(),
                self.tool_runtime(vibe_protocol::ToolKind::Pi)
                    .map(|_| self.pi_presence_dir()),
            )
            .await;
        let codex = codex
            .into_iter()
            .zip(prefetched.codex_active)
            .collect::<Vec<_>>();
        let claude = claude.into_iter().map(|runtime| (runtime, None)).collect();
        let claude_epoch = self.discovery_reads.epoch();
        let mut pending = Vec::new();
        for (tool, runtimes) in [
            (vibe_protocol::ToolKind::Codex, codex),
            (vibe_protocol::ToolKind::Claude, claude),
        ] {
            for (runtime, active_ids) in runtimes {
                let allow_native = tool != vibe_protocol::ToolKind::Codex
                    || !self.codex_home_has_owned_route(&runtime.home)?;
                let launch_config = self.conversation_launch_config(tool, &runtime.home, &launches);
                let native_discovery = Arc::clone(&self.native_discovery);
                pending.push(async move {
                    let home = runtime.home.clone();
                    let name = tool.as_str();
                    let source_id = format!(
                        "{name}:{}",
                        vibe_integrations::session_home_digest(&runtime.home)
                    );
                    let key = format!(
                        "{}:native={allow_native}",
                        conversation_read_key(tool, &runtime)
                    );
                    let mut discovered = tokio::time::timeout(
                        CONVERSATION_SOURCE_TOTAL_TIMEOUT,
                        self.discovery_reads.read(key, move || {
                            discover_tool_source(
                                tool,
                                &runtime,
                                &native_discovery,
                                allow_native,
                                active_ids,
                                claude_epoch,
                            )
                        }),
                    )
                    .await
                    .unwrap_or_else(|_| {
                        Err(ApiError::new(
                            ErrorCode::CapabilityUnavailable,
                            "conversation source discovery timed out",
                            true,
                        ))
                    });
                    if let Ok(items) = &mut discovered {
                        self.refresh_config_file_states(tool, &home, items).await;
                    }
                    (tool, source_id, launch_config, discovered)
                });
            }
        }
        let mut result = ConversationListResult {
            hidden_session_ids: Vec::new(),
            conversations: Vec::new(),
            sources: Vec::new(),
        };
        for (tool, source_id, launch_config, discovered) in
            futures_util::future::join_all(pending).await
        {
            let error_code = match discovered {
                Ok(mut items) => {
                    for conversation in &mut items {
                        conversation.launch_config.clone_from(&launch_config);
                    }
                    result.conversations.append(&mut items);
                    None
                }
                Err(error) => Some(error.code),
            };
            result
                .sources
                .push(vibe_protocol::ConversationSourceStatus {
                    tool,
                    source_id,
                    available: error_code.is_none(),
                    error_code,
                });
        }
        self.append_pi_conversations(&mut result, prefetched.pi_owners)
            .await;
        self.append_agy_conversations(&mut result, prefetched.agy_owners)
            .await;
        for (summary, _) in self.embedded_empty_codex(None).await? {
            if !result
                .conversations
                .iter()
                .any(|item| item.session_id == summary.session_id)
            {
                result.conversations.push(summary);
            }
        }
        self.finish_discovered_conversations(result).await
    }

    async fn finish_discovered_conversations(
        &self,
        mut result: ConversationListResult,
    ) -> Result<ConversationListResult, ApiError> {
        self.mark_embedded_terminals(&mut result.conversations)?;
        self.refresh_post_prompt_catalog(&mut result.conversations)
            .await?;
        self.fill_missing_launch_configs(&mut result.conversations);
        result.conversations.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| left.session_id.as_str().cmp(right.session_id.as_str()))
        });
        self.ensure_default_guards(&result.conversations).await?;
        // Association above may have authenticated a new native peer in this very pass.
        self.mark_embedded_terminals(&mut result.conversations)?;
        let preferences = self.workspace_preferences()?;
        for conversation in &mut result.conversations {
            self.apply_conversation_preferences(conversation, &preferences)
                .await?;
        }
        Ok(result)
    }

    /// Rows built outside per-Home discovery (an embedded Codex before its first prompt, or a
    /// post-prompt catalog row) still carry the launch label their session Home proves
    /// (ADR0099). Homes without a recorded launch stay unknown; lookup failure keeps rows as-is.
    pub(super) fn fill_missing_launch_configs(&self, conversations: &mut [ConversationSummary]) {
        use vibe_protocol::ToolKind;
        // `tool:digest` of `tool:digest:native`; the prefix also names the tool.
        let source = |row: &ConversationSummary| {
            let (source, _) = row.session_id.as_str().rsplit_once(':')?;
            source.contains(':').then(|| source.to_owned())
        };
        let mut missing = conversations
            .iter()
            .filter(|row| row.launch_config.is_none())
            .filter_map(|row| Some((source(row)?, None)))
            .collect::<std::collections::HashMap<_, _>>();
        if missing.is_empty() {
            return;
        }
        let launches = self.model_config_launches();
        for (tool, name) in [(ToolKind::Codex, "codex"), (ToolKind::Claude, "claude")] {
            let prefix = format!("{name}:");
            if !missing.keys().any(|key| key.starts_with(&prefix)) {
                continue;
            }
            let Ok(runtimes) = self.tool_runtimes(tool) else {
                continue;
            };
            for runtime in runtimes {
                let key = format!(
                    "{prefix}{}",
                    vibe_integrations::session_home_digest(&runtime.home)
                );
                if let Some(label @ None) = missing.get_mut(&key) {
                    *label = self.conversation_launch_config(tool, &runtime.home, &launches);
                }
            }
        }
        for row in conversations
            .iter_mut()
            .filter(|row| row.launch_config.is_none())
        {
            if let Some(Some(label)) = source(row).and_then(|key| missing.get(&key)) {
                row.launch_config = Some(label.clone());
            }
        }
    }

    /// Marks sessions already linked to an embedded terminal, independent of rollout originator.
    ///
    /// Process ancestry is recorded while the terminal is alive; persisting the link lets a later
    /// read hide the session even if the originating Codex version ignored the originator override.
    fn mark_embedded_terminals(
        &self,
        conversations: &mut [ConversationSummary],
    ) -> Result<(), ApiError> {
        if conversations.is_empty() {
            return Ok(());
        }
        let linked = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRepository::new(&database)
                .list()
                .map_err(storage_api_error)?
                .into_iter()
                .flat_map(|record| record.authenticated_session_ids())
                .collect::<HashSet<_>>()
        };
        mark_embedded_links(conversations, &linked);
        Ok(())
    }

    /// Applies the stored name and refreshed native status, then records terminal evidence.
    async fn apply_conversation_preferences(
        &self,
        conversation: &mut ConversationSummary,
        preferences: &vibe_protocol::WorkspacePreferences,
    ) -> Result<(), ApiError> {
        conversation.display_name = preferences
            .session_names
            .get(conversation.session_id.as_str())
            .cloned()
            .or_else(|| conversation.display_name.take());
        self.refresh_claude_status(conversation).await?;
        self.refresh_claude_send_capability(conversation).await?;
        self.observe_terminal_reply(conversation, None);
        Ok(())
    }

    pub(super) async fn refresh_claude_send_capability(
        &self,
        conversation: &mut ConversationSummary,
    ) -> Result<(), ApiError> {
        use vibe_protocol::ConversationSendUnavailableReason as Reason;
        if conversation.tool != vibe_protocol::ToolKind::Claude {
            return Ok(());
        }
        conversation.actions.stop = false;
        if !conversation.not_started
            && conversation.status == ConversationRuntimeStatus::InProgress
            && let Ok(Some(turn)) = self
                .claude_running_turn_recent(&conversation.session_id)
                .await
            && conversation.native_turn_id.as_deref() == Some(&turn.id)
        {
            conversation.actions.stop = self
                .claude_stop_target(&conversation.session_id, turn.process, false)
                .await
                .is_ok();
        }
        let runtime = self.session_runtime(conversation.tool, &conversation.session_id)?;
        let reason = if let Some(runtime) = runtime {
            match claude_adapter(&runtime)?
                .native_status_recent(&conversation.session_id)
                .await
            {
                Ok(status) => {
                    let bridged = self
                        .claude_bridge_ready(&conversation.session_id, status.process)
                        .await;
                    // ADR0381: name the one fixable cause before transient busy/unbridged states.
                    if !bridged
                        && self
                            .claude_external_unintegrated(&conversation.session_id, status.process)
                            .await
                    {
                        Some(Reason::ExternalIntegrationDisabled)
                    } else if !status.idle {
                        Some(Reason::SessionBusy)
                    } else if bridged {
                        None
                    } else {
                        Some(Reason::NativeInputUnavailable)
                    }
                }
                Err(ClaudeError::NativeInputUnavailable) => Some(Reason::NativeInputUnavailable),
                Err(_) => Some(Reason::IdentityUnverified),
            }
        } else {
            Some(Reason::ToolUnavailable)
        };
        conversation.actions.send = reason.is_none();
        conversation.actions.send_unavailable_reason = reason;
        Ok(())
    }

    /// Mutation authority uses fresh native discovery, never the display read pool.
    pub(super) async fn active_terminal_target(
        &self,
        session_id: vibe_protocol::ToolSessionId,
    ) -> Result<vibe_platform::NativeDirectoryTerminal, ApiError> {
        let tool = session_tool(&session_id)?;
        if tool == vibe_protocol::ToolKind::Pi {
            return self.pi_directory_target(&session_id).await;
        }
        if tool == vibe_protocol::ToolKind::Antigravity {
            return self.agy_directory_target(&session_id).await;
        }
        self.reject_owned_codex_process_route(&session_id).await?;
        let runtime = self
            .session_runtime(tool, &session_id)?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "session is unavailable", false))?;
        let home = match tool {
            vibe_protocol::ToolKind::Codex => codex_adapter(&runtime)?.home().to_path_buf(),
            vibe_protocol::ToolKind::Claude => claude_adapter(&runtime)?.home().to_path_buf(),
            vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => {
                return Err(crate::tool_not_integrated());
            }
        };
        let native = Arc::clone(&self.native_discovery);
        let discovered = tokio::time::timeout(
            CONVERSATION_SOURCE_DISCOVERY_TIMEOUT,
            tokio::task::spawn_blocking(move || match tool {
                vibe_protocol::ToolKind::Codex => discover_codex_conversations(&runtime, &native),
                vibe_protocol::ToolKind::Claude => {
                    discover_claude_conversations(&runtime, false, &native)
                }
                vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => {
                    Err(crate::tool_not_integrated())
                }
            }),
        )
        .await
        .map_err(|_| {
            ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "session discovery timed out",
                true,
            )
        })?
        .map_err(|_| internal_error())??;
        discovered
            .into_iter()
            .find(|session| session.session_id == session_id)
            .map(|session| vibe_platform::NativeDirectoryTerminal {
                tool,
                home,
                directory: session.working_directory,
            })
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "session is no longer active", false))
    }

    /// ADR0554: projects live persisted guard state onto conversation summaries.
    pub(super) fn project_guard_states(&self, conversations: &mut [ConversationSummary]) {
        if conversations.is_empty() {
            return;
        }
        let Ok(list) = self.list_guards() else {
            return;
        };
        let enabled: HashSet<&str> = list
            .guards
            .iter()
            .filter(|guard| guard.enabled)
            .map(|guard| guard.session_id.as_str())
            .collect();
        for conversation in conversations {
            conversation.guard_enabled = enabled.contains(conversation.session_id.as_str());
        }
    }

    pub(super) async fn read_conversation(
        &self,
        request: ConversationReadRequest,
    ) -> Result<ConversationReadResult, ApiError> {
        let session_id = request.session_id.clone();
        let result = self.read_conversation_inner(request).await;
        let mut result = self.with_branch_copy(&session_id, result)?;
        self.project_guard_states(std::slice::from_mut(&mut result.conversation));
        Ok(result)
    }

    async fn read_conversation_inner(
        &self,
        request: ConversationReadRequest,
    ) -> Result<ConversationReadResult, ApiError> {
        let tool = session_tool(&request.session_id)?;
        if tool == vibe_protocol::ToolKind::Pi {
            return self.read_pi_conversation(&request.session_id).await;
        }
        if tool == vibe_protocol::ToolKind::Antigravity {
            return self.read_agy_conversation(&request.session_id).await;
        }
        if let Some(result) = self
            .read_post_prompt_conversation(&request.session_id)
            .await?
        {
            return Ok(result);
        }
        let runtime = self
            .session_runtime(tool, &request.session_id)?
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "tool integration is unavailable",
                    false,
                )
            })?;
        let requested_session = request.session_id.clone();
        let session_id = request.session_id;
        let home = runtime.home.clone();
        let native_discovery = Arc::clone(&self.native_discovery);
        let launch_config =
            self.conversation_launch_config(tool, &runtime.home, &self.model_config_launches());
        let key = format!(
            "{}:{}",
            conversation_read_key(tool, &runtime),
            session_id.as_str()
        );
        let result = self
            .detail_reads
            .read(key, move || match tool {
                vibe_protocol::ToolKind::Codex => {
                    read_codex_with_empty(&runtime, &session_id, &native_discovery)
                }
                vibe_protocol::ToolKind::Claude => {
                    read_claude_with_empty(&runtime, &session_id, &native_discovery)
                }
                vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => {
                    Err(crate::tool_not_integrated())
                }
            })
            .await;
        let mut result = match result {
            Ok(result) => result,
            Err(error)
                if tool == vibe_protocol::ToolKind::Codex && error.code == ErrorCode::NotFound =>
            {
                let Some((conversation, _)) = self
                    .embedded_empty_codex(Some(&requested_session))
                    .await?
                    .pop()
                else {
                    return Err(error);
                };
                ConversationReadResult {
                    conversation,
                    history: Some(vibe_protocol::ConversationHistory {
                        messages: Vec::new(),
                        diagnostics: Vec::new(),
                        truncated: false,
                    }),
                    error_detail: None,
                    record_too_large: false,
                }
            }
            Err(error) => return Err(error),
        };
        result.conversation.launch_config = launch_config;
        self.refresh_config_file_states(
            tool,
            &home,
            std::slice::from_mut(&mut result.conversation),
        )
        .await;
        result.conversation.display_name = self
            .workspace_preferences()?
            .session_names
            .get(result.conversation.session_id.as_str())
            .cloned();
        self.refresh_claude_status(&mut result.conversation).await?;
        self.refresh_claude_send_capability(&mut result.conversation)
            .await?;
        if result.conversation.status != ConversationRuntimeStatus::Failed {
            result.error_detail = None;
        }
        self.observe_terminal_reply(&result.conversation, super::confirmed_message_id(&result));
        self.mark_embedded_terminals(std::slice::from_mut(&mut result.conversation))?;
        Ok(result)
    }

    pub(super) async fn send_conversation(
        &self,
        request: ConversationSendRequest,
    ) -> Result<ConversationSendResult, ApiError> {
        self.send_conversation_owned(request, None).await
    }

    pub(super) async fn send_conversation_owned(
        &self,
        request: ConversationSendRequest,
        owner: Option<uuid::Uuid>,
    ) -> Result<ConversationSendResult, ApiError> {
        let operation = self.session_operation(&request.session_id);
        let _operation = operation.lock().await;
        self.send_conversation_owned_locked(request, owner).await
    }

    pub(super) async fn send_conversation_owned_locked(
        &self,
        request: ConversationSendRequest,
        owner: Option<uuid::Uuid>,
    ) -> Result<ConversationSendResult, ApiError> {
        self.refuse_while_compacting(&request.session_id)?;
        if let Some(result) = self.begin_or_replay_owned(
            "conversation.send",
            request.session_id.as_str(),
            None,
            request.operation_id,
            &request,
            owner,
        )? {
            return decode_receipt(result);
        }
        let operation_id = request.operation_id;
        let outcome = async {
            if let Some(device) = owner {
                self.check_interaction_device(device)?;
            }
            let tool = session_tool(&request.session_id)?;
            if tool == vibe_protocol::ToolKind::Pi {
                self.send_pi_conversation(&request).await
            } else if tool == vibe_protocol::ToolKind::Antigravity {
                // ADR0408: typed into its verified built-in terminal and confirmed by its record.
                self.send_agy_conversation(&request).await
            } else if tool == vibe_protocol::ToolKind::Claude {
                self.send_claude_conversation(&request, owner).await
            } else {
                self.send_codex_conversation(&request, owner).await
            }
        }
        .await;
        self.finish_conversation_action(operation_id, outcome)
    }

    async fn send_claude_conversation(
        &self,
        request: &ConversationSendRequest,
        owner: Option<uuid::Uuid>,
    ) -> Result<ConversationSendResult, ApiError> {
        let runtime = self
            .session_runtime(vibe_protocol::ToolKind::Claude, &request.session_id)?
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "Claude integration is unavailable",
                    false,
                )
            })?;
        let target = request.session_id.clone();
        let read_runtime = runtime.clone();
        let discovery = Arc::clone(&self.native_discovery);
        tokio::task::spawn_blocking(move || {
            read_claude_with_empty(&read_runtime, &target, &discovery).map(|_| ())
        })
        .await
        .map_err(|_| internal_error())??;
        self.send_via_claude_bridge(&runtime, request, owner).await
    }

    pub(super) async fn stop_conversation(
        &self,
        request: ConversationStopRequest,
    ) -> Result<ConversationStopResult, ApiError> {
        self.stop_conversation_owned(request, None).await
    }

    pub(super) async fn stop_conversation_owned(
        &self,
        request: ConversationStopRequest,
        owner: Option<uuid::Uuid>,
    ) -> Result<ConversationStopResult, ApiError> {
        let operation = self.session_operation(&request.session_id);
        let _operation = operation.lock().await;
        if let Some(device) = owner {
            self.check_interaction_device(device)?;
        }
        if let Some(result) = self.begin_or_replay_owned(
            "conversation.stop",
            request.session_id.as_str(),
            None,
            request.operation_id,
            &request,
            owner,
        )? {
            return decode_receipt(result);
        }
        let operation_id = request.operation_id;
        let outcome = async {
            let tool = session_tool(&request.session_id)?;
            match tool {
                vibe_protocol::ToolKind::Claude => {
                    return self.stop_claude_conversation(&request, owner).await;
                }
                vibe_protocol::ToolKind::Pi => {
                    return self.stop_pi_conversation(&request, owner).await;
                }
                vibe_protocol::ToolKind::Antigravity => {
                    return self.stop_agy_conversation(&request, owner).await;
                }
                vibe_protocol::ToolKind::Codex => {}
            }
            self.stop_codex_conversation(&request, owner).await
        }
        .await;
        self.finish_conversation_action(operation_id, outcome)
    }

    pub(super) async fn conversation_process(
        &self,
        session_id: vibe_protocol::ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        self.session_process_identity(session_id, false, false)
            .await
    }

    /// Display-only [`Self::conversation_process`]: a Claude process is located in the shared
    /// recent agent list (ADR0515/ADR0526); its start identity is still verified fresh.
    pub(super) async fn conversation_process_display(
        &self,
        session_id: vibe_protocol::ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        self.session_process_identity(session_id, false, true).await
    }

    /// ADR0359: the unique native writer, which may be a shared daemon owning other threads.
    /// Only for read-only boundaries such as continuation; never for terminate/guard/close.
    pub(super) async fn conversation_writer_process(
        &self,
        session_id: vibe_protocol::ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        self.session_process_identity(session_id, true, false).await
    }

    async fn session_process_identity(
        &self,
        session_id: vibe_protocol::ToolSessionId,
        writer: bool,
        display: bool,
    ) -> Result<ProcessIdentity, ApiError> {
        let tool = session_tool(&session_id)?;
        if tool == vibe_protocol::ToolKind::Pi {
            return self.pi_session_process(&session_id).await;
        }
        if tool == vibe_protocol::ToolKind::Antigravity {
            return self.agy_session_process(&session_id).await;
        }
        self.reject_owned_codex_process_route(&session_id).await?;
        let runtime = self.session_runtime(tool, &session_id)?.ok_or_else(|| {
            ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "tool integration is unavailable",
                false,
            )
        })?;
        let target = tokio::task::spawn_blocking(move || match tool {
            vibe_protocol::ToolKind::Codex => {
                let adapter = codex_adapter(&runtime)?;
                let session = find_codex_session(&adapter, &session_id)?;
                let identity = if writer {
                    adapter.session_writer_process(session.native_id)
                } else {
                    adapter.session_process(session.native_id)
                };
                Ok(identity
                    .map_err(codex_api_error)?
                    .map(|identity| (identity.process_id, Some(identity))))
            }
            vibe_protocol::ToolKind::Claude => {
                let adapter = claude_adapter(&runtime)?;
                let session = find_claude_session(&runtime, &session_id)?;
                let pid = if display {
                    adapter.session_process_id_recent(session.native_id)
                } else {
                    adapter.session_process_id(session.native_id)
                };
                Ok(pid.map_err(claude_api_error)?.map(|pid| (pid, None)))
            }
            vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => {
                Err(crate::tool_not_integrated())
            }
        })
        .await
        .map_err(|_| internal_error())??
        .ok_or_else(|| {
            ApiError::new(
                ErrorCode::StaleTarget,
                "session process is no longer active",
                true,
            )
        })?;
        let current =
            self.hook_processes.identity(target.0).await.map_err(|_| {
                ApiError::new(ErrorCode::StaleTarget, "session process changed", true)
            })?;
        if target.1.is_some_and(|expected| current != expected) {
            return Err(ApiError::new(
                ErrorCode::StaleTarget,
                "session process changed",
                true,
            ));
        }
        Ok(current)
    }

    pub(super) async fn terminate_preview(
        &self,
        request: ConversationTerminatePreviewRequest,
    ) -> Result<ConversationTerminatePreviewResult, ApiError> {
        let process = self.conversation_process(request.session_id).await?;
        Ok(ConversationTerminatePreviewResult {
            process: ConversationProcessIdentity {
                process_id: process.process_id,
                started_at: process.started_at.to_string(),
            },
        })
    }

    pub(super) async fn terminate_conversation(
        &self,
        request: ConversationTerminateRequest,
    ) -> Result<ConversationTerminateResult, ApiError> {
        let operation = self.session_operation(&request.session_id);
        let _operation = operation.lock().await;
        if let Some(result) = self.begin_or_replay(
            "conversation.terminate",
            request.session_id.as_str(),
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let operation_id = request.operation_id;
        let outcome = async {
            let session_id = request.session_id.clone();
            let identity = self.conversation_process(session_id.clone()).await?;
            // Serialize the confirmed process exit with guard failure observation and retry
            // submission. Once this lock is held no continuation can cross into the tool before
            // the matching guard is persistently disabled below.
            let _guard_operation = self.guard_operations.lock().await;
            self.disable_guard_locked(&session_id)?;
            self.disable_session_automations_locked(&session_id).await?;
            terminate_confirmed_process(&self.hook_processes, identity, &request.expected_process)
                .await?;
            let mut ended = false;
            for _ in 0..40 {
                match self.hook_processes.identity(identity.process_id).await {
                    Err(error) if error.code == PlatformErrorCode::NotFound => {
                        ended = true;
                        break;
                    }
                    Ok(current) if current != identity => {
                        ended = true;
                        break;
                    }
                    Err(_) => break,
                    Ok(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
            if !ended {
                return Err(ApiError::new(
                    ErrorCode::OutcomeUnknown,
                    "process exit was not confirmed",
                    true,
                ));
            }
            self.disable_guard_locked(&session_id)?;
            self.discovery_reads.invalidate();
            Ok(ConversationTerminateResult { accepted: true })
        }
        .await;
        self.finish_conversation_action(operation_id, outcome)
    }

    pub(super) async fn fork_conversation(
        &self,
        request: ConversationForkRequest,
    ) -> Result<ConversationForkResult, ApiError> {
        if let Some(result) = self.begin_or_replay(
            "conversation.fork",
            request.session_id.as_str(),
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let operation_id = request.operation_id;
        let outcome = async {
            let tool = session_tool(&request.session_id)?;
            if tool != vibe_protocol::ToolKind::Codex {
                return Err(ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "this tool does not confirm direct fork delivery",
                    false,
                ));
            }
            self.reject_owned_codex_process_route(&request.session_id)
                .await?;
            let runtime = self
                .session_runtime(tool, &request.session_id)?
                .ok_or_else(|| {
                    ApiError::new(
                        ErrorCode::CapabilityUnavailable,
                        "tool integration is unavailable",
                        false,
                    )
                })?;
            tokio::task::spawn_blocking(move || {
                let adapter = codex_adapter(&runtime)?;
                let session = find_codex_session(&adapter, &request.session_id)?;
                let mut server = adapter.connect().map_err(codex_api_error)?;
                let native_session_id = server
                    .fork(session.native_id, &request.native_turn_id, request.before)
                    .map_err(codex_api_error)?;
                Ok(ConversationForkResult { native_session_id })
            })
            .await
            .map_err(|_| internal_error())?
        }
        .await;
        self.finish_conversation_action(operation_id, outcome)
    }
}

pub(super) async fn terminate_confirmed_process<P: ProcessPlatform>(
    processes: &P,
    identity: ProcessIdentity,
    expected: &ConversationProcessIdentity,
) -> Result<(), ApiError> {
    let expected_start = expected
        .started_at
        .parse::<u64>()
        .map_err(|_| invalid_request("invalid process identity"))?;
    if expected.process_id != identity.process_id || expected_start != identity.started_at {
        return Err(ApiError::new(
            ErrorCode::StaleTarget,
            "session process changed since confirmation",
            false,
        ));
    }
    processes
        .terminate_process(identity)
        .await
        .map_err(|error| match error.code {
            PlatformErrorCode::IdentityMismatch | PlatformErrorCode::NotFound => {
                ApiError::new(ErrorCode::StaleTarget, "session process changed", false)
            }
            PlatformErrorCode::PermissionDenied => ApiError::new(
                ErrorCode::Forbidden,
                "process termination was rejected",
                false,
            ),
            _ => ApiError::new(
                ErrorCode::OutcomeUnknown,
                "process termination result is unknown",
                true,
            ),
        })
}

pub(super) fn discover_codex_conversations(
    runtime: &ToolRuntimeConfig,
    discovery: &NativeDiscoveryCaches,
) -> Result<Vec<ConversationSummary>, ApiError> {
    discover_codex_conversations_scoped(runtime, discovery, true, None)
}

type CodexActiveIds = Option<Result<HashSet<uuid::Uuid>, CodexError>>;
pub(super) type PresenceLockOwners = std::collections::HashMap<uuid::Uuid, Vec<ProcessIdentity>>;

/// ADR0517: how long a display lock-owner scan may be reused while nothing changed.
pub(super) const LOCK_PROBE_REUSE: Duration = Duration::from_secs(6);

/// The last display lock-owner scan and what it was taken against (ADR0517).
pub(super) struct LockProbeSnapshot {
    at: Instant,
    key: LockProbeKey,
    locks: PrefetchedLocks,
}

#[derive(PartialEq, Eq)]
struct LockProbeKey {
    events: u64,
    reads_epoch: u64,
    /// Each probed directory with its modification time; creating or removing a lock file
    /// changes it, so a new session is always scanned immediately.
    directories: Vec<(PathBuf, Option<std::time::SystemTime>)>,
}

impl ServiceState {
    pub(super) fn note_lock_event(&self) {
        self.lock_events
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Display-only lock owners: reuses the previous `lsof` scan for up to
    /// [`LOCK_PROBE_REUSE`] while every lock directory, the read epoch and the Hook event counter
    /// are unchanged and every listed Codex/agy/pi holder still runs (ADR0517, ADR0527).
    /// Errors are never reused; mutation paths keep their own fresh probes.
    pub(super) async fn prefetch_active_locks_reusing(
        &self,
        runtimes: &[ToolRuntimeConfig],
        agy_presence: Option<PathBuf>,
        pi_presence: Option<PathBuf>,
    ) -> PrefetchedLocks {
        let mut directories: Vec<PathBuf> = runtimes
            .iter()
            .filter_map(|runtime| codex_adapter(runtime).ok())
            .map(|adapter| adapter.home().join("thread-writer-locks"))
            .collect();
        // ADR0527: a Codex thread lock released by a still-running daemon, or an existing lock
        // file re-opened on resume, changes neither the directory nor any holder; such display
        // changes may lag by at most LOCK_PROBE_REUSE. New sessions create a file and are seen
        // at once, exited holders fail the liveness check, and Vibe's own close/switch paths
        // bump the read epoch.
        directories.extend(agy_presence.iter().cloned());
        directories.extend(pi_presence.iter().cloned());
        let key = LockProbeKey {
            events: self.lock_events.load(std::sync::atomic::Ordering::Relaxed),
            reads_epoch: self.discovery_reads.epoch(),
            directories: directories
                .into_iter()
                .map(|directory| {
                    let modified = std::fs::metadata(&directory)
                        .and_then(|metadata| metadata.modified())
                        .ok();
                    (directory, modified)
                })
                .collect(),
        };
        if let Ok(cached) = self.lock_probe.lock()
            && let Some(snapshot) = cached.as_ref()
            && snapshot.at.elapsed() < LOCK_PROBE_REUSE
            && snapshot.key == key
            && snapshot.locks.codex_active.len() == runtimes.len()
            && snapshot.locks.owners_still_running()
        {
            return snapshot.locks.clone();
        }
        let at = Instant::now();
        let (agy_probed, pi_probed) = (agy_presence.is_some(), pi_presence.is_some());
        let locks = prefetch_active_locks(runtimes, agy_presence, pi_presence).await;
        let reusable = locks.reusable()
            && (!agy_probed || locks.agy_owners.is_some())
            && (!pi_probed || locks.pi_owners.is_some());
        if let Ok(mut cached) = self.lock_probe.lock() {
            *cached = reusable.then(|| LockProbeSnapshot {
                at,
                key,
                locks: locks.clone(),
            });
        }
        locks
    }
}

#[derive(Clone)]
pub(super) struct PrefetchedLocks {
    codex_active: Vec<CodexActiveIds>,
    /// Every process holding a Codex thread lock in this scan, for reuse liveness (ADR0527).
    codex_holders: Vec<ProcessIdentity>,
    pub(super) agy_owners: Option<PresenceLockOwners>,
    pi_owners: Option<PresenceLockOwners>,
}

impl PrefetchedLocks {
    /// Only a complete Codex scan may be reused: an unavailable Home is retried next pass.
    fn reusable(&self) -> bool {
        self.codex_active
            .iter()
            .all(|active| matches!(active, Some(Ok(_))))
    }

    /// A holder that exited releases its lock without touching the directory.
    fn owners_still_running(&self) -> bool {
        let mut checked = HashSet::new();
        [&self.agy_owners, &self.pi_owners]
            .into_iter()
            .flatten()
            .flat_map(|owners| owners.values().flatten())
            .chain(&self.codex_holders)
            .filter(|owner| checked.insert(**owner))
            .all(|owner| vibe_platform::process_still_running(*owner))
    }
}

fn parse_uuid_lock_owners(
    owners: Result<
        std::collections::HashMap<String, Vec<ProcessIdentity>>,
        vibe_platform::PlatformError,
    >,
) -> Option<PresenceLockOwners> {
    let owners = owners.ok()?;
    Some(
        owners
            .into_iter()
            .filter_map(|(stem, processes)| {
                let id = uuid::Uuid::parse_str(&stem).ok()?;
                (stem == id.hyphenated().to_string()).then_some((id, processes))
            })
            .collect(),
    )
}

/// Probes live lock owners for every Codex Home, agy presence directory, and pi presence
/// directory in one platform scan (ADR0420). `None` leaves that source to probe itself.
async fn prefetch_active_locks(
    runtimes: &[ToolRuntimeConfig],
    agy_presence: Option<PathBuf>,
    pi_presence: Option<PathBuf>,
) -> PrefetchedLocks {
    let count = runtimes.len();
    if count == 0 && agy_presence.is_none() && pi_presence.is_none() {
        return PrefetchedLocks {
            codex_active: Vec::new(),
            codex_holders: Vec::new(),
            agy_owners: None,
            pi_owners: None,
        };
    }
    let runtimes = runtimes.to_vec();
    let probe = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let codex_dirs: Vec<Option<PathBuf>> = runtimes
            .iter()
            .map(|runtime| {
                codex_adapter(runtime)
                    .ok()
                    .map(|adapter| adapter.home().join("thread-writer-locks"))
            })
            .collect();
        let mut all_dirs: Vec<PathBuf> = Vec::new();
        let mut codex_slots: Vec<Option<usize>> = Vec::with_capacity(count);
        for dir in codex_dirs {
            if let Some(dir) = dir {
                codex_slots.push(Some(all_dirs.len()));
                all_dirs.push(dir);
            } else {
                codex_slots.push(None);
            }
        }
        let agy_slot = agy_presence.map(|dir| {
            let slot = all_dirs.len();
            all_dirs.push(dir);
            slot
        });
        let pi_slot = pi_presence.map(|dir| {
            let slot = all_dirs.len();
            all_dirs.push(dir);
            slot
        });
        let dir_refs: Vec<&std::path::Path> = all_dirs.iter().map(PathBuf::as_path).collect();
        let mut scanned = vibe_platform::lock_owners_many(&dir_refs)
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>();
        let mut codex_holders = Vec::new();
        let codex_active = codex_slots
            .into_iter()
            .map(|slot| {
                slot.and_then(|index| scanned.get_mut(index)?.take())
                    .map(|result| {
                        result
                            .map(|owners| {
                                owners
                                    .into_iter()
                                    .filter_map(|(name, holders)| {
                                        codex_holders.extend(holders);
                                        uuid::Uuid::parse_str(&name).ok()
                                    })
                                    .collect()
                            })
                            .map_err(|_| CodexError::ReadState)
                    })
            })
            .collect::<Vec<_>>();
        let agy_owners = agy_slot
            .and_then(|index| scanned.get_mut(index)?.take())
            .and_then(parse_uuid_lock_owners);
        let pi_owners = pi_slot
            .and_then(|index| scanned.get_mut(index)?.take())
            .and_then(parse_uuid_lock_owners);
        reads::phase("locks", "active_probe_batch", started);
        PrefetchedLocks {
            codex_active,
            codex_holders,
            agy_owners,
            pi_owners,
        }
    });
    match tokio::time::timeout(CONVERSATION_SOURCE_DISCOVERY_TIMEOUT, probe).await {
        Ok(Ok(result)) if result.codex_active.len() == count => result,
        _ => PrefetchedLocks {
            codex_active: (0..count).map(|_| None).collect(),
            codex_holders: Vec::new(),
            agy_owners: None,
            pi_owners: None,
        },
    }
}

fn discover_codex_conversations_scoped(
    runtime: &ToolRuntimeConfig,
    discovery: &NativeDiscoveryCaches,
    allow_native: bool,
    active_ids: CodexActiveIds,
) -> Result<Vec<ConversationSummary>, ApiError> {
    let started = Instant::now();
    let adapter = codex_adapter(runtime)?;
    reads::phase("codex", "tool_probe", started);
    let started = Instant::now();
    let active_ids = active_ids
        .unwrap_or_else(|| adapter.active_session_ids())
        .map_err(codex_api_error)?;
    reads::phase("codex", "active_probe", started);
    let started = Instant::now();
    // Only inspect live writer identities; the adapter excludes native internal subagents from
    // this list even when the shared daemon still holds their locks.
    let cache = discovery.codex(adapter.home())?;
    let mut cache = cache.lock().map_err(|_| internal_error())?;
    let sessions = adapter
        .discover_active_sessions_cached(&active_ids, &mut cache)
        .map_err(codex_api_error)?;
    let missing = cache.unrecorded_ids(&active_ids);
    drop(cache);
    reads::phase("codex", "file_read", started);
    let started = Instant::now();
    let mut server = if !allow_native || sessions.is_empty() {
        None
    } else {
        adapter.connect().ok()
    };
    let mut result = sessions
        .into_iter()
        .enumerate()
        .map(|(index, session)| {
            let turn = if index < 8 {
                match server
                    .as_mut()
                    .map(|server| server.latest_turn(session.native_id))
                {
                    Some(Ok(turn)) => turn,
                    Some(Err(_)) => {
                        server = None;
                        None
                    }
                    None => None,
                }
            } else {
                None
            };
            let status =
                turn.as_ref()
                    .map_or(ConversationRuntimeStatus::Unknown, |turn| {
                        match turn.status {
                            CodexTurnStatus::InProgress => ConversationRuntimeStatus::InProgress,
                            CodexTurnStatus::Completed => ConversationRuntimeStatus::Completed,
                            CodexTurnStatus::Interrupted => ConversationRuntimeStatus::Idle,
                            CodexTurnStatus::Failed => ConversationRuntimeStatus::Failed,
                        }
                    });
            let native_turn_id = turn.map(|turn| turn.id);
            Ok(ConversationSummary {
                completion_pending: false,
                not_started: false,
                embedded_terminal: vibe_integrations::is_embedded_terminal_origin(
                    session.originator.as_deref(),
                ),
                guard_enabled: false,
                display_name: None,
                config_file_state: None,
                session_config: None,
                launch_config: None,
                latest_message_id: session.latest_message_id,
                session_id: session.id,
                tool: vibe_protocol::ToolKind::Codex,
                working_directory: session.working_directory,
                created_at: session.created_at,
                updated_at: session.updated_at,
                preview: session.last_user_preview,
                status,
                actions: ConversationActions {
                    send_unavailable_reason: None,
                    send: allow_native,
                    stop: allow_native,
                    fork: allow_native,
                    guard: conversation_guard_available(
                        vibe_protocol::ToolKind::Codex,
                        allow_native,
                    ),
                },
                native_turn_id,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    if allow_native
        && !missing.is_empty()
        && let Ok(empty) = discover_empty_codex(&adapter, discovery, &active_ids, &missing)
    {
        result.extend(empty);
    }
    reads::phase("codex", "native_query", started);
    Ok(result)
}

// Called only by the read pool's blocking worker. Supplemental failures never hide file sessions.
fn discover_empty_codex(
    adapter: &CodexAdapter,
    discovery: &NativeDiscoveryCaches,
    active_ids: &std::collections::HashSet<uuid::Uuid>,
    missing: &std::collections::HashSet<uuid::Uuid>,
) -> Result<Vec<ConversationSummary>, ApiError> {
    let observer = discovery.empty_codex(adapter.home())?;
    let empty = tokio::runtime::Handle::current()
        .block_on(observer.discover(adapter, missing))
        .map_err(|_| internal_error())?;
    // Re-index after native reads: a first prompt may have created a rollout meanwhile.
    let cache = discovery.codex(adapter.home())?;
    let mut cache = cache.lock().map_err(|_| internal_error())?;
    adapter
        .discover_active_sessions_cached(active_ids, &mut cache)
        .map_err(codex_api_error)?;
    let still_missing = cache.unrecorded_ids(active_ids);
    let still_active = adapter.active_session_ids().map_err(codex_api_error)?;
    Ok(empty
        .into_iter()
        .filter(|item| {
            still_missing.contains(&item.native_id) && still_active.contains(&item.native_id)
        })
        .map(|item| empty_codex_summary(adapter, item))
        .collect())
}

fn empty_codex_summary(
    adapter: &CodexAdapter,
    item: vibe_integrations::EmptyCodexSession,
) -> ConversationSummary {
    empty_native_summary(
        vibe_protocol::ToolKind::Codex,
        adapter.home(),
        item.native_id,
        item.working_directory,
        vibe_integrations::is_embedded_terminal_origin(item.originator.as_deref()),
    )
}

pub(super) fn empty_native_summary(
    tool: vibe_protocol::ToolKind,
    home: &std::path::Path,
    id: uuid::Uuid,
    working_directory: PathBuf,
    embedded_terminal: bool,
) -> ConversationSummary {
    let name = tool.as_str();
    ConversationSummary {
        completion_pending: false,
        not_started: true,
        embedded_terminal,
        guard_enabled: false,
        display_name: None,
        latest_message_id: None,
        launch_config: None,
        config_file_state: None,
        session_config: None,
        session_id: vibe_protocol::ToolSessionId::parse(format!(
            "{name}:{}:{id}",
            vibe_integrations::session_home_digest(home)
        ))
        .expect("validated native identity"),
        tool,
        working_directory,
        created_at: None,
        updated_at: None,
        preview: String::new(),
        status: ConversationRuntimeStatus::Idle,
        native_turn_id: None,
        actions: ConversationActions {
            send_unavailable_reason: None,
            send: true,
            stop: false,
            fork: false,
            guard: tool == vibe_protocol::ToolKind::Codex,
        },
    }
}

// Only the explicit send path calls this helper, on its blocking worker. Discovery remains read-only.
pub(super) fn send_empty_codex(
    adapter: &CodexAdapter,
    request: &ConversationSendRequest,
) -> Result<ConversationSendResult, ApiError> {
    send_empty_codex_input(adapter, request, &[])
}

pub(super) fn send_empty_codex_input(
    adapter: &CodexAdapter,
    request: &ConversationSendRequest,
    images: &[String],
) -> Result<ConversationSendResult, ApiError> {
    let id = adapter
        .native_session_id(&request.session_id)
        .map_err(codex_api_error)?;
    tokio::runtime::Handle::current().block_on(async {
        let native = vibe_integrations::LiveCodex::connect(adapter)
            .await
            .map_err(empty_codex_identity_error)?;
        let native_action_id = native
            .start_empty_turn_with_images(
                adapter,
                id,
                request
                    .operation_id
                    .to_string()
                    .parse()
                    .map_err(|_| internal_error())?,
                &request.text,
                images,
            )
            .await
            .map_err(empty_codex_api_error)?;
        Ok(ConversationSendResult {
            accepted: true,
            native_action_id,
            session_id: None,
        })
    })
}

fn empty_codex_api_error(error: vibe_integrations::LiveCodexError) -> ApiError {
    use vibe_integrations::LiveCodexError as E;
    match error {
        E::OutcomeUnknown | E::Disconnected => {
            ApiError::outcome_unknown("Codex first message could not be confirmed")
        }
        E::StaleRequest => ApiError::new(
            ErrorCode::StaleTarget,
            "Codex empty session changed; refresh before sending",
            false,
        ),
        E::Rejected => ApiError::new(
            ErrorCode::Conflict,
            "Codex rejected the first message",
            false,
        ),
        E::Unavailable | E::Incompatible => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "Codex native session connection is unavailable",
            false,
        ),
    }
}

fn read_codex_with_empty(
    runtime: &ToolRuntimeConfig,
    session_id: &vibe_protocol::ToolSessionId,
    discovery: &NativeDiscoveryCaches,
) -> Result<ConversationReadResult, ApiError> {
    match read_codex_conversation(runtime, session_id) {
        Err(error) if error.code == ErrorCode::NotFound => {}
        result => return result,
    }
    codex_adapter(runtime)?
        .native_session_id(session_id)
        .map_err(codex_api_error)?;
    let empty = discover_codex_conversations(runtime, discovery)?
        .into_iter()
        .find(|session| session.not_started && session.session_id == *session_id);
    if let Some(conversation) = empty {
        // A racing first prompt always hands back to the normal, independently validated path.
        let adapter = codex_adapter(runtime)?;
        if adapter
            .read_session(session_id)
            .map_err(codex_api_error)?
            .is_some()
        {
            return read_codex_conversation(runtime, session_id);
        }
        return Ok(ConversationReadResult {
            error_detail: None,
            record_too_large: false,
            conversation,
            history: Some(vibe_protocol::ConversationHistory {
                messages: Vec::new(),
                diagnostics: Vec::new(),
                truncated: false,
            }),
        });
    }
    read_codex_conversation(runtime, session_id)
}

fn discover_tool_source(
    tool: vibe_protocol::ToolKind,
    runtime: &ToolRuntimeConfig,
    discovery: &NativeDiscoveryCaches,
    allow_native: bool,
    active_ids: CodexActiveIds,
    claude_epoch: u64,
) -> Result<Vec<ConversationSummary>, ApiError> {
    match tool {
        vibe_protocol::ToolKind::Codex => {
            discover_codex_conversations_scoped(runtime, discovery, allow_native, active_ids)
        }
        vibe_protocol::ToolKind::Claude => {
            discover_claude_conversations_with_epoch(runtime, false, discovery, Some(claude_epoch))
        }
        vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => {
            Err(crate::tool_not_integrated())
        }
    }
}

pub(super) fn discover_claude_conversations(
    runtime: &ToolRuntimeConfig,
    hook_available: bool,
    discovery: &NativeDiscoveryCaches,
) -> Result<Vec<ConversationSummary>, ApiError> {
    discover_claude_conversations_with_epoch(runtime, hook_available, discovery, None)
}

fn discover_claude_conversations_with_epoch(
    runtime: &ToolRuntimeConfig,
    hook_available: bool,
    discovery: &NativeDiscoveryCaches,
    empty_agents_epoch: Option<u64>,
) -> Result<Vec<ConversationSummary>, ApiError> {
    let started = Instant::now();
    let adapter = claude_adapter(runtime)?;
    reads::phase("claude", "tool_probe", started);
    let started = Instant::now();
    let agents = match empty_agents_epoch {
        Some(epoch) => {
            let cache = discovery.claude(adapter.home())?;
            adapter
                .probe_agents_cached(&cache, epoch)
                .map_err(claude_api_error)?
        }
        None => adapter.agents().map_err(claude_api_error)?,
    };
    let active_ids = agents.iter().map(|agent| agent.session_id).collect();
    reads::phase("claude", "active_probe", started);
    let started = Instant::now();
    // The agent probe already proves which sessions are open, so unrelated history is never opened
    // for the bounded summary list.
    let cache = discovery.claude(adapter.home())?;
    let mut cache = cache.lock().map_err(|_| internal_error())?;
    let sessions = adapter
        .discover_active_sessions_cached(&active_ids, &mut cache)
        .map_err(claude_api_error)?;
    let missing = cache.unrecorded_ids(&active_ids);
    drop(cache);
    let mut result = sessions
        .into_iter()
        .map(|session| ConversationSummary {
            completion_pending: false,
            not_started: false,
            embedded_terminal: false,
            guard_enabled: false,
            display_name: None,
            config_file_state: None,
            session_config: None,
            launch_config: None,
            latest_message_id: session.latest_message_id,
            session_id: session.id,
            tool: vibe_protocol::ToolKind::Claude,
            working_directory: session.working_directory,
            created_at: session.created_at,
            updated_at: session.updated_at,
            preview: session.last_user_preview,
            status: ConversationRuntimeStatus::Unknown,
            actions: ConversationActions {
                send_unavailable_reason: None,
                send: hook_available,
                stop: false,
                fork: false,
                guard: conversation_guard_available(vibe_protocol::ToolKind::Claude, false),
            },
            native_turn_id: None,
        })
        .collect::<Vec<_>>();
    if !missing.is_empty()
        && let Ok(empty) = discover_empty_claude(&adapter, discovery, &agents, &missing)
    {
        result.extend(empty);
    }
    reads::phase("claude", "file_read", started);
    Ok(result)
}

fn discover_empty_claude(
    adapter: &ClaudeAdapter,
    discovery: &NativeDiscoveryCaches,
    agents: &[vibe_integrations::ClaudeAgent],
    missing: &std::collections::HashSet<uuid::Uuid>,
) -> Result<Vec<ConversationSummary>, ApiError> {
    let candidates = tokio::runtime::Handle::current()
        .block_on(async {
            tokio::time::timeout(Duration::from_millis(1500), async {
                let mut verified = Vec::new();
                for agent in agents
                    .iter()
                    .filter(|agent| {
                        missing.contains(&agent.session_id)
                            && agent.kind == vibe_integrations::ClaudeAgentKind::Interactive
                            && agents
                                .iter()
                                .filter(|other| other.process_id == agent.process_id)
                                .count()
                                == 1
                    })
                    .take(32)
                {
                    if adapter.verify_empty_agent(agent).await.is_ok() {
                        verified.push(agent.clone());
                    }
                }
                verified
            })
            .await
        })
        .map_err(|_| internal_error())?;
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let current = adapter.agents().map_err(claude_api_error)?;
    let active = current.iter().map(|agent| agent.session_id).collect();
    let cache = discovery.claude(adapter.home())?;
    let mut cache = cache.lock().map_err(|_| internal_error())?;
    adapter
        .discover_active_sessions_cached(&active, &mut cache)
        .map_err(claude_api_error)?;
    let missing = cache.unrecorded_ids(&active);
    Ok(candidates
        .into_iter()
        .filter(|agent| {
            missing.contains(&agent.session_id)
                && current.contains(agent)
                && current
                    .iter()
                    .filter(|other| other.process_id == agent.process_id)
                    .count()
                    == 1
        })
        .map(|agent| {
            empty_native_summary(
                vibe_protocol::ToolKind::Claude,
                adapter.home(),
                agent.session_id,
                agent.working_directory,
                false,
            )
        })
        .collect())
}

fn read_claude_with_empty(
    runtime: &ToolRuntimeConfig,
    session_id: &vibe_protocol::ToolSessionId,
    discovery: &NativeDiscoveryCaches,
) -> Result<ConversationReadResult, ApiError> {
    match read_claude_conversation(runtime, session_id) {
        Err(error) if error.code == ErrorCode::NotFound => {}
        result => return result,
    }
    let adapter = claude_adapter(runtime)?;
    if !adapter.owns_session(session_id) {
        return Err(invalid_request("Claude home identity is invalid"));
    }
    let empty = discover_claude_conversations(runtime, false, discovery)?
        .into_iter()
        .find(|session| session.not_started && session.session_id == *session_id);
    if let Some(conversation) = empty {
        if adapter
            .read_session(session_id)
            .map_err(claude_api_error)?
            .is_some()
        {
            return read_claude_conversation(runtime, session_id);
        }
        return Ok(ConversationReadResult {
            conversation,
            error_detail: None,
            record_too_large: false,
            history: Some(vibe_protocol::ConversationHistory {
                messages: Vec::new(),
                diagnostics: Vec::new(),
                truncated: false,
            }),
        });
    }
    read_claude_conversation(runtime, session_id)
}

pub(super) fn read_codex_conversation(
    runtime: &ToolRuntimeConfig,
    session_id: &vibe_protocol::ToolSessionId,
) -> Result<ConversationReadResult, ApiError> {
    let started = Instant::now();
    let adapter = codex_adapter(runtime)?;
    reads::phase("codex", "tool_probe", started);
    let started = Instant::now();
    let session = adapter
        .read_session(session_id)
        .map_err(codex_api_error)?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "conversation was not found", false))?;
    reads::phase("codex", "file_read", started);
    let started = Instant::now();
    // Native text remains readable when app-server is temporarily unavailable.
    let turn = adapter
        .connect()
        .ok()
        .and_then(|mut server| server.latest_turn(session.native_id).ok());
    reads::phase("codex", "native_query", started);
    Ok(project_codex_record(session, turn.ok_or(())))
}

pub(super) fn project_codex_record(
    session: CodexSessionSummary,
    turn: Result<Option<super::CodexTurn>, ()>,
) -> ConversationReadResult {
    let status = match turn.as_ref() {
        Ok(Some(turn)) => match turn.status {
            CodexTurnStatus::InProgress => ConversationRuntimeStatus::InProgress,
            CodexTurnStatus::Completed => ConversationRuntimeStatus::Completed,
            CodexTurnStatus::Interrupted => ConversationRuntimeStatus::Idle,
            CodexTurnStatus::Failed => ConversationRuntimeStatus::Failed,
        },
        Ok(None) => ConversationRuntimeStatus::Idle,
        Err(()) => ConversationRuntimeStatus::Unknown,
    };
    let available = turn.is_ok();
    ConversationReadResult {
        error_detail: turn
            .as_ref()
            .ok()
            .and_then(|turn| turn.as_ref())
            .filter(|turn| turn.status == CodexTurnStatus::Failed)
            .and_then(|turn| turn.error_detail.clone()),
        record_too_large: session.record_too_large,
        history: session.history,
        conversation: ConversationSummary {
            completion_pending: false,
            not_started: false,
            embedded_terminal: vibe_integrations::is_embedded_terminal_origin(
                session.originator.as_deref(),
            ),
            guard_enabled: false,
            display_name: None,
            config_file_state: None,
            session_config: None,
            launch_config: None,
            latest_message_id: session.latest_message_id,
            session_id: session.id,
            tool: vibe_protocol::ToolKind::Codex,
            working_directory: session.working_directory,
            created_at: session.created_at,
            updated_at: session.updated_at,
            preview: session.last_user_preview,
            status,
            actions: ConversationActions {
                send_unavailable_reason: None,
                send: available,
                stop: available,
                fork: available,
                guard: conversation_guard_available(vibe_protocol::ToolKind::Codex, available),
            },
            native_turn_id: turn.ok().flatten().map(|turn| turn.id),
        },
    }
}

pub(super) fn read_claude_conversation(
    runtime: &ToolRuntimeConfig,
    session_id: &vibe_protocol::ToolSessionId,
) -> Result<ConversationReadResult, ApiError> {
    let session = claude_adapter(runtime)?
        .read_session(session_id)
        .map_err(claude_api_error)?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "conversation was not found", false))?;
    Ok(ConversationReadResult {
        error_detail: session.error_detail,
        record_too_large: session.record_too_large,
        history: session.history,
        conversation: ConversationSummary {
            completion_pending: false,
            not_started: false,
            embedded_terminal: false,
            guard_enabled: false,
            display_name: None,
            config_file_state: None,
            session_config: None,
            launch_config: None,
            latest_message_id: session.latest_message_id,
            session_id: session.id,
            tool: vibe_protocol::ToolKind::Claude,
            working_directory: session.working_directory,
            created_at: session.created_at,
            updated_at: session.updated_at,
            preview: session.last_user_preview,
            status: ConversationRuntimeStatus::Unknown,
            actions: ConversationActions {
                send_unavailable_reason: None,
                send: false,
                stop: false,
                fork: false,
                guard: conversation_guard_available(vibe_protocol::ToolKind::Claude, false),
            },
            native_turn_id: None,
        },
    })
}

pub(super) const fn conversation_guard_available(
    tool: vibe_protocol::ToolKind,
    native_tool_available: bool,
) -> bool {
    match tool {
        vibe_protocol::ToolKind::Codex => native_tool_available,
        // ADR0390: pi guards run through the extension control channel.
        // ADR0405: agy guards run through the waiting Stop Hook.
        vibe_protocol::ToolKind::Claude
        | vibe_protocol::ToolKind::Pi
        | vibe_protocol::ToolKind::Antigravity => true,
    }
}

pub(super) fn codex_adapter(runtime: &ToolRuntimeConfig) -> Result<CodexAdapter, ApiError> {
    // Version output is diagnostic metadata; each native path validates its own interface
    // and exact session identity before exposing capabilities or performing an operation.
    CodexAdapter::new(&runtime.executable, &runtime.home).map_err(codex_api_error)
}

pub(super) fn claude_adapter(runtime: &ToolRuntimeConfig) -> Result<ClaudeAdapter, ApiError> {
    let adapter =
        ClaudeAdapter::new(&runtime.executable, &runtime.home).map_err(claude_api_error)?;
    adapter.verified_version().map_err(claude_api_error)?;
    Ok(adapter)
}

pub(super) fn find_codex_session(
    adapter: &CodexAdapter,
    session_id: &vibe_protocol::ToolSessionId,
) -> Result<CodexSessionSummary, ApiError> {
    adapter
        .read_session(session_id)
        .map_err(codex_api_error)?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "conversation was not found", false))
}

/// File identity takes priority. Only a truly absent rollout may use live empty metadata.
/// Call on a blocking worker; shared writers remain forbidden by the caller's process check.
pub(super) fn verified_codex_guard_target(
    adapter: &CodexAdapter,
    session_id: &vibe_protocol::ToolSessionId,
) -> Result<(uuid::Uuid, bool), ApiError> {
    match find_codex_session(adapter, session_id) {
        Ok(session) if !session.is_subagent => return Ok((session.native_id, false)),
        Ok(_) => {
            return Err(ApiError::new(
                ErrorCode::StaleTarget,
                "not a main session",
                false,
            ));
        }
        Err(error) if error.code == ErrorCode::NotFound => {}
        Err(error) => return Err(error),
    }
    let id = adapter
        .native_session_id(session_id)
        .map_err(codex_api_error)?;
    tokio::runtime::Handle::current().block_on(async {
        let native = vibe_integrations::LiveCodex::connect(adapter)
            .await
            .map_err(empty_codex_identity_error)?;
        native
            .verify_empty_thread(adapter, id)
            .await
            .map_err(empty_codex_identity_error)?;
        Ok((id, true))
    })
}

fn empty_codex_identity_error(error: vibe_integrations::LiveCodexError) -> ApiError {
    if error == vibe_integrations::LiveCodexError::StaleRequest {
        ApiError::new(
            ErrorCode::StaleTarget,
            "Codex empty session changed; refresh before acting",
            false,
        )
    } else {
        ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "Codex empty session identity could not be verified",
            false,
        )
    }
}

pub(super) fn find_claude_session(
    runtime: &ToolRuntimeConfig,
    session_id: &vibe_protocol::ToolSessionId,
) -> Result<vibe_integrations::ClaudeSessionSummary, ApiError> {
    let adapter = claude_adapter(runtime)?;
    adapter
        .read_session(session_id)
        .map_err(claude_api_error)?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "conversation was not found", false))
}

pub(super) fn session_tool(
    session_id: &vibe_protocol::ToolSessionId,
) -> Result<vibe_protocol::ToolKind, ApiError> {
    match session_id.as_str().split(':').next() {
        Some("codex") => Ok(vibe_protocol::ToolKind::Codex),
        Some("claude") => Ok(vibe_protocol::ToolKind::Claude),
        Some("pi") => Ok(vibe_protocol::ToolKind::Pi),
        Some("antigravity") => Ok(vibe_protocol::ToolKind::Antigravity),
        _ => Err(invalid_request("conversation tool identity is invalid")),
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn codex_api_error(error: CodexError) -> ApiError {
    match error {
        CodexError::InvalidInput | CodexError::MessageTooLarge => {
            invalid_request("conversation input is invalid")
        }
        CodexError::OutcomeUnknown
        | CodexError::TransportClosed
        | CodexError::TransportTimeout
        | CodexError::InvalidMessage
        | CodexError::IncompatibleResponse
        | CodexError::SequenceOverflow => {
            ApiError::outcome_unknown("conversation operation could not be confirmed")
        }
        CodexError::UnsafePath | CodexError::HomeMismatch => ApiError::new(
            ErrorCode::Forbidden,
            "Codex profile path or identity is unsafe",
            false,
        ),
        CodexError::InvalidSession | CodexError::AmbiguousSession => ApiError::new(
            ErrorCode::StaleTarget,
            "Codex conversation identity is invalid",
            false,
        ),
        CodexError::RpcRejected => ApiError::new(
            ErrorCode::Conflict,
            "Codex rejected the conversation operation",
            false,
        ),
        _ => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "Codex integration is unavailable",
            false,
        ),
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn claude_api_error(error: ClaudeError) -> ApiError {
    match error {
        ClaudeError::OutcomeUnknown => ApiError::outcome_unknown(
            "Claude message delivery was not confirmed; do not resend automatically",
        ),
        ClaudeError::Unauthorized => ApiError::new(
            ErrorCode::Unauthorized,
            "remote device is unavailable",
            false,
        ),
        ClaudeError::InvalidInput => invalid_request("conversation input is invalid"),
        ClaudeError::UnsafePath | ClaudeError::IdentityMismatch => ApiError::new(
            ErrorCode::Forbidden,
            "Claude profile path or identity is unsafe",
            false,
        ),
        ClaudeError::InvalidSession | ClaudeError::AmbiguousSession => ApiError::new(
            ErrorCode::StaleTarget,
            "Claude conversation identity is invalid",
            false,
        ),
        ClaudeError::OperationConflict => ApiError::new(
            ErrorCode::Conflict,
            "Claude operation identity conflicts",
            false,
        ),
        _ => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "Claude integration is unavailable",
            false,
        ),
    }
}
