//! ADR0390: the per-session pi control helper, commands with receipts, stop and guard
//! continuation. A command is delivered at most once; anything unconfirmed is never replayed.
use super::{LiveSession, TurnState, stale, unavailable};
use crate::{
    ApiError, CodexTurn, CodexTurnStatus, ConversationSendRequest, ConversationSendResult,
    ConversationStopRequest, ConversationStopResult, ErrorCode, ServiceState, internal_error,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use uuid::Uuid;
use vibe_platform::{ProcessIdentity, ProcessPlatform};
use vibe_protocol::ToolSessionId;

/// How long one poll waits for a command before returning empty.
#[cfg(not(test))]
const POLL_WAIT: Duration = Duration::from_secs(2);
/// A helper that has not polled within this window is no longer a usable route.
const CONTROL_FRESH: Duration = Duration::from_secs(6);
/// Unclaimed commands are withdrawn after this, which proves they were never delivered.
#[cfg(not(test))]
const CLAIM_DEADLINE: Duration = Duration::from_secs(3);
/// A claimed command without a receipt after this is an unknown outcome.
#[cfg(not(test))]
const RECEIPT_DEADLINE: Duration = Duration::from_secs(5);
/// How long a delivered message may take to appear in the session file (ADR0393).
const SEND_RECORD_WAIT: Duration = Duration::from_secs(5);
/// Largest message accepted from the phone, as for Claude.
const MAX_SEND_TEXT: usize = 8192;
/// A delivered abort must be followed by a new `agent_end` within this window.
#[cfg(not(test))]
const STOP_CONFIRMATION: Duration = Duration::from_secs(10);
// Shorter windows keep the delivery-outcome tests fast; the state machine is identical.
#[cfg(test)]
const POLL_WAIT: Duration = Duration::from_millis(300);
#[cfg(test)]
const CLAIM_DEADLINE: Duration = Duration::from_secs(1);
#[cfg(test)]
const RECEIPT_DEADLINE: Duration = Duration::from_secs(1);
#[cfg(test)]
const STOP_CONFIRMATION: Duration = Duration::from_secs(3);
const MAX_COMMAND_TEXT: usize = 16 * 1024;
const WAIT_STEP: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Command {
    Abort,
    /// ADR0577: compact the context of an idle session.
    Compact,
    Message(String),
    /// ADR0397: text (may be empty) with images staged as private files.
    MessageWithImages {
        text: String,
        images: Vec<StagedImage>,
    },
}

/// One phone image written 0600 for the extension to read and attach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StagedImage {
    pub path: PathBuf,
    pub mime: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Queued,
    Claimed,
    Done,
    Refused,
}

#[derive(Debug, Clone)]
struct Pending {
    id: Uuid,
    command: Command,
    phase: Phase,
}

/// The control helper bound to one live session and its single in-flight command.
#[derive(Debug, Clone, Default)]
pub(super) struct Channel {
    helper: Option<(ProcessIdentity, Instant)>,
    pending: Option<Pending>,
    notify: Arc<Notify>,
}

impl Channel {
    pub(super) fn ready(&self) -> bool {
        self.helper
            .is_some_and(|(_, seen)| seen.elapsed() <= CONTROL_FRESH)
    }
}

/// What the extension reported for one delivered command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    Done,
    Refused,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PiControlPoll {
    session_file: PathBuf,
    pi_process: ProcessIdentity,
    hook_process: ProcessIdentity,
    #[serde(default)]
    working_directory: Option<PathBuf>,
    #[serde(default)]
    model_config: Option<Uuid>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Done,
    Refused,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PiControlAck {
    session_file: PathBuf,
    pi_process: ProcessIdentity,
    hook_process: ProcessIdentity,
    command_id: Uuid,
    outcome: Outcome,
}

fn not_delivered() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "the pi control helper did not take the command",
        false,
    )
}

fn delivery_unknown() -> ApiError {
    ApiError::outcome_unknown("the pi command was taken but its result was not confirmed")
}

fn turn_stale() -> ApiError {
    ApiError::new(
        ErrorCode::StaleTarget,
        "the requested turn is no longer running",
        false,
    )
}

