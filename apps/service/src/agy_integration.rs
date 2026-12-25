//! Antigravity CLI integration (ADR0401): a per-launch private Hook directory, authenticated
//! lifecycle events, live-conversation discovery and read-only transcripts; later ADRs add
//! stopping, text handoff, guards, saved configurations, phone sends and (ADR0410, in
//! `question`) answering agy's own `ask_question` dialog from the phone.
use super::{
    ApiError, ConversationActions, ConversationReadResult, ConversationRuntimeStatus,
    ConversationSummary, ErrorCode, ServiceState, internal_error, invalid_request,
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use uuid::Uuid;
use vibe_integrations::{AgyTranscript, AgyTranscriptFile};
use vibe_platform::{ProcessIdentity, ProcessPlatform};
use vibe_protocol::{ToolKind, ToolSessionId};

/// Live agy conversations this Service tracks; older ones are never evicted to make room.
const MAX_LIVE_SESSIONS: usize = 256;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AgyHookEventRequest {
    event: String,
    conversation_id: Uuid,
    transcript_path: PathBuf,
    working_directory: PathBuf,
    agy_process: ProcessIdentity,
    hook_process: ProcessIdentity,
    termination_reason: Option<String>,
    #[serde(default)]
    failed: bool,
    /// ADR0419: `false` when background tasks or subagents are still running on `Stop`.
    #[serde(default)]
    fully_idle: Option<bool>,
    /// ADR0404: the saved configuration the private launcher exported.
    #[serde(default)]
    model_config: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnState {
    Idle,
    Working,
    Completed,
    Failed,
    /// The user cancelled the reply; listed as idle, never as completed.
    Interrupted,
}

/// ADR0403: one pending "stop before the next model call" for the current turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StopRequest {
    turn: u64,
    claimed: bool,
}

#[derive(Debug, Clone)]
struct LiveSession {
    file: AgyTranscriptFile,
    process: ProcessIdentity,
    working_directory: PathBuf,
    state: TurnState,
    turn: u64,
    stop: Option<StopRequest>,
    /// Count of `Stop` events and the newest termination reason, for stop confirmation.
    stops: u64,
    last_termination: Option<String>,
    model_config: Option<Uuid>,
    /// ADR0422: Unix milliseconds when the current reply became `Working` (0 = unknown).
    working_since_ms: u64,
    /// ADR0568: this agy process now shows another conversation (its native lock moved there).
    /// Kept, not removed, so turn IDs stay unique when the user switches back.
    superseded: bool,
}

impl LiveSession {
    /// Stable per process and prompt, so completion highlights fire once per reply.
    fn turn_id(&self) -> Option<String> {
        (self.turn > 0).then(|| {
            format!(
                "agy-hook:{}:{}:{}",
                self.process.process_id, self.process.started_at, self.turn
            )
        })
    }
}

/// ADR0405: the one `Stop` Hook of a failed turn waiting for a guard continuation.
struct GuardWaiter {
    process: ProcessIdentity,
    turn: u64,
    sender: tokio::sync::oneshot::Sender<String>,
}

#[derive(Default)]
pub(super) struct AgyRuntime {
    sessions: HashMap<Uuid, LiveSession>,
    guard_waiters: HashMap<Uuid, GuardWaiter>,
    /// ADR0410: the open `ask_question` dialog of each conversation.
    questions: HashMap<Uuid, question::PendingQuestion>,
}

/// ADR0405: a failed turn's `Stop` Hook asking for a guard continuation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AgyGuardWaitRequest {
    conversation_id: Uuid,
    transcript_path: PathBuf,
    agy_process: ProcessIdentity,
    hook_process: ProcessIdentity,
}

#[cfg(not(test))]
/// Below the 35 second client response timeout of the helper's Service call.
const GUARD_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(test)]
const GUARD_WAIT: std::time::Duration = std::time::Duration::from_millis(800);
const GUARD_CONFIRMATION: std::time::Duration = std::time::Duration::from_secs(15);
/// ADR0408: longest phone message typed into agy, and how long its user step may take.
const MAX_SEND_TEXT: usize = 16 * 1024;
#[cfg(not(test))]
const SEND_CONFIRMATION: std::time::Duration = std::time::Duration::from_secs(20);
#[cfg(test)]
const SEND_CONFIRMATION: std::time::Duration = std::time::Duration::from_millis(800);

/// Line endings unified, outer whitespace trimmed: how a sent text is compared to its step.
fn normalized(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_owned()
}

fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "agy integration is unavailable",
        false,
    )
}

fn turn_stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "the requested turn is no longer running",
        false,
    )
}

/// ADR0403: how long a stop waits for the next model-call boundary, then for the `Stop` event.
#[cfg(not(test))]
const STOP_CLAIM: std::time::Duration = std::time::Duration::from_secs(10);
#[cfg(test)]
const STOP_CLAIM: std::time::Duration = std::time::Duration::from_millis(600);
/// ADR0411: how long a built-in terminal Escape interrupt waits for the `Stop` event.
#[cfg(not(test))]
const HOST_STOP_CONFIRMATION: std::time::Duration = std::time::Duration::from_secs(10);
#[cfg(test)]
const HOST_STOP_CONFIRMATION: std::time::Duration = std::time::Duration::from_millis(600);
const STOP_CONFIRMATION: std::time::Duration = std::time::Duration::from_secs(5);
/// ADR0422: how long agy's summary must already show this reply idle before it ends without a
/// `Stop` Hook (agy 1.5.17 sends none after Escape).
#[cfg(not(test))]
const INTERRUPT_SETTLE: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(test)]
const INTERRUPT_SETTLE: std::time::Duration = std::time::Duration::from_millis(150);
/// Which stop is waiting for agy to end the reply.
#[derive(Clone, Copy)]
enum StopRoute {
    /// ADR0411: one verified Escape through the built-in terminal Host.
    HostEscape,
    /// ADR0403: a stop claimed by the next `PreInvocation` Hook.
    HookClaim,
}

/// ADR0422: recorded as the termination of a reply ended by agy's stable idle summary.
const INFERRED_IDLE: &str = "VIBE_INFERRED_IDLE";
const STOP_STEP: std::time::Duration = std::time::Duration::from_millis(50);

fn stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "agy process identity could not be verified",
        false,
    )
}

const fn status(state: TurnState) -> ConversationRuntimeStatus {
    match state {
        TurnState::Idle | TurnState::Interrupted => ConversationRuntimeStatus::Idle,
        TurnState::Working => ConversationRuntimeStatus::InProgress,
        TurnState::Completed => ConversationRuntimeStatus::Completed,
        TurnState::Failed => ConversationRuntimeStatus::Failed,
    }
}

/// Maps agy's read-only summary DB state for lock-discovered sessions without ever inventing
/// `Completed` (which requires a verified Hook turn to avoid spurious completion notifications).
fn lock_discovered_agy_status(
    meta: Option<&vibe_integrations::AgyConversationMetadata>,
) -> ConversationRuntimeStatus {
    if meta.is_some_and(|m| {
        m.status.as_deref() == Some("CASCADE_RUN_STATUS_RUNNING") || m.not_fully_idle
    }) {
        ConversationRuntimeStatus::InProgress
    } else {
        ConversationRuntimeStatus::Idle
    }
}

/// ADR0488: agy's summary shows the conversation fully idle (no reply, background task or
/// subagent running) and not killed.
fn agy_metadata_idle(meta: &vibe_integrations::AgyConversationMetadata) -> bool {
    meta.status.as_deref() == Some("CASCADE_RUN_STATUS_IDLE")
        && !meta.not_fully_idle
        && !meta.killed
}

pub(crate) fn agy_session_id(home: &Path, id: Uuid) -> Result<ToolSessionId, ApiError> {
    ToolSessionId::parse(format!(
        "antigravity:{}:{id}",
        vibe_integrations::session_home_digest(home)
    ))
    .map_err(|_| internal_error())
}

/// Whether a reported working directory is (inside) a private Vibe Hook directory: agy then
/// picked it as the agent's directory, which ADR0401 rule 2 must never let pass as normal.
fn inside_hook_directory(directory: &Path) -> bool {
    directory
        .components()
        .any(|part| part.as_os_str() == vibe_integrations::AGY_HOOKS_DIRECTORY)
}

fn now_ms() -> u64 {
    super::unix_time_millis().unwrap_or(0)
}

/// ADR0422: agy's summary proves this reply over without a `Stop` Hook: idle, no background
/// work, not killed, written after the reply began, and unchanged for `INTERRUPT_SETTLE`.
fn summary_settled_idle(
    meta: &vibe_integrations::AgyConversationMetadata,
    working_since_ms: u64,
    now_ms: u64,
) -> bool {
    let settle = u64::try_from(INTERRUPT_SETTLE.as_millis()).unwrap_or(u64::MAX);
    working_since_ms > 0
        && meta.status.as_deref() == Some("CASCADE_RUN_STATUS_IDLE")
        && !meta.not_fully_idle
        && !meta.killed
        && meta.last_modified_ms.is_some_and(|modified| {
            modified > working_since_ms && now_ms.saturating_sub(modified) >= settle
        })
}

