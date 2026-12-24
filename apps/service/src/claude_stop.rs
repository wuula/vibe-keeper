//! A single interrupt to an identity-verified terminal, confirmed by fresh native idle.
use super::{ApiError, ConversationStopRequest, ConversationStopResult, ErrorCode, ServiceState};
use vibe_integrations::{ClaudeNativeStatus, ClaudeSessionStatus};
use vibe_platform::{ProcessIdentity, WindowDescriptor};
use vibe_protocol::ToolSessionId;

/// ADR0526: list/detail display locates Claude processes in the shared recent agent list
/// (ADR0515); every action keeps a fresh `claude agents` probe.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Probe {
    Fresh,
    Display,
}

pub(super) struct ClaudeRunningTurn {
    pub process: ProcessIdentity,
    pub id: String,
    idle_after_ms: u64,
}

pub(super) enum ClaudeStopTarget {
    /// The Vibe-owned built-in terminal whose verified foreground tool is this Claude (ADR0376).
    Host(Box<vibe_storage::TerminalRecord>),
    Direct(String),
    Window(WindowDescriptor, String),
}

/// What happened when the built-in terminal Host was asked to interrupt.
pub(super) enum HostInterrupt {
    Written,
    /// Definitely nothing was written (not foreground, or an older Host without the RPC).
    Refused,
    Unknown,
}

