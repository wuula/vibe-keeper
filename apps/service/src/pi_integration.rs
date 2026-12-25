//! pi coding agent integration (ADR0389): per-launch extension, authenticated lifecycle events,
//! live-session discovery and read-only transcripts. ADR0390 adds the per-session control
//! channel used to stop a reply and run guard continuations (`control`). Sending, forks and
//! saved model configurations stay unavailable for pi.
use super::{
    ApiError, ConversationActions, ConversationReadResult, ConversationRuntimeStatus,
    ConversationSummary, ErrorCode, ServiceState, internal_error, invalid_request,
};
use serde::Deserialize;
use std::{collections::HashMap, path::PathBuf};
use uuid::Uuid;
use vibe_integrations::{PiSessionFile, PiTranscript};
use vibe_platform::{ProcessIdentity, ProcessPlatform};
use vibe_protocol::{ToolKind, ToolSessionId};

/// Live pi sessions this Service tracks; older ones are never evicted to make room.
const MAX_LIVE_SESSIONS: usize = 256;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PiHookEventRequest {
    event: String,
    sequence: u64,
    session_file: PathBuf,
    working_directory: PathBuf,
    pi_process_id: u32,
    pi_process: Option<ProcessIdentity>,
    hook_process: ProcessIdentity,
    stop_reason: Option<String>,
    /// ADR0398: the saved configuration the extension saw in pi's launch arguments.
    #[serde(default)]
    model_config: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnState {
    Idle,
    Working,
    Completed,
    Failed,
    /// The user (or a Vibe stop) aborted the reply; listed as idle, never as completed.
    Interrupted,
}

#[derive(Debug, Clone)]
struct LiveSession {
    /// ADR0399: the canonical pi agent directory this session's file lives in.
    home: PathBuf,
    file: PiSessionFile,
    process: ProcessIdentity,
    working_directory: PathBuf,
    state: TurnState,
    sequence: u64,
    turn: u64,
    control: control::Channel,
    model_config: Option<Uuid>,
}

impl LiveSession {
    fn new(
        home: PathBuf,
        file: PiSessionFile,
        process: ProcessIdentity,
        working_directory: PathBuf,
    ) -> Self {
        Self {
            home,
            file,
            process,
            working_directory,
            state: TurnState::Idle,
            sequence: 0,
            turn: 0,
            control: control::Channel::default(),
            model_config: None,
        }
    }

    /// Stable per process and prompt, so completion highlights fire once per reply.
    fn turn_id(&self) -> Option<String> {
        (self.turn > 0).then(|| {
            format!(
                "pi-hook:{}:{}:{}",
                self.process.process_id, self.process.started_at, self.turn
            )
        })
    }
}

/// Other pi agent directories seen in verified events (ADR0399), beyond the configured one.
const MAX_EXTRA_HOMES: usize = 32;

#[derive(Default)]
pub(super) struct PiRuntime {
    sessions: HashMap<Uuid, LiveSession>,
    /// Digest → canonical home, so session ids of other homes stay resolvable.
    homes: HashMap<String, PathBuf>,
}

fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "pi integration is unavailable",
        false,
    )
}

fn stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "pi process identity could not be verified",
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

fn pi_session_id(home: &std::path::Path, id: Uuid) -> Result<ToolSessionId, ApiError> {
    ToolSessionId::parse(format!(
        "pi:{}:{id}",
        vibe_integrations::session_home_digest(home)
    ))
    .map_err(|_| internal_error())
}

impl ServiceState {
    /// Private directory under `state_root` holding live pi presence lock files (ADR0420).
    pub(super) fn pi_presence_dir(&self) -> PathBuf {
        self.state_root
            .join(vibe_integrations::PI_PRESENCE_DIRECTORY)
    }

