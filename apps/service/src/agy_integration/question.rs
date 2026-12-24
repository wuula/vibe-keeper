//! ADR0410: agy's native `ask_question` dialog on the phone. The `PreToolUse` Hook reports the
//! questions; an answer is typed as keys into the verified built-in terminal only while no
//! keyboard input reached that terminal since the question was asked, and it counts as
//! delivered only when agy records exactly those answers for that question.
use super::{ServiceState, inside_hook_directory, invalid_request, stale};
use crate::{ApiError, ErrorCode, internal_error};
use serde::Deserialize;
use serde_json::Value;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use uuid::Uuid;
use vibe_integrations::NativeInteraction;
use vibe_platform::ProcessIdentity;
use vibe_protocol::{
    HostToolWriteOutcome as Outcome, InteractionOutcome, InteractionPhase,
    InteractionRespondRequest, InteractionRespondResult, InteractionSnapshot,
    InteractionUnavailableReason, ToolSessionId,
};

/// agy draws its dialog right after the Hook returns; an answer arriving sooner waits for it.
#[cfg(not(test))]
const DIALOG_READY: Duration = Duration::from_millis(1500);
#[cfg(test)]
const DIALOG_READY: Duration = Duration::from_millis(0);
/// Pause between keys so agy handles each before the next one arrives.
const KEY_STEP: Duration = Duration::from_millis(40);
#[cfg(not(test))]
const ANSWER_CONFIRMATION: Duration = Duration::from_secs(20);
#[cfg(test)]
const ANSWER_CONFIRMATION: Duration = Duration::from_millis(800);
const ANSWER_POLL: Duration = Duration::from_millis(200);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgyQuestionEventRequest {
    event: String,
    conversation_id: Uuid,
    transcript_path: PathBuf,
    working_directory: PathBuf,
    agy_process: ProcessIdentity,
    hook_process: ProcessIdentity,
    tool_call_id: String,
    step_index: u64,
    #[serde(default)]
    arguments: Value,
}

/// The built-in terminal that may answer, and its user-input sequence when the question came.
#[derive(Clone, Copy, PartialEq, Eq)]
struct QuestionChannel {
    terminal_id: vibe_protocol::TerminalId,
    host_generation: vibe_protocol::HostGeneration,
    input_sequence: u64,
}

/// The one open `ask_question` dialog of a live agy conversation.
pub(super) struct PendingQuestion {
    process: ProcessIdentity,
    call_id: String,
    step_index: u64,
    /// `None` when the questions have a shape this integration does not answer.
    native: Option<NativeInteraction>,
    channel: Option<QuestionChannel>,
    asked_at: Instant,
}

impl PendingQuestion {
    pub(super) const fn process(&self) -> ProcessIdentity {
        self.process
    }
}

fn interaction_stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "native request is no longer pending",
        false,
    )
}

fn input_unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "this agy question can only be answered on the computer",
        false,
    )
}

impl ServiceState {
    /// Records or withdraws the open question of a verified, already listed agy conversation.
    pub(crate) async fn agy_question_event(
        &self,
        request: AgyQuestionEventRequest,
    ) -> Result<Value, ApiError> {
        if !vibe_integrations::AGY_QUESTION_EVENTS.contains(&request.event.as_str())
            || request.tool_call_id.is_empty()
            || request.tool_call_id.len() > 256
        {
            return Err(invalid_request("unknown agy question event"));
        }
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
        let id = file.conversation_id;
        let live = self
            .live_agy_session(id)
            .await
            .filter(|live| live.process == process && live.file == file)
            .ok_or_else(stale)?;
        if request.event == "PostToolUse" {
            let mut runtime = self.agy_sessions.lock().map_err(|_| internal_error())?;
            if runtime
                .questions
                .get(&id)
                .is_some_and(|q| q.process == process && q.call_id == request.tool_call_id)
            {
                runtime.questions.remove(&id);
            }
            return Ok(Value::from("Accepted"));
        }
        let native = NativeInteraction::agy(Uuid::new_v4(), &request.arguments, self.locale()).ok();
        let channel = if native.is_some() {
            self.agy_question_channel(live.process).await
        } else {
            None
        };
        // agy shows one dialog at a time; a new question replaces any older one.
        let mut runtime = self.agy_sessions.lock().map_err(|_| internal_error())?;
        if runtime
            .questions
            .get(&id)
            .is_some_and(|q| q.process == process && q.call_id == request.tool_call_id)
        {
            // Repeated Hook delivery must not restore a submitted answer or bind a fresh
            // keyboard sequence after the computer changed the dialog.
            return Ok(Value::from("Accepted"));
        }
        runtime.questions.insert(
            id,
            PendingQuestion {
                process,
                call_id: request.tool_call_id,
                step_index: request.step_index,
                native,
                channel,
                asked_at: Instant::now(),
            },
        );
        Ok(Value::from("Accepted"))
    }

