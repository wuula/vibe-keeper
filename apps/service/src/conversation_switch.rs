//! ADR0488: the phone moves an idle external agy/Claude conversation into a built-in terminal.
//!
//! Every precondition is proven before the receipt is written, so a refusal has no side effect.
//! After that the exact native process is ended and its exit confirmed before the same
//! conversation is reopened in a built-in terminal; any doubt is recorded as unknown and never
//! retried.
use super::conversations::{claude_adapter, session_tool, terminate_confirmed_process};
use super::projects::owner_prefix;
use super::{ServiceState, internal_error};
use std::time::Duration;
use vibe_platform::{NativeSessionLaunch, PlatformErrorCode, ProcessIdentity, ProcessPlatform};
use vibe_protocol::{
    ApiError, ConversationLaunchError as LaunchError, ConversationLaunchState as LaunchState,
    ConversationLaunchStatus, ConversationProcessIdentity, ConversationReadRequest,
    ConversationSendUnavailableReason as Reason, ErrorCode, HostResizeRequest, OperationId,
    TerminalCreateRequest, ToolKind, ToolSessionId,
};

pub(super) const SWITCH_METHOD: &str = "conversation.switch_built_in";
const POLL: Duration = Duration::from_millis(50);
/// Same bound as `conversation.terminate` for a confirmed process exit.
const EXIT_POLLS: u32 = 40;
/// ADR0488 rule 5: time for the reopened agy to take its presence lock.
const AGY_REGISTRATION: Duration = Duration::from_secs(15);

/// Receipt fingerprint: the same operation must name the same session and message.
#[derive(serde::Serialize)]
struct SwitchFingerprint<'a> {
    session_id: &'a ToolSessionId,
    expected_latest_message_id: Option<&'a str>,
}

/// Everything proven before any side effect.
struct Prepared {
    tool: ToolKind,
    native_id: uuid::Uuid,
    process: ProcessIdentity,
    launch: NativeSessionLaunch,
}

/// How an accepted switch ended, mapped onto the launch receipt.
enum Outcome {
    Opened,
    Failed(LaunchError),
    Unknown,
}

fn refused(message: &'static str) -> ApiError {
    ApiError::new(ErrorCode::StaleTarget, message, false)
}

fn unavailable(message: &'static str) -> ApiError {
    ApiError::new(ErrorCode::CapabilityUnavailable, message, false)
}

/// The tool-specific reason under which the phone offers the switch (ADR0488 rule 2).
const fn switch_reason(tool: ToolKind) -> Option<Reason> {
    match tool {
        ToolKind::Antigravity => Some(Reason::ExternalTerminal),
        ToolKind::Claude => Some(Reason::ExternalIntegrationDisabled),
        ToolKind::Codex | ToolKind::Pi => None,
    }
}

/// Reopens the same native conversation instead of starting or forking a new one.
fn resume_arguments(tool: ToolKind, native_id: uuid::Uuid) -> Vec<String> {
    let flag = if tool == ToolKind::Antigravity {
        "--conversation"
    } else {
        "--resume"
    };
    vec![flag.to_owned(), native_id.to_string()]
}

impl ServiceState {
    pub(super) async fn switch_conversation_to_built_in(
        &self,
        session_id: ToolSessionId,
        request: vibe_remote::RemoteSessionSwitchRequest,
        owner: uuid::Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        self.check_launch_owner(Some(owner))?;
        let state = self.self_weak.upgrade().ok_or_else(internal_error)?;
        // The Service owns the side effect even when the phone disconnects mid-request.
        tokio::spawn(async move { state.switch_locked(session_id, request, owner).await })
            .await
            .map_err(|_| ApiError::outcome_unknown("switch task was interrupted"))?
    }

