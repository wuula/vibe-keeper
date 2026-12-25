//! ADR0582: the phone starts a new conversation that ends with one chosen reply.
//!
//! The original conversation is only read and may stay open. Codex and agy branch it themselves;
//! Claude and pi open a private copy that holds only the kept turns. Every precondition is proven
//! before the receipt is written, so a refusal has no side effect.
use super::conversations::{claude_adapter, codex_adapter, empty_native_summary, session_tool};
use super::past_sessions::{find_id, reason_error};
use super::projects::owner_prefix;
use super::{ServiceState, internal_error};
use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};
use uuid::Uuid;
use vibe_integrations::{
    AgyBrancher, AppServer, BranchError, BranchPoint, PastSession, claude_branch_history,
    pi_branch_history,
};
use vibe_platform::NativeSessionLaunch;
use vibe_protocol::{
    ApiError, ConversationHistory, ConversationLaunchError as LaunchError,
    ConversationLaunchStatus, ConversationReadRequest, ConversationReadResult,
    ConversationRuntimeStatus as Status, ErrorCode, OperationId, ToolKind, ToolSessionId,
};

pub(super) const BRANCH_METHOD: &str = "conversation.branch";
/// The storage holds eight copies; older ones have long been read by the tool that opened them.
const KEPT_COPIES: usize = 6;
const COPY_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a just opened conversation may be missing from its tool's own records.
const STARTING: Duration = Duration::from_secs(60);

/// Receipt fingerprint: the same operation must name the same conversation and reply.
#[derive(serde::Serialize)]
struct Fingerprint<'a> {
    session_id: &'a ToolSessionId,
    message_id: &'a str,
}

/// How the new conversation comes into being once the receipt is written.
enum Branch {
    Copy(Vec<u8>),
    Codex(Box<AppServer>, BranchPoint),
    Agy(Box<AgyBrancher>, BranchPoint),
}

fn branch_error(error: BranchError) -> ApiError {
    match error {
        BranchError::ReplyMissing | BranchError::Unfinished => ApiError::new(
            ErrorCode::StaleTarget,
            "the reply changed or is not finished",
            false,
        ),
        BranchError::Unavailable | BranchError::OutcomeUnknown => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "this conversation cannot be branched",
            false,
        ),
    }
}

impl ServiceState {
    pub(super) async fn branch_conversation(
        &self,
        session: ToolSessionId,
        message: String,
        operation_id: OperationId,
        owner: Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        self.check_launch_owner(Some(owner))?;
        let state = self.self_weak.upgrade().ok_or_else(internal_error)?;
        // The Service owns the side effect even when the phone disconnects mid-request.
        tokio::spawn(async move {
            state
                .branch_locked(session, message, operation_id, owner)
                .await
        })
        .await
        .map_err(|_| ApiError::outcome_unknown("branch task was interrupted"))?
    }

    async fn branch_locked(
        &self,
        id: ToolSessionId,
        message: String,
        operation_id: OperationId,
        owner: Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        let _gate = self.project_operations.lock().await;
        let operation = self.session_operation(&id);
        let _operation = operation.lock().await;
        self.check_launch_owner(Some(owner))?;
        let target = format!("{}branch:{id}", owner_prefix(Some(owner)));
        let fingerprint = Fingerprint {
            session_id: &id,
            message_id: &message,
        };
        if self.receipt_exists(operation_id)? {
            // Replays the same request or rejects a reused operation ID.
            self.begin_or_replay(BRANCH_METHOD, &target, None, operation_id, &fingerprint)?;
            return self.launch_status(operation_id, owner);
        }
        self.reject_owned_codex_process_route(&id).await?;
        let session = self.find_past_session(&id).await?;
        let launch = self
            .past_session_target(&session)
            .map_err(|_| reason_error())?;
        let branch = self
            .prepare_branch(&id, &session, &launch, message.clone())
            .await?;
        self.check_launch_owner(Some(owner))?;
        if self
            .begin_or_replay(BRANCH_METHOD, &target, None, operation_id, &fingerprint)?
            .is_some()
        {
            return self.launch_status(operation_id, owner);
        }
        let outcome = self.open_branch(&id, &session, launch, branch).await;
        self.record_launch_outcome(
            operation_id,
            outcome.map(|(terminal, id)| (terminal, Some(id))),
        )
    }