    async fn pi_presence_owners(&self) -> Option<super::conversations::PresenceLockOwners> {
        let directory = self.pi_presence_dir();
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

    /// ADR0581: whether some pi may have this conversation open. `None` when that cannot be told:
    /// a pi without the Vibe extension does not say which conversation it holds.
    pub(super) async fn pi_conversation_open(&self, id: Uuid) -> Option<bool> {
        if self
            .live_pi_sessions()
            .await
            .iter()
            .any(|(live, _)| *live == id)
            || self.pi_presence_owners().await?.contains_key(&id)
        {
            return Some(true);
        }
        (self.unintegrated_pi_processes().await? == 0).then_some(false)
    }

    /// Whether this Service has any live tracked or presence-locked pi session.
    pub(super) async fn pi_has_active_sessions(&self) -> bool {
        if !self.live_pi_sessions().await.is_empty() {
            return true;
        }
        self.pi_presence_owners()
            .await
            .is_some_and(|owners| !owners.is_empty())
    }

    /// ADR0420: adopts live pi sessions proven by a held `pi-presence/<id>.lock` whose holder
    /// is verified as a live descendant of the live pi process, and prunes stale unlocked files.
    async fn adopt_pi_presence_locks(
        &self,
        prefetched_owners: Option<super::conversations::PresenceLockOwners>,
    ) {
        let directory = self.pi_presence_dir();
        let owners = match prefetched_owners {
            Some(map) => map,
            None => self.pi_presence_owners().await.unwrap_or_default(),
        };
        let active_stems: std::collections::HashSet<String> = owners
            .keys()
            .map(|id| id.hyphenated().to_string())
            .collect();
        let prune_dir = directory.clone();
        let _ = tokio::task::spawn_blocking(move || {
            prune_stale_pi_presence_locks(&prune_dir, &active_stems);
        })
        .await;
        if owners.is_empty() {
            return;
        }
        for (id, processes) in owners {
            let [holder] = processes.as_slice() else {
                continue;
            };
            let already_tracked = self.pi_sessions.lock().is_ok_and(|runtime| {
                runtime
                    .sessions
                    .get(&id)
                    .is_some_and(|live| live.process.process_id != 0)
            });
            if already_tracked {
                continue;
            }
            let lock_path = directory.join(format!("{}.lock", id.hyphenated()));
            let Ok(Some(record)) = tokio::task::spawn_blocking(move || {
                vibe_integrations::read_pi_presence_record(&lock_path)
            })
            .await
            else {
                continue;
            };
            if record.hook_process != *holder {
                continue;
            }
            let Ok((home, file)) = self.pi_resolve_session_file(&record.session_file) else {
                continue;
            };
            if file.session_id != id || !record.working_directory.is_absolute() {
                continue;
            }
            if self
                .hook_processes
                .identity(record.pi_process.process_id)
                .await
                .ok()
                != Some(record.pi_process)
                || self
                    .hook_processes
                    .identity(record.hook_process.process_id)
                    .await
                    .ok()
                    != Some(record.hook_process)
                || !self
                    .hook_processes
                    .is_descendant(record.hook_process, record.pi_process)
                    .await
                    .unwrap_or(false)
            {
                continue;
            }
            if self.pi_remember_home(&home).is_err() {
                continue;
            }
            if let Ok(mut runtime) = self.pi_sessions.lock() {
                if runtime.sessions.contains_key(&id)
                    || runtime.sessions.len() >= MAX_LIVE_SESSIONS
                    || runtime
                        .sessions
                        .values()
                        .any(|live| live.process == record.pi_process)
                {
                    continue;
                }
                let mut live =
                    LiveSession::new(home, file, record.pi_process, record.working_directory);
                live.model_config = record.model_config;
                runtime.sessions.insert(id, live);
            }
        }
    }

    /// ADR0389 + ADR0420: lists live extension-reported, control-recovered, and presence-locked pi sessions.
    pub(super) async fn append_pi_conversations(
        &self,
        result: &mut super::ConversationListResult,
        prefetched_owners: Option<super::conversations::PresenceLockOwners>,
    ) {
        let Some(source_id) = self.pi_source_id() else {
            return;
        };
        let discovered = self
            .discover_pi_conversations_with_locks(prefetched_owners)
            .await;
        let error_code = discovered.as_ref().err().map(|error| error.code);
        result.conversations.extend(discovered.unwrap_or_default());
        let extra = self.pi_sessions.lock().map_or_else(
            |_| Vec::new(),
            |runtime| runtime.homes.keys().cloned().collect::<Vec<_>>(),
        );
        for source_id in
            std::iter::once(source_id).chain(extra.into_iter().map(|d| format!("pi:{d}")))
        {
            result
                .sources
                .push(vibe_protocol::ConversationSourceStatus {
                    tool: ToolKind::Pi,
                    source_id,
                    available: error_code.is_none(),
                    error_code,
                });
        }
    }

    /// ADR0399: the configured home, or another pi agent directory the reported file names.
    fn pi_resolve_session_file(
        &self,
        reported: &std::path::Path,
    ) -> Result<(PathBuf, PiSessionFile), ApiError> {
        let home = self.pi_home()?;
        if let Some(file) = vibe_integrations::pi_session_file(&home, reported) {
            return Ok((home, file));
        }
        vibe_integrations::pi_session_home(reported)
            .ok_or_else(|| invalid_request("pi session file is outside a pi agent directory"))
    }

    /// Remembers another home so its session ids resolve; bounded.
    fn pi_remember_home(&self, home: &std::path::Path) -> Result<(), ApiError> {
        if self.pi_home().ok().as_deref() == Some(home) {
            return Ok(());
        }
        let digest = vibe_integrations::session_home_digest(home);
        let mut runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
        if !runtime.homes.contains_key(&digest) && runtime.homes.len() >= MAX_EXTRA_HOMES {
            return Err(ApiError::new(
                ErrorCode::CapacityExceeded,
                "too many pi agent directories",
                false,
            ));
        }
        runtime.homes.insert(digest, home.to_path_buf());
        Ok(())
    }

    pub(super) fn pi_home(&self) -> Result<PathBuf, ApiError> {
        let runtime = self.tool_runtime(ToolKind::Pi).ok_or_else(unavailable)?;
        runtime.home.canonicalize().map_err(|_| unavailable())
    }

    /// The source namespace (`pi:<digest>`) of the configured pi home.
    pub(super) fn pi_source_id(&self) -> Option<String> {
        let home = self.pi_home().ok()?;
        Some(format!(
            "pi:{}",
            vibe_integrations::session_home_digest(&home)
        ))
    }

    /// Records one extension event after proving it came from that live pi process.
    pub(super) async fn pi_hook_event(
        &self,
        request: PiHookEventRequest,
    ) -> Result<&'static str, ApiError> {
        let (home, file) = self.pi_resolve_session_file(&request.session_file)?;
        if !request.working_directory.is_absolute() {
            return Err(invalid_request("pi working directory is invalid"));
        }
        // Reject unknown events before any state is created for them.
        if !vibe_integrations::PI_HOOK_EVENTS.contains(&request.event.as_str()) {
            return Err(invalid_request("unknown pi hook event"));
        }
        self.note_lock_event();
        if request.event == "session_shutdown" {
            // pi may already have exited; removal only hides this exact process's row.
            let mut runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
            runtime.sessions.retain(|id, live| {
                !(*id == file.session_id
                    && live.process.process_id == request.pi_process_id
                    && request
                        .pi_process
                        .is_none_or(|process| process == live.process))
            });
            return Ok("Accepted");
        }
        let process = request.pi_process.ok_or_else(stale)?;
        if process.process_id != request.pi_process_id
            || self.hook_processes.identity(process.process_id).await.ok() != Some(process)
            || self
                .hook_processes
                .identity(request.hook_process.process_id)
                .await
                .ok()
                != Some(request.hook_process)
            || !self
                .hook_processes
                .is_descendant(request.hook_process, process)
                .await
                .unwrap_or(false)
        {
            return Err(stale());
        }
        self.pi_remember_home(&home)?;
        let mut runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
        if request.event == "session_start" {
            // One pi process shows one session; `/new`, `/resume` and `/fork` replace it.
            runtime
                .sessions
                .retain(|id, live| *id == file.session_id || live.process != process);
        }
        let known = runtime.sessions.contains_key(&file.session_id);
        if !known && runtime.sessions.len() >= MAX_LIVE_SESSIONS {
            return Err(ApiError::new(
                ErrorCode::CapacityExceeded,
                "too many live pi sessions",
                false,
            ));
        }
        let live = runtime.sessions.entry(file.session_id).or_insert_with(|| {
            LiveSession::new(
                home.clone(),
                file.clone(),
                process,
                request.working_directory.clone(),
            )
        });
        if live.process != process {
            // The same session reopened by a new pi process starts a fresh event stream.
            *live = LiveSession::new(
                home.clone(),
                file.clone(),
                process,
                request.working_directory.clone(),
            );
        }
        // Helper processes may arrive out of order; only newer events advance the state.
        if request.sequence <= live.sequence {
            return Ok("Ignored");
        }
        live.sequence = request.sequence;
        live.model_config = request.model_config;
        match request.event.as_str() {
            "session_start" => live.state = TurnState::Idle,
            "agent_start" => {
                live.state = TurnState::Working;
                live.turn = live.turn.saturating_add(1);
            }
            "agent_end" => {
                live.state = match request.stop_reason.as_deref() {
                    Some("error") => TurnState::Failed,
                    // A user interrupt is not a completed reply.
                    Some("aborted") => TurnState::Interrupted,
                    _ => TurnState::Completed,
                };
            }
            _ => return Err(invalid_request("unknown pi hook event")),
        }
        Ok("Accepted")
    }