/// Applies one verified Hook event to its conversation; the value is the event's answer.
fn apply_event(
    live: &mut LiveSession,
    request: &AgyHookEventRequest,
) -> Result<serde_json::Value, ApiError> {
    match request.event.as_str() {
        "SessionStart" => {
            live.state = TurnState::Idle;
            live.stop = None;
        }
        // Called before every model call; only the first one of a reply opens a turn.
        "PreInvocation" => {
            if live.state != TurnState::Working {
                live.state = TurnState::Working;
                live.working_since_ms = now_ms();
                live.turn = live.turn.saturating_add(1);
            }
            // ADR0403: a pending stop for this turn is claimed here and ends it now.
            if let Some(stop) = live
                .stop
                .as_mut()
                .filter(|stop| stop.turn == live.turn && !stop.claimed)
            {
                stop.claimed = true;
                return Ok(serde_json::json!({ "terminate": true }));
            }
        }
        "Stop" => {
            let terminal = match request.termination_reason.as_deref() {
                Some("ERROR") => Some(TurnState::Failed),
                // A Hook-ended (ADR0403 stop) or user-cancelled reply is not completed.
                Some("TERMINAL_CUSTOM_HOOK" | "USER_CANCELED") => Some(TurnState::Interrupted),
                _ if request.failed => Some(TurnState::Failed),
                // ADR0419: background tasks or subagents are still running and will wake agy up;
                // keep the reply Working on the same turn so no premature completion fires.
                Some("EARLY_CONTINUE") => None,
                _ if request.fully_idle == Some(false) => None,
                _ => Some(TurnState::Completed),
            };
            if let Some(next) = terminal {
                live.state = next;
                live.stops = live.stops.saturating_add(1);
                live.last_termination
                    .clone_from(&request.termination_reason);
                // The turn is over; an unclaimed stop has nothing left to stop.
                if live.stop.is_some_and(|stop| !stop.claimed) {
                    live.stop = None;
                }
            } else if live.state != TurnState::Working {
                live.state = TurnState::Working;
                live.working_since_ms = now_ms();
                if live.turn == 0 {
                    live.turn = 1;
                }
            }
        }
        _ => return Err(invalid_request("unknown agy hook event")),
    }
    Ok(serde_json::Value::from("Accepted"))
}

impl ServiceState {
    pub(super) fn agy_home(&self) -> Result<PathBuf, ApiError> {
        let runtime = self
            .tool_runtime(ToolKind::Antigravity)
            .ok_or_else(unavailable)?;
        runtime.home.canonicalize().map_err(|_| unavailable())
    }

    /// Native agy presence-lock directory (`<home>/presence`), when configured (ADR0420).
    pub(super) fn agy_presence_dir(&self) -> Option<PathBuf> {
        Some(self.agy_home().ok()?.join("presence"))
    }

    pub(super) async fn agy_presence_owners(
        &self,
    ) -> Option<super::conversations::PresenceLockOwners> {
        let directory = self.agy_presence_dir()?;
        let owners = tokio::task::spawn_blocking(move || vibe_platform::lock_owners(&directory))
            .await
            .ok()?
            .ok()?;
        Some(
            owners
                .into_iter()
                .filter_map(|(stem, processes)| {
                    let id = Uuid::parse_str(&stem).ok()?;
                    (stem == id.hyphenated().to_string()).then_some((id, processes))
                })
                .collect(),
        )
    }

    /// Whether this Service's agy home has any live Hook-reported or presence-locked conversation.
    pub(super) async fn agy_has_active_sessions(&self) -> bool {
        if !self.live_agy_sessions().await.is_empty() {
            return true;
        }
        self.agy_presence_owners()
            .await
            .is_some_and(|owners| !owners.is_empty())
    }

    /// The source namespace (`antigravity:<digest>`) of the agy data directory.
    pub(super) fn agy_source_id(&self) -> Option<String> {
        let home = self.agy_home().ok()?;
        Some(format!(
            "antigravity:{}",
            vibe_integrations::session_home_digest(&home)
        ))
    }

    /// ADR0401 + ADR0420: merges Hook-reported and presence-locked agy conversations.
    pub(super) async fn append_agy_conversations(
        &self,
        result: &mut super::ConversationListResult,
        prefetched_owners: Option<super::conversations::PresenceLockOwners>,
    ) {
        let Some(source_id) = self.agy_source_id() else {
            return;
        };
        let discovered = self
            .discover_agy_conversations_with_locks(prefetched_owners)
            .await;
        let error_code = discovered.as_ref().err().map(|error| error.code);
        result.conversations.extend(discovered.unwrap_or_default());
        result
            .sources
            .push(vibe_protocol::ConversationSourceStatus {
                tool: ToolKind::Antigravity,
                source_id,
                available: error_code.is_none(),
                error_code,
            });
    }

    /// ADR0488 rule 5: registers a reopened conversation for a process the caller proved to be
    /// the agy it just started (agy fires no `SessionStart` on `--conversation`). Equivalent to
    /// `SessionStart`: idle, turn 0, replacing any other conversation of that process. A record
    /// the process already reported through its Hooks is kept.
    pub(super) fn register_agy_session(
        &self,
        id: Uuid,
        process: ProcessIdentity,
        working_directory: PathBuf,
    ) -> Result<(), ApiError> {
        let home = self.agy_home()?;
        let path = home
            .join("brain")
            .join(id.to_string())
            .join(".system_generated")
            .join("logs")
            .join("transcript_full.jsonl");
        let file =
            vibe_integrations::agy_transcript_file(&home, id, &path).ok_or_else(internal_error)?;
        let mut runtime = self.agy_sessions.lock().map_err(|_| internal_error())?;
        runtime
            .sessions
            .retain(|other, live| *other == id || live.process != process);
        if !runtime.sessions.contains_key(&id) && runtime.sessions.len() >= MAX_LIVE_SESSIONS {
            return Err(ApiError::new(
                ErrorCode::CapacityExceeded,
                "too many live agy conversations",
                false,
            ));
        }
        let fresh = LiveSession {
            file,
            process,
            working_directory,
            state: TurnState::Idle,
            turn: 0,
            stop: None,
            stops: 0,
            last_termination: None,
            model_config: None,
            working_since_ms: 0,
            superseded: false,
        };
        let live = runtime.sessions.entry(id).or_insert_with(|| fresh.clone());
        if live.process != process {
            *live = fresh;
        }
        live.superseded = false;
        Ok(())
    }

    /// Records one Hook event after proving it came from that live agy process.
    pub(super) async fn agy_hook_event(
        &self,
        request: AgyHookEventRequest,
    ) -> Result<serde_json::Value, ApiError> {
        // Reject unknown events before any state is created for them.
        if !vibe_integrations::AGY_HOOK_EVENTS.contains(&request.event.as_str()) {
            return Err(invalid_request("unknown agy hook event"));
        }
        self.note_lock_event();
        let home = self.agy_home()?;
        let file = vibe_integrations::agy_transcript_file(
            &home,
            request.conversation_id,
            &request.transcript_path,
        )
        .ok_or_else(|| invalid_request("agy transcript is outside the agy data directory"))?;
        if !request.working_directory.is_absolute()
            || inside_hook_directory(&request.working_directory)
        {
            return Err(invalid_request("agy working directory is invalid"));
        }
        let process = request.agy_process;
        self.verify_agy_hook(process, request.hook_process).await?;
        // ADR0514: a subagent reports Hooks from its parent's agy process under its own id. It is
        // not a user conversation: never listed, and its `SessionStart` must not replace the parent.
        let tracked = self
            .agy_sessions
            .lock()
            .map_err(|_| internal_error())?
            .sessions
            .get(&file.conversation_id)
            .is_some_and(|live| live.process == process);
        if !tracked && Self::agy_subagent(&home, file.conversation_id).await {
            return Ok(serde_json::Value::from("Accepted"));
        }
        let mut runtime = self.agy_sessions.lock().map_err(|_| internal_error())?;
        if request.event == "SessionStart" {
            // One agy process shows one conversation; a new conversation replaces it.
            runtime
                .sessions
                .retain(|id, live| *id == file.conversation_id || live.process != process);
            runtime.questions.retain(|id, question| {
                *id == file.conversation_id || question.process() != process
            });
        }
        let known = runtime.sessions.contains_key(&file.conversation_id);
        if !known && runtime.sessions.len() >= MAX_LIVE_SESSIONS {
            return Err(ApiError::new(
                ErrorCode::CapacityExceeded,
                "too many live agy conversations",
                false,
            ));
        }
        let fresh = || LiveSession {
            file: file.clone(),
            process,
            working_directory: request.working_directory.clone(),
            state: TurnState::Idle,
            turn: 0,
            stop: None,
            stops: 0,
            last_termination: None,
            model_config: request.model_config,
            working_since_ms: 0,
            superseded: false,
        };
        let live = runtime
            .sessions
            .entry(file.conversation_id)
            .or_insert_with(fresh);
        if live.process != process {
            // The same conversation resumed by a new agy process starts a fresh event stream.
            *live = fresh();
        }
        live.superseded = false;
        let answer = apply_event(live, &request)?;
        let failed_stop = request.event == "Stop" && live.state == TurnState::Failed;
        // ADR0410: any lifecycle event means agy no longer shows that conversation's dialog.
        if runtime
            .questions
            .get(&file.conversation_id)
            .is_some_and(|question| question.process() == process)
        {
            runtime.questions.remove(&file.conversation_id);
        }
        drop(runtime);
        // ADR0405: a failed Stop with an armed guard waits for its continuation.
        if failed_stop && self.agy_guard_armed(&agy_session_id(&home, file.conversation_id)?) {
            return Ok(serde_json::json!({ "await_guard": true }));
        }
        Ok(answer)
    }

