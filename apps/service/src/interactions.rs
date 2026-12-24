//! Transient native requests. The Service owns authorization; neither browser nor Hook picks targets.
use super::{ServiceState, internal_error, invalid_request, session_tool};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;
use vibe_integrations::{
    ClaudeHookConfiguration, ClaudeHookEvent, ClaudeHookEventName, ClaudeHookInstaller,
    CodexAdapter, LiveCodex, NativeInteraction,
};
use vibe_platform::{ProcessIdentity, ProcessPlatform};
use vibe_protocol::{
    ApiError, ErrorCode, InteractionOutcome, InteractionPhase, InteractionRespondRequest,
    InteractionRespondResult, InteractionSnapshot, InteractionUnavailableReason, ToolKind,
    ToolSessionId,
};
use vibe_storage::{HookRecoveryRecord, HookRecoveryRepository, RequestDigest};

const VIEW_TTL: Duration = Duration::from_secs(15);

const REQUEST_TTL: Duration = Duration::from_secs(600);

#[derive(Default)]
pub(super) struct CodexInteractionConnections(
    HashMap<(PathBuf, Option<uuid::Uuid>), CodexConnection>,
);

struct CodexConnection {
    native: Arc<LiveCodex>,
    attached: HashSet<String>,
}

impl CodexConnection {
    async fn attach_loaded(&mut self, thread: &str) -> Result<(), ApiError> {
        if self.attached.contains(thread) {
            return Ok(());
        }
        // Joining an observer must never launch an archived session or switch the TUI.
        let loaded = self
            .native
            .call("thread/loaded/list", json!({}))
            .await
            .map_err(|_| unavailable())?;
        if !loaded["data"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(thread)))
        {
            return Err(unavailable());
        }
        self.native
            .call(
                "thread/resume",
                json!({"threadId":thread, "excludeTurns":true}),
            )
            .await
            .map_err(|_| unavailable())?;
        self.attached.insert(thread.to_owned());
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct InteractionRuntime {
    claude: HashMap<Uuid, ClaudePending>,
    contexts: Vec<ClaudeContext>,
    pub(super) viewers: HashMap<(String, Uuid), Instant>,
}

struct ClaudeContext {
    session: String,
    process: ProcessIdentity,
    tool: String,
    call_id: String,
    input: Value,
    at: Instant,
}

struct ClaudePending {
    session: String,
    process: ProcessIdentity,
    hook: ProcessIdentity,
    call_id: String,
    native: NativeInteraction,
    response: Option<Value>,
    claimed: bool,
    device: Option<Uuid>,
    at: Instant,
    expires_at_ms: i64,
}

/// Only allowlisted fields of a current native tool event; intentionally no Debug.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClaudeInteractionEvent {
    #[serde(rename = "tool_name")]
    name: String,
    #[serde(rename = "tool_use_id")]
    call_id: Option<String>,
    #[serde(rename = "tool_input")]
    input: Option<Value>,
    #[serde(default)]
    permission_suggestions: Value,
}

