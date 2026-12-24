//! Fresh tool evidence and confirmed input for local automation only.
use super::{
    ApiError, Duration, ErrorCode, Instant, ProcessIdentity, ServiceState, codex_adapter,
    codex_api_error, find_codex_session, internal_error, invalid_request, session_tool,
};
use std::collections::HashSet;
use vibe_core::automation::Observation;
use vibe_integrations::{ClaudeHookObservation, ClaudeSessionStatus};
use vibe_protocol::{
    AutomationBuiltinTarget, AutomationConfig, AutomationTargetsResult,
    ConversationProcessIdentity, ConversationRole, ConversationSendRequest, OperationId, ToolKind,
    ToolSessionId,
};

impl ServiceState {
    pub(super) async fn automation_observation(&self, session: &ToolSessionId) -> Observation {
        // ADR0394: pi follows the Codex pattern on its verified control channel.
        if session_tool(session) == Ok(ToolKind::Pi) {
            return self.pi_automation_observation(session).await;
        }
        // ADR0412: agy scheduled messages observe the verified Hook turn state.
        if session_tool(session) == Ok(ToolKind::Antigravity) {
            return self.agy_automation_observation(session).await;
        }
        if session_tool(session) == Ok(ToolKind::Claude) {
            return match self.claude_automation_observation(session).await {
                Ok(value) if value.status == ClaudeSessionStatus::Completed => {
                    value.event_id.map_or(Observation::Unknown, |event| {
                        Observation::Idle(format!("{}:{event}", value.process.started_at))
                    })
                }
                Ok(value) if value.status == ClaudeSessionStatus::Closed => Observation::Missing,
                Ok(_) => Observation::Busy,
                Err(_) => Observation::Unknown,
            };
        }
        match self.owned_codex_target(session).await {
            Ok(Some(target)) => {
                return match target.turn(self).await {
                    Ok(Some(turn)) if turn.status == super::CodexTurnStatus::Completed => {
                        Observation::Idle(turn.id)
                    }
                    Ok(Some(_)) => Observation::Busy,
                    _ => Observation::Unknown,
                };
            }
            Err(_) => return Observation::Unknown,
            Ok(None) => {}
        }
        let Ok(Some(runtime)) = self.session_runtime(ToolKind::Codex, session) else {
            return Observation::Missing;
        };
        let session = session.clone();
        match tokio::task::spawn_blocking(move || {
            let adapter = codex_adapter(&runtime)?;
            let target = find_codex_session(&adapter, &session)?;
            let mut server = adapter.connect().map_err(codex_api_error)?;
            let turn = server
                .latest_turn(target.native_id)
                .map_err(codex_api_error)?;
            Ok::<_, ApiError>(match turn {
                Some(turn) if turn.status == super::CodexTurnStatus::Completed => {
                    Observation::Idle(turn.id)
                }
                Some(_) => Observation::Busy,
                None => Observation::Unknown,
            })
        })
        .await
        {
            Ok(Ok(observation)) => observation,
            Ok(Err(error)) if error.code == ErrorCode::NotFound => Observation::Missing,
            _ => Observation::Unknown,
        }
    }

    pub(super) async fn claude_automation_observation(
        &self,
        session: &ToolSessionId,
    ) -> Result<ClaudeHookObservation, ApiError> {
        self.claude_observation(session, super::claude_stop::Probe::Fresh)
            .await
    }