    /// Live sessions whose pi process is still the reported one; others are dropped.
    async fn live_pi_sessions(&self) -> Vec<(Uuid, LiveSession)> {
        let snapshot = self.pi_sessions.lock().map_or_else(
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
                alive.push((id, live));
            } else {
                gone.push((id, live.process));
            }
        }
        if let Ok(mut runtime) = self.pi_sessions.lock() {
            runtime
                .sessions
                .retain(|id, live| !gone.contains(&(*id, live.process)));
        }
        alive
    }

    fn pi_summary(
        home: &std::path::Path,
        id: Uuid,
        live: &LiveSession,
        transcript: Option<&PiTranscript>,
    ) -> Result<ConversationSummary, ApiError> {
        let started = transcript.is_some_and(|t| t.latest_message_id.is_some());
        Ok(ConversationSummary {
            completion_pending: false,
            not_started: !started,
            embedded_terminal: false,
            guard_enabled: false,
            display_name: transcript.and_then(|t| t.name.clone()),
            latest_message_id: transcript.and_then(|t| t.latest_message_id.clone()),
            session_id: pi_session_id(home, id)?,
            tool: ToolKind::Pi,
            launch_config: None,
            config_file_state: None,
            session_config: None,
            working_directory: transcript
                .and_then(|t| t.working_directory.clone())
                .unwrap_or_else(|| live.working_directory.clone()),
            created_at: transcript.and_then(|t| t.created_at.clone()),
            updated_at: transcript.and_then(|t| t.updated_at.clone()),
            preview: transcript.map(|t| t.preview.clone()).unwrap_or_default(),
            status: status(live.state),
            actions: ConversationActions {
                // ADR0393: phone sending goes through the same control helper.
                send_unavailable_reason: Self::pi_send_unavailable(live),
                send: Self::pi_send_unavailable(live).is_none(),
                // ADR0390: stopping needs a reply in progress and a bound control helper.
                stop: live.state == TurnState::Working && live.control.ready(),
                fork: false,
                guard: super::conversations::conversation_guard_available(ToolKind::Pi, true),
            },
            native_turn_id: live.turn_id(),
        })
    }

    /// Rows for live, verified pi sessions (event-reported, poll-recovered, or presence-locked).
    #[cfg(test)]
    pub(super) async fn discover_pi_conversations(
        &self,
    ) -> Result<Vec<ConversationSummary>, ApiError> {
        self.discover_pi_conversations_with_locks(None).await
    }

    async fn discover_pi_conversations_with_locks(
        &self,
        prefetched_owners: Option<super::conversations::PresenceLockOwners>,
    ) -> Result<Vec<ConversationSummary>, ApiError> {
        // The configured home must exist for pi to be integrated at all.
        self.pi_home()?;
        self.adopt_pi_presence_locks(prefetched_owners).await;
        let mut rows = Vec::new();
        for (id, live) in self.live_pi_sessions().await {
            let file = live.file.clone();
            let discovery = std::sync::Arc::clone(&self.native_discovery);
            let transcript =
                tokio::task::spawn_blocking(move || discovery.read_pi_session(&file).ok())
                    .await
                    .map_err(|_| internal_error())?;
            let mut row = Self::pi_summary(&live.home, id, &live, transcript.as_ref())?;
            row.launch_config = Some(self.pi_launch_config(live.model_config));
            rows.push(row);
        }
        Ok(rows)
    }

    /// ADR0398: the saved configuration a live pi was launched with, or the local default.
    fn pi_launch_config(&self, config: Option<Uuid>) -> vibe_protocol::ConversationLaunchConfig {
        config
            .and_then(|id| self.model_config_record(id).ok())
            .filter(|record| record.summary.tool == ToolKind::Pi)
            .map_or(
                vibe_protocol::ConversationLaunchConfig::LocalDefault,
                |record| vibe_protocol::ConversationLaunchConfig::Saved {
                    config_id: record.summary.config_id,
                    revision: record.summary.revision,
                    name: record.summary.name,
                },
            )
    }

    fn pi_native_id(&self, session: &ToolSessionId) -> Result<(PathBuf, Uuid), ApiError> {
        let configured = self.pi_home()?;
        let mut parts = session.as_str().splitn(3, ':');
        let (Some("pi"), Some(digest), Some(id)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid_request("pi session identity is invalid"));
        };
        let id =
            Uuid::parse_str(id).map_err(|_| invalid_request("pi session identity is invalid"))?;
        // ADR0399: the configured home, or another verified pi agent directory seen this run.
        let home = if vibe_integrations::session_home_digest(&configured) == digest {
            configured
        } else {
            self.pi_sessions
                .lock()
                .map_err(|_| internal_error())?
                .homes
                .get(digest)
                .cloned()
                .ok_or_else(|| {
                    ApiError::new(
                        ErrorCode::NotFound,
                        "pi session belongs to another home",
                        false,
                    )
                })?
        };
        if &pi_session_id(&home, id)? != session {
            return Err(ApiError::new(
                ErrorCode::NotFound,
                "pi session belongs to another home",
                false,
            ));
        }
        Ok((home, id))
    }

    /// The verified live pi process of a session, for terminal association only.
    pub(super) async fn pi_session_process(
        &self,
        session: &ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        let (_, id) = self.pi_native_id(session)?;
        self.live_pi_sessions()
            .await
            .into_iter()
            .find_map(|(live_id, live)| (live_id == id).then_some(live.process))
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::StaleTarget,
                    "session process is no longer active",
                    true,
                )
            })
    }

    /// ADR0391: a live pi session as a directory/continuation target in the canonical pi home.
    pub(super) async fn pi_directory_target(
        &self,
        session: &ToolSessionId,
    ) -> Result<vibe_platform::NativeDirectoryTerminal, ApiError> {
        let (home, id) = self.pi_native_id(session)?;
        let live = self
            .live_pi_sessions()
            .await
            .into_iter()
            .find_map(|(live_id, live)| (live_id == id).then_some(live))
            .ok_or_else(|| {
                ApiError::new(ErrorCode::NotFound, "session is no longer active", false)
            })?;
        Ok(vibe_platform::NativeDirectoryTerminal {
            tool: ToolKind::Pi,
            home,
            directory: live.working_directory,
        })
    }

    /// ADR0396: the bounded history of a live pi session whose current turn is `turn`, for the
    /// final reply attached to a completion notification. Anything else is unavailable.
    pub(super) async fn pi_terminal_history(
        &self,
        session: &ToolSessionId,
        turn: &str,
        found: impl Fn(&vibe_protocol::ConversationHistory) -> bool + Send + 'static,
    ) -> Result<Option<(vibe_protocol::ConversationHistory, bool)>, ApiError> {
        let (_, id) = self.pi_native_id(session)?;
        let Some(live) = self
            .live_pi_sessions()
            .await
            .into_iter()
            .find_map(|(live_id, live)| (live_id == id).then_some(live))
            .filter(|live| live.turn_id().as_deref() == Some(turn))
        else {
            return Ok(None);
        };
        let file = live.file;
        let read = tokio::task::spawn_blocking(move || {
            // ADR0574: the newest records normally hold the reply; long files are slow to parse.
            match vibe_integrations::read_recent_pi_session(&file) {
                Ok(recent) if found(&recent.history) => Ok(recent),
                _ => vibe_integrations::read_pi_session(&file),
            }
        })
        .await
        .map_err(|_| internal_error())?;
        Ok(match read {
            Ok(transcript) => Some((transcript.history, false)),
            Err(vibe_integrations::PiError::TooLarge) => Some((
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

    /// ADR0396: an older page of a live or historical pi session, 50 messages at a time.
    pub(super) async fn pi_history_page(
        &self,
        session: &ToolSessionId,
        before: Option<String>,
    ) -> Result<vibe_protocol::ConversationHistoryPage, ApiError> {
        let (home, id) = self.pi_native_id(session)?;
        let live = self
            .live_pi_sessions()
            .await
            .into_iter()
            .find_map(|(live_id, live)| (live_id == id).then_some(live.file));
        tokio::task::spawn_blocking(move || {
            let file = live
                .or_else(|| vibe_integrations::find_pi_session_file(&home, id))
                .ok_or(vibe_integrations::HistoryPageError::Unavailable)?;
            vibe_integrations::read_pi_history_page(&file, before.as_deref(), 50)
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

    /// Read-only transcript of a live or historical session file in the pi home.
    pub(super) async fn read_pi_conversation(
        &self,
        session: &ToolSessionId,
    ) -> Result<ConversationReadResult, ApiError> {
        let (home, id) = self.pi_native_id(session)?;
        let live = self
            .live_pi_sessions()
            .await
            .into_iter()
            .find_map(|(live_id, live)| (live_id == id).then_some(live));
        let lookup = home.clone();
        let file = match &live {
            Some(live) => Some(live.file.clone()),
            None => tokio::task::spawn_blocking(move || {
                vibe_integrations::find_pi_session_file(&lookup, id)
            })
            .await
            .map_err(|_| internal_error())?,
        }
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "pi session not found", false))?;
        let read = tokio::task::spawn_blocking(move || vibe_integrations::read_pi_session(&file))
            .await
            .map_err(|_| internal_error())?;
        let (transcript, too_large) = match read {
            Ok(transcript) => (Some(transcript), false),
            // Not written yet: a live session before its first message.
            Err(vibe_integrations::PiError::Unreadable) if live.is_some() => (None, false),
            Err(vibe_integrations::PiError::TooLarge) => (None, true),
            Err(_) => {
                return Err(ApiError::new(
                    ErrorCode::NotFound,
                    "pi session is unreadable",
                    false,
                ));
            }
        };
        let closed = LiveSession::new(
            home.clone(),
            vibe_integrations::PiSessionFile {
                session_id: id,
                path: PathBuf::new(),
            },
            ProcessIdentity {
                process_id: 0,
                started_at: 0,
            },
            home.clone(),
        );
        let mut conversation = Self::pi_summary(
            &home,
            id,
            live.as_ref().unwrap_or(&closed),
            transcript.as_ref(),
        )?;
        if live.is_none() {
            conversation.status = ConversationRuntimeStatus::Closed;
            conversation.native_turn_id = None;
            conversation.actions.guard = false;
            conversation.actions.send = false;
            conversation.actions.send_unavailable_reason =
                Some(vibe_protocol::ConversationSendUnavailableReason::IdentityUnverified);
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

    /// Path of the per-launch extension; written once per Service process.
    async fn pi_launch_extension(&self) -> Option<PathBuf> {
        if let Some(path) = self.pi_launch_extension.get() {
            return Some(path.clone());
        }
        let helper = self.staged_hook_helper().await.ok()?;
        let presence_dir = self.pi_presence_dir();
        let source = vibe_integrations::pi_launch_extension_with_presence(
            &helper,
            &self.claude_hook_endpoint,
            &presence_dir,
        )
        .ok()?;
        let path = self
            .state_root
            .join("pi-launch-extension")
            .join("vibe-keeper.ts");
        let target = path.clone();
        tokio::task::spawn_blocking(move || {
            vibe_integrations::write_pi_launch_extension(&target, &source)
        })
        .await
        .ok()?
        .ok()?;
        Some(self.pi_launch_extension.get_or_init(|| path).clone())
    }

    /// ADR0392: what the built-in shell's `pi` function needs to inject the launch extension.
    pub(crate) async fn pi_shell_environment(&self) -> Vec<(String, String)> {
        let Some(executable) = self
            .tool_runtime(ToolKind::Pi)
            .map(|runtime| runtime.executable.to_string_lossy().into_owned())
        else {
            return Vec::new();
        };
        let Some(extension) = self.pi_launch_extension().await else {
            return Vec::new();
        };
        vec![
            (
                vibe_platform::PI_LAUNCH_EXTENSION_ENV.to_owned(),
                extension.to_string_lossy().into_owned(),
            ),
            (vibe_platform::PI_EXECUTABLE_ENV.to_owned(), executable),
        ]
    }

    /// ADR0395: `-e <private model extension> --provider vibe-keeper --model <model>` for one
    /// saved configuration. The extension holds the key, so it is written 0600 in the state root.
    pub(crate) async fn pi_model_config_arguments(
        &self,
        config_id: Uuid,
        config: &str,
    ) -> Option<Vec<String>> {
        let (source, model) = vibe_integrations::pi_model_config_launch(config).ok()?;
        let path = self
            .state_root
            .join("pi-model-configs")
            .join(format!("{}.ts", config_id.simple()));
        let target = path.clone();
        tokio::task::spawn_blocking(move || {
            vibe_integrations::write_pi_launch_extension(&target, &source)
        })
        .await
        .ok()?
        .ok()?;
        Some(vec![
            "-e".to_owned(),
            path.to_string_lossy().into_owned(),
            "--provider".to_owned(),
            vibe_integrations::PI_MODEL_PROVIDER.to_owned(),
            "--model".to_owned(),
            model,
        ])
    }

    /// Prepends `-e <extension>` to a Vibe-started pi. Without a helper pi still starts, just
    /// without session reporting.
    pub(super) async fn inject_pi_launch_extension(
        &self,
        launch: &mut vibe_platform::NativeSessionLaunch,
    ) {
        if launch.tool != ToolKind::Pi {
            return;
        }
        if let Some(path) = self.pi_launch_extension().await {
            let path = path.to_string_lossy().into_owned();
            if launch
                .arguments
                .windows(2)
                .any(|pair| pair[0] == "-e" && pair[1] == path)
            {
                return;
            }
            launch.arguments.splice(0..0, ["-e".to_owned(), path]);
        }
    }
}

fn prune_stale_pi_presence_locks(
    directory: &std::path::Path,
    active_stems: &std::collections::HashSet<String>,
) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.take(512).flatten() {
        let path = entry.path();
        if path.extension().and_then(std::ffi::OsStr::to_str) != Some("lock") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(std::ffi::OsStr::to_str) else {
            continue;
        };
        if active_stems.contains(stem) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= std::time::Duration::from_secs(30))
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

mod control;
pub(crate) mod global;
pub(crate) use control::{PiControlAck, PiControlPoll};
// The fixtures run Unix shell scripts and check Unix file modes.
#[cfg(all(test, unix))]
mod tests;