    /// The unique live built-in terminal whose Host verifies this foreground agy. The list's
    /// cached session association may not exist yet when a fast first reply asks a question.
    /// Capture the sequence now; never acquire a new one after the dialog has opened.
    async fn agy_question_channel(&self, process: ProcessIdentity) -> Option<QuestionChannel> {
        let (terminal, input_sequence) = self.agy_verified_host_terminal(process).await?;
        Some(QuestionChannel {
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
            input_sequence: input_sequence?,
        })
    }

    /// The open question of a live agy conversation, if any, as a phone interaction.
    pub(crate) async fn agy_pending_interactions(
        &self,
        session: &ToolSessionId,
    ) -> Result<InteractionSnapshot, ApiError> {
        let mut snapshot = InteractionSnapshot {
            available: true,
            unavailable_reason: None,
            requests: Vec::new(),
        };
        let (_, id) = self.agy_native_id(session)?;
        let live = self.live_agy_session(id).await;
        let channel = if let Some(live) = &live {
            self.agy_question_channel(live.process).await
        } else {
            None
        };
        let mut runtime = self.agy_sessions.lock().map_err(|_| internal_error())?;
        let Some(question) = runtime.questions.get_mut(&id) else {
            return Ok(snapshot);
        };
        if live.is_none_or(|live| live.process != question.process) {
            runtime.questions.remove(&id);
            return Ok(snapshot);
        }
        if question.channel != channel {
            // Never bind a fresh sequence to a dialog the computer may already have changed.
            question.channel = None;
        }
        match &question.native {
            None => {
                snapshot.unavailable_reason =
                    Some(InteractionUnavailableReason::UnsupportedRequest);
            }
            Some(native) => {
                snapshot.requests.push(native.request.clone());
                if question.channel.is_none() {
                    snapshot.available = false;
                    snapshot.unavailable_reason =
                        Some(InteractionUnavailableReason::NativeInputUnavailable);
                }
            }
        }
        Ok(snapshot)
    }

    /// Puts the question back to waiting after a definite refusal (nothing was typed);
    /// `lost_channel` keeps it viewable but no longer answerable from the phone.
    fn restore_agy_question(&self, id: Uuid, request: Uuid, lost_channel: bool) {
        if let Ok(mut runtime) = self.agy_sessions.lock()
            && let Some(question) = runtime.questions.get_mut(&id)
            && let Some(native) = question.native.as_mut()
            && native.request.id == request
        {
            native.request.phase = InteractionPhase::Waiting;
            native.request.revision = 1;
            if lost_channel {
                question.channel = None;
            }
        }
    }

