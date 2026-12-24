//! ADR0577: one native context compaction requested from the phone. Delivery is confirmed by the
//! request itself; the result comes only from records the tool appends afterwards.
use super::{
    ApiError, ErrorCode, ServiceState, codex_send::send_error, conversations::session_tool,
    decode_receipt, internal_error,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;
use vibe_integrations::{CompactionProgress, CompactionWatch, LiveCodex};
use vibe_protocol::{HostToolInput, HostToolWriteOutcome, OperationId, ToolKind, ToolSessionId};
use vibe_remote::{RemoteCompactState as State, RemoteSessionCompactResult};

/// Longest wait for the native result; afterwards it is unknown and sending is allowed again.
const RESULT_DEADLINE: Duration = Duration::from_secs(300);
const RESULT_STEP: Duration = Duration::from_millis(500);
/// Lets the native command menu settle before the separate Enter.
const COMMAND_SETTLE: Duration = Duration::from_millis(300);
const MAX_JOBS: usize = 64;

#[derive(Debug, Clone, Copy)]
pub(super) struct Job {
    operation: OperationId,
    device: Uuid,
    state: State,
}

/// The latest compaction of each session. Memory only: after a restart the result is unknown.
pub(super) type Jobs = Arc<Mutex<HashMap<String, Job>>>;

fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "this session cannot be compacted from the phone now",
        false,
    )
}

fn unknown() -> ApiError {
    ApiError::outcome_unknown("the compaction may have been requested")
}

impl ServiceState {
    /// A tool may drop or misplace a message that arrives while it compacts.
    pub(super) fn refuse_while_compacting(&self, session: &ToolSessionId) -> Result<(), ApiError> {
        let jobs = self.compactions.lock().map_err(|_| internal_error())?;
        if jobs
            .get(session.as_str())
            .is_some_and(|job| job.state == State::Running)
        {
            return Err(ApiError::new(
                ErrorCode::StaleTarget,
                "the session is compacting its context",
                true,
            ));
        }
        Ok(())
    }

    pub(super) fn compact_status(
        &self,
        session: &ToolSessionId,
        operation: OperationId,
        device: Uuid,
    ) -> Result<RemoteSessionCompactResult, ApiError> {
        let jobs = self.compactions.lock().map_err(|_| internal_error())?;
        Ok(RemoteSessionCompactResult {
            state: jobs
                .get(session.as_str())
                .filter(|job| job.operation == operation && job.device == device)
                .map_or(State::Unknown, |job| job.state),
        })
    }

    pub(super) async fn compact_conversation(
        &self,
        session: ToolSessionId,
        operation: OperationId,
        device: Uuid,
    ) -> Result<RemoteSessionCompactResult, ApiError> {
        let lock = self.session_operation(&session);
        let _operation = lock.lock().await;
        self.check_interaction_device(device)?;
        if let Some(receipt) = self.begin_or_replay(
            "conversation.compact",
            session.as_str(),
            None,
            operation,
            &serde_json::json!({"session_id": session, "device_id": device}),
        )? {
            let first: RemoteSessionCompactResult = decode_receipt(receipt)?;
            return if first.state == State::Running {
                self.compact_status(&session, operation, device)
            } else {
                Ok(first)
            };
        }
        let outcome = match self.refuse_while_compacting(&session) {
            Ok(()) => self.start_compaction(&session).await,
            Err(error) => Err(error),
        };
        let (outcome, watch) = match outcome {
            Ok(Some(watch)) => (Ok(State::Running), Some(watch)),
            Ok(None) => (Ok(State::Failed), None),
            Err(error) => (Err(error), None),
        };
        if let Some(watch) = watch {
            self.follow_compaction(&session, operation, device, watch)?;
        }
        self.finish_conversation_action(
            operation,
            outcome.map(|state| RemoteSessionCompactResult { state }),
        )
    }

    fn follow_compaction(
        &self,
        session: &ToolSessionId,
        operation: OperationId,
        device: Uuid,
        mut watch: CompactionWatch,
    ) -> Result<(), ApiError> {
        let key = session.as_str().to_owned();
        {
            let mut jobs = self.compactions.lock().map_err(|_| internal_error())?;
            if jobs.len() >= MAX_JOBS {
                jobs.retain(|_, job| job.state == State::Running);
            }
            jobs.insert(
                key.clone(),
                Job {
                    operation,
                    device,
                    state: State::Running,
                },
            );
        }
        let jobs = Arc::clone(&self.compactions);
        tokio::spawn(async move {
            let deadline = Instant::now() + RESULT_DEADLINE;
            let state = loop {
                let read = tokio::task::spawn_blocking(move || {
                    let progress = watch.poll();
                    (watch, progress)
                })
                .await;
                let Ok((returned, progress)) = read else {
                    break State::Unknown;
                };
                watch = returned;
                match progress {
                    CompactionProgress::Completed => break State::Completed,
                    CompactionProgress::Failed => break State::Failed,
                    CompactionProgress::Unknown => break State::Unknown,
                    CompactionProgress::Running if Instant::now() >= deadline => {
                        break State::Unknown;
                    }
                    CompactionProgress::Running => tokio::time::sleep(RESULT_STEP).await,
                }
            };
            if let Ok(mut jobs) = jobs.lock()
                && let Some(job) = jobs.get_mut(&key).filter(|job| job.operation == operation)
            {
                job.state = state;
            }
        });
        Ok(())
    }