    /// Hook observation; an in-progress Hook is cross-checked against Claude's native status,
    /// located per `probe` (ADR0526).
    pub(super) async fn claude_observation(
        &self,
        session: &ToolSessionId,
        probe: super::claude_stop::Probe,
    ) -> Result<ClaudeHookObservation, ApiError> {
        let runtime = self
            .session_runtime(ToolKind::Claude, session)?
            .ok_or_else(unavailable)?;
        let native_id = session
            .as_str()
            .rsplit(':')
            .next()
            .and_then(|value| value.parse().ok())
            .ok_or_else(unavailable)?;
        let observation = {
            let registries = self.claude_hooks.lock().await;
            registries
                .get(&runtime.home)
                .ok_or_else(unavailable)?
                .observation(native_id, &self.hook_processes)
                .await
                .map_err(super::claude_api_error)?
        };
        if observation.status != ClaudeSessionStatus::InProgress {
            return Ok(observation);
        }
        let adapter = super::conversations::claude_adapter(&runtime)?;
        let native = match probe {
            super::claude_stop::Probe::Fresh => adapter.native_status(session).await,
            super::claude_stop::Probe::Display => adapter.native_status_recent(session).await,
        };
        let Ok(native) = native else {
            return Ok(observation);
        };
        let now = super::unix_time_millis().map_err(|_| super::internal_error())?;
        // An idle snapshot predating UserPromptSubmit is normal startup, not an interrupt.
        // Wait for normal Stop/StopFailure delivery; an unconfirmed end fails closed for retry.
        if !native.idle
            || native.process != observation.process
            || !native
                .status_updated_at_ms
                .is_some_and(|at| at > observation.observed_at_ms && now.saturating_sub(at) >= 1000)
        {
            return Ok(observation);
        }
        let registries = self.claude_hooks.lock().await;
        let current = registries
            .get(&runtime.home)
            .ok_or_else(unavailable)?
            .observation(native_id, &self.hook_processes)
            .await
            .map_err(super::claude_api_error)?;
        if current != observation {
            return Ok(current);
        }
        Ok(ClaudeHookObservation {
            status: ClaudeSessionStatus::Interrupted,
            ..observation
        })
    }

    pub(super) async fn automation_targets(
        &self,
        session: &ToolSessionId,
    ) -> Result<AutomationTargetsResult, ApiError> {
        match session_tool(session)? {
            // ADR0412: agy scheduled messages support only a unique verified built-in terminal.
            ToolKind::Antigravity => {
                let builtin = self.agy_builtin_automation_target(session).await;
                return Ok(AutomationTargetsResult {
                    unavailable_reason: builtin
                        .is_none()
                        .then(|| "built_in_terminal_required".into()),
                    builtin,
                });
            }
            ToolKind::Claude => {}
            // ADR0538: Codex/pi still deliver through native input, but only while the session
            // runs in a built-in terminal; no terminal target is stored for them.
            ToolKind::Codex | ToolKind::Pi => {
                return Ok(AutomationTargetsResult {
                    unavailable_reason: (!self
                        .native_automation_in_builtin_terminal(session)
                        .await?)
                        .then(|| "built_in_terminal_required".into()),
                    builtin: None,
                });
            }
        }
        // ADR0508: Claude terminal messages go only to a Host-verified built-in terminal
        // (ADR0377); external Terminal/iTerm2 panes are no longer a delivery route.
        let observation = self.claude_automation_observation(session).await.ok();
        let builtin = match &observation {
            Some(observation) => {
                let process = self.conversation_process(session.clone()).await?;
                if process != observation.process {
                    return Err(unavailable());
                }
                self.builtin_automation_target(session, process).await?
            }
            None => None,
        };
        // Already in a built-in terminal: what is missing is the verified Hook/process evidence.
        let unavailable_reason = builtin.is_none().then(|| {
            if matches!(self.claude_host_terminal(session), Ok(Some(_))) {
                "authenticated_hook_required"
            } else {
                "built_in_terminal_required"
            }
            .into()
        });
        Ok(AutomationTargetsResult {
            unavailable_reason,
            builtin,
        })
    }

    /// ADR0538: whether a Codex/pi session currently runs in a Vibe Keeper built-in terminal —
    /// an owned Codex runtime, or the unique running built-in terminal whose current session it
    /// is. Unknown ownership is an error, never a guess. Other tools are never "native".
    pub(super) async fn native_automation_in_builtin_terminal(
        &self,
        session: &ToolSessionId,
    ) -> Result<bool, ApiError> {
        match session_tool(session)? {
            ToolKind::Codex if self.owned_codex_target(session).await?.is_some() => Ok(true),
            ToolKind::Codex | ToolKind::Pi => Ok(self.builtin_terminal_of(session)?.is_some()),
            ToolKind::Claude | ToolKind::Antigravity => Ok(false),
        }
    }