impl ServiceState {
    /// Proves the caller is a live descendant of the live pi process and resolves `session_file`.
    async fn verify_pi_control_identity(
        &self,
        session_file: &std::path::Path,
        pi: ProcessIdentity,
        hook: ProcessIdentity,
    ) -> Result<(PathBuf, vibe_integrations::PiSessionFile), ApiError> {
        let resolved = self.pi_resolve_session_file(session_file)?;
        if self.hook_processes.identity(pi.process_id).await.ok() != Some(pi)
            || self.hook_processes.identity(hook.process_id).await.ok() != Some(hook)
            || !self
                .hook_processes
                .is_descendant(hook, pi)
                .await
                .unwrap_or(false)
        {
            return Err(stale());
        }
        Ok(resolved)
    }

    /// Proves the caller is a live descendant of the live pi process that already owns `file`.
    async fn verify_pi_control(
        &self,
        session_file: &std::path::Path,
        pi: ProcessIdentity,
        hook: ProcessIdentity,
    ) -> Result<Uuid, ApiError> {
        let (_, file) = self
            .verify_pi_control_identity(session_file, pi, hook)
            .await?;
        let runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
        match runtime.sessions.get(&file.session_id) {
            Some(live) if live.process == pi => Ok(file.session_id),
            Some(_) => Err(stale()),
            None => Err(ApiError::new(
                ErrorCode::NotFound,
                "pi session is not registered yet",
                true,
            )),
        }
    }