    /// Returns the pinned record watch, or `None` when the tool refused at once.
    async fn start_compaction(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<CompactionWatch>, ApiError> {
        match session_tool(session)? {
            ToolKind::Codex => self.compact_codex(session).await.map(Some),
            ToolKind::Claude => self.compact_claude(session).await.map(Some),
            ToolKind::Pi => self.compact_pi_conversation(session).await,
            ToolKind::Antigravity => Err(unavailable()),
        }
    }

    async fn compact_codex(&self, session: &ToolSessionId) -> Result<CompactionWatch, ApiError> {
        if let Some(target) = self.owned_codex_target(session).await? {
            let _mutation = target.mutation(self).await?;
            let watch = pin(ToolKind::Codex, target.adapter.home(), target.id).await?;
            if target
                .native
                .prepare_send(target.id)
                .await
                .map_err(send_error)?
                .is_some()
            {
                return Err(unavailable());
            }
            target.revalidate(self).await?;
            target.native.compact(target.id).await.map_err(send_error)?;
            return Ok(watch);
        }
        let runtime = self
            .session_runtime(ToolKind::Codex, session)?
            .ok_or_else(unavailable)?;
        let target = session.clone();
        let (adapter, id, writer) = tokio::task::spawn_blocking(move || {
            let adapter = super::codex_adapter(&runtime)?;
            let session = super::conversations::find_codex_session(&adapter, &target)?;
            if session.is_subagent {
                return Err(unavailable());
            }
            let writer = adapter
                .session_writer_process(session.native_id)
                .map_err(super::codex_api_error)?
                .ok_or_else(unavailable)?;
            Ok((adapter, session.native_id, writer))
        })
        .await
        .map_err(|_| internal_error())??;
        let watch = pin(ToolKind::Codex, adapter.home(), id).await?;
        let native = LiveCodex::connect(&adapter).await.map_err(send_error)?;
        if native.prepare_send(id).await.map_err(send_error)?.is_some() {
            return Err(unavailable());
        }
        let current = tokio::task::spawn_blocking(move || adapter.session_writer_process(id))
            .await
            .map_err(|_| internal_error())?
            .map_err(super::codex_api_error)?;
        if current != Some(writer) {
            return Err(unavailable());
        }
        native.compact(id).await.map_err(send_error)?;
        Ok(watch)
    }

    /// Claude has no compaction interface, so the fixed command is typed into its verified idle
    /// built-in terminal. Keyboard input on the computer in between cancels the write.
    async fn compact_claude(&self, session: &ToolSessionId) -> Result<CompactionWatch, ApiError> {
        let runtime = self
            .session_runtime(ToolKind::Claude, session)?
            .ok_or_else(unavailable)?;
        let native = session
            .as_str()
            .rsplit(':')
            .next()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or_else(unavailable)?;
        let before = self.claude_native_status(session).await?;
        let terminal = self
            .claude_host_terminal(session)?
            .ok_or_else(unavailable)?;
        if !before.idle || !self.host_verifies_tool(&terminal, before.process).await {
            return Err(unavailable());
        }
        let watch = pin(ToolKind::Claude, &runtime.home, native).await?;
        let client = self
            .control_client(&terminal)
            .await
            .map_err(|_| unavailable())?;
        // An older Host without the sequence cannot protect what the user is typing.
        let sequence = client
            .observe_tool(vibe_protocol::HostObserveToolRequest {
                process_id: before.process.process_id,
                started_at: before.process.started_at,
            })
            .await
            .ok()
            .filter(|observed| observed.verified)
            .and_then(|observed| observed.input_sequence)
            .ok_or_else(unavailable)?;
        let stage = |input| {
            client.tool_input(vibe_protocol::HostToolInputRequest {
                process_id: before.process.process_id,
                started_at: before.process.started_at,
                input,
                input_sequence: Some(sequence),
            })
        };
        match stage(HostToolInput::Text {
            text: "/compact".to_owned(),
        })
        .await
        {
            Ok(result) => match result.outcome {
                HostToolWriteOutcome::Written => {}
                HostToolWriteOutcome::NotForeground | HostToolWriteOutcome::InputChanged => {
                    return Err(unavailable());
                }
                HostToolWriteOutcome::OutcomeUnknown => return Err(unknown()),
            },
            Err(super::TerminalHostClientError::Remote(error))
                if error.code == ErrorCode::InvalidRequest =>
            {
                return Err(unavailable());
            }
            Err(super::TerminalHostClientError::Remote(_)) => return Err(unknown()),
            Err(_) => {
                self.invalidate_host_session(&terminal);
                return Err(unknown());
            }
        }
        tokio::time::sleep(COMMAND_SETTLE).await;
        let current = self
            .claude_native_status(session)
            .await
            .map_err(|_| unknown())?;
        if !current.idle || current.process != before.process {
            return Err(unknown());
        }
        match stage(HostToolInput::Enter).await {
            Ok(result) if result.outcome == HostToolWriteOutcome::Written => Ok(watch),
            Ok(_) | Err(_) => Err(unknown()),
        }
    }
}

async fn pin(
    tool: ToolKind,
    home: &std::path::Path,
    native: Uuid,
) -> Result<CompactionWatch, ApiError> {
    let home = home.to_path_buf();
    tokio::task::spawn_blocking(move || CompactionWatch::in_home(tool, &home, native))
        .await
        .map_err(|_| internal_error())?
        .map_err(|_| unavailable())
}
