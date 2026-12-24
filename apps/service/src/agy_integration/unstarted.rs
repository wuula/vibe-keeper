//! ADR0544: remote-only discovery, read and first-message promotion for unstarted built-in agy
//! terminals. agy creates no conversation ID, presence lock or `SessionStart` Hook before its
//! first prompt, so a freshly launched built-in terminal is projected by its own `terminal_id`
//! until the first message creates a real native conversation.
use super::{MAX_SEND_TEXT, SEND_CONFIRMATION, STOP_STEP, agy_session_id, normalized, unavailable};
use crate::{
    ApiError, ConversationActions, ConversationReadResult, ConversationRuntimeStatus,
    ConversationSummary, ErrorCode, ServiceState, internal_error, invalid_request,
    storage_api_error,
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};
use uuid::Uuid;
use vibe_platform::{ProcessIdentity, ProcessPlatform};
use vibe_protocol::{
    ConversationSendRequest, ConversationSendResult, ConversationSendUnavailableReason as Reason,
    HostForeground, HostObserveToolRequest, HostToolInput, HostToolWriteOutcome as Outcome,
    TerminalId, ToolKind, ToolSessionId,
};
use vibe_storage::{TerminalRecord, WorkspaceRepository, WorkspaceTerminalRecord};

struct UnstartedAgyTerminal {
    home: PathBuf,
    record: WorkspaceTerminalRecord,
    terminal: TerminalRecord,
    shell: ProcessIdentity,
    tool_process: Option<ProcessIdentity>,
    starting: bool,
}

impl ServiceState {
    /// ADR0544: remote-facing placeholder rows for running built-in agy terminals that have not
    /// started any conversation yet. Desktop `list_conversations()` omits them because the desktop
    /// sidebar already renders running built-in terminals directly.
    pub(crate) async fn unstarted_built_in_agy_conversations(
        &self,
    ) -> Result<Vec<ConversationSummary>, ApiError> {
        let Ok(home) = self.agy_home() else {
            return Ok(Vec::new());
        };
        let records = self.candidate_unstarted_agy_terminals(&home)?;
        if records.is_empty() {
            return Ok(Vec::new());
        }
        let active_processes = self.active_agy_processes().await;
        let mut rows = Vec::new();
        for record in records {
            let Some(candidate) = self
                .inspect_unstarted_agy_terminal(&home, record, &active_processes)
                .await
            else {
                continue;
            };
            rows.push(self.unstarted_agy_summary(&candidate).await?);
        }
        Ok(rows)
    }

    /// Read-only view of one unstarted built-in agy placeholder (remote fallback on `NotFound`).
    pub(crate) async fn read_unstarted_built_in_agy(
        &self,
        session_id: &ToolSessionId,
    ) -> Result<Option<ConversationReadResult>, ApiError> {
        let Ok((home, id)) = self.agy_native_id(session_id) else {
            return Ok(None);
        };
        let Some(candidate) = self.find_unstarted_agy_terminal(&home, id).await? else {
            return Ok(None);
        };
        let conversation = self.unstarted_agy_summary(&candidate).await?;
        Ok(Some(ConversationReadResult {
            conversation,
            history: Some(vibe_protocol::ConversationHistory {
                messages: Vec::new(),
                diagnostics: Vec::new(),
                truncated: false,
            }),
            error_detail: None,
            record_too_large: false,
        }))
    }

    /// Directory target for an unstarted built-in agy placeholder (remote "open terminal here").
    pub(super) async fn unstarted_built_in_agy_directory(
        &self,
        home: &Path,
        id: Uuid,
    ) -> Option<vibe_platform::NativeDirectoryTerminal> {
        let candidate = self.find_unstarted_agy_terminal(home, id).await.ok()??;
        let directory = PathBuf::from(candidate.terminal.working_directory);
        (!directory.as_os_str().is_empty()).then(|| vibe_platform::NativeDirectoryTerminal {
            tool: ToolKind::Antigravity,
            home: home.to_path_buf(),
            directory,
        })
    }

    /// ADR0544: types the first phone message into an unstarted built-in agy terminal after
    /// verifying trust, Hook support and foreground process identity, then waits for `SessionStart`
    /// and exact transcript confirmation to promote it to its real native `session_id`.
    pub(super) async fn send_unstarted_built_in_agy(
        &self,
        request: &ConversationSendRequest,
        text: &str,
    ) -> Result<ConversationSendResult, ApiError> {
        if text.is_empty()
            || text.len() > MAX_SEND_TEXT
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(invalid_request("message text is invalid"));
        }
        let (home, id) = self.agy_native_id(&request.session_id)?;
        let candidate = self
            .find_unstarted_agy_terminal(&home, id)
            .await?
            .ok_or_else(unavailable)?;
        let Some(tool_process) = candidate.tool_process else {
            return Err(unavailable());
        };
        if candidate.starting {
            return Err(unavailable());
        }
        let working_directory = PathBuf::from(&candidate.terminal.working_directory);
        if self
            .unstarted_agy_send_unavailable(&home, &working_directory, Some(tool_process), false)
            .await
            .is_some()
        {
            return Err(unavailable());
        }
        let client = self
            .control_client(&candidate.terminal)
            .await
            .map_err(|_| unavailable())?;
        let observed = client
            .observe_tool(HostObserveToolRequest {
                process_id: tool_process.process_id,
                started_at: tool_process.started_at,
            })
            .await
            .map_err(|_| unavailable())?;
        if !observed.verified
            || !observed.status.input_ready
            || observed.status.foreground != HostForeground::Tool
            || observed.status.tool_exit_count > 0
        {
            return Err(unavailable());
        }
        // Re-check right before writing that no conversation already started in this terminal.
        if self
            .terminal_has_active_agy(candidate.shell, &self.active_agy_processes().await)
            .await
        {
            return Err(unavailable());
        }

