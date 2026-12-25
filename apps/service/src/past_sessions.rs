//! ADR0581: the phone lists, reads and continues finished conversations of all four tools.
//!
//! Every precondition is proven before the receipt is written, so a refusal has no side effect.
//! A conversation that may still be open anywhere is never opened a second time.
use super::conversations::{claude_adapter, codex_adapter, session_tool};
use super::projects::owner_prefix;
use super::{ServiceState, internal_error};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use vibe_integrations::{PastSession, PastSessionIndex, PastSessionQuery};
use vibe_platform::NativeSessionLaunch;
use vibe_protocol::{
    ApiError, ConversationLaunchError as LaunchError, ConversationLaunchStatus, ErrorCode,
    OperationId, ToolKind, ToolSessionId,
};
use vibe_remote::{
    RemotePastSession, RemotePastSessionList, RemotePastSessionQuery, RemotePastSessionRead,
    RemoteResumeUnavailableReason as Reason,
};

pub(super) const RESUME_METHOD: &str = "conversation.resume_past";
/// ADR0581 rule 6: a reopened tool needs a moment before its own lock or registry shows it.
const REOPENED: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(super) struct Runtime {
    index: Arc<Mutex<PastSessionIndex>>,
    /// When each conversation was last submitted to a terminal.
    reopened: Mutex<HashMap<ToolSessionId, Instant>>,
}

fn session_id(session: &PastSession) -> Result<ToolSessionId, ApiError> {
    format!(
        "{}:{}:{}",
        session.tool.as_str(),
        vibe_integrations::session_home_digest(&session.home),
        session.native_id
    )
    .parse()
    .map_err(|_| internal_error())
}

pub(super) fn find_id(session_id: &str) -> Option<Uuid> {
    Uuid::parse_str(session_id.rsplit(':').next()?).ok()
}

pub(super) fn reason_error() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "the directory or tool of this conversation is unavailable",
        false,
    )
}

fn not_found() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "conversation was not found", false)
}

/// Continues the same conversation instead of starting or forking one.
fn resume_arguments(tool: ToolKind, home: &Path, id: Uuid) -> Option<Vec<String>> {
    Some(match tool {
        ToolKind::Claude => vec!["--resume".into(), id.to_string()],
        ToolKind::Codex => vec!["resume".into(), id.to_string()],
        ToolKind::Antigravity => vec!["--conversation".into(), id.to_string()],
        // The exact record file; an ID alone is matched by prefix.
        ToolKind::Pi => vec![
            "--session".into(),
            vibe_integrations::find_pi_session_file(home, id)?
                .path
                .to_str()?
                .into(),
        ],
    })
}

impl ServiceState {
    /// Every tool home that can hold finished conversations.
    fn past_session_homes(&self) -> Result<Vec<(ToolKind, PathBuf)>, ApiError> {
        let mut homes = Vec::new();
        for tool in [ToolKind::Codex, ToolKind::Claude] {
            for runtime in self.tool_runtimes(tool)? {
                if let Ok(home) = runtime.home.canonicalize()
                    && !homes.contains(&(tool, home.clone()))
                {
                    homes.push((tool, home));
                }
            }
        }
        homes.extend(
            self.agy_home()
                .ok()
                .map(|home| (ToolKind::Antigravity, home)),
        );
        homes.extend(self.pi_home().ok().map(|home| (ToolKind::Pi, home)));
        Ok(homes)
    }

    fn past_session_names(&self) -> Result<HashMap<Uuid, String>, ApiError> {
        Ok(self
            .workspace_preferences()?
            .session_names
            .into_iter()
            .filter_map(|(session, name)| Some((find_id(&session)?, name)))
            .collect())
    }