    /// ADR0514: agy's summary database names a parent for this conversation (a subagent).
    async fn agy_subagent(home: &Path, id: Uuid) -> bool {
        let home = home.to_path_buf();
        tokio::task::spawn_blocking(move || {
            vibe_integrations::agy_conversation_metadata(&home, id)
                .is_some_and(|meta| meta.parent_conversation_id.is_some())
        })
        .await
        .unwrap_or(false)
    }

    /// The Hook and agy are the current live processes and the Hook descends from agy.
    async fn verify_agy_hook(
        &self,
        agy: ProcessIdentity,
        hook: ProcessIdentity,
    ) -> Result<(), ApiError> {
        if self.hook_processes.identity(agy.process_id).await.ok() != Some(agy)
            || self.hook_processes.identity(hook.process_id).await.ok() != Some(hook)
            || !self
                .hook_processes
                .is_descendant(hook, agy)
                .await
                .unwrap_or(false)
        {
            return Err(stale());
        }
        Ok(())
    }

    /// A guard record that exists and is not paused.
    fn agy_guard_armed(&self, session: &ToolSessionId) -> bool {
        self.guard_record(session)
            .ok()
            .and_then(|record| Self::restore_guard(&record).ok())
            .is_some_and(|guard| {
                !matches!(guard.snapshot().state, vibe_core::GuardState::Paused { .. })
            })
    }

    /// ADR0405: waits (bounded) for the guard continuation of this failed turn.
    pub(super) async fn agy_guard_wait(
        &self,
        request: AgyGuardWaitRequest,
    ) -> Result<serde_json::Value, ApiError> {
        let home = self.agy_home()?;
        let file = vibe_integrations::agy_transcript_file(
            &home,
            request.conversation_id,
            &request.transcript_path,
        )
        .ok_or_else(|| invalid_request("agy transcript is outside the agy data directory"))?;
        self.verify_agy_hook(request.agy_process, request.hook_process)
            .await?;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let turn = self.with_agy_session(file.conversation_id, request.agy_process, |live| {
            if live.state != TurnState::Failed {
                return Err(turn_stale());
            }
            Ok(live.turn)
        })?;
        self.agy_sessions
            .lock()
            .map_err(|_| internal_error())?
            .guard_waiters
            .insert(
                file.conversation_id,
                GuardWaiter {
                    process: request.agy_process,
                    turn,
                    sender,
                },
            );
        let outcome = tokio::time::timeout(GUARD_WAIT, receiver).await;
        if let Ok(mut runtime) = self.agy_sessions.lock() {
            runtime.guard_waiters.retain(|id, waiter| {
                !(*id == file.conversation_id
                    && waiter.process == request.agy_process
                    && waiter.turn == turn)
            });
        }
        Ok(match outcome {
            Ok(Ok(text)) => serde_json::json!({ "continue": text }),
            _ => serde_json::Value::Null,
        })
    }