    /// Types one phone answer into agy's untouched dialog and confirms it from the transcript.
    /// After the first key is written every doubt is an unknown outcome, never replayed.
    #[allow(clippy::too_many_lines)] // One ordered sequence of checks, writes and confirmation.
    pub(crate) async fn answer_agy_question(
        &self,
        session: &ToolSessionId,
        answer: &InteractionRespondRequest,
        device: Uuid,
    ) -> Result<InteractionRespondResult, ApiError> {
        use vibe_protocol::HostToolInputRequest;
        let (_, id) = self.agy_native_id(session)?;
        let live = self
            .live_agy_session(id)
            .await
            .ok_or_else(interaction_stale)?;
        let (plan, channel, step_index, ready_after) = {
            let mut runtime = self.agy_sessions.lock().map_err(|_| internal_error())?;
            let question = runtime
                .questions
                .get_mut(&id)
                .filter(|q| q.process == live.process)
                .ok_or_else(interaction_stale)?;
            let native = question
                .native
                .as_mut()
                .filter(|native| native.request.id == answer.request_id)
                .ok_or_else(interaction_stale)?;
            let choices = native
                .agy_choices(answer)
                .map_err(crate::interactions::answer_error)?;
            let plan = vibe_integrations::agy_answer_plan(&native.request.questions, &choices)
                .map_err(crate::interactions::answer_error)?;
            let channel = question.channel.ok_or_else(input_unavailable)?;
            let ready_after = DIALOG_READY.saturating_sub(question.asked_at.elapsed());
            // From here on this request is being answered; a second answer is stale.
            native.request.phase = InteractionPhase::Submitted;
            native.request.revision = 2;
            (plan, channel, question.step_index, ready_after)
        };
        // A fast phone tap waits for the original dialog; it does not create a failed/unknown
        // submission just because the Hook is still returning. All checks below run afterward.
        tokio::time::sleep(ready_after).await;
        let refused = |lost_channel: bool| {
            self.restore_agy_question(id, answer.request_id, lost_channel);
            input_unavailable()
        };
        let Ok(terminal) = self.running_terminal(channel.terminal_id, channel.host_generation)
        else {
            return Err(refused(true));
        };
        let Ok(client) = self.control_client(&terminal).await else {
            return Err(refused(false));
        };
        let unknown = || ApiError::outcome_unknown("the agy answer may have been typed");
        for (index, input) in plan.inputs.into_iter().enumerate() {
            if index > 0 {
                tokio::time::sleep(KEY_STEP).await;
            }
            // A device can be revoked or the dialog withdrawn while earlier keys are in flight.
            let valid_device = self.check_interaction_device(device);
            let still_pending = self
                .agy_sessions
                .lock()
                .map_err(|_| unknown())?
                .questions
                .get(&id)
                .is_some_and(|q| {
                    q.process == live.process
                        && q.channel == Some(channel)
                        && q.native.as_ref().is_some_and(|n| {
                            n.request.id == answer.request_id
                                && n.request.phase == InteractionPhase::Submitted
                        })
                });
            if valid_device.is_err() || !still_pending {
                if index > 0 {
                    return Err(unknown());
                }
                self.restore_agy_question(id, answer.request_id, false);
                valid_device?;
                return Err(interaction_stale());
            }
            let written = client
                .tool_input(HostToolInputRequest {
                    process_id: live.process.process_id,
                    started_at: live.process.started_at,
                    input,
                    input_sequence: Some(channel.input_sequence),
                })
                .await;
            match written {
                Ok(result) if result.outcome == Outcome::Written => {}
                // Nothing of this answer was typed yet: a definite refusal.
                Ok(result) if index == 0 && result.outcome == Outcome::NotForeground => {
                    return Err(refused(false));
                }
                // The computer typed into the terminal since the question came.
                Ok(result) if index == 0 && result.outcome == Outcome::InputChanged => {
                    return Err(refused(true));
                }
                // An older Host rejects keys or the sequence before writing anything.
                Err(crate::TerminalHostClientError::Remote(error))
                    if index == 0 && error.code == ErrorCode::InvalidRequest =>
                {
                    return Err(refused(true));
                }
                Err(crate::TerminalHostClientError::Remote(_)) | Ok(_) => return Err(unknown()),
                Err(_) => {
                    self.invalidate_host_session(&terminal);
                    return Err(unknown());
                }
            }
        }
        let deadline = tokio::time::Instant::now() + ANSWER_CONFIRMATION;
        loop {
            let file = live.file.clone();
            let recorded = tokio::task::spawn_blocking(move || {
                vibe_integrations::read_agy_question_answers(&file, step_index)
            })
            .await
            .map_err(|_| unknown())?
            .map_err(|_| unknown())?;
            if let Some(recorded) = recorded {
                // Exactly the typed answers; anything else (skipped, edited) is unknown.
                return if recorded == plan.expected {
                    Ok(InteractionRespondResult {
                        operation_id: answer.operation_id,
                        state: InteractionOutcome::Resolved,
                    })
                } else {
                    Err(unknown())
                };
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(unknown());
            }
            tokio::time::sleep(ANSWER_POLL).await;
        }
    }
}