impl ClaudeInteractionEvent {
    fn valid(&self) -> bool {
        self.name.len() <= 128
            && self
                .call_id
                .as_ref()
                .is_none_or(|id| !id.is_empty() && id.len() <= 256)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HookPoll {
    request_id: Uuid,
    hook_process: ProcessIdentity,
}

fn session_name(event: &ClaudeHookEvent) -> String {
    format!(
        "claude:{}:{}",
        vibe_integrations::session_home_digest(&event.home),
        event.session_id
    )
}

impl ServiceState {
    pub(super) async fn note_interaction_view(
        &self,
        session: &ToolSessionId,
        device: Uuid,
    ) -> Result<(), ApiError> {
        self.check_interaction_device(device)?;
        if session_tool(session)? != ToolKind::Claude {
            return Ok(());
        }
        let mut runtime = self.interactions.lock().await;
        runtime.viewers.retain(|_, at| at.elapsed() < VIEW_TTL);
        let key = (session.as_str().to_owned(), device);
        if runtime.viewers.len() < 128 || runtime.viewers.contains_key(&key) {
            runtime.viewers.insert(key, Instant::now());
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)] // Keep the identity and durable barrier checks in their lock order.
    pub(super) async fn observe_interaction(
        &self,
        event: &ClaudeHookEvent,
        payload: Option<ClaudeInteractionEvent>,
    ) -> Result<(), ApiError> {
        let session = session_name(event);
        let fingerprint = payload
            .as_ref()
            .map(|payload| recovery_fingerprint(event, payload));
        let mut runtime = self.interactions.lock().await;
        runtime.contexts.retain(|c| c.at.elapsed() < REQUEST_TTL);
        runtime.claude.retain(|_, c| c.at.elapsed() < REQUEST_TTL);
        if matches!(
            event.event,
            ClaudeHookEventName::SessionStart
                | ClaudeHookEventName::SessionEnd
                | ClaudeHookEventName::UserPromptSubmit
                | ClaudeHookEventName::Stop
                | ClaudeHookEventName::StopFailure
        ) {
            self.withdraw_recovery(&session, None)?;
            runtime.contexts.retain(|c| c.session != session);
            runtime.claude.retain(|_, c| c.session != session);
        }
        let Some(payload) = payload else {
            return Ok(());
        };
        if !payload.valid() {
            return Ok(());
        }
        if matches!(
            event.event,
            ClaudeHookEventName::PostToolUse | ClaudeHookEventName::PostToolUseFailure
        ) {
            if let Some(id) = payload.call_id {
                self.withdraw_recovery(&session, Some(&id))?;
                runtime.claude.retain(|_, c| {
                    c.session != session || c.process != event.claude_process || c.call_id != id
                });
                runtime.contexts.retain(|c| {
                    c.session != session || c.process != event.claude_process || c.call_id != id
                });
            }
            return Ok(());
        }
        let Some(input) = payload.input else {
            return Ok(());
        };
        let Ok(native) = NativeInteraction::claude_with_suggestions(
            event.event_id,
            &payload.name,
            &input,
            &payload.permission_suggestions,
            self.locale(),
        ) else {
            return Ok(());
        };
        if event.event == ClaudeHookEventName::PreToolUse {
            let Some(call_id) = payload.call_id else {
                return Ok(());
            };
            if runtime.contexts.len() >= 128 {
                return Ok(());
            }
            runtime
                .contexts
                .retain(|c| c.session != session || c.call_id != call_id);
            runtime.contexts.push(ClaudeContext {
                session,
                process: event.claude_process,
                tool: payload.name,
                call_id,
                input,
                at: Instant::now(),
            });
        } else if event.event == ClaudeHookEventName::PermissionRequest && runtime.claude.len() < 64
        {
            runtime.viewers.retain(|_, at| at.elapsed() < VIEW_TTL);
            // AskUserQuestion keeps its native UI active while this Hook waits, so the user
            // can open the phone later or answer on the computer. Permission approvals still
            // defer immediately when no authorized phone is viewing this session.
            if payload.name != "AskUserQuestion"
                && !runtime.viewers.keys().any(|(viewed, device)| {
                    viewed == &session && self.check_interaction_device(*device).is_ok()
                })
            {
                return Ok(());
            }
            let contexts: Vec<_> = runtime
                .contexts
                .iter()
                .filter(|c| {
                    c.session == session
                        && c.process == event.claude_process
                        && c.tool == payload.name
                        && c.input == input
                })
                .collect();
            if contexts.len() != 1 {
                return Ok(());
            }
            let call_id = contexts[0].call_id.clone();
            if runtime.claude.values().any(|c| {
                c.session == session
                    && c.call_id == call_id
                    && c.native.request.id != event.event_id
            }) {
                return Ok(());
            }
            let now = recovery_now()?;
            let record = HookRecoveryRecord {
                id: event.event_id,
                session: session.clone(),
                call_id: call_id.clone(),
                fingerprint: fingerprint.ok_or_else(internal_error)?,
                created_at_ms: now,
                expires_at_ms: now + 600_000,
                recoverable: true,
            };
            if !HookRecoveryRepository::new(&*self.database.lock().map_err(|_| internal_error())?)
                .register(&record)
                .map_err(super::storage_api_error)?
            {
                return Ok(());
            }
            runtime
                .claude
                .entry(event.event_id)
                .or_insert(ClaudePending {
                    session,
                    process: event.claude_process,
                    hook: event.hook_process,
                    call_id,
                    native,
                    response: None,
                    claimed: false,
                    device: None,
                    at: Instant::now(),
                    expires_at_ms: record.expires_at_ms,
                });
        }
        Ok(())
    }

    fn withdraw_recovery(&self, session: &str, call: Option<&str>) -> Result<(), ApiError> {
        HookRecoveryRepository::new(&*self.database.lock().map_err(|_| internal_error())?)
            .withdraw(session, call)
            .map_err(super::storage_api_error)
    }

    pub(super) async fn restore_interaction(
        &self,
        event: &ClaudeHookEvent,
        payload: Option<ClaudeInteractionEvent>,
    ) -> Result<Value, ApiError> {
        let Some(payload) = payload.filter(ClaudeInteractionEvent::valid) else {
            return Err(stale());
        };
        if event.event != ClaudeHookEventName::PermissionRequest {
            return Err(stale());
        }
        let mut runtime = self.interactions.lock().await;
        if let Some(pending) = runtime.claude.get(&event.event_id) {
            if pending.hook != event.hook_process || !self.live_hook(pending).await {
                return Err(stale());
            }
            return Ok(json!({"state":"waiting"}));
        }
        let Some(record) =
            HookRecoveryRepository::new(&*self.database.lock().map_err(|_| internal_error())?)
                .get(event.event_id)
                .map_err(super::storage_api_error)?
        else {
            return Err(stale());
        };
        let now = recovery_now()?;
        if !record.recoverable
            || now < record.created_at_ms
            || now >= record.expires_at_ms
            || record.fingerprint != recovery_fingerprint(event, &payload)
            || runtime.claude.len() >= 64
        {
            return Err(stale());
        }
        let native = NativeInteraction::claude_with_suggestions(
            Uuid::new_v4(),
            &payload.name,
            payload.input.as_ref().ok_or_else(stale)?,
            &payload.permission_suggestions,
            self.locale(),
        )
        .map_err(|_| stale())?;
        let pending = ClaudePending {
            session: record.session,
            process: event.claude_process,
            hook: event.hook_process,
            call_id: record.call_id,
            native,
            response: None,
            claimed: false,
            device: None,
            at: Instant::now(),
            expires_at_ms: record.expires_at_ms,
        };
        if !self.live_hook(&pending).await {
            return Err(stale());
        }
        runtime.claude.insert(event.event_id, pending);
        Ok(json!({"state":"waiting"}))
    }

    pub(super) async fn poll_interaction(&self, poll: HookPoll) -> Result<Value, ApiError> {
        let mut runtime = self.interactions.lock().await;
        let Some(pending) = runtime.claude.get_mut(&poll.request_id) else {
            return Ok(json!({"state":"withdrawn"}));
        };
        if pending.hook != poll.hook_process || !self.live_hook(pending).await {
            return Err(ApiError::new(
                ErrorCode::Forbidden,
                "Hook request identity changed",
                false,
            ));
        }
        if pending.at.elapsed() >= REQUEST_TTL
            || recovery_now()? >= pending.expires_at_ms
            || pending.claimed
        {
            return Ok(json!({"state":"withdrawn"}));
        }
        if pending
            .device
            .is_some_and(|device| self.check_interaction_device(device).is_err())
        {
            runtime.claude.remove(&poll.request_id);
            return Ok(json!({"state":"withdrawn"}));
        }
        if let Some(response) = pending.response.take() {
            pending.claimed = true;
            return Ok(json!({"state":"answer", "response":response}));
        }
        Ok(json!({"state":"waiting"}))
    }

    async fn live_hook(&self, pending: &ClaudePending) -> bool {
        self.live_native(pending).await
            && self
                .hook_processes
                .identity(pending.hook.process_id)
                .await
                .ok()
                == Some(pending.hook)
            && self
                .hook_processes
                .is_descendant(pending.hook, pending.process)
                .await
                .unwrap_or(false)
    }

    async fn live_native(&self, pending: &ClaudePending) -> bool {
        self.hook_processes
            .identity(pending.process.process_id)
            .await
            .ok()
            == Some(pending.process)
    }

    async fn codex_interaction_connection(
        &self,
        session: &ToolSessionId,
        already_guarded: bool,
    ) -> Result<Option<Arc<LiveCodex>>, ApiError> {
        let owned = self.owned_codex_target(session).await?;
        let _operation = match &owned {
            Some(target) if !already_guarded => Some(target.mutation(self).await?),
            _ => None,
        };
        let runtime = if let Some(target) = &owned {
            super::ToolRuntimeConfig {
                executable: self
                    .codex
                    .as_ref()
                    .ok_or_else(unavailable)?
                    .executable
                    .clone(),
                home: target.adapter.home().to_path_buf(),
            }
        } else {
            self.session_runtime(ToolKind::Codex, session)?
                .ok_or_else(unavailable)?
        };
        let connection_key = (
            runtime.home.clone(),
            owned
                .as_ref()
                .map(super::codex_owner::OwnedCodexTarget::generation),
        );
        let mut connections = self.codex_interactions.lock().await;
        let thread = native_id(session)?;
        if connections
            .0
            .get(&connection_key)
            .is_some_and(|c| c.native.pending(thread).is_err())
        {
            connections.0.remove(&connection_key);
        }
        let needs_attach = connections
            .0
            .get(&connection_key)
            .is_none_or(|connection| !connection.attached.contains(thread));
        let unstarted = if !needs_attach {
            false
        } else if let Some(target) = &owned {
            // Do not reenter read_conversation while holding this runtime's operation gate.
            target.record().await?.is_none()
        } else {
            self.unstarted_native_interactions(&runtime, session)
                .await?
        };
        if unstarted {
            // Empty threads have no interaction stream to attach to yet. In particular, resume
            // must not materialize a rollout merely because a paired browser opened this chat.
            return Ok(None);
        }
        if !connections.0.contains_key(&connection_key) {
            if connections.0.len() >= 16 {
                return Err(unavailable());
            }
            let adapter =
                CodexAdapter::new(&runtime.executable, &runtime.home).map_err(|_| unavailable())?;
            let native = if let Some(target) = &owned {
                target.native.clone()
            } else {
                Arc::new(
                    LiveCodex::connect(&adapter)
                        .await
                        .map_err(|_| unavailable())?,
                )
            };
            connections.0.insert(
                connection_key.clone(),
                CodexConnection {
                    native,
                    attached: HashSet::new(),
                },
            );
        }
        let connection = connections
            .0
            .get_mut(&connection_key)
            .ok_or_else(unavailable)?;
        connection.attach_loaded(thread).await?;
        if let Some(target) = &owned {
            target.revalidate(self).await?;
        }
        Ok(Some(connection.native.clone()))
    }

    async fn unstarted_native_interactions(
        &self,
        runtime: &super::ToolRuntimeConfig,
        session: &ToolSessionId,
    ) -> Result<bool, ApiError> {
        let tool = session_tool(session)?;
        let runtime = runtime.clone();
        let target = session.clone();
        let missing = tokio::task::spawn_blocking(move || match tool {
            ToolKind::Codex => CodexAdapter::new(&runtime.executable, &runtime.home)
                .map_err(super::codex_api_error)?
                .read_session(&target)
                .map(|record| record.is_none())
                .map_err(super::codex_api_error),
            ToolKind::Claude => {
                vibe_integrations::ClaudeAdapter::new(&runtime.executable, &runtime.home)
                    .map_err(super::claude_api_error)?
                    .read_session(&target)
                    .map(|record| record.is_none())
                    .map_err(super::claude_api_error)
            }
            ToolKind::Antigravity | ToolKind::Pi => Err(crate::tool_not_integrated()),
        })
        .await
        .map_err(|_| internal_error())??;
        if !missing {
            return Ok(false);
        }
        // Only the existing discovery path can prove an unrecorded thread is a live, interactive
        // empty session. Missing, corrupt or mismatched identities must not become neutral success.
        let record = self
            .read_conversation(vibe_protocol::ConversationReadRequest {
                session_id: session.clone(),
            })
            .await?;
        Ok(record.conversation.not_started)
    }

    pub(super) async fn pending_interactions(
        &self,
        session: ToolSessionId,
    ) -> Result<InteractionSnapshot, ApiError> {
        let mut snapshot = InteractionSnapshot {
            available: true,
            unavailable_reason: None,
            requests: Vec::new(),
        };
        match session_tool(&session)? {
            ToolKind::Codex => {
                let connection = match self.codex_interaction_connection(&session, false).await {
                    Ok(Some(connection)) => connection,
                    Ok(None) => return Ok(snapshot),
                    Err(_) => return Ok(offline(InteractionUnavailableReason::NativeDisconnected)),
                };
                let refreshed = connection
                    .refresh_async_questions(native_id(&session)?)
                    .await;
                let (_, pending) = connection
                    .pending(native_id(&session)?)
                    .map_err(|_| unavailable())?;
                if refreshed.is_err() && pending.iter().any(|r| r.method == "vibe/asyncUserInput") {
                    return Err(unavailable());
                }
                for request in pending {
                    if let Ok(mut native) =
                        project_codex(&connection, &request, self.locale()).await
                    {
                        if request.submitted {
                            native.request.phase = InteractionPhase::Submitted;
                            native.request.revision = 2;
                        }
                        snapshot.requests.push(native.request);
                    } else {
                        snapshot.unavailable_reason =
                            Some(InteractionUnavailableReason::UnsupportedRequest);
                    }
                }
            }
            ToolKind::Claude => {
                let mut runtime = self.interactions.lock().await;
                runtime.contexts.retain(|c| c.at.elapsed() < REQUEST_TTL);
                let mut removed = Vec::new();
                for (id, pending) in &runtime.claude {
                    if pending.session != session.as_str() {
                        continue;
                    }
                    if pending.at.elapsed() >= REQUEST_TTL
                        || recovery_now()? >= pending.expires_at_ms
                        || !self.live_native(pending).await
                        || (!pending.claimed && !self.live_hook(pending).await)
                    {
                        removed.push(*id);
                    } else {
                        snapshot.requests.push(pending.native.request.clone());
                    }
                }
                for id in removed {
                    runtime.claude.remove(&id);
                }
                snapshot.available = !snapshot.requests.is_empty()
                    || runtime
                        .contexts
                        .iter()
                        .any(|c| c.session == session.as_str());
                drop(runtime);
                if !snapshot.available {
                    if let Some(runtime) = self.session_runtime(ToolKind::Claude, &session)?
                        && self
                            .unstarted_native_interactions(&runtime, &session)
                            .await
                            .unwrap_or(false)
                    {
                        snapshot.available = true;
                        return Ok(snapshot);
                    }
                    snapshot.unavailable_reason =
                        Some(self.claude_hook_configuration(&session).await);
                }
            }
            // ADR0410: agy's own `ask_question` dialog.
            ToolKind::Antigravity => return self.agy_pending_interactions(&session).await,
            ToolKind::Pi => return Err(crate::tool_not_integrated()),
        }
        Ok(snapshot)
    }

    async fn claude_hook_configuration(
        &self,
        session: &ToolSessionId,
    ) -> InteractionUnavailableReason {
        use InteractionUnavailableReason as Reason;
        let Ok(Some(runtime)) = self.session_runtime(ToolKind::Claude, session) else {
            return Reason::HookConfigurationUnavailable;
        };
        match tokio::task::spawn_blocking(move || {
            ClaudeHookInstaller::new(&runtime.home).configuration()
        })
        .await
        {
            Ok(Ok(ClaudeHookConfiguration::Missing)) => Reason::HookNotInstalled,
            Ok(Ok(ClaudeHookConfiguration::Outdated)) => Reason::HookOutdated,
            Ok(Ok(ClaudeHookConfiguration::Disabled)) => Reason::HookDisabled,
            Ok(Ok(ClaudeHookConfiguration::Configured)) => Reason::HookNotReady,
            _ => Reason::HookConfigurationUnavailable,
        }
    }

    pub(super) async fn respond_interaction(
        &self,
        session: ToolSessionId,
        device: Uuid,
        answer: InteractionRespondRequest,
    ) -> Result<InteractionRespondResult, ApiError> {
        let lock = self.session_operation(&session);
        let _guard = lock.lock().await;
        self.check_interaction_device(device)?;
        if let Some(receipt) = self.begin_or_replay_owned(
            "conversation.respond",
            session.as_str(),
            None,
            answer.operation_id,
            &answer,
            Some(device),
        )? {
            return super::decode_receipt(receipt);
        }
        let result = self.submit_interaction(&session, device, &answer).await;
        self.finish_conversation_action(answer.operation_id, result)
    }

    async fn submit_interaction(
        &self,
        session: &ToolSessionId,
        device: Uuid,
        answer: &InteractionRespondRequest,
    ) -> Result<InteractionRespondResult, ApiError> {
        match session_tool(session)? {
            ToolKind::Codex => {
                let owned = self.owned_codex_target(session).await?;
                let _mutation = if let Some(target) = &owned {
                    Some(target.mutation(self).await?)
                } else {
                    None
                };
                let connection = self
                    .codex_interaction_connection(session, true)
                    .await?
                    .ok_or_else(stale)?;
                let refreshed = connection
                    .refresh_async_questions(native_id(session)?)
                    .await;
                let (_, requests) = connection
                    .pending(native_id(session)?)
                    .map_err(|_| unavailable())?;
                let request = requests
                    .into_iter()
                    .find(|r| r.id == answer.request_id && !r.submitted)
                    .ok_or_else(stale)?;
                if request.method == "vibe/asyncUserInput" && refreshed.is_err() {
                    return Err(unavailable());
                }
                let native = project_codex(&connection, &request, self.locale()).await?;
                let response = native.answer(answer).map_err(answer_error)?;
                self.check_interaction_device(device)?;
                if let Some(target) = &owned {
                    target.revalidate(self).await?;
                }
                connection
                    .respond(request.id, native_id(session)?, response)
                    .await
                    .map_err(|error| {
                        if error == vibe_integrations::LiveCodexError::StaleRequest {
                            stale()
                        } else {
                            ApiError::outcome_unknown("native answer outcome is unknown")
                        }
                    })?;
            }
            ToolKind::Claude => {
                let mut runtime = self.interactions.lock().await;
                let (original_id, pending) = runtime
                    .claude
                    .iter_mut()
                    .find(|(_, c)| {
                        c.native.request.id == answer.request_id && c.session == session.as_str()
                    })
                    .ok_or_else(stale)?;
                if pending.at.elapsed() >= REQUEST_TTL
                    || recovery_now()? >= pending.expires_at_ms
                    || !self.live_hook(pending).await
                {
                    return Err(stale());
                }
                let response = pending.native.answer(answer).map_err(answer_error)?;
                self.check_interaction_device(device)?;
                if !HookRecoveryRepository::new(
                    &*self.database.lock().map_err(|_| internal_error())?,
                )
                .block(*original_id)
                .map_err(super::storage_api_error)?
                {
                    return Err(stale());
                }
                pending.response = Some(response);
                pending.device = Some(device);
                pending.native.request.phase = InteractionPhase::Submitted;
                pending.native.request.revision = 2;
            }
            // ADR0410: typed into agy's dialog and confirmed from its transcript.
            ToolKind::Antigravity => {
                self.check_interaction_device(device)?;
                return self.answer_agy_question(session, answer, device).await;
            }
            ToolKind::Pi => return Err(crate::tool_not_integrated()),
        }
        Ok(InteractionRespondResult {
            operation_id: answer.operation_id,
            state: InteractionOutcome::Submitted,
        })
    }

    pub(super) fn check_interaction_device(&self, device: Uuid) -> Result<(), ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let now = i64::try_from(super::unix_time_millis().map_err(|_| internal_error())?)
            .map_err(|_| internal_error())?;
        let devices = vibe_storage::DeviceRepository::new(&database)
            .list(now)
            .map_err(super::storage_api_error)?;
        if !devices
            .iter()
            .any(|d| d.device_id == device && d.state == vibe_storage::DeviceState::Active)
        {
            return Err(ApiError::new(
                ErrorCode::Unauthorized,
                "remote device is unavailable",
                false,
            ));
        }
        Ok(())
    }
}

fn native_id(session: &ToolSessionId) -> Result<&str, ApiError> {
    session
        .as_str()
        .rsplit(':')
        .next()
        .ok_or_else(|| invalid_request("invalid session"))
}

async fn project_codex(
    connection: &LiveCodex,
    request: &vibe_integrations::NativePendingRequest,
    locale: vibe_protocol::Locale,
) -> Result<NativeInteraction, ApiError> {
    let mut params = request.params.clone();
    if request.method == "item/fileChange/requestApproval" {
        params["changes"] = connection
            .file_changes(request.id, &request.thread_id)
            .await
            .map_err(|_| unavailable())?;
    }
    NativeInteraction::codex(request.id, &request.method, &params, locale)
        .map_err(|_| unavailable())
}
fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "native interaction unavailable",
        false,
    )
}
fn stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "native request is no longer pending",
        false,
    )
}
pub(crate) fn answer_error(error: vibe_integrations::InteractionError) -> ApiError {
    if error == vibe_integrations::InteractionError::Stale {
        stale()
    } else {
        invalid_request("invalid interaction answer")
    }
}
fn offline(reason: InteractionUnavailableReason) -> InteractionSnapshot {
    InteractionSnapshot {
        available: false,
        unavailable_reason: Some(reason),
        requests: Vec::new(),
    }
}

fn recovery_fingerprint(event: &ClaudeHookEvent, payload: &ClaudeInteractionEvent) -> [u8; 32] {
    let value = json!({"session":session_name(event), "process":event.claude_process,
        "hook":event.hook_process, "tool":payload.name, "input":payload.input, "suggestions":payload.permission_suggestions});
    *RequestDigest::sha256(value.to_string().as_bytes()).as_bytes()
}

fn recovery_now() -> Result<i64, ApiError> {
    i64::try_from(super::unix_time_millis().map_err(|_| internal_error())?)
        .map_err(|_| internal_error())
}