    /// The unique running built-in terminal (any integration route) whose current session is this.
    fn builtin_terminal_of(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<vibe_storage::TerminalRecord>, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let records = vibe_storage::WorkspaceRepository::new(&database)
            .list()
            .map_err(super::storage_api_error)?;
        let mut matches = records
            .into_iter()
            .filter(|record| record.active_session_id.as_ref() == Some(session));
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

    /// The running built-in terminal whose Host currently verifies this Claude as foreground.
    async fn builtin_automation_target(
        &self,
        session: &ToolSessionId,
        process: ProcessIdentity,
    ) -> Result<Option<AutomationBuiltinTarget>, ApiError> {
        let Some(terminal) = self.claude_host_terminal(session)? else {
            return Ok(None);
        };
        if !self.host_verifies_tool(&terminal, process).await {
            return Ok(None);
        }
        Ok(Some(AutomationBuiltinTarget {
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
            process: ConversationProcessIdentity {
                process_id: process.process_id,
                started_at: process.started_at.to_string(),
            },
        }))
    }

    pub(super) async fn validate_automation_target(
        &self,
        config: &AutomationConfig,
    ) -> Result<(), ApiError> {
        match session_tool(&config.session_id)? {
            ToolKind::Codex | ToolKind::Pi => {
                if config.builtin_target.is_some() {
                    return Err(invalid_request("Codex and pi automation use native input"));
                }
                if !self
                    .native_automation_in_builtin_terminal(&config.session_id)
                    .await?
                {
                    return Err(unavailable());
                }
                if matches!(
                    self.automation_observation(&config.session_id).await,
                    Observation::Missing | Observation::Unknown
                ) {
                    return Err(unavailable());
                }
            }
            ToolKind::Claude => {
                // Terminal keystrokes must not contain embedded submission/control keys.
                if config.text.chars().any(char::is_control) {
                    return Err(invalid_request(
                        "Claude terminal messages must be a single line without control characters",
                    ));
                }
                let current = self.automation_targets(&config.session_id).await?;
                if config.builtin_target.is_none() || current.builtin != config.builtin_target {
                    return Err(unavailable());
                }
            }
            ToolKind::Antigravity => {
                if config
                    .text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                {
                    return Err(invalid_request(
                        "Antigravity CLI scheduled messages contain invalid control characters",
                    ));
                }
                let current = self.automation_targets(&config.session_id).await?;
                if config.builtin_target.is_none() || current.builtin != config.builtin_target {
                    return Err(unavailable());
                }
            }
        }
        Ok(())
    }

    pub(super) async fn send_automation(
        &self,
        config: &AutomationConfig,
        operation_id: OperationId,
    ) -> Result<(), ApiError> {
        let tool = session_tool(&config.session_id)?;
        if matches!(tool, ToolKind::Codex | ToolKind::Pi) {
            if !self
                .native_automation_in_builtin_terminal(&config.session_id)
                .await?
            {
                return Err(unavailable());
            }
            return self
                .send_conversation_owned_locked(
                    ConversationSendRequest {
                        session_id: config.session_id.clone(),
                        operation_id,
                        text: config.text.clone(),
                    },
                    None,
                )
                .await
                .map(|_| ());
        }
        if let Some(receipt) = self.begin_or_replay(
            "automation.execute",
            config.session_id.as_str(),
            None,
            operation_id,
            config,
        )? {
            return super::decode_receipt(receipt);
        }
        let result = if tool == ToolKind::Antigravity {
            self.send_agy_automation(config).await
        } else {
            self.send_claude_automation(config).await
        };
        self.finish_conversation_action(operation_id, result)
    }

    async fn send_agy_automation(&self, config: &AutomationConfig) -> Result<(), ApiError> {
        self.validate_automation_target(config).await?;
        let target = config.builtin_target.as_ref().ok_or_else(unavailable)?;
        self.send_agy_builtin_automation(config, target).await
    }

    async fn send_claude_automation(&self, config: &AutomationConfig) -> Result<(), ApiError> {
        self.validate_automation_target(config).await?;
        let target = config.builtin_target.as_ref().ok_or_else(unavailable)?;
        self.send_claude_builtin_automation(config, target).await
    }

    /// Types the message into the verified built-in terminal (ADR0377): text, re-verify native
    /// state, then Enter; success only when the exact text appears as a new user message.
    async fn send_claude_builtin_automation(
        &self,
        config: &AutomationConfig,
        target: &AutomationBuiltinTarget,
    ) -> Result<(), ApiError> {
        use vibe_protocol::{HostToolInput, HostToolWriteOutcome as Outcome};
        let process = ProcessIdentity {
            process_id: target.process.process_id,
            started_at: target
                .process
                .started_at
                .parse()
                .map_err(|_| unavailable())?,
        };
        let terminal = self
            .claude_host_terminal(&config.session_id)?
            .filter(|terminal| {
                terminal.terminal_id == target.terminal_id
                    && terminal.host_generation == target.host_generation
            })
            .ok_or_else(unavailable)?;
        let before = self
            .claude_automation_observation(&config.session_id)
            .await?;
        if before.status != ClaudeSessionStatus::Completed || before.process != process {
            return Err(unavailable());
        }
        let previous_ids: HashSet<_> = self
            .claude_automation_history(&config.session_id)
            .await?
            .into_iter()
            .map(|message| message.id)
            .collect();
        let client = self
            .control_client(&terminal)
            .await
            .map_err(|_| unavailable())?;
        let stage = |input| {
            client.tool_input(vibe_protocol::HostToolInputRequest {
                process_id: process.process_id,
                started_at: process.started_at,
                input,
                input_sequence: None,
            })
        };
        // Nothing written yet: a definite refusal stays a plain unavailability.
        match stage(HostToolInput::Text {
            text: config.text.clone(),
        })
        .await
        {
            Ok(result) if result.outcome == Outcome::Written => {}
            Ok(result) if result.outcome == Outcome::NotForeground => {
                return Err(unavailable());
            }
            Err(super::TerminalHostClientError::Remote(error))
                if error.code == ErrorCode::InvalidRequest =>
            {
                return Err(unavailable());
            }
            Err(super::TerminalHostClientError::Remote(_)) | Ok(_) => return Err(unknown()),
            Err(_) => {
                self.invalidate_host_session(&terminal);
                return Err(unknown());
            }
        }
        // Text is now in the input box; every later doubt is unknown and never replayed.
        let current = self
            .claude_automation_observation(&config.session_id)
            .await
            .map_err(|_| unknown())?;
        if current != before {
            return Err(unknown());
        }
        match stage(HostToolInput::Enter).await {
            Ok(result) if result.outcome == Outcome::Written => {}
            Ok(_) | Err(_) => return Err(unknown()),
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let after = self
                .claude_automation_observation(&config.session_id)
                .await
                .map_err(|_| unknown())?;
            if after.process != process {
                return Err(unknown());
            }
            if after.event_id != before.event_id
                && self
                    .claude_automation_history(&config.session_id)
                    .await
                    .map_err(|_| unknown())?
                    .iter()
                    .any(|message| {
                        message.role == ConversationRole::User
                            && !previous_ids.contains(&message.id)
                            && message.text == config.text
                    })
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(unknown())
    }

    pub(super) async fn claude_automation_history(
        &self,
        session: &ToolSessionId,
    ) -> Result<Vec<vibe_protocol::ConversationMessage>, ApiError> {
        let runtime = self
            .session_runtime(ToolKind::Claude, session)?
            .ok_or_else(unavailable)?;
        let session = session.clone();
        tokio::task::spawn_blocking(move || {
            super::conversations::read_claude_conversation(&runtime, &session).map(|value| {
                value
                    .history
                    .map_or_else(Vec::new, |history| history.messages)
            })
        })
        .await
        .map_err(|_| internal_error())?
    }
}

fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "live session and exact terminal input must be verified",
        false,
    )
}
fn unknown() -> ApiError {
    ApiError::outcome_unknown(
        "Claude message delivery could not be confirmed; review before resuming",
    )
}