    async fn switch_locked(
        &self,
        session_id: ToolSessionId,
        request: vibe_remote::RemoteSessionSwitchRequest,
        owner: uuid::Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        let _gate = self.project_operations.lock().await;
        let operation = self.session_operation(&session_id);
        let _operation = operation.lock().await;
        self.check_launch_owner(Some(owner))?;
        let target = format!("{}switch:{session_id}", owner_prefix(Some(owner)));
        let fingerprint = SwitchFingerprint {
            session_id: &session_id,
            expected_latest_message_id: request.expected_latest_message_id.as_deref(),
        };
        if self.receipt_exists(request.operation_id)? {
            // Replays the same request or rejects a reused operation ID.
            self.begin_or_replay(
                SWITCH_METHOD,
                &target,
                None,
                request.operation_id,
                &fingerprint,
            )?;
            return self.launch_status(request.operation_id, owner);
        }
        let prepared = self
            .prepare_switch(&session_id, request.expected_latest_message_id.as_deref())
            .await?;
        if self
            .begin_or_replay(
                SWITCH_METHOD,
                &target,
                None,
                request.operation_id,
                &fingerprint,
            )?
            .is_some()
        {
            return self.launch_status(request.operation_id, owner);
        }
        let outcome = self.execute_switch(&session_id, prepared).await;
        let status = ConversationLaunchStatus {
            operation_id: request.operation_id,
            state: match outcome {
                Outcome::Opened => LaunchState::Opened,
                Outcome::Failed(_) => LaunchState::Failed,
                Outcome::Unknown => LaunchState::OutcomeUnknown,
            },
            error: match outcome {
                Outcome::Opened => None,
                Outcome::Failed(error) => Some(error),
                Outcome::Unknown => Some(LaunchError::OutcomeUnknown),
            },
            terminal_id: None,
            session_id: None,
        };
        match status.error {
            None => self.resolve_succeeded(request.operation_id, &status)?,
            Some(LaunchError::OutcomeUnknown) => self.resolve_unknown(request.operation_id)?,
            Some(error) => {
                let code = serde_json::to_value(error).map_err(|_| internal_error())?;
                self.resolve_failed(
                    request.operation_id,
                    code.as_str().ok_or_else(internal_error)?,
                )?;
            }
        }
        Ok(status)
    }

    /// ADR0488 rule 4: proves the session may be switched now; refusals have no side effect.
    async fn prepare_switch(
        &self,
        session_id: &ToolSessionId,
        expected_latest_message_id: Option<&str>,
    ) -> Result<Prepared, ApiError> {
        let tool = session_tool(session_id)?;
        let wanted = switch_reason(tool)
            .ok_or_else(|| unavailable("only agy and Claude sessions can be switched"))?;
        let fresh = self
            .read_conversation(ConversationReadRequest {
                session_id: session_id.clone(),
            })
            .await?
            .conversation;
        if fresh.actions.send_unavailable_reason != Some(wanted) {
            return Err(refused("this session cannot be switched now"));
        }
        if fresh.latest_message_id.as_deref() != expected_latest_message_id {
            return Err(refused("the conversation changed since it was shown"));
        }
        let process = self.conversation_process(session_id.clone()).await?;
        // agy is launch-only (one local home); Claude reopens in the session's own home.
        let runtime = if tool == ToolKind::Claude {
            self.session_runtime(tool, session_id)?
        } else {
            self.tool_runtime(tool).cloned()
        }
        .ok_or_else(|| unavailable("tool integration is unavailable"))?;
        if tool == ToolKind::Claude {
            // The external reason is reported before busy, so idleness is proven separately.
            let status = claude_adapter(&runtime)?
                .native_status(session_id)
                .await
                .map_err(|_| refused("Claude status could not be confirmed"))?;
            if !status.idle || status.process != process {
                return Err(refused("Claude is not idle"));
            }
        }
        let directory = fresh
            .working_directory
            .canonicalize()
            .ok()
            .filter(|path| path.is_absolute() && path.is_dir())
            .ok_or_else(|| refused("the session directory is unavailable"))?;
        if tool == ToolKind::Antigravity
            && !vibe_integrations::agy_workspace_trusted(&self.agy_home()?, &directory)
        {
            return Err(unavailable("agy does not trust this directory yet"));
        }
        if !vibe_platform::launch_executable_available(&runtime.executable) {
            return Err(unavailable("tool executable is unavailable"));
        }
        let native_id = session_id
            .as_str()
            .rsplit(':')
            .next()
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
            .ok_or_else(|| refused("session identity is invalid"))?;
        let mut launch = NativeSessionLaunch {
            arguments: resume_arguments(tool, native_id),
            tool,
            executable: runtime.executable.clone(),
            home: runtime.home.clone(),
            directory,
        };
        let plain = launch.arguments.len();
        self.inject_claude_launch_hooks(&mut launch).await;
        self.inject_agy_launch_hooks(&mut launch).await;
        // Without the per-launch Hooks the reopened session could not be sent to either.
        if launch.arguments.len() == plain {
            return Err(unavailable("launch hooks are unavailable"));
        }
        Ok(Prepared {
            tool,
            native_id,
            process,
            launch,
        })
    }