impl ServiceState {
    /// A native peer-delivered message need not produce `UserPromptSubmit`. Its verified busy
    /// transition is a separate stop identity, never authorization for automatic failure retry.
    pub(super) async fn claude_running_turn(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<ClaudeRunningTurn>, ApiError> {
        let native = self.claude_native_status(session).await?;
        self.claude_running_turn_from(session, &native, Probe::Fresh)
            .await
    }

    /// Display-only [`Self::claude_running_turn`]: the process is located in the shared recent
    /// agent list (ADR0515). Stop/send actions keep the fresh variant.
    pub(super) async fn claude_running_turn_recent(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<ClaudeRunningTurn>, ApiError> {
        let native = self.claude_native_status_recent(session).await?;
        self.claude_running_turn_from(session, &native, Probe::Display)
            .await
    }

    /// Display-only [`Self::claude_native_status`] from the shared recent agent list (ADR0515).
    pub(super) async fn claude_native_status_recent(
        &self,
        session: &ToolSessionId,
    ) -> Result<ClaudeNativeStatus, ApiError> {
        let runtime = self
            .session_runtime(vibe_protocol::ToolKind::Claude, session)?
            .ok_or_else(unavailable)?;
        super::conversations::claude_adapter(&runtime)?
            .native_status_recent(session)
            .await
            .map_err(super::claude_api_error)
    }

    /// The authenticated native registry status of this exact live Claude.
    pub(super) async fn claude_native_status(
        &self,
        session: &ToolSessionId,
    ) -> Result<ClaudeNativeStatus, ApiError> {
        let runtime = self
            .session_runtime(vibe_protocol::ToolKind::Claude, session)?
            .ok_or_else(unavailable)?;
        super::conversations::claude_adapter(&runtime)?
            .native_status(session)
            .await
            .map_err(super::claude_api_error)
    }

    /// Same as [`Self::claude_running_turn`] for an already verified native status.
    pub(super) async fn claude_running_turn_from(
        &self,
        session: &ToolSessionId,
        native: &ClaudeNativeStatus,
        probe: Probe,
    ) -> Result<Option<ClaudeRunningTurn>, ApiError> {
        if !native.busy {
            return Ok(None);
        }
        let observation = self.claude_observation(session, probe).await.ok();
        if let Some(hook) = &observation {
            if hook.process != native.process {
                return Ok(None);
            }
            if hook.status == ClaudeSessionStatus::InProgress {
                return Ok(hook.event_id.map(|event| ClaudeRunningTurn {
                    process: native.process,
                    id: format!(
                        "claude-hook:{}:{}:{event}:{}",
                        native.process.process_id,
                        native.process.started_at,
                        native.status_updated_at_ms.unwrap_or_default()
                    ),
                    idle_after_ms: hook
                        .observed_at_ms
                        .max(native.status_updated_at_ms.unwrap_or_default()),
                }));
            }
        }
        let Some(at) = native.status_updated_at_ms.filter(|at| {
            *at > 0
                && observation
                    .as_ref()
                    .is_none_or(|hook| *at > hook.observed_at_ms)
        }) else {
            return Ok(None);
        };
        Ok(Some(ClaudeRunningTurn {
            process: native.process,
            id: format!(
                "claude-native:{}:{}:{at}",
                native.process.process_id, native.process.started_at
            ),
            idle_after_ms: at,
        }))
    }

    /// Chooses how to stop this exact Claude process.
    ///
    /// A built-in terminal association is preferred because it needs no system permission.
    /// `verify_host` is false only for capability projection, which must not call the Host on
    /// every list refresh; the stop itself always re-verifies the Host foreground first.
    pub(super) async fn claude_stop_target(
        &self,
        session: &ToolSessionId,
        process: ProcessIdentity,
        verify_host: bool,
    ) -> Result<ClaudeStopTarget, ApiError> {
        if let Some(terminal) = self.claude_host_terminal(session)?
            && (!verify_host || self.host_verifies_tool(&terminal, process).await)
        {
            return Ok(ClaudeStopTarget::Host(Box::new(terminal)));
        }
        // Only the list's stop-availability check skips Host verification; it is display.
        let probe = if verify_host {
            Probe::Fresh
        } else {
            Probe::Display
        };
        self.platform_stop_target(session, process, probe).await
    }

    async fn platform_stop_target(
        &self,
        session: &ToolSessionId,
        process: ProcessIdentity,
        probe: Probe,
    ) -> Result<ClaudeStopTarget, ApiError> {
        if let Ok(Some(binding)) = self.window.terminal_interrupt_target(process).await {
            return Ok(ClaudeStopTarget::Direct(binding));
        }
        let mut panes = self.claude_window_panes(session, probe).await?;
        let (Some((window, pane)), None) = (panes.pop(), panes.pop()) else {
            return Err(unavailable());
        };
        Ok(ClaudeStopTarget::Window(window, pane))
    }

    /// External Terminal/iTerm2 panes running this Hook-verified Claude. Discovery runs only with
    /// enhanced window control on; it now serves stopping alone (ADR0378, ADR0508).
    async fn claude_window_panes(
        &self,
        session: &ToolSessionId,
        probe: Probe,
    ) -> Result<Vec<(WindowDescriptor, String)>, ApiError> {
        if !self.workspace_preferences()?.enhanced_guard_enabled {
            return Ok(Vec::new());
        }
        let Ok(observation) = self.claude_observation(session, probe).await else {
            return Ok(Vec::new());
        };
        let process = match probe {
            Probe::Fresh => self.conversation_process(session.clone()).await?,
            Probe::Display => self.conversation_process_display(session.clone()).await?,
        };
        if process != observation.process {
            return Err(unavailable());
        }
        let windows =
            tokio::time::timeout(std::time::Duration::from_secs(5), self.window.windows())
                .await
                .map_err(|_| unavailable())?
                .map_err(super::platform_api_error)?;
        let mut panes = Vec::new();
        for window in windows {
            if let Ok(pane) = self
                .window
                .terminal_pane(&window, observation.process)
                .await
            {
                panes.push((window, pane));
            }
        }
        Ok(panes)
    }

    /// The single running built-in terminal whose verified active session is this one.
    pub(super) fn claude_host_terminal(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<vibe_storage::TerminalRecord>, ApiError> {
        let database = self.database.lock().map_err(|_| super::internal_error())?;
        let records = vibe_storage::WorkspaceRepository::new(&database)
            .list()
            .map_err(super::storage_api_error)?;
        let mut matches = records.into_iter().filter(|record| {
            record.integration.is_legacy() && record.active_session_id.as_ref() == Some(session)
        });
        let (Some(record), None) = (matches.next(), matches.next()) else {
            return Ok(None);
        };
        let Ok(terminal) = vibe_storage::TerminalRepository::new(&database).get(record.terminal_id)
        else {
            return Ok(None);
        };
        Ok((terminal.host_generation == record.host_generation
            && terminal.state == vibe_storage::TerminalState::Running)
            .then_some(terminal))
    }

    pub(super) async fn host_verifies_tool(
        &self,
        terminal: &vibe_storage::TerminalRecord,
        process: ProcessIdentity,
    ) -> bool {
        let Ok(client) = self.control_client(terminal).await else {
            return false;
        };
        match client
            .observe_tool(vibe_protocol::HostObserveToolRequest {
                process_id: process.process_id,
                started_at: process.started_at,
            })
            .await
        {
            Ok(result) => {
                result.verified && result.status.foreground == vibe_protocol::HostForeground::Tool
            }
            Err(super::TerminalHostClientError::Remote(_)) => false,
            Err(_) => {
                self.invalidate_host_session(terminal);
                false
            }
        }
    }

    pub(super) async fn host_interrupt(
        &self,
        terminal: &vibe_storage::TerminalRecord,
        process: ProcessIdentity,
    ) -> HostInterrupt {
        use vibe_protocol::HostToolWriteOutcome as Outcome;
        let Ok(client) = self.control_client(terminal).await else {
            return HostInterrupt::Refused;
        };
        match client
            .interrupt_tool(vibe_protocol::HostInterruptToolRequest {
                process_id: process.process_id,
                started_at: process.started_at,
            })
            .await
        {
            Ok(result) => match result.outcome {
                Outcome::Written => HostInterrupt::Written,
                // Interrupts never bind an input sequence, so `InputChanged` means nothing written.
                Outcome::NotForeground | Outcome::InputChanged => HostInterrupt::Refused,
                Outcome::OutcomeUnknown => HostInterrupt::Unknown,
            },
            // An older Host rejects the unknown method before touching its PTY.
            Err(super::TerminalHostClientError::Remote(error))
                if error.code == ErrorCode::InvalidRequest =>
            {
                HostInterrupt::Refused
            }
            Err(super::TerminalHostClientError::Remote(_)) => HostInterrupt::Unknown,
            Err(_) => {
                self.invalidate_host_session(terminal);
                HostInterrupt::Unknown
            }
        }
    }

    async fn send_platform_interrupt(
        &self,
        target: ClaudeStopTarget,
        process: ProcessIdentity,
    ) -> Result<(), ApiError> {
        match target {
            ClaudeStopTarget::Direct(binding) => {
                self.window.send_terminal_interrupt(process, &binding).await
            }
            ClaudeStopTarget::Window(window, pane) => {
                if !self.workspace_preferences()?.enhanced_guard_enabled {
                    return Err(unavailable());
                }
                self.window
                    .send_terminal_escape(&window, process, &pane)
                    .await
            }
            ClaudeStopTarget::Host(_) => return Err(unavailable()),
        }
        .map_err(|_| unknown())
    }

    pub(super) async fn stop_claude_conversation(
        &self,
        request: &ConversationStopRequest,
        owner: Option<uuid::Uuid>,
    ) -> Result<ConversationStopResult, ApiError> {
        let before = self
            .claude_running_turn(&request.session_id)
            .await?
            .filter(|turn| turn.id == request.native_turn_id)
            .ok_or_else(stale)?;
        let target = self
            .claude_stop_target(&request.session_id, before.process, true)
            .await?;
        let runtime = self
            .session_runtime(vibe_protocol::ToolKind::Claude, &request.session_id)?
            .ok_or_else(unavailable)?;
        let adapter = super::conversations::claude_adapter(&runtime)?;
        let _guard_operation = self.guard_operations.lock().await;
        if let Some(device) = owner {
            self.check_interaction_device(device)?;
        }
        let ready = self
            .claude_running_turn(&request.session_id)
            .await?
            .filter(|turn| turn.process == before.process && turn.id == before.id)
            .ok_or_else(unavailable)?;
        if matches!(target, ClaudeStopTarget::Window(..))
            && !self.workspace_preferences()?.enhanced_guard_enabled
        {
            return Err(unavailable());
        }
        self.disable_guard_locked(&request.session_id)?;
        match target {
            ClaudeStopTarget::Host(terminal) => {
                match self.host_interrupt(&terminal, before.process).await {
                    HostInterrupt::Written => {}
                    HostInterrupt::Unknown => return Err(unknown()),
                    // Nothing reached the PTY, so an existing permissioned path may still act.
                    HostInterrupt::Refused => {
                        let fallback = self
                            .platform_stop_target(&request.session_id, before.process, Probe::Fresh)
                            .await?;
                        self.send_platform_interrupt(fallback, before.process)
                            .await?;
                    }
                }
            }
            target => self.send_platform_interrupt(target, before.process).await?,
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let current = adapter
                .native_status(&request.session_id)
                .await
                .map_err(|_| unknown())?;
            if current.process != before.process {
                return Err(unknown());
            }
            if current.idle
                && current
                    .status_updated_at_ms
                    .is_some_and(|at| at > ready.idle_after_ms)
            {
                return Ok(ConversationStopResult { accepted: true });
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(unknown());
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    }
}
fn stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "the requested turn is no longer running",
        false,
    )
}
fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "verify one exact terminal input buffer before stopping Claude",
        false,
    )
}
fn unknown() -> ApiError {
    ApiError::outcome_unknown(
        "guard is disabled; native interruption was not confirmed and must not be replayed",
    )
}