    /// Proves the chosen reply and that the tool can branch there; changes nothing.
    async fn prepare_branch(
        &self,
        id: &ToolSessionId,
        session: &PastSession,
        launch: &NativeSessionLaunch,
        message: String,
    ) -> Result<Branch, ApiError> {
        let (tool, home, native) = (session.tool, session.home.clone(), session.native_id);
        let runtime = match tool {
            ToolKind::Codex | ToolKind::Claude => self.session_runtime(tool, id)?,
            ToolKind::Antigravity | ToolKind::Pi => None,
        };
        let (requested, executable, directory) = (
            id.clone(),
            launch.executable.clone(),
            launch.directory.clone(),
        );
        let (branch, latest_turn) = tokio::task::spawn_blocking(move || {
            let unavailable = || branch_error(BranchError::Unavailable);
            Ok::<_, ApiError>(match tool {
                ToolKind::Claude => {
                    let adapter = claude_adapter(&runtime.ok_or_else(unavailable)?)?;
                    let copy = adapter
                        .branch_record(&requested, &message, Uuid::new_v4())
                        .map_err(branch_error)?;
                    (Branch::Copy(copy.bytes), copy.latest_turn)
                }
                ToolKind::Pi => {
                    let file = vibe_integrations::find_pi_session_file(&home, native)
                        .ok_or_else(unavailable)?;
                    let copy = vibe_integrations::pi_branch_record(&file, &message, Uuid::new_v4())
                        .map_err(branch_error)?;
                    (Branch::Copy(copy.bytes), copy.latest_turn)
                }
                ToolKind::Codex => {
                    let adapter = codex_adapter(&runtime.ok_or_else(unavailable)?)?;
                    let point = adapter
                        .branch_point(&requested, &message)
                        .map_err(branch_error)?;
                    let server = adapter.connect().map_err(|_| unavailable())?;
                    // The record itself proves that a Codex turn is finished.
                    (Branch::Codex(Box::new(server), point), false)
                }
                ToolKind::Antigravity => {
                    let file = vibe_integrations::find_agy_history_file(&home, native)
                        .ok_or_else(unavailable)?;
                    let point = vibe_integrations::agy_branch_point(&file, &message)
                        .map_err(branch_error)?;
                    let latest = point.latest_turn;
                    let agy = AgyBrancher::connect(&executable, &home, &directory)
                        .map_err(branch_error)?;
                    (Branch::Agy(Box::new(agy), point), latest)
                }
            })
        })
        .await
        .map_err(|_| internal_error())??;
        if latest_turn {
            // An earlier turn is always finished; only the newest one can still be running.
            self.detail_reads.invalidate();
            let status = self
                .read_conversation(ConversationReadRequest {
                    session_id: id.clone(),
                })
                .await?
                .conversation
                .status;
            if status == Status::InProgress {
                return Err(branch_error(BranchError::Unfinished));
            }
        }
        if let Branch::Copy(bytes) = &branch
            && bytes.len() as u64 > vibe_platform::CONTINUATION_SOURCE_MAX_BYTES
        {
            return Err(branch_error(BranchError::Unavailable));
        }
        Ok(branch)
    }

    async fn open_branch(
        &self,
        source: &ToolSessionId,
        session: &PastSession,
        mut launch: NativeSessionLaunch,
        branch: Branch,
    ) -> Result<(vibe_protocol::TerminalId, ToolSessionId), LaunchError> {
        let (native, directory) = (session.native_id, launch.directory.clone());
        let mut copy = false;
        let (id, arguments) = match branch {
            Branch::Copy(bytes) => {
                let id = Uuid::new_v4();
                let root = self.branch_copies();
                let path = tokio::task::spawn_blocking(move || {
                    reclaim_copies(&root, KEPT_COPIES);
                    vibe_platform::stage_branch_copy(&root, id, &bytes).or_else(|_| {
                        // Several large copies may fill the storage before it has six of them.
                        reclaim_copies(&root, 1);
                        vibe_platform::stage_branch_copy(&root, id, &bytes)
                    })
                })
                .await
                .map_err(|_| LaunchError::LaunchFailed)?
                .map_err(|_| LaunchError::LaunchFailed)?;
                copy = true;
                let path = path.to_str().ok_or(LaunchError::LaunchFailed)?.to_owned();
                let arguments = if session.tool == ToolKind::Claude {
                    vec![
                        "--resume".into(),
                        path,
                        "--fork-session".into(),
                        "--session-id".into(),
                        id.to_string(),
                    ]
                } else {
                    vec!["--session-id".into(), id.to_string(), "--fork".into(), path]
                };
                (id, arguments)
            }
            Branch::Codex(mut server, point) => {
                let id = tokio::task::spawn_blocking(move || server.fork(native, &point.id, false))
                    .await
                    .map_err(|_| LaunchError::OutcomeUnknown)?
                    .map_err(|error| match error {
                        vibe_integrations::CodexError::RpcRejected => LaunchError::LaunchFailed,
                        _ => LaunchError::OutcomeUnknown,
                    })?;
                (id, vec!["resume".into(), id.to_string()])
            }
            Branch::Agy(mut agy, point) => {
                let cwd = directory.clone();
                let id = tokio::task::spawn_blocking(move || agy.branch(native, &cwd, &point))
                    .await
                    .map_err(|_| LaunchError::OutcomeUnknown)?
                    .map_err(|error| match error {
                        BranchError::OutcomeUnknown => LaunchError::OutcomeUnknown,
                        _ => LaunchError::LaunchFailed,
                    })?;
                (id, vec!["--conversation".into(), id.to_string()])
            }
        };
        let session_id = sibling(source, id).ok_or(LaunchError::OutcomeUnknown)?;
        launch.arguments = arguments;
        self.inject_claude_launch_hooks(&mut launch).await;
        self.inject_pi_launch_extension(&mut launch).await;
        self.inject_agy_launch_hooks(&mut launch).await;
        self.mark_reopened(&session_id, true);
        let terminal = match self.open_resumed_ai_terminal(launch).await {
            Ok(terminal) => terminal,
            Err(error) => {
                if error != LaunchError::OutcomeUnknown {
                    self.mark_reopened(&session_id, false);
                    if copy {
                        let _ =
                            vibe_platform::discard_continuation_snapshot(&self.branch_copies(), id);
                    }
                }
                return Err(error);
            }
        };
        if session.tool == ToolKind::Antigravity {
            self.register_reopened_agy_later(id, terminal, directory);
        }
        self.discovery_reads.invalidate();
        Ok((terminal, session_id))
    }