    /// ADR0420: verifies a polling control helper and recovers the session if Service restarted.
    async fn verify_or_recover_pi_control(
        &self,
        request: &PiControlPoll,
    ) -> Result<Uuid, ApiError> {
        let (home, file) = self
            .verify_pi_control_identity(
                &request.session_file,
                request.pi_process,
                request.hook_process,
            )
            .await?;
        let existing = {
            let runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
            match runtime.sessions.get(&file.session_id) {
                Some(live) if live.process == request.pi_process => Some(Ok(file.session_id)),
                Some(_) => Some(Err(stale())),
                None => None,
            }
        };
        if let Some(outcome) = existing {
            return outcome;
        }
        self.pi_remember_home(&home)?;
        let cwd = if let Some(dir) = request
            .working_directory
            .as_ref()
            .filter(|dir| dir.is_absolute())
        {
            dir.clone()
        } else {
            let probe = file.clone();
            tokio::task::spawn_blocking(move || vibe_integrations::read_pi_session_cwd(&probe))
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| home.clone())
        };
        let mut runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
        match runtime.sessions.get(&file.session_id) {
            Some(live) if live.process == request.pi_process => return Ok(file.session_id),
            Some(_) => return Err(stale()),
            None => {}
        }
        // One pi process shows one session; replace any stale session previously held by it.
        runtime
            .sessions
            .retain(|id, live| *id == file.session_id || live.process != request.pi_process);
        if runtime.sessions.len() >= super::MAX_LIVE_SESSIONS {
            return Err(ApiError::new(
                ErrorCode::CapacityExceeded,
                "too many live pi sessions",
                false,
            ));
        }
        let mut live = LiveSession::new(home, file.clone(), request.pi_process, cwd);
        live.model_config = request.model_config;
        runtime.sessions.insert(file.session_id, live);
        Ok(file.session_id)
    }

    /// The bound helper of a session, if another helper polls while it is still alive.
    fn pi_control_owner(&self, id: Uuid) -> Result<Option<ProcessIdentity>, ApiError> {
        let runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
        Ok(runtime
            .sessions
            .get(&id)
            .and_then(|live| live.control.helper.map(|(helper, _)| helper)))
    }

    /// `pi.hook.poll`: binds the first verified helper (recovering its session after Service
    /// restart per ADR0420) and hands it the queued command once.
    pub(crate) async fn pi_control_poll(&self, request: PiControlPoll) -> Result<Value, ApiError> {
        let id = self.verify_or_recover_pi_control(&request).await?;
        if let Some(owner) = self.pi_control_owner(id)?
            && owner != request.hook_process
            && self.hook_processes.identity(owner.process_id).await.ok() == Some(owner)
        {
            return Err(stale());
        }
        let notify = {
            let mut runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
            let live = runtime.sessions.get_mut(&id).ok_or_else(stale)?;
            live.control.helper = Some((request.hook_process, Instant::now()));
            if live
                .control
                .pending
                .as_ref()
                .is_some_and(|pending| pending.phase == Phase::Queued)
            {
                None
            } else {
                Some(Arc::clone(&live.control.notify))
            }
        };
        if let Some(notify) = notify {
            // notify_one keeps a permit when a command is queued before this wait starts.
            let _ = tokio::time::timeout(POLL_WAIT, notify.notified()).await;
        }
        let mut runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
        let Some(live) = runtime.sessions.get_mut(&id) else {
            return Ok(Value::Null);
        };
        if live.process != request.pi_process
            || live.control.helper.map(|(helper, _)| helper) != Some(request.hook_process)
        {
            return Ok(Value::Null);
        }
        live.control.helper = Some((request.hook_process, Instant::now()));
        let Some(pending) = live
            .control
            .pending
            .as_mut()
            .filter(|pending| pending.phase == Phase::Queued)
        else {
            return Ok(Value::Null);
        };
        // Taking is irreversible: a lost reply stays unknown and is never offered again.
        pending.phase = Phase::Claimed;
        Ok(match &pending.command {
            Command::Abort => json!({"id": pending.id, "kind": "abort"}),
            Command::Compact => json!({"id": pending.id, "kind": "compact"}),
            Command::Message(text) => json!({"id": pending.id, "kind": "message", "text": text}),
            Command::MessageWithImages { text, images } => json!({
                "id": pending.id, "kind": "message", "text": text,
                "images": images.iter().map(|i| json!({"path": i.path, "mime": i.mime})).collect::<Vec<_>>(),
            }),
        })
    }

    /// `pi.hook.ack`: the extension's receipt for a claimed command; repeats are harmless.
    pub(crate) async fn pi_control_ack(
        &self,
        request: PiControlAck,
    ) -> Result<&'static str, ApiError> {
        let id = self
            .verify_pi_control(
                &request.session_file,
                request.pi_process,
                request.hook_process,
            )
            .await?;
        let mut runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
        let live = runtime.sessions.get_mut(&id).ok_or_else(stale)?;
        if live.control.helper.map(|(helper, _)| helper) != Some(request.hook_process) {
            return Err(stale());
        }
        match live.control.pending.as_mut() {
            Some(pending)
                if pending.id == request.command_id && pending.phase == Phase::Claimed =>
            {
                pending.phase = match request.outcome {
                    Outcome::Done => Phase::Done,
                    Outcome::Refused => Phase::Refused,
                };
                Ok("Accepted")
            }
            _ => Ok("Ignored"),
        }
    }

    /// Queues one command for the exact live process and waits for its receipt.
    pub(super) async fn deliver_pi_command(
        &self,
        id: Uuid,
        process: ProcessIdentity,
        command: Command,
    ) -> Result<Delivery, ApiError> {
        let invalid = match &command {
            Command::Message(text) => text.trim().is_empty() || text.len() > MAX_COMMAND_TEXT,
            Command::MessageWithImages { text, images } => {
                images.is_empty() || images.len() > 4 || text.len() > MAX_COMMAND_TEXT
            }
            Command::Abort | Command::Compact => false,
        };
        if invalid {
            return Err(crate::invalid_request("pi command text is invalid"));
        }
        let command_id = Uuid::new_v4();
        {
            let mut runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
            let live = runtime
                .sessions
                .get_mut(&id)
                .filter(|live| live.process == process)
                .ok_or_else(stale)?;
            if !live.control.ready()
                || live
                    .control
                    .pending
                    .as_ref()
                    .is_some_and(|p| matches!(p.phase, Phase::Queued | Phase::Claimed))
            {
                return Err(unavailable());
            }
            live.control.pending = Some(Pending {
                id: command_id,
                command,
                phase: Phase::Queued,
            });
            live.control.notify.notify_one();
        }
        let started = Instant::now();
        let mut claimed = false;
        loop {
            tokio::time::sleep(WAIT_STEP).await;
            let mut runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
            let Some(live) = runtime
                .sessions
                .get_mut(&id)
                .filter(|live| live.process == process)
            else {
                // The session ended; a claimed command may or may not have run.
                return Err(if claimed {
                    delivery_unknown()
                } else {
                    not_delivered()
                });
            };
            let Some(pending) = live
                .control
                .pending
                .as_ref()
                .filter(|pending| pending.id == command_id)
            else {
                return Err(delivery_unknown());
            };
            match pending.phase {
                Phase::Done | Phase::Refused => {
                    let delivery = if pending.phase == Phase::Done {
                        Delivery::Done
                    } else {
                        Delivery::Refused
                    };
                    live.control.pending = None;
                    return Ok(delivery);
                }
                Phase::Queued if started.elapsed() >= CLAIM_DEADLINE => {
                    live.control.pending = None;
                    return Err(not_delivered());
                }
                Phase::Claimed if started.elapsed() >= CLAIM_DEADLINE + RECEIPT_DEADLINE => {
                    live.control.pending = None;
                    return Err(delivery_unknown());
                }
                Phase::Claimed => claimed = true,
                Phase::Queued => {}
            }
        }
    }

    /// The live session of a pi conversation, re-verified against its process.
    async fn live_pi_session(
        &self,
        session: &ToolSessionId,
    ) -> Result<(Uuid, LiveSession), ApiError> {
        let (_, id) = self.pi_native_id(session)?;
        self.live_pi_sessions()
            .await
            .into_iter()
            .find(|(live_id, _)| *live_id == id)
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::StaleTarget,
                    "session process is no longer active",
                    true,
                )
            })
    }

    /// ADR0390 §5: one abort through the control helper, confirmed by a new `agent_end`.
    pub(crate) async fn stop_pi_conversation(
        &self,
        request: &ConversationStopRequest,
        owner: Option<Uuid>,
    ) -> Result<ConversationStopResult, ApiError> {
        let (id, before) = self.live_pi_session(&request.session_id).await?;
        if before.state != TurnState::Working
            || before.turn_id().as_deref() != Some(request.native_turn_id.as_str())
        {
            return Err(turn_stale());
        }
        if !before.control.ready() {
            return Err(unavailable());
        }
        {
            let _guard_operation = self.guard_operations.lock().await;
            if let Some(device) = owner {
                self.check_interaction_device(device)?;
            }
            self.disable_guard_locked(&request.session_id)?;
        }
        match self
            .deliver_pi_command(id, before.process, Command::Abort)
            .await?
        {
            Delivery::Done => {}
            // The reply ended before the abort ran; nothing was interrupted.
            Delivery::Refused => return Err(turn_stale()),
        }
        let deadline = tokio::time::Instant::now() + STOP_CONFIRMATION;
        loop {
            let current = {
                let runtime = self.pi_sessions.lock().map_err(|_| internal_error())?;
                runtime.sessions.get(&id).cloned()
            };
            match current {
                Some(live)
                    if live.process == before.process
                        && live.sequence > before.sequence
                        && live.state != TurnState::Working =>
                {
                    return Ok(ConversationStopResult { accepted: true });
                }
                Some(live) if live.process == before.process => {}
                _ => {
                    return Err(ApiError::outcome_unknown(
                        "pi exited before the stop was confirmed",
                    ));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(ApiError::outcome_unknown(
                    "the pi abort was delivered but the reply end was not confirmed",
                ));
            }
            tokio::time::sleep(WAIT_STEP * 3).await;
        }
    }

    /// ADR0577: asks an idle pi to compact. The watch is pinned before anything is delivered;
    /// a refusal is a definite "not compacted".
    pub(crate) async fn compact_pi_conversation(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<vibe_integrations::CompactionWatch>, ApiError> {
        let (id, live) = self.live_pi_session(session).await?;
        if Self::pi_send_unavailable(&live).is_some() {
            return Err(unavailable());
        }
        let watch = vibe_integrations::CompactionWatch::in_file(
            vibe_protocol::ToolKind::Pi,
            live.file.path.clone(),
        )
        .map_err(|_| unavailable())?;
        Ok(
            match self
                .deliver_pi_command(id, live.process, Command::Compact)
                .await?
            {
                Delivery::Done => Some(watch),
                Delivery::Refused => None,
            },
        )
    }

    /// ADR0393: why a live pi session cannot take a message now, or `None` when it can.
    pub(super) fn pi_send_unavailable(
        live: &LiveSession,
    ) -> Option<vibe_protocol::ConversationSendUnavailableReason> {
        use vibe_protocol::ConversationSendUnavailableReason as Reason;
        if !live.control.ready() {
            Some(Reason::NativeInputUnavailable)
        } else if live.state == TurnState::Working {
            Some(Reason::SessionBusy)
        } else {
            None
        }
    }

    /// ADR0393: one message through the control helper while pi is idle. The extension's
    /// receipt is the delivery proof; the new user entry in the session file names it.
    pub(crate) async fn send_pi_conversation(
        &self,
        request: &ConversationSendRequest,
    ) -> Result<ConversationSendResult, ApiError> {
        self.send_pi_input(request, &[]).await
    }

    /// ADR0393/ADR0397: text, optionally with validated phone images (data URLs).
    pub(crate) async fn send_pi_input(
        &self,
        request: &ConversationSendRequest,
        images: &[String],
    ) -> Result<ConversationSendResult, ApiError> {
        if (images.is_empty() && request.text.trim().is_empty())
            || request.text.len() > MAX_SEND_TEXT
            || request
                .text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(crate::invalid_request("conversation input is invalid"));
        }
        let (id, live) = self.live_pi_session(&request.session_id).await?;
        if Self::pi_send_unavailable(&live).is_some() {
            return Err(unavailable());
        }
        let file = live.file.clone();
        let user_entries = move || {
            vibe_integrations::read_pi_session(&file)
                .map(|transcript| {
                    transcript
                        .history
                        .messages
                        .into_iter()
                        .filter(|m| m.role == vibe_protocol::ConversationRole::User)
                        .map(|m| (m.id, m.text))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let read = user_entries.clone();
        let before = tokio::task::spawn_blocking(read)
            .await
            .map_err(|_| internal_error())?;
        let staged = if images.is_empty() {
            None
        } else {
            Some(self.stage_pi_images(request.operation_id, images).await?)
        };
        let command = match &staged {
            None => Command::Message(request.text.clone()),
            Some((_, images)) => Command::MessageWithImages {
                text: request.text.clone(),
                images: images.clone(),
            },
        };
        let delivered = self.deliver_pi_command(id, live.process, command).await;
        if let Some((directory, _)) = staged {
            // A claimed-but-unconfirmed command may still be reading its files.
            let delay = if delivered
                .as_ref()
                .is_err_and(|error| error.code == ErrorCode::OutcomeUnknown)
            {
                Duration::from_secs(120)
            } else {
                Duration::ZERO
            };
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                let _ = tokio::fs::remove_dir_all(directory).await;
            });
        }
        match delivered? {
            Delivery::Done => {}
            // Busy or switched session at the moment of delivery: nothing was sent.
            Delivery::Refused => return Err(unavailable()),
        }
        let deadline = tokio::time::Instant::now() + SEND_RECORD_WAIT;
        loop {
            let read = user_entries.clone();
            let entries = tokio::task::spawn_blocking(read)
                .await
                .map_err(|_| internal_error())?;
            if let Some((entry, _)) = entries.into_iter().rev().find(|(entry, text)| {
                *text == request.text && !before.iter().any(|(known, _)| known == entry)
            }) {
                return Ok(ConversationSendResult {
                    accepted: true,
                    native_action_id: entry,
                    session_id: None,
                });
            }
            if tokio::time::Instant::now() >= deadline {
                // pi confirmed the message; only its file record is late.
                return Ok(ConversationSendResult {
                    accepted: true,
                    native_action_id: format!("pi-send:{}", request.operation_id),
                    session_id: None,
                });
            }
            tokio::time::sleep(WAIT_STEP * 4).await;
        }
    }

    /// Validates phone images and writes them 0600 under a per-operation private directory.
    async fn stage_pi_images(
        &self,
        operation: vibe_protocol::OperationId,
        images: &[String],
    ) -> Result<(PathBuf, Vec<StagedImage>), ApiError> {
        vibe_integrations::image_input("", images)
            .map_err(|_| crate::invalid_request("invalid raster image or image limit"))?;
        let directory = self
            .state_root
            .join("pi-images")
            .join(operation.to_string());
        let images = images.to_vec();
        let target = directory.clone();
        tokio::task::spawn_blocking(move || {
            use base64::Engine as _;
            std::fs::create_dir_all(&target)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700))?;
            }
            let mut staged = Vec::new();
            for (index, image) in images.iter().enumerate() {
                let Some((prefix, data)) = image.split_once(',') else {
                    return Err(std::io::Error::other("image"));
                };
                let (mime, extension) = match prefix {
                    "data:image/png;base64" => ("image/png", "png"),
                    "data:image/jpeg;base64" => ("image/jpeg", "jpg"),
                    "data:image/webp;base64" => ("image/webp", "webp"),
                    _ => return Err(std::io::Error::other("image")),
                };
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(std::io::Error::other)?;
                let path = target.join(format!("{index}.{extension}"));
                let mut options = std::fs::OpenOptions::new();
                options.create_new(true).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                std::io::Write::write_all(&mut options.open(&path)?, &bytes)?;
                staged.push(StagedImage { path, mime });
            }
            Ok(staged)
        })
        .await
        .map_err(|_| internal_error())?
        .map(|staged| (directory, staged))
        .map_err(|_| internal_error())
    }

    /// ADR0394: idle once a reply completed (or before the first one), keyed by that turn,
    /// so each idle period triggers a scheduled message at most once.
    pub(crate) async fn pi_automation_observation(
        &self,
        session: &ToolSessionId,
    ) -> vibe_core::automation::Observation {
        use vibe_core::automation::Observation;
        let Ok((_, live)) = self.live_pi_session(session).await else {
            return Observation::Missing;
        };
        if Self::pi_send_unavailable(&live).is_some() {
            return if live.state == TurnState::Working {
                Observation::Busy
            } else {
                Observation::Unknown
            };
        }
        match (live.state, live.turn_id()) {
            (TurnState::Completed, Some(turn)) => Observation::Idle(turn),
            (TurnState::Idle, None) => Observation::Idle(format!(
                "pi-start:{}:{}",
                live.process.process_id, live.process.started_at
            )),
            // Failed or aborted replies belong to the guard or the user, not automation.
            _ => Observation::Busy,
        }
    }

    /// The guard view of the latest pi turn (ADR0390 §6).
    pub(crate) async fn pi_guard_turn(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<CodexTurn>, ApiError> {
        let (_, live) = self.live_pi_session(session).await?;
        let Some(id) = live.turn_id() else {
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
            tokio::task::spawn_blocking(move || vibe_integrations::read_pi_session(&file).ok())
                .await
                .map_err(|_| internal_error())?
                .and_then(|transcript| transcript.error_detail)
        } else {
            None
        };
        Ok(Some(CodexTurn {
            id,
            status,
            error_detail,
        }))
    }

    /// Sends the guard continuation only for the exact failed turn that triggered it.
    pub(crate) async fn submit_pi_guard(
        &self,
        session: &ToolSessionId,
        text: &str,
        failure: vibe_protocol::OperationId,
    ) -> Result<(), ApiError> {
        let (id, live) = self.live_pi_session(session).await?;
        let turn = live.turn_id().ok_or_else(unavailable)?;
        if live.state != TurnState::Failed
            || crate::guards::native_failure_id(session, &turn) != failure
        {
            return Err(unavailable());
        }
        match self
            .deliver_pi_command(id, live.process, Command::Message(text.to_owned()))
            .await?
        {
            Delivery::Done => Ok(()),
            Delivery::Refused => Err(unavailable()),
        }
    }

    /// Whether a live pi session has written its first message yet (guard enabling).
    pub(crate) async fn pi_guard_not_started(
        &self,
        session: &ToolSessionId,
    ) -> Result<bool, ApiError> {
        let (_, live) = self.live_pi_session(session).await?;
        let file = live.file;
        Ok(
            tokio::task::spawn_blocking(move || vibe_integrations::read_pi_session(&file).ok())
                .await
                .map_err(|_| internal_error())?
                .is_none_or(|transcript| transcript.latest_message_id.is_none()),
        )
    }
}