        let stage = |input| {
            client.tool_input(vibe_protocol::HostToolInputRequest {
                process_id: tool_process.process_id,
                started_at: tool_process.started_at,
                input,
                input_sequence: None,
            })
        };
        let unknown = || ApiError::outcome_unknown("the agy message may have been typed");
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
                self.invalidate_host_session(&candidate.terminal);
                return Err(unknown());
            }
        }
        if self
            .terminal_has_active_agy(candidate.shell, &self.active_agy_processes().await)
            .await
        {
            return Err(unknown());
        }
        match stage(HostToolInput::Enter).await {
            Ok(result) if result.outcome == Outcome::Written => {}
            Ok(_) | Err(crate::TerminalHostClientError::Remote(_)) => return Err(unknown()),
            Err(_) => {
                self.invalidate_host_session(&candidate.terminal);
                return Err(unknown());
            }
        }

        self.wait_unstarted_agy_promotion(&home, tool_process, text)
            .await
    }

    async fn wait_unstarted_agy_promotion(
        &self,
        home: &Path,
        tool_process: ProcessIdentity,
        text: &str,
    ) -> Result<ConversationSendResult, ApiError> {
        let unknown = || ApiError::outcome_unknown("the agy message may have been typed");
        let deadline = tokio::time::Instant::now() + SEND_CONFIRMATION;
        while tokio::time::Instant::now() < deadline {
            let live_sessions = self.live_agy_sessions().await;
            for (new_id, live) in live_sessions {
                if !process_matches_or_descends(live.process, tool_process).await {
                    continue;
                }
                let file = live.file.clone();
                let steps = tokio::task::spawn_blocking(move || Self::agy_user_steps(&file))
                    .await
                    .map_err(|_| unknown())?;
                if let Some((step, body)) = steps.first() {
                    return if steps.len() == 1 && normalized(body) == text {
                        let promoted = agy_session_id(home, new_id)?;
                        self.discovery_reads.invalidate();
                        Ok(ConversationSendResult {
                            accepted: true,
                            native_action_id: step.clone(),
                            session_id: Some(promoted),
                        })
                    } else {
                        Err(unknown())
                    };
                }
            }
            tokio::time::sleep(STOP_STEP * 4).await;
        }
        Err(unknown())
    }

    fn candidate_unstarted_agy_terminals(
        &self,
        home: &Path,
    ) -> Result<Vec<WorkspaceTerminalRecord>, ApiError> {
        let records = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRepository::new(&database)
                .list()
                .map_err(storage_api_error)?
        };
        Ok(records
            .into_iter()
            .filter(|record| eligible_unstarted_agy_record(record, home))
            .collect())
    }

    async fn find_unstarted_agy_terminal(
        &self,
        home: &Path,
        id: Uuid,
    ) -> Result<Option<UnstartedAgyTerminal>, ApiError> {
        let target_id = TerminalId::from_uuid(id);
        let record = self
            .candidate_unstarted_agy_terminals(home)?
            .into_iter()
            .find(|record| record.terminal_id == target_id);
        let Some(record) = record else {
            return Ok(None);
        };
        let active_processes = self.active_agy_processes().await;
        Ok(self
            .inspect_unstarted_agy_terminal(home, record, &active_processes)
            .await)
    }

    async fn active_agy_processes(&self) -> HashSet<ProcessIdentity> {
        let mut processes: HashSet<ProcessIdentity> = self
            .live_agy_sessions()
            .await
            .into_iter()
            .map(|(_, live)| live.process)
            .collect();
        if let Some(owners) = self.agy_presence_owners().await {
            for holders in owners.into_values() {
                for process in holders {
                    if self.hook_processes.identity(process.process_id).await.ok() == Some(process)
                    {
                        processes.insert(process);
                    }
                }
            }
        }
        processes
    }

    async fn terminal_has_active_agy(
        &self,
        shell: ProcessIdentity,
        active_processes: &HashSet<ProcessIdentity>,
    ) -> bool {
        for process in active_processes {
            if process_matches_or_descends(*process, shell).await {
                return true;
            }
        }
        false
    }

    async fn inspect_unstarted_agy_terminal(
        &self,
        home: &Path,
        record: WorkspaceTerminalRecord,
        active_processes: &HashSet<ProcessIdentity>,
    ) -> Option<UnstartedAgyTerminal> {
        let (Some(process_id), Some(started_at)) =
            (record.child_process_id, record.child_process_started_at)
        else {
            return None;
        };
        let shell = ProcessIdentity {
            process_id,
            started_at,
        };
        if self.terminal_has_active_agy(shell, active_processes).await {
            return None;
        }
        let terminal = self
            .running_terminal(record.terminal_id, record.host_generation)
            .ok()?;
        let client = self.control_client(&terminal).await.ok()?;
        let status = client.status().await.ok()?;
        if status.tool_exit_count > 0 || status.foreground == HostForeground::Shell {
            return None;
        }
        let starting = !status.input_ready || status.foreground != HostForeground::Tool;
        let tool_process = if starting {
            None
        } else {
            status.tool_process.map(|p| ProcessIdentity {
                process_id: p.process_id,
                started_at: p.started_at,
            })
        };
        Some(UnstartedAgyTerminal {
            home: home.to_path_buf(),
            record,
            terminal,
            shell,
            tool_process,
            starting,
        })
    }

    async fn unstarted_agy_summary(
        &self,
        candidate: &UnstartedAgyTerminal,
    ) -> Result<ConversationSummary, ApiError> {
        let working_directory = PathBuf::from(&candidate.terminal.working_directory);
        let reason = self
            .unstarted_agy_send_unavailable(
                &candidate.home,
                &working_directory,
                candidate.tool_process,
                candidate.starting,
            )
            .await;
        let model_config = self.unstarted_agy_model_config_id(&candidate.terminal.command);
        Ok(ConversationSummary {
            completion_pending: false,
            not_started: true,
            embedded_terminal: true,
            guard_enabled: false,
            display_name: None,
            latest_message_id: None,
            session_id: agy_session_id(&candidate.home, candidate.record.terminal_id.as_uuid())?,
            tool: ToolKind::Antigravity,
            launch_config: Some(self.agy_launch_config(model_config)),
            config_file_state: None,
            session_config: None,
            working_directory,
            created_at: None,
            updated_at: None,
            preview: String::new(),
            status: ConversationRuntimeStatus::Idle,
            actions: ConversationActions {
                send: reason.is_none(),
                send_unavailable_reason: reason,
                stop: false,
                fork: false,
                guard: false,
            },
            native_turn_id: None,
        })
    }

    async fn unstarted_agy_send_unavailable(
        &self,
        home: &Path,
        working_directory: &Path,
        tool_process: Option<ProcessIdentity>,
        starting: bool,
    ) -> Option<Reason> {
        if starting {
            return Some(Reason::HookNotReady);
        }
        if tool_process.is_none() {
            return Some(Reason::NativeInputUnavailable);
        }
        if !self.agy_hooks_supported_for(working_directory).await {
            return Some(Reason::NativeInputUnavailable);
        }
        let trust_home = home.to_path_buf();
        let trust_dir = working_directory.to_path_buf();
        let trusted = tokio::task::spawn_blocking(move || {
            vibe_integrations::agy_workspace_trusted(&trust_home, &trust_dir)
        })
        .await
        .unwrap_or(false);
        if !trusted {
            return Some(Reason::WorkspaceUntrusted);
        }
        None
    }

    async fn agy_hooks_supported_for(&self, directory: &Path) -> bool {
        if vibe_platform::agy_hook_command(
            &self.state_root.join("vibe-keeper"),
            &vibe_integrations::AGY_HOOK_COMMAND,
        )
        .is_none()
        {
            return false;
        }
        let candidates = self.agy_hooks_candidates();
        let directory = directory.to_path_buf();
        tokio::task::spawn_blocking(move || {
            candidates.into_iter().any(|candidate| {
                vibe_integrations::agy_hooks_directory_sorts_after(&candidate, &directory)
            })
        })
        .await
        .unwrap_or(false)
    }

    fn unstarted_agy_model_config_id(&self, command: &str) -> Option<Uuid> {
        let prefix = self.state_root.join("agy-model-configs");
        let prefix_str = prefix.to_str()?;
        let rest = command.strip_prefix(prefix_str)?;
        let rest = rest.trim_start_matches(['/', '\\']);
        let segment = rest.split(['/', '\\']).next()?;
        Uuid::parse_str(segment).ok()
    }
}

fn eligible_unstarted_agy_record(record: &WorkspaceTerminalRecord, home: &Path) -> bool {
    if !record.integration.is_legacy()
        || !record.shell_first
        || record.tool != Some(ToolKind::Antigravity)
        || record.active_session_id.is_some()
    {
        return false;
    }
    let Some((ToolKind::Antigravity, recorded_home)) = &record.tool_home else {
        return false;
    };
    if recorded_home == home {
        return true;
    }
    match (recorded_home.canonicalize(), home.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

async fn process_matches_or_descends(process: ProcessIdentity, ancestor: ProcessIdentity) -> bool {
    process == ancestor
        || vibe_platform::process_is_descendant(process, ancestor)
            .await
            .unwrap_or(false)
}