    fn branch_copies(&self) -> PathBuf {
        self.state_root
            .canonicalize()
            .unwrap_or_else(|_| self.state_root.clone())
            .join("branch-copies")
    }

    /// Claude writes a branched conversation only after its first message, and any tool needs a
    /// moment to start. Until then the private copy shows what the conversation contains.
    pub(super) fn with_branch_copy(
        &self,
        session: &ToolSessionId,
        result: Result<ConversationReadResult, ApiError>,
    ) -> Result<ConversationReadResult, ApiError> {
        let Ok(tool @ (ToolKind::Claude | ToolKind::Pi)) = session_tool(session) else {
            return result;
        };
        let Some(id) = find_id(session.as_str()) else {
            return result;
        };
        let root = self.branch_copies();
        let path = root.join(format!("{id}.jsonl"));
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            return result;
        };
        let starting = metadata
            .modified()
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age < STARTING);
        match result {
            Ok(result) if !result.conversation.not_started => {
                // The tool's own record is complete; the copy is no longer needed.
                let _ = vibe_platform::discard_continuation_snapshot(&root, id);
                Ok(result)
            }
            Err(error) if error.code != ErrorCode::NotFound || !starting => Err(error),
            result => {
                let Ok(bytes) = vibe_platform::read_continuation_source(&root, &path) else {
                    return result;
                };
                let mut result = match result {
                    Ok(result) => result,
                    Err(error) => {
                        let mut conversation = empty_native_summary(
                            tool,
                            &root,
                            id,
                            copied_directory(&bytes).ok_or(error)?,
                            true,
                        );
                        conversation.session_id = session.clone();
                        ConversationReadResult {
                            conversation,
                            history: None,
                            error_detail: None,
                            record_too_large: false,
                        }
                    }
                };
                result.history = Some(copied_history(tool, &bytes));
                Ok(result)
            }
        }
    }
}

fn copied_history(tool: ToolKind, bytes: &[u8]) -> ConversationHistory {
    if tool == ToolKind::Claude {
        claude_branch_history(bytes)
    } else {
        pi_branch_history(bytes)
    }
}

fn copied_directory(bytes: &[u8]) -> Option<PathBuf> {
    bytes.split(|byte| *byte == b'\n').find_map(|line| {
        serde_json::from_slice::<serde_json::Value>(line).ok()?["cwd"]
            .as_str()
            .map(PathBuf::from)
    })
}

/// The identity of `id` in the same tool home as `source`.
fn sibling(source: &ToolSessionId, id: Uuid) -> Option<ToolSessionId> {
    let (home, _) = source.as_str().rsplit_once(':')?;
    format!("{home}:{id}").parse().ok()
}

fn reclaim_copies(root: &std::path::Path, kept: usize) {
    let Ok(mut copies) = vibe_platform::continuation_snapshots(root) else {
        return;
    };
    copies.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    let now = SystemTime::now();
    for (index, (id, at)) in copies.into_iter().enumerate() {
        let expired = now.duration_since(at).is_ok_and(|age| age >= COPY_LIFETIME);
        if expired || index >= kept {
            let _ = vibe_platform::discard_continuation_snapshot(root, id);
        }
    }
}

#[cfg(test)]
mod tests;