    async fn past_session_index<T: Send + 'static>(
        &self,
        read: impl FnOnce(&mut PastSessionIndex) -> T + Send + 'static,
    ) -> Result<T, ApiError> {
        let index = Arc::clone(&self.past_sessions.index);
        tokio::task::spawn_blocking(move || {
            // A panicked read leaves only a cache behind.
            read(
                &mut index
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
        })
        .await
        .map_err(|_| internal_error())
    }

    pub(super) async fn past_sessions(
        &self,
        query: RemotePastSessionQuery,
    ) -> Result<RemotePastSessionList, ApiError> {
        let active = self.list_conversations().await?;
        let excluded = active
            .conversations
            .iter()
            .map(|conversation| &conversation.session_id)
            .chain(&active.hidden_session_ids)
            .filter_map(|session| find_id(session.as_str()))
            .collect::<HashSet<_>>();
        let homes = self.past_session_homes()?;
        let query = PastSessionQuery {
            text: query.q.unwrap_or_default(),
            directory: query.directory.map(PathBuf::from),
            before: query
                .before
                .map(|cursor| cursor.parse())
                .transpose()
                .map_err(|()| super::invalid_request("history cursor is invalid"))?,
            names: self.past_session_names()?,
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|now| u64::try_from(now.as_millis()).ok())
            .ok_or_else(internal_error)?;
        let page = self
            .past_session_index(move |index| index.page(&homes, &query, &excluded, now))
            .await?;
        let launches = self.model_config_launches();
        let mut configs = HashMap::new();
        Ok(RemotePastSessionList {
            sessions: page
                .sessions
                .iter()
                .map(|session| {
                    let config = configs
                        .entry((session.tool.as_str(), session.home.clone()))
                        .or_insert_with(|| {
                            self.conversation_launch_config(session.tool, &session.home, &launches)
                        })
                        .clone();
                    remote_session(session, config)
                })
                .collect::<Result<_, _>>()?,
            next_cursor: page.next.map(|cursor| cursor.to_string()),
        })
    }

    pub(super) async fn find_past_session(
        &self,
        session: &ToolSessionId,
    ) -> Result<PastSession, ApiError> {
        let tool = session_tool(session)?;
        let id = find_id(session.as_str()).ok_or_else(not_found)?;
        let digest = session.as_str().split(':').nth(1).unwrap_or_default();
        let home = self
            .past_session_homes()?
            .into_iter()
            .find(|(kind, home)| {
                *kind == tool && vibe_integrations::session_home_digest(home) == digest
            })
            .ok_or_else(not_found)?
            .1;
        self.past_session_index(move |index| index.find(tool, &home, id))
            .await?
            .ok_or_else(not_found)
    }

    pub(super) async fn read_past_session(
        &self,
        id: ToolSessionId,
    ) -> Result<RemotePastSessionRead, ApiError> {
        let mut session = self.find_past_session(&id).await?;
        if let Some(name) = self.past_session_names()?.remove(&session.native_id) {
            session.title = name;
        }
        let (page, launch) = tokio::join!(
            self.conversation_history_page(id.clone(), None),
            self.past_session_launch(&id, &session)
        );
        let config = self.conversation_launch_config(
            session.tool,
            &session.home,
            &self.model_config_launches(),
        );
        Ok(RemotePastSessionRead {
            session: remote_session(&session, config)?,
            page: page?,
            resume_unavailable_reason: launch.err(),
        })
    }

    /// Where and with which tool the conversation would open; the arguments are still empty.
    pub(super) fn past_session_target(
        &self,
        session: &PastSession,
    ) -> Result<NativeSessionLaunch, Reason> {
        let directory = session
            .working_directory
            .canonicalize()
            .ok()
            .filter(|path| path.is_dir())
            .ok_or(Reason::DirectoryMissing)?;
        let runtime = self
            .tool_runtime(session.tool)
            .filter(|runtime| vibe_platform::launch_executable_available(&runtime.executable))
            .ok_or(Reason::ToolUnavailable)?;
        if session.tool == ToolKind::Antigravity
            && !vibe_integrations::agy_workspace_trusted(&session.home, &directory)
        {
            return Err(Reason::WorkspaceUntrusted);
        }
        Ok(NativeSessionLaunch {
            arguments: Vec::new(),
            tool: session.tool,
            executable: runtime.executable.clone(),
            home: session.home.clone(),
            directory,
        })
    }

    /// The exact resume command, or why the conversation cannot be continued now.
    async fn past_session_launch(
        &self,
        id: &ToolSessionId,
        session: &PastSession,
    ) -> Result<NativeSessionLaunch, Reason> {
        let mut launch = self.past_session_target(session)?;
        if self.past_session_open(id, session).await? {
            return Err(Reason::AlreadyOpen);
        }
        launch.arguments = resume_arguments(session.tool, &session.home, session.native_id)
            .ok_or(Reason::Unconfirmed)?;
        Ok(launch)
    }

    /// ADR0581 rule 6: fresh native evidence; anything unreadable is `Unconfirmed`, never closed.
    async fn past_session_open(
        &self,
        id: &ToolSessionId,
        session: &PastSession,
    ) -> Result<bool, Reason> {
        let native = session.native_id;
        {
            let mut reopened = self
                .past_sessions
                .reopened
                .lock()
                .map_err(|_| Reason::Unconfirmed)?;
            reopened.retain(|_, at| at.elapsed() < REOPENED);
            if reopened.contains_key(id) {
                return Ok(true);
            }
        }
        match session.tool {
            ToolKind::Codex | ToolKind::Claude => {
                let runtime = self
                    .session_runtime(session.tool, id)
                    .ok()
                    .flatten()
                    .ok_or(Reason::Unconfirmed)?;
                let tool = session.tool;
                tokio::task::spawn_blocking(move || {
                    if tool == ToolKind::Codex {
                        codex_adapter(&runtime)
                            .ok()?
                            .session_writer_process(native)
                            .ok()
                            .map(|owner| owner.is_some())
                    } else {
                        claude_adapter(&runtime)
                            .ok()?
                            .session_process_id(native)
                            .ok()
                            .map(|owner| owner.is_some())
                    }
                })
                .await
                .ok()
                .flatten()
                .ok_or(Reason::Unconfirmed)
            }
            ToolKind::Antigravity => self
                .agy_presence_owners()
                .await
                .map(|owners| owners.contains_key(&native))
                .ok_or(Reason::Unconfirmed),
            ToolKind::Pi => self
                .pi_conversation_open(native)
                .await
                .ok_or(Reason::Unconfirmed),
        }
    }

    pub(super) async fn resume_past_session(
        &self,
        session: ToolSessionId,
        operation_id: OperationId,
        owner: Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        self.check_launch_owner(Some(owner))?;
        let state = self.self_weak.upgrade().ok_or_else(internal_error)?;
        // The Service owns the side effect even when the phone disconnects mid-request.
        tokio::spawn(async move { state.resume_locked(session, operation_id, owner).await })
            .await
            .map_err(|_| ApiError::outcome_unknown("resume task was interrupted"))?
    }

    async fn resume_locked(
        &self,
        id: ToolSessionId,
        operation_id: OperationId,
        owner: Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        let _gate = self.project_operations.lock().await;
        let operation = self.session_operation(&id);
        let _operation = operation.lock().await;
        self.check_launch_owner(Some(owner))?;
        let target = format!("{}resume:{id}", owner_prefix(Some(owner)));
        if self.receipt_exists(operation_id)? {
            // Replays the same request or rejects a reused operation ID.
            self.begin_or_replay(RESUME_METHOD, &target, None, operation_id, &id)?;
            return self.launch_status(operation_id, owner);
        }
        let session = self.find_past_session(&id).await?;
        let mut launch = self.past_session_launch(&id, &session).await.map_err(|_| {
            ApiError::new(
                ErrorCode::StaleTarget,
                "this conversation cannot be continued now",
                false,
            )
        })?;
        self.inject_claude_launch_hooks(&mut launch).await;
        self.inject_pi_launch_extension(&mut launch).await;
        self.inject_agy_launch_hooks(&mut launch).await;
        self.check_launch_owner(Some(owner))?;
        if self
            .begin_or_replay(RESUME_METHOD, &target, None, operation_id, &id)?
            .is_some()
        {
            return self.launch_status(operation_id, owner);
        }
        self.mark_reopened(&id, true);
        let directory = launch.directory.clone();
        let outcome = self.open_resumed_ai_terminal(launch).await;
        if matches!(&outcome, Err(error) if *error != LaunchError::OutcomeUnknown) {
            self.mark_reopened(&id, false);
        }
        if let Ok(terminal) = &outcome
            && session.tool == ToolKind::Antigravity
        {
            self.register_reopened_agy_later(session.native_id, *terminal, directory);
        }
        self.record_launch_outcome(operation_id, outcome.map(|terminal| (terminal, Some(id))))
    }

    /// Waits for agy's presence lock in the background; the phone must not wait with it.
    pub(super) fn register_reopened_agy_later(
        &self,
        id: Uuid,
        terminal: vibe_protocol::TerminalId,
        directory: PathBuf,
    ) {
        let Some(state) = self.self_weak.upgrade() else {
            return;
        };
        tokio::spawn(async move {
            state.register_reopened_agy(id, terminal, directory).await;
            state.discovery_reads.invalidate();
            let _ = state.list_conversations().await;
        });
    }

    pub(super) fn mark_reopened(&self, id: &ToolSessionId, open: bool) {
        let mut reopened = self
            .past_sessions
            .reopened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if open {
            reopened.insert(id.clone(), Instant::now());
        } else {
            reopened.remove(id);
        }
    }
}

fn remote_session(
    session: &PastSession,
    launch_config: Option<vibe_protocol::ConversationLaunchConfig>,
) -> Result<RemotePastSession, ApiError> {
    Ok(RemotePastSession {
        session_id: session_id(session)?,
        tool: session.tool,
        title: session.title.clone(),
        working_directory: session.working_directory.clone(),
        updated_at_ms: session.updated_at_ms,
        launch_config,
    })
}

#[cfg(test)]
mod tests;