    /// ADR0488 rules 5–6, after the receipt is pending.
    async fn execute_switch(&self, session_id: &ToolSessionId, prepared: Prepared) -> Outcome {
        let Prepared {
            tool,
            native_id,
            process,
            launch,
        } = prepared;
        match self.end_switched_process(session_id, process).await {
            Ok(true) => {}
            Ok(false) => return Outcome::Unknown,
            Err(error) if error.code == ErrorCode::OutcomeUnknown => return Outcome::Unknown,
            Err(_) => return Outcome::Failed(LaunchError::TerminalUnavailable),
        }
        if tool == ToolKind::Antigravity && !self.agy_lock_released(native_id, process).await {
            return Outcome::Unknown;
        }
        self.discovery_reads.invalidate();
        let working_directory = launch.directory.clone();
        let spawn = self.native_ai_spawn_plan(launch);
        let operation_id = OperationId::new();
        let create = TerminalCreateRequest {
            operation_id,
            display_name: Some(tool.label().to_owned()),
            working_directory: Some(spawn.working_directory.clone()),
            initial_size: HostResizeRequest {
                rows: 30,
                columns: 100,
                pixel_width: 0,
                pixel_height: 0,
            },
        };
        if self
            .begin_or_replay(
                "terminal.create",
                "terminal.create",
                None,
                operation_id,
                &create,
            )
            .is_err()
        {
            return Outcome::Failed(LaunchError::LaunchFailed);
        }
        let terminal = match self
            .spawn_terminal_prepared(create, spawn, None, None)
            .await
        {
            Ok(created) => created.terminal,
            Err(error) if error.code == ErrorCode::OutcomeUnknown => return Outcome::Unknown,
            Err(_) => return Outcome::Failed(LaunchError::LaunchFailed),
        };
        if tool == ToolKind::Antigravity {
            self.register_reopened_agy(native_id, terminal.terminal_id, working_directory)
                .await;
        }
        // Links the new terminal to the session and refreshes the phone list.
        self.discovery_reads.invalidate();
        let _ = self.list_conversations().await;
        Outcome::Opened
    }

    /// Ends the exact process with the same guard/automation shutdown as `conversation.terminate`.
    /// `Ok(false)` means the exit was not confirmed in time.
    async fn end_switched_process(
        &self,
        session_id: &ToolSessionId,
        process: ProcessIdentity,
    ) -> Result<bool, ApiError> {
        {
            let _guard_operation = self.guard_operations.lock().await;
            self.disable_guard_locked(session_id)?;
            self.disable_session_automations_locked(session_id).await?;
            terminate_confirmed_process(
                &self.hook_processes,
                process,
                &ConversationProcessIdentity {
                    process_id: process.process_id,
                    started_at: process.started_at.to_string(),
                },
            )
            .await?;
        }
        for _ in 0..EXIT_POLLS {
            match self.hook_processes.identity(process.process_id).await {
                Err(error) if error.code == PlatformErrorCode::NotFound => return Ok(true),
                Ok(current) if current != process => return Ok(true),
                Err(_) => return Ok(false),
                Ok(_) => tokio::time::sleep(POLL).await,
            }
        }
        Ok(false)
    }

    /// agy's presence lock is free (or held by another process) after the old one exited.
    async fn agy_lock_released(&self, id: uuid::Uuid, old: ProcessIdentity) -> bool {
        for _ in 0..EXIT_POLLS {
            match self.agy_lock_owner(id).await {
                None => return true,
                Some(owner) if owner != old => return true,
                Some(_) => tokio::time::sleep(POLL).await,
            }
        }
        false
    }

    /// ADR0488 rule 5: agy fires no `SessionStart` when reopened, so the conversation is
    /// registered once the new presence-lock holder is proven to descend from the new Host.
    pub(super) async fn register_reopened_agy(
        &self,
        id: uuid::Uuid,
        terminal: vibe_protocol::TerminalId,
        working_directory: std::path::PathBuf,
    ) {
        let host = {
            let Ok(database) = self.database.lock() else {
                return;
            };
            vibe_storage::TerminalRepository::new(&database)
                .get(terminal)
                .ok()
                .and_then(|record| {
                    Some(ProcessIdentity {
                        process_id: record.process_id?,
                        started_at: record.process_started_at?,
                    })
                })
        };
        let Some(host) = host else {
            return;
        };
        let deadline = tokio::time::Instant::now() + AGY_REGISTRATION;
        while tokio::time::Instant::now() < deadline {
            if let Some(owner) = self.agy_lock_owner(id).await
                && matches!(
                    vibe_platform::process_descends_from_any(owner, &[host]).await,
                    Ok(Some(_))
                )
            {
                let _ = self.register_agy_session(id, owner, working_directory);
                return;
            }
            tokio::time::sleep(POLL * 4).await;
        }
    }
}