    /// ADR0405: hands the continuation of the exact failed turn to its waiting Hook, then waits
    /// for agy to call the model again.
    pub(crate) async fn submit_agy_guard(
        &self,
        session: &ToolSessionId,
        text: &str,
        failure: vibe_protocol::OperationId,
    ) -> Result<(), ApiError> {
        let (_, id) = self.agy_native_id(session)?;
        let live = self.live_agy_session(id).await.ok_or_else(unavailable)?;
        let turn = live.turn_id().ok_or_else(unavailable)?;
        if live.state != TurnState::Failed
            || crate::guards::native_failure_id(session, &turn) != failure
        {
            return Err(unavailable());
        }
        let waiter = {
            let mut runtime = self.agy_sessions.lock().map_err(|_| internal_error())?;
            match runtime.guard_waiters.remove(&id) {
                Some(waiter) if waiter.process == live.process && waiter.turn == live.turn => {
                    waiter
                }
                Some(other) => {
                    runtime.guard_waiters.insert(id, other);
                    return Err(unavailable());
                }
                None => return Err(unavailable()),
            }
        };
        // The Hook gave up (timeout or exit) before the text arrived: nothing was delivered.
        waiter
            .sender
            .send(text.to_owned())
            .map_err(|_| unavailable())?;
        let deadline = tokio::time::Instant::now() + GUARD_CONFIRMATION;
        loop {
            match self.with_agy_session(id, live.process, |current| Ok(current.turn)) {
                Ok(current) if current > live.turn => return Ok(()),
                Ok(_) => {}
                Err(_) => {
                    return Err(ApiError::outcome_unknown(
                        "agy exited before the guard continuation was confirmed",
                    ));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(ApiError::outcome_unknown(
                    "the guard continuation was handed over but agy did not resume",
                ));
            }
            tokio::time::sleep(STOP_STEP).await;
        }
    }

    /// ADR0408: why a live agy cannot take a phone message now, or `None` when it can: it must
    /// be idle and run in exactly one live built-in terminal.
    fn agy_send_unavailable(
        &self,
        session: &ToolSessionId,
        live: &LiveSession,
    ) -> Result<Option<vibe_protocol::ConversationSendUnavailableReason>, ApiError> {
        use vibe_protocol::ConversationSendUnavailableReason as Reason;
        Ok(if live.state == TurnState::Working {
            Some(Reason::SessionBusy)
        } else if self.claude_host_terminal(session)?.is_none() {
            Some(Reason::NativeInputUnavailable)
        } else {
            None
        })
    }

    /// ADR0488: an idle agy on the local default configuration, proven to run outside every
    /// built-in terminal, may be switched into one from the phone.
    async fn agy_switchable(
        &self,
        id: Uuid,
        process: ProcessIdentity,
        model_config: Option<Uuid>,
    ) -> bool {
        if model_config.is_some() {
            return false;
        }
        let Ok(home) = self.agy_home() else {
            return false;
        };
        let idle = tokio::task::spawn_blocking(move || {
            vibe_integrations::agy_conversation_metadata(&home, id).is_some_and(|meta| {
                agy_metadata_idle(&meta) && meta.parent_conversation_id.is_none()
            })
        })
        .await
        .unwrap_or(false);
        idle && self.process_outside_built_in_terminals(process).await
    }

    /// ADR0488: refines a generic "no input path" into the switchable external reason.
    async fn agy_refine_reason(
        &self,
        id: Uuid,
        process: ProcessIdentity,
        model_config: Option<Uuid>,
        reason: Option<vibe_protocol::ConversationSendUnavailableReason>,
    ) -> Option<vibe_protocol::ConversationSendUnavailableReason> {
        use vibe_protocol::ConversationSendUnavailableReason as Reason;
        if reason == Some(Reason::NativeInputUnavailable)
            && self.agy_switchable(id, process, model_config).await
        {
            Some(Reason::ExternalTerminal)
        } else {
            reason
        }
    }

    fn agy_user_steps(file: &AgyTranscriptFile) -> Vec<(String, String)> {
        vibe_integrations::read_agy_transcript(file)
            .map(|t| {
                t.history
                    .messages
                    .into_iter()
                    .filter(|m| m.role == vibe_protocol::ConversationRole::User)
                    .map(|m| (m.id, m.text))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// ADR0408 + ADR0412: types one validated text message into the verified built-in terminal of
    /// an idle agy as a bracketed paste, re-verifies, presses Enter, and succeeds only when the
    /// exact text appears as the sole new user step. Every doubt after the first write is unknown.
    async fn send_agy_to_terminal(
        &self,
        id: Uuid,
        before: &LiveSession,
        terminal: &vibe_storage::TerminalRecord,
        text: &str,
    ) -> Result<vibe_protocol::ConversationSendResult, ApiError> {
        use vibe_protocol::{HostToolInput, HostToolWriteOutcome as Outcome};
        let file = before.file.clone();
        let seen: std::collections::HashSet<String> =
            tokio::task::spawn_blocking(move || Self::agy_user_steps(&file))
                .await
                .map_err(|_| internal_error())?
                .into_iter()
                .map(|(id, _)| id)
                .collect();
        let client = self
            .control_client(terminal)
            .await
            .map_err(|_| unavailable())?;
        let stage = |input| {
            client.tool_input(vibe_protocol::HostToolInputRequest {
                process_id: before.process.process_id,
                started_at: before.process.started_at,
                input,
                input_sequence: None,
            })
        };
        let unknown = || ApiError::outcome_unknown("the agy message may have been typed");
        // Nothing written yet: a definite refusal stays a plain unavailability.
        match stage(HostToolInput::Paste {
            text: text.to_owned(),
        })
        .await
        {
            Ok(result) if result.outcome == Outcome::Written => {}
            Ok(result) if result.outcome == Outcome::NotForeground => return Err(unavailable()),
            Err(crate::TerminalHostClientError::Remote(error))
                if error.code == ErrorCode::InvalidRequest =>
            {
                return Err(unavailable());
            }
            Err(crate::TerminalHostClientError::Remote(_)) | Ok(_) => return Err(unknown()),
            Err(_) => {
                self.invalidate_host_session(terminal);
                return Err(unknown());
            }
        }
        // The text is in agy's input box now; it must still be the same idle turn.
        let current = self.live_agy_session(id).await.ok_or_else(unknown)?;
        if current.process != before.process
            || current.turn != before.turn
            || current.state == TurnState::Working
        {
            return Err(unknown());
        }
        match stage(HostToolInput::Enter).await {
            Ok(result) if result.outcome == Outcome::Written => {}
            Ok(_) | Err(_) => return Err(unknown()),
        }
        let deadline = tokio::time::Instant::now() + SEND_CONFIRMATION;
        while tokio::time::Instant::now() < deadline {
            let file = before.file.clone();
            let steps = tokio::task::spawn_blocking(move || Self::agy_user_steps(&file))
                .await
                .map_err(|_| unknown())?;
            let new: Vec<_> = steps.iter().filter(|(id, _)| !seen.contains(id)).collect();
            if let Some((step, body)) = new.first() {
                // Exactly one new user step with exactly this text; a draft merged in is unknown.
                return if new.len() == 1 && normalized(body) == text {
                    Ok(vibe_protocol::ConversationSendResult {
                        accepted: true,
                        native_action_id: step.clone(),
                        session_id: None,
                    })
                } else {
                    Err(unknown())
                };
            }
            tokio::time::sleep(STOP_STEP * 4).await;
        }
        Err(unknown())
    }

    /// ADR0408: types one phone message into the verified built-in terminal of an idle agy.
    pub(crate) async fn send_agy_conversation(
        &self,
        request: &vibe_protocol::ConversationSendRequest,
    ) -> Result<vibe_protocol::ConversationSendResult, ApiError> {
        let text = normalized(&request.text);
        if text.is_empty()
            || text.len() > MAX_SEND_TEXT
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(invalid_request("message text is invalid"));
        }
        let (_, id) = self.agy_native_id(&request.session_id)?;
        let Some(before) = self.live_agy_session(id).await else {
            return self.send_unstarted_built_in_agy(request, &text).await;
        };
        if self
            .agy_send_unavailable(&request.session_id, &before)?
            .is_some()
        {
            return Err(unavailable());
        }
        let terminal = self
            .claude_host_terminal(&request.session_id)?
            .ok_or_else(unavailable)?;
        self.send_agy_to_terminal(id, &before, &terminal, &text)
            .await
    }

    /// ADR0412: automation idle/busy state of a live agy conversation. Only completed or fresh
    /// idle sessions may receive scheduled messages; working, failed or interrupted turns are busy.
    pub(crate) async fn agy_automation_observation(
        &self,
        session: &ToolSessionId,
    ) -> vibe_core::automation::Observation {
        use vibe_core::automation::Observation;
        let Ok((_, id)) = self.agy_native_id(session) else {
            return Observation::Missing;
        };
        let Some(live) = self.live_agy_session(id).await else {
            return Observation::Missing;
        };
        match live.state {
            TurnState::Completed => live
                .turn_id()
                .map_or(Observation::Unknown, Observation::Idle),
            TurnState::Idle => Observation::Idle(format!(
                "agy-start:{}:{}",
                live.process.process_id, live.process.started_at
            )),
            TurnState::Working | TurnState::Failed | TurnState::Interrupted => Observation::Busy,
        }
    }

    /// ADR0412: the unique verified built-in terminal running this live agy session, if any.
    pub(crate) async fn agy_builtin_automation_target(
        &self,
        session: &ToolSessionId,
    ) -> Option<vibe_protocol::AutomationBuiltinTarget> {
        let (_, id) = self.agy_native_id(session).ok()?;
        let live = self.live_agy_session(id).await?;
        let (terminal, _) = self.agy_verified_host_terminal(live.process).await?;
        Some(vibe_protocol::AutomationBuiltinTarget {
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
            process: vibe_protocol::ConversationProcessIdentity {
                process_id: live.process.process_id,
                started_at: live.process.started_at.to_string(),
            },
        })
    }

    /// ADR0412: delivers one scheduled message to an idle agy in its exact verified built-in
    /// terminal, reusing ADR0408 bracketed paste + Enter + verbatim transcript confirmation.
    pub(crate) async fn send_agy_builtin_automation(
        &self,
        config: &vibe_protocol::AutomationConfig,
        target: &vibe_protocol::AutomationBuiltinTarget,
    ) -> Result<(), ApiError> {
        let process = ProcessIdentity {
            process_id: target.process.process_id,
            started_at: target
                .process
                .started_at
                .parse()
                .map_err(|_| unavailable())?,
        };
        let (_, id) = self.agy_native_id(&config.session_id)?;
        let before = self.live_agy_session(id).await.ok_or_else(unavailable)?;
        if before.process != process
            || !matches!(before.state, TurnState::Completed | TurnState::Idle)
        {
            return Err(unavailable());
        }
        let (terminal, _) = self
            .agy_verified_host_terminal(before.process)
            .await
            .filter(|(terminal, _)| {
                terminal.terminal_id == target.terminal_id
                    && terminal.host_generation == target.host_generation
            })
            .ok_or_else(unavailable)?;
        let text = normalized(&config.text);
        if text.is_empty()
            || text.len() > MAX_SEND_TEXT
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(invalid_request("agy scheduled message text is invalid"));
        }
        self.send_agy_to_terminal(id, &before, &terminal, &text)
            .await
            .map(|_| ())
    }

    /// ADR0405: the current turn of a live agy conversation, for guard observation.
    pub(crate) async fn agy_guard_turn(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<crate::CodexTurn>, ApiError> {
        use crate::CodexTurnStatus;
        let (_, id) = self.agy_native_id(session)?;
        let live = self.live_agy_session(id).await.ok_or_else(|| {
            ApiError::new(ErrorCode::NotFound, "guard session unavailable", false)
        })?;
        let Some(turn) = live.turn_id() else {
            return Ok(None);
        };
        let status = match live.state {
            TurnState::Working => CodexTurnStatus::InProgress,
            TurnState::Completed => CodexTurnStatus::Completed,
            TurnState::Failed => CodexTurnStatus::Failed,
            TurnState::Interrupted => CodexTurnStatus::Interrupted,
            TurnState::Idle => return Ok(None),
        };
        let error_detail = if status == CodexTurnStatus::Failed {
            let file = live.file.clone();
            tokio::task::spawn_blocking(move || vibe_integrations::read_agy_transcript(&file).ok())
                .await
                .map_err(|_| internal_error())?
                .and_then(|transcript| transcript.error_detail)
        } else {
            None
        };
        Ok(Some(crate::CodexTurn {
            id: turn,
            status,
            error_detail,
        }))
    }

    /// Whether a live agy conversation has no visible message yet (guard enabling).
    pub(crate) async fn agy_guard_not_started(
        &self,
        session: &ToolSessionId,
    ) -> Result<bool, ApiError> {
        let (_, id) = self.agy_native_id(session)?;
        let live = self.live_agy_session(id).await.ok_or_else(unavailable)?;
        let file = live.file;
        Ok(
            tokio::task::spawn_blocking(move || vibe_integrations::read_agy_transcript(&file).ok())
                .await
                .map_err(|_| internal_error())?
                .is_none_or(|transcript| transcript.latest_message_id.is_none()),
        )
    }

    /// Live conversations whose agy process is still the reported one; others are dropped.
    async fn live_agy_sessions(&self) -> Vec<(Uuid, LiveSession)> {
        let snapshot = self.agy_sessions.lock().map_or_else(
            |_| Vec::new(),
            |runtime| {
                runtime
                    .sessions
                    .iter()
                    .map(|(id, live)| (*id, live.clone()))
                    .collect::<Vec<_>>()
            },
        );
        let mut alive = Vec::new();
        let mut gone = Vec::new();
        for (id, live) in snapshot {
            if self
                .hook_processes
                .identity(live.process.process_id)
                .await
                .ok()
                == Some(live.process)
            {
                if !live.superseded {
                    alive.push((id, live));
                }
            } else {
                gone.push((id, live.process));
            }
        }
        if let Ok(mut runtime) = self.agy_sessions.lock() {
            runtime
                .sessions
                .retain(|id, live| !gone.contains(&(*id, live.process)));
            runtime
                .questions
                .retain(|id, question| !gone.contains(&(*id, question.process())));
        }
        for (id, live) in &mut alive {
            if let Some(settled) = self.settle_agy_interrupt(*id, live).await {
                *live = settled;
            }
        }
        alive
    }

    /// ADR0422: ends a `Working` reply as interrupted (idle, never completed, no new turn) once
    /// agy's own summary shows it stably idle; `None` when nothing changed.
    async fn settle_agy_interrupt(&self, id: Uuid, live: &LiveSession) -> Option<LiveSession> {
        if live.state != TurnState::Working || live.working_since_ms == 0 {
            return None;
        }
        let home = self.agy_home().ok()?;
        let meta = tokio::task::spawn_blocking(move || {
            vibe_integrations::agy_conversation_metadata(&home, id)
        })
        .await
        .ok()??;
        if !summary_settled_idle(&meta, live.working_since_ms, now_ms()) {
            return None;
        }
        self.with_agy_session(id, live.process, |current| {
            if current.state != TurnState::Working
                || current.working_since_ms != live.working_since_ms
                || current.stops != live.stops
            {
                return Err(turn_stale());
            }
            current.state = TurnState::Interrupted;
            current.stops = current.stops.saturating_add(1);
            current.last_termination = Some(INFERRED_IDLE.to_owned());
            if current.stop.is_some_and(|stop| !stop.claimed) {
                current.stop = None;
            }
            Ok(current.clone())
        })
        .ok()
    }

    /// The tracked conversation after applying ADR0422's idle settlement.
    async fn settled_agy_session(
        &self,
        id: Uuid,
        process: ProcessIdentity,
    ) -> Result<LiveSession, ApiError> {
        let live = self.with_agy_session(id, process, |live| Ok(live.clone()))?;
        Ok(self.settle_agy_interrupt(id, &live).await.unwrap_or(live))
    }

    async fn live_agy_session(&self, id: Uuid) -> Option<LiveSession> {
        self.live_agy_sessions()
            .await
            .into_iter()
            .find_map(|(live_id, live)| (live_id == id).then_some(live))
    }

    fn agy_summary(
        home: &Path,
        id: Uuid,
        live: Option<&LiveSession>,
        transcript: Option<&AgyTranscript>,
    ) -> Result<ConversationSummary, ApiError> {
        let started = transcript.is_some_and(|t| t.latest_message_id.is_some());
        Ok(ConversationSummary {
            completion_pending: false,
            not_started: !started,
            embedded_terminal: false,
            guard_enabled: false,
            display_name: None,
            latest_message_id: transcript.and_then(|t| t.latest_message_id.clone()),
            session_id: agy_session_id(home, id)?,
            tool: ToolKind::Antigravity,
            launch_config: Some(vibe_protocol::ConversationLaunchConfig::LocalDefault),
            config_file_state: None,
            session_config: None,
            working_directory: live.map_or_else(PathBuf::new, |l| l.working_directory.clone()),
            created_at: transcript.and_then(|t| t.created_at.clone()),
            updated_at: transcript.and_then(|t| t.updated_at.clone()),
            preview: transcript.map(|t| t.preview.clone()).unwrap_or_default(),
            status: live.map_or(ConversationRuntimeStatus::Closed, |l| status(l.state)),
            actions: ConversationActions {
                send: false,
                send_unavailable_reason: Some(
                    vibe_protocol::ConversationSendUnavailableReason::NativeInputUnavailable,
                ),
                // ADR0403: stopped before the next model call, through the PreInvocation Hook.
                stop: live.is_some_and(|l| l.state == TurnState::Working),
                fork: false,
                // ADR0405: failed turns continue through the waiting Stop Hook.
                guard: live.is_some(),
            },
            native_turn_id: live.and_then(LiveSession::turn_id),
        })
    }

    /// ADR0568: `/resume` fires no `SessionStart`, so agy's own lock decides which conversation a
    /// process shows. Returns the lock owners the decision was made from.
    async fn settle_superseded_agy_sessions(
        &self,
        home: &Path,
        prefetched: Option<super::conversations::PresenceLockOwners>,
    ) -> super::conversations::PresenceLockOwners {
        let scanned = match prefetched {
            Some(owners) => Some(owners),
            None => self.agy_presence_owners().await,
        };
        let Some(mut owners) = scanned else {
            return super::conversations::PresenceLockOwners::default();
        };
        let mut superseded = self.superseded_agy_sessions(home, &owners).await;
        if superseded.iter().any(|(_, _, known)| !known) {
            // A shared scan may predate a conversation that just started: confirm before hiding.
            let Some(fresh) = self.agy_presence_owners().await else {
                return owners;
            };
            owners = fresh;
            let confirmed = self.superseded_agy_sessions(home, &owners).await;
            superseded.retain(|(id, process, _)| {
                confirmed
                    .iter()
                    .any(|(other, holder, _)| other == id && holder == process)
            });
        }
        if let Ok(mut runtime) = self.agy_sessions.lock() {
            for (id, live) in &mut runtime.sessions {
                live.superseded = superseded
                    .iter()
                    .any(|(other, process, _)| other == id && *process == live.process);
            }
        }
        owners
    }

    /// Tracked conversations `(id, process, already marked)` without a lock of their own whose
    /// process is the sole holder of another user conversation's lock.
    async fn superseded_agy_sessions(
        &self,
        home: &Path,
        owners: &super::conversations::PresenceLockOwners,
    ) -> Vec<(Uuid, ProcessIdentity, bool)> {
        let tracked = self.agy_sessions.lock().map_or_else(
            |_| Vec::new(),
            |runtime| {
                runtime
                    .sessions
                    .iter()
                    .map(|(id, live)| (*id, live.process, live.superseded))
                    .collect::<Vec<_>>()
            },
        );
        let mut superseded = Vec::new();
        for (id, process, known) in tracked {
            if owners
                .get(&id)
                .is_some_and(|holders| holders.contains(&process))
            {
                continue;
            }
            let mut replaced = false;
            for (other, holders) in owners {
                if holders.as_slice() == [process] && !Self::agy_subagent(home, *other).await {
                    replaced = true;
                    break;
                }
            }
            // ADR0514 removes a subagent registered early; it was never on screen.
            if replaced && !Self::agy_subagent(home, id).await {
                superseded.push((id, process, known));
            }
        }
        superseded
    }

    /// Rows for live Hook-reported and presence-locked agy conversations (ADR0401, ADR0420).
    #[cfg(test)]
    pub(super) async fn discover_agy_conversations(
        &self,
    ) -> Result<Vec<ConversationSummary>, ApiError> {
        self.discover_agy_conversations_with_locks(None).await
    }

    async fn discover_agy_conversations_with_locks(
        &self,
        prefetched_owners: Option<super::conversations::PresenceLockOwners>,
    ) -> Result<Vec<ConversationSummary>, ApiError> {
        let home = self.agy_home()?;
        let owners = self
            .settle_superseded_agy_sessions(&home, prefetched_owners)
            .await;
        let live_sessions = self.live_agy_sessions().await;
        let mut seen_ids = std::collections::HashSet::new();
        let mut hook_processes = std::collections::HashSet::new();
        let mut rows = Vec::new();
        let mut subagents = Vec::new();
        for (id, live) in live_sessions {
            let file = live.file.clone();
            let title_home = home.clone();
            let discovery = std::sync::Arc::clone(&self.native_discovery);
            let (transcript, meta) = tokio::task::spawn_blocking(move || {
                (
                    discovery.read_agy_transcript(&file).ok(),
                    vibe_integrations::agy_conversation_metadata(&title_home, id),
                )
            })
            .await
            .map_err(|_| internal_error())?;
            // ADR0514: a subagent whose first Hook beat agy's summary row; it neither lists nor
            // hides its parent's lock-discovered row.
            if meta
                .as_ref()
                .is_some_and(|m| m.parent_conversation_id.is_some())
            {
                subagents.push((id, live.process));
                continue;
            }
            seen_ids.insert(id);
            hook_processes.insert(live.process);
            let title = meta.and_then(|m| m.title);
            let mut row = Self::agy_summary(&home, id, Some(&live), transcript.as_ref())?;
            let reason = self.agy_send_unavailable(&row.session_id, &live)?;
            let reason = self
                .agy_refine_reason(id, live.process, live.model_config, reason)
                .await;
            row.actions.send = reason.is_none();
            row.actions.send_unavailable_reason = reason;
            // ADR0407: the title agy generated, read-only from its summary database.
            row.display_name = title;
            row.launch_config = Some(self.agy_launch_config(live.model_config));
            rows.push(row);
        }
        if !subagents.is_empty()
            && let Ok(mut runtime) = self.agy_sessions.lock()
        {
            runtime
                .sessions
                .retain(|id, live| !subagents.contains(&(*id, live.process)));
            runtime
                .questions
                .retain(|id, question| !subagents.contains(&(*id, question.process())));
        }
        // ADR0420: also list live conversations proven by agy's native presence lock before a
        // Hook arrives, without enabling Hook-only controls or forging completion turns.
        let mut locked_ids: Vec<(Uuid, ProcessIdentity)> = owners
            .into_iter()
            .filter_map(|(id, processes)| {
                let [owner] = processes.as_slice() else {
                    return None;
                };
                (!seen_ids.contains(&id) && !hook_processes.contains(owner)).then_some((id, *owner))
            })
            .collect();
        locked_ids.sort_by_key(|(id, _)| *id);
        for (id, owner) in locked_ids {
            let scan_home = home.clone();
            let discovery = std::sync::Arc::clone(&self.native_discovery);
            let (meta, transcript) = tokio::task::spawn_blocking(move || {
                let meta = vibe_integrations::agy_conversation_metadata(&scan_home, id);
                let transcript = vibe_integrations::find_agy_history_file(&scan_home, id)
                    .and_then(|file| discovery.read_agy_transcript(&file).ok());
                (meta, transcript)
            })
            .await
            .map_err(|_| internal_error())?;
            if meta
                .as_ref()
                .and_then(|m| m.parent_conversation_id.as_ref())
                .is_some()
            {
                continue;
            }
            let mut row = Self::agy_summary(&home, id, None, transcript.as_ref())?;
            row.status = lock_discovered_agy_status(meta.as_ref());
            row.working_directory = meta
                .as_ref()
                .and_then(|m| m.working_directory.clone())
                .unwrap_or_default();
            row.display_name = meta.and_then(|m| m.title);
            let reason = self
                .agy_refine_reason(id, owner, None, row.actions.send_unavailable_reason)
                .await;
            row.actions.send_unavailable_reason = reason;
            rows.push(row);
        }
        Ok(rows)
    }

    /// ADR0404: the saved configuration a live agy was launched with, or the local default.
    fn agy_launch_config(&self, config: Option<Uuid>) -> vibe_protocol::ConversationLaunchConfig {
        config
            .and_then(|id| self.model_config_record(id).ok())
            .filter(|record| record.summary.tool == ToolKind::Antigravity)
            .map_or(
                vibe_protocol::ConversationLaunchConfig::LocalDefault,
                |record| vibe_protocol::ConversationLaunchConfig::Saved {
                    config_id: record.summary.config_id,
                    revision: record.summary.revision,
                    name: record.summary.name,
                },
            )
    }

    pub(crate) fn agy_native_id(
        &self,
        session: &ToolSessionId,
    ) -> Result<(PathBuf, Uuid), ApiError> {
        let home = self.agy_home()?;
        let mut parts = session.as_str().splitn(3, ':');
        let (Some("antigravity"), Some(_), Some(id)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid_request("agy session identity is invalid"));
        };
        let id =
            Uuid::parse_str(id).map_err(|_| invalid_request("agy session identity is invalid"))?;
        if &agy_session_id(&home, id)? != session {
            return Err(ApiError::new(
                ErrorCode::NotFound,
                "agy session belongs to another home",
                false,
            ));
        }
        Ok((home, id))
    }

    /// The verified live agy process of a conversation, for terminal association and closing.
    pub(super) async fn agy_session_process(
        &self,
        session: &ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        let (_, id) = self.agy_native_id(session)?;
        if let Some(live) = self.live_agy_session(id).await {
            return Ok(live.process);
        }
        // ADR0420: fall back to the unique live holder of agy's native presence lock.
        if let Some(owner) = self.agy_lock_owner(id).await {
            return Ok(owner);
        }
        Err(ApiError::new(
            ErrorCode::StaleTarget,
            "session process is no longer active",
            true,
        ))
    }

    pub(super) async fn agy_lock_owner(&self, id: Uuid) -> Option<ProcessIdentity> {
        let owners = self.agy_presence_owners().await?;
        let [owner] = owners.get(&id)?.as_slice() else {
            return None;
        };
        (self.hook_processes.identity(owner.process_id).await.ok() == Some(*owner))
            .then_some(*owner)
    }

    /// ADR0403: a live agy conversation as a directory/continuation source in the agy home.
    pub(super) async fn agy_directory_target(
        &self,
        session: &ToolSessionId,
    ) -> Result<vibe_platform::NativeDirectoryTerminal, ApiError> {
        let (home, id) = self.agy_native_id(session)?;
        if let Some(live) = self.live_agy_session(id).await {
            return Ok(vibe_platform::NativeDirectoryTerminal {
                tool: ToolKind::Antigravity,
                home,
                directory: live.working_directory,
            });
        }
        if self.agy_lock_owner(id).await.is_some() {
            let meta_home = home.clone();
            let directory = tokio::task::spawn_blocking(move || {
                vibe_integrations::agy_conversation_metadata(&meta_home, id)
                    .and_then(|meta| meta.working_directory)
            })
            .await
            .map_err(|_| internal_error())?;
            if let Some(directory) = directory {
                return Ok(vibe_platform::NativeDirectoryTerminal {
                    tool: ToolKind::Antigravity,
                    home,
                    directory,
                });
            }
        }
        if let Some(target) = self.unstarted_built_in_agy_directory(&home, id).await {
            return Ok(target);
        }
        Err(ApiError::new(
            ErrorCode::NotFound,
            "session is no longer active",
            false,
        ))
    }

    /// The bounded history of a live conversation whose current turn is `turn`, for the final
    /// reply attached to a completion notification (as ADR0396). Anything else is unavailable.
    pub(super) async fn agy_terminal_history(
        &self,
        session: &ToolSessionId,
        turn: &str,
    ) -> Result<Option<(vibe_protocol::ConversationHistory, bool)>, ApiError> {
        let (_, id) = self.agy_native_id(session)?;
        let Some(live) = self
            .live_agy_session(id)
            .await
            .filter(|live| live.turn_id().as_deref() == Some(turn))
        else {
            return Ok(None);
        };
        let file = live.file;
        let read =
            tokio::task::spawn_blocking(move || vibe_integrations::read_agy_transcript(&file))
                .await
                .map_err(|_| internal_error())?;
        Ok(match read {
            Ok(transcript) => Some((transcript.history, false)),
            Err(vibe_integrations::AgyError::TooLarge) => Some((
                vibe_protocol::ConversationHistory {
                    messages: Vec::new(),
                    diagnostics: Vec::new(),
                    truncated: true,
                },
                true,
            )),
            Err(_) => None,
        })
    }

    /// An older page of a live or historical agy conversation, 50 messages at a time.
    pub(super) async fn agy_history_page(
        &self,
        session: &ToolSessionId,
        before: Option<String>,
    ) -> Result<vibe_protocol::ConversationHistoryPage, ApiError> {
        let (home, id) = self.agy_native_id(session)?;
        let live = self.live_agy_session(id).await.map(|live| live.file);
        tokio::task::spawn_blocking(move || {
            let file = live
                .or_else(|| vibe_integrations::find_agy_history_file(&home, id))
                .ok_or(vibe_integrations::HistoryPageError::Unavailable)?;
            vibe_integrations::read_agy_history_page(&file, before.as_deref(), 50)
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(|error| match error {
            vibe_integrations::HistoryPageError::StaleCursor => ApiError::new(
                ErrorCode::StaleTarget,
                "history cursor expired; reload recent history",
                false,
            ),
            vibe_integrations::HistoryPageError::Unavailable => ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "history unavailable",
                false,
            ),
        })
    }

    /// Read-only transcript of a live or historical conversation in the agy data directory.
    pub(super) async fn read_agy_conversation(
        &self,
        session: &ToolSessionId,
    ) -> Result<ConversationReadResult, ApiError> {
        let (home, id) = self.agy_native_id(session)?;
        let live = self.live_agy_session(id).await;
        let file = if let Some(live) = &live {
            Some(live.file.clone())
        } else {
            let lookup = home.clone();
            tokio::task::spawn_blocking(move || {
                vibe_integrations::find_agy_history_file(&lookup, id)
            })
            .await
            .map_err(|_| internal_error())?
        }
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "agy conversation not found", false))?;
        let read =
            tokio::task::spawn_blocking(move || vibe_integrations::read_agy_transcript(&file))
                .await
                .map_err(|_| internal_error())?;
        let (transcript, too_large) = match read {
            Ok(transcript) => (Some(transcript), false),
            // Not written yet: a live conversation before its first step.
            Err(vibe_integrations::AgyError::Unreadable) if live.is_some() => (None, false),
            Err(vibe_integrations::AgyError::TooLarge) => (None, true),
            Err(_) => {
                return Err(ApiError::new(
                    ErrorCode::NotFound,
                    "agy conversation is unreadable",
                    false,
                ));
            }
        };
        let mut conversation = Self::agy_summary(&home, id, live.as_ref(), transcript.as_ref())?;
        let meta_home = home.clone();
        let meta = tokio::task::spawn_blocking(move || {
            vibe_integrations::agy_conversation_metadata(&meta_home, id)
        })
        .await
        .map_err(|_| internal_error())?;
        conversation.display_name = meta.as_ref().and_then(|m| m.title.clone());
        if let Some(live) = &live {
            conversation.launch_config = Some(self.agy_launch_config(live.model_config));
            let reason = self.agy_send_unavailable(&conversation.session_id, live)?;
            let reason = self
                .agy_refine_reason(id, live.process, live.model_config, reason)
                .await;
            conversation.actions.send = reason.is_none();
            conversation.actions.send_unavailable_reason = reason;
        } else if let Some(owner) = self.agy_lock_owner(id).await {
            conversation.actions.send_unavailable_reason = self
                .agy_refine_reason(
                    id,
                    owner,
                    None,
                    conversation.actions.send_unavailable_reason,
                )
                .await;
            conversation.status = lock_discovered_agy_status(meta.as_ref());
            if let Some(directory) = meta.and_then(|m| m.working_directory) {
                conversation.working_directory = directory;
            }
        }
        let failed = conversation.status == ConversationRuntimeStatus::Failed;
        Ok(ConversationReadResult {
            error_detail: transcript
                .as_ref()
                .and_then(|t| t.error_detail.clone())
                .filter(|_| failed),
            record_too_large: too_large,
            conversation,
            history: transcript.map(|t| t.history),
        })
    }

    /// The unique running built-in terminal whose Host currently verifies `process` as its
    /// foreground tool, together with the Host's optional user-input sequence (ADR0410/ADR0411).
    /// Descendant filtering avoids touching unrelated Hosts or relying on cached list links.
    pub(super) async fn agy_verified_host_terminal(
        &self,
        process: ProcessIdentity,
    ) -> Option<(vibe_storage::TerminalRecord, Option<u64>)> {
        let records = {
            let database = self.database.lock().ok()?;
            vibe_storage::WorkspaceRepository::new(&database)
                .list()
                .ok()?
        };
        let mut found = None;
        for record in records.into_iter().filter(|r| r.integration.is_legacy()) {
            let (Some(process_id), Some(started_at)) =
                (record.child_process_id, record.child_process_started_at)
            else {
                continue;
            };
            let ancestor = ProcessIdentity {
                process_id,
                started_at,
            };
            if process != ancestor
                && !vibe_platform::process_is_descendant(process, ancestor)
                    .await
                    .unwrap_or(false)
            {
                continue;
            }
            let Ok(terminal) = self.running_terminal(record.terminal_id, record.host_generation)
            else {
                continue;
            };
            let Ok(client) = self.control_client(&terminal).await else {
                continue;
            };
            let Ok(observed) = client
                .observe_tool(vibe_protocol::HostObserveToolRequest {
                    process_id: process.process_id,
                    started_at: process.started_at,
                })
                .await
            else {
                continue;
            };
            if !observed.verified
                || observed.status.foreground != vibe_protocol::HostForeground::Tool
            {
                continue;
            }
            if found.replace((terminal, observed.input_sequence)).is_some() {
                return None;
            }
        }
        found
    }

    /// ADR0411 + ADR0403: in a verified built-in terminal, sends one Escape through
    /// `host.interrupt_tool` and confirms cancellation via `Stop`; if nothing was written
    /// (external terminal, old Host, or not foreground), falls back to the ADR0403
    /// `PreInvocation` Hook stop.
    pub(crate) async fn stop_agy_conversation(
        &self,
        request: &vibe_protocol::ConversationStopRequest,
        owner: Option<Uuid>,
    ) -> Result<vibe_protocol::ConversationStopResult, ApiError> {
        let (_, id) = self.agy_native_id(&request.session_id)?;
        let before = self.live_agy_session(id).await.ok_or_else(turn_stale)?;
        if before.state != TurnState::Working
            || before.turn_id().as_deref() != Some(request.native_turn_id.as_str())
        {
            return Err(turn_stale());
        }
        {
            let _guard_operation = self.guard_operations.lock().await;
            if let Some(device) = owner {
                self.check_interaction_device(device)?;
            }
            self.disable_guard_locked(&request.session_id)?;
        }
        if let Some((terminal, _)) = self.agy_verified_host_terminal(before.process).await {
            self.with_agy_session(id, before.process, |live| {
                if live.state != TurnState::Working || live.stops != before.stops {
                    return Err(turn_stale());
                }
                Ok(())
            })?;
            match self.host_interrupt(&terminal, before.process).await {
                super::claude_stop::HostInterrupt::Written => {
                    return self
                        .wait_agy_stop_confirmation(
                            id,
                            before.process,
                            before.stops,
                            StopRoute::HostEscape,
                        )
                        .await;
                }
                super::claude_stop::HostInterrupt::Unknown => {
                    return Err(ApiError::outcome_unknown(
                        "guard is disabled; agy interrupt outcome was not confirmed and must not be replayed",
                    ));
                }
                // Nothing reached the PTY (older Host or not foreground): fall back to Hook stop.
                super::claude_stop::HostInterrupt::Refused => {}
            }
        }
        let stop = StopRequest {
            turn: before.turn,
            claimed: false,
        };
        self.with_agy_session(id, before.process, |live| {
            if live.stop.is_some() || live.stops != before.stops {
                return Err(turn_stale());
            }
            live.stop = Some(stop);
            Ok(())
        })?;
        let claim_deadline = tokio::time::Instant::now() + STOP_CLAIM;
        loop {
            let current = self.settled_agy_session(id, before.process).await;
            match current {
                Ok(live) if live.stop.is_some_and(|stop| stop.claimed) => break,
                // The reply ended on its own before a model-call boundary; nothing was stopped.
                Ok(live) if live.stops != before.stops => return Err(turn_stale()),
                Ok(_) => {}
                Err(_) => return Err(turn_stale()),
            }
            if tokio::time::Instant::now() >= claim_deadline {
                let withdrawn = self.with_agy_session(id, before.process, |live| {
                    if live.stop.is_some_and(|stop| stop.claimed) {
                        return Ok(false);
                    }
                    live.stop = None;
                    Ok(true)
                })?;
                if withdrawn {
                    return Err(ApiError::new(
                        ErrorCode::CapabilityUnavailable,
                        "agy stops only before its next model call; the current step is still running",
                        true,
                    ));
                }
                break;
            }
            tokio::time::sleep(STOP_STEP).await;
        }
        self.wait_agy_stop_confirmation(id, before.process, before.stops, StopRoute::HookClaim)
            .await
    }

    async fn wait_agy_stop_confirmation(
        &self,
        id: Uuid,
        process: ProcessIdentity,
        stops_before: u64,
        route: StopRoute,
    ) -> Result<vibe_protocol::ConversationStopResult, ApiError> {
        // ADR0422: only our own verified Escape may be confirmed by agy's stable idle summary.
        let (accept_inferred, timeout, different_reason, timed_out) = match route {
            StopRoute::HostEscape => (
                true,
                HOST_STOP_CONFIRMATION,
                "Escape was sent to agy, but the reply ended differently",
                "Escape was sent to agy, but cancellation was not confirmed",
            ),
            StopRoute::HookClaim => (
                false,
                STOP_CONFIRMATION,
                "the agy stop was claimed but the reply ended differently",
                "the agy stop was claimed but the reply end was not confirmed",
            ),
        };
        let confirm_deadline = tokio::time::Instant::now() + timeout;
        loop {
            match self.settled_agy_session(id, process).await {
                Ok(live) if live.stops != stops_before => {
                    let termination = live.last_termination.as_deref();
                    return if matches!(termination, Some("TERMINAL_CUSTOM_HOOK" | "USER_CANCELED"))
                        || (accept_inferred && termination == Some(INFERRED_IDLE))
                    {
                        Ok(vibe_protocol::ConversationStopResult { accepted: true })
                    } else {
                        Err(ApiError::outcome_unknown(different_reason))
                    };
                }
                Ok(_) => {}
                Err(_) => {
                    return Err(ApiError::outcome_unknown(
                        "agy exited before the stop was confirmed",
                    ));
                }
            }
            if tokio::time::Instant::now() >= confirm_deadline {
                return Err(ApiError::outcome_unknown(timed_out));
            }
            tokio::time::sleep(STOP_STEP).await;
        }
    }

    /// Runs `change` on the tracked conversation `id` of exactly `process`.
    fn with_agy_session<T>(
        &self,
        id: Uuid,
        process: ProcessIdentity,
        change: impl FnOnce(&mut LiveSession) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let mut runtime = self.agy_sessions.lock().map_err(|_| internal_error())?;
        let live = runtime
            .sessions
            .get_mut(&id)
            .filter(|live| live.process == process)
            .ok_or_else(turn_stale)?;
        change(live)
    }

    /// ADR0401 rule 2 + ADR0425: the system temporary directory (one subdirectory per Service
    /// state root, never the shared name itself) first, then the state root.
    fn agy_hooks_candidates(&self) -> Vec<PathBuf> {
        #[cfg(not(test))]
        let temporary = std::env::temp_dir();
        // Tests keep even their instance directories inside their own temporary root.
        #[cfg(test)]
        let temporary = self
            .state_root
            .parent()
            .map_or_else(std::env::temp_dir, Path::to_path_buf);
        [
            temporary.is_absolute().then(|| {
                vibe_integrations::agy_instance_hooks_directory(&temporary, &self.state_root)
            }),
            self.state_root
                .is_absolute()
                .then(|| self.state_root.join(vibe_integrations::AGY_HOOKS_DIRECTORY)),
        ]
        .into_iter()
        .flatten()
        .map(|path| vibe_platform::agy_hooks_launch_path(&path))
        .collect()
    }

    /// ADR0401 rule 2: a private Hook directory that sorts after `directory` (system temporary
    /// directory first, then the state root), written privately. `None` means agy starts
    /// unchanged for this directory.
    async fn agy_hooks_directory(&self, directory: &Path) -> Option<PathBuf> {
        let helper = self.staged_hook_helper().await.ok()?;
        let endpoint = vibe_integrations::agy_endpoint_hex(&self.claude_hook_endpoint);
        let arguments = [
            vibe_integrations::AGY_HOOK_COMMAND[0],
            vibe_integrations::AGY_HOOK_COMMAND[1],
            "--service-endpoint-hex",
            endpoint.as_str(),
        ];
        let command = vibe_platform::agy_hook_command(&helper, &arguments)?;
        let document = vibe_integrations::agy_launch_hooks(&command).ok()?;
        let candidates = self.agy_hooks_candidates();
        let directory = directory.to_path_buf();
        tokio::task::spawn_blocking(move || {
            candidates.into_iter().find(|candidate| {
                vibe_integrations::agy_hooks_directory_sorts_after(candidate, &directory)
                    && vibe_integrations::write_agy_launch_hooks(candidate, &document).is_ok()
                    // Written now, so every spelling is real; compare again with the link resolved.
                    && vibe_integrations::agy_hooks_directory_sorts_after(candidate, &directory)
            })
        })
        .await
        .ok()?
    }

    /// ADR0404: the private launcher of one saved configuration, rewritten for each launch so
    /// an edited configuration takes effect. `None` leaves the configuration unavailable.
    pub(crate) async fn agy_model_config_launcher(
        &self,
        config_id: Uuid,
        config: &str,
        agy: &Path,
    ) -> Option<PathBuf> {
        let (settings, mut environment) =
            vibe_integrations::agy_model_config_launch(config).ok()?;
        environment.push((
            vibe_platform::AGY_MODEL_CONFIG_ENV.to_owned(),
            config_id.simple().to_string(),
        ));
        let settings = serde_json::to_vec(&settings).ok()?;
        let directory = self
            .state_root
            .join("agy-model-configs")
            .join(config_id.simple().to_string());
        let agy = agy.to_path_buf();
        tokio::task::spawn_blocking(move || {
            vibe_platform::write_agy_model_config_launcher(
                &directory,
                &agy,
                &settings,
                &environment,
            )
            .ok()
        })
        .await
        .ok()?
    }

    /// ADR0414/ADR0417: environment variables for the built-in shell's `agy` function, pointing at
    /// the private Hook directory and the exact agy executable this Service uses.
    pub(crate) async fn agy_shell_environment(&self) -> Vec<(String, String)> {
        let Some(runtime) = self.tool_runtime(ToolKind::Antigravity) else {
            return Vec::new();
        };
        let Some(executable) = runtime.executable.to_str().map(str::to_owned) else {
            return Vec::new();
        };
        if let Some(hooks) = self.agy_launch_hooks_dir.get() {
            return vec![
                (
                    vibe_platform::AGY_LAUNCH_HOOKS_DIR_ENV.to_owned(),
                    hooks.to_string_lossy().into_owned(),
                ),
                (vibe_platform::AGY_EXECUTABLE_ENV.to_owned(), executable),
            ];
        }
        let Some(helper) = self.staged_hook_helper().await.ok() else {
            return Vec::new();
        };
        let endpoint = vibe_integrations::agy_endpoint_hex(&self.claude_hook_endpoint);
        let arguments = [
            vibe_integrations::AGY_HOOK_COMMAND[0],
            vibe_integrations::AGY_HOOK_COMMAND[1],
            "--service-endpoint-hex",
            endpoint.as_str(),
        ];
        let Some(command) = vibe_platform::agy_hook_command(&helper, &arguments) else {
            return Vec::new();
        };
        let Ok(document) = vibe_integrations::agy_launch_hooks(&command) else {
            return Vec::new();
        };
        let candidates = self.agy_hooks_candidates();
        let hooks = tokio::task::spawn_blocking(move || {
            candidates.into_iter().find_map(|candidate| {
                vibe_integrations::write_agy_launch_hooks(&candidate, &document).ok()?;
                Some(vibe_platform::agy_hooks_launch_path(
                    &candidate.canonicalize().unwrap_or(candidate),
                ))
            })
        })
        .await
        .ok()
        .flatten();
        let Some(hooks) = hooks else {
            return Vec::new();
        };
        let hooks = self.agy_launch_hooks_dir.get_or_init(|| hooks);
        vec![
            (
                vibe_platform::AGY_LAUNCH_HOOKS_DIR_ENV.to_owned(),
                hooks.to_string_lossy().into_owned(),
            ),
            (vibe_platform::AGY_EXECUTABLE_ENV.to_owned(), executable),
        ]
    }

    /// ADR0561: starts agy the way the user's own shell does when an alias, function or PATH
    /// wrapper replaces the executable this Service resolved. A saved configuration keeps its
    /// own launcher, and a plain agy keeps starting directly.
    async fn follow_shell_agy(&self, launch: &mut vibe_platform::NativeSessionLaunch) {
        if !self.shell_login_env_warmup
            || self
                .tool_runtime(ToolKind::Antigravity)
                .is_none_or(|runtime| runtime.executable != launch.executable)
        {
            return;
        }
        let shell = self.terminal_executable.clone();
        let cache = std::sync::Arc::clone(&self.shell_login_env);
        let directory = self.state_root.join("agy-shell-launcher");
        let agy = launch.executable.clone();
        let launcher = tokio::task::spawn_blocking(move || {
            // Without a current snapshot the launcher loads the profile and finds out itself.
            let environment = cache.current_if_fresh(&shell);
            if environment
                .as_ref()
                .is_some_and(|environment| !environment.agy_is_customized(&agy))
            {
                return None;
            }
            // ADR0569: the terminal gets this same snapshot, so a function that needs nothing
            // else from the profile runs without loading it a second time.
            let function = environment
                .as_ref()
                .and_then(vibe_platform::ShellLoginEnvironment::standalone_agy_function);
            vibe_platform::write_agy_shell_launcher(&directory, &shell, &agy, function).ok()
        })
        .await
        .ok()
        .flatten();
        if let Some(launcher) = launcher {
            launch.executable = launcher;
        }
    }

    /// Prepends `--add-dir <private Hook directory>` to a Vibe-started agy. Without a helper,
    /// or when no candidate sorts after the launch directory, agy starts unchanged.
    pub(super) async fn inject_agy_launch_hooks(
        &self,
        launch: &mut vibe_platform::NativeSessionLaunch,
    ) {
        if launch.tool != ToolKind::Antigravity {
            return;
        }
        self.follow_shell_agy(launch).await;
        let Some(path) = self.agy_hooks_directory(&launch.directory).await else {
            return;
        };
        let path = path.to_string_lossy().into_owned();
        if launch
            .arguments
            .windows(2)
            .any(|pair| pair[0] == "--add-dir" && pair[1] == path)
        {
            return;
        }
        launch
            .arguments
            .splice(0..0, ["--add-dir".to_owned(), path]);
    }
}

pub(crate) mod global;
pub(crate) mod question;
// The fixtures run Unix shell scripts and check Unix file modes.
#[cfg(all(test, unix))]
mod tests;
mod unstarted;
