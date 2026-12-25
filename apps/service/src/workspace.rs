use super::{
    ApiError, ErrorCode, Hello, HostLiveness, HostResizeRequest, PathBuf, ReceiptRepository,
    ReceiptState, Request, Response, ServiceState, StorageError, TerminalBackend,
    TerminalCreateRequest, TerminalCreateResult, TerminalHostClientError, TerminalRecord,
    TerminalRepository, TerminalState, TerminalSummary, Value, decode_params, error_code_text,
    host_api_error, host_liveness, internal_error, invalid_request, platform_api_error,
    require_empty_params, require_terminal_client, serialize_result, storage_api_error, success,
    terminal_summary,
};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use vibe_protocol::{
    ConversationLaunchRequest, ConversationLaunchState, HostForeground, ShellLaunchRequest,
    WORKSPACE_FILES_DEFAULT_LIMIT, WORKSPACE_FILES_MAX_LIMIT, WorkspaceFile, WorkspaceFileRequest,
    WorkspaceFiles, WorkspaceList, WorkspaceOperation, WorkspaceRoot, WorkspaceRootAddRequest,
    WorkspaceRootAddResult, WorkspaceRootId, WorkspaceRootRemoveRequest, WorkspaceRootRemoveResult,
    WorkspaceRootSource, WorkspaceRoots, WorkspaceShellRequest, WorkspaceStatusRequest,
    WorkspaceStatusResult, WorkspaceTarget, WorkspaceTerminal,
};
use vibe_storage::{
    StoredWorkspaceRoots, WorkspaceRepository, WorkspaceRootRepository, WorkspaceTerminalRecord,
};

static FILE_APPLICATION_PICKER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// ADR0431: one save at a time, so the revision check and the replacement are not interleaved.
static FILE_WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Maximum number of simultaneously live shell-first terminals.
///
/// The limit is deliberately a hard refusal: existing user shells are never evicted to make
/// room, because doing so would silently destroy the user's foreground AI process and history.
/// ADR0531: every new session now occupies a built-in slot, so the guard is 64 (was 32).
pub(super) const SHELL_FIRST_TERMINAL_LIMIT: usize = 64;

/// Minimum idle window before an abandoned shell-first terminal may be reclaimed automatically.
pub(super) const SHELL_FIRST_IDLE_RECLAIM_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Why a candidate shell-first terminal was not reclaimed in this sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReclaimSkipReason {
    ServiceGrace,
    ClientIdle,
    IoIdle,
    ForegroundTool,
    ForegroundUnknown,
    AssociatedAiAlive,
    AssociatedAiUnknown,
    PriorOutcomeUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReclaimDecision {
    Reclaim,
    Skip(ReclaimSkipReason),
}

/// Complete evidence required before automatic reclamation.
///
/// Every `None` is a "cannot prove" result and must skip reclamation. The policy never treats a
/// missing probe as evidence that the terminal is idle.
#[derive(Debug, Clone, Copy)]
pub(super) struct ReclaimEvidence {
    pub service_uptime: Duration,
    pub client_idle: Option<Duration>,
    pub io_idle: Option<Duration>,
    pub foreground: Option<HostForeground>,
    pub associated_ai_live: Option<bool>,
    pub prior_outcome_unknown: bool,
}

pub(super) fn reclaim_decision(evidence: &ReclaimEvidence) -> ReclaimDecision {
    if evidence.prior_outcome_unknown {
        return ReclaimDecision::Skip(ReclaimSkipReason::PriorOutcomeUnknown);
    }
    if evidence.service_uptime < SHELL_FIRST_IDLE_RECLAIM_AFTER {
        return ReclaimDecision::Skip(ReclaimSkipReason::ServiceGrace);
    }
    let Some(client_idle) = evidence.client_idle else {
        return ReclaimDecision::Skip(ReclaimSkipReason::ClientIdle);
    };
    if client_idle < SHELL_FIRST_IDLE_RECLAIM_AFTER {
        return ReclaimDecision::Skip(ReclaimSkipReason::ClientIdle);
    }
    let Some(io_idle) = evidence.io_idle else {
        return ReclaimDecision::Skip(ReclaimSkipReason::IoIdle);
    };
    if io_idle < SHELL_FIRST_IDLE_RECLAIM_AFTER {
        return ReclaimDecision::Skip(ReclaimSkipReason::IoIdle);
    }
    match evidence.foreground {
        Some(HostForeground::Shell) => {}
        Some(HostForeground::Tool) => {
            return ReclaimDecision::Skip(ReclaimSkipReason::ForegroundTool);
        }
        Some(HostForeground::Unknown) | None => {
            return ReclaimDecision::Skip(ReclaimSkipReason::ForegroundUnknown);
        }
    }
    match evidence.associated_ai_live {
        Some(false) => ReclaimDecision::Reclaim,
        Some(true) => ReclaimDecision::Skip(ReclaimSkipReason::AssociatedAiAlive),
        None => ReclaimDecision::Skip(ReclaimSkipReason::AssociatedAiUnknown),
    }
}

/// ADR0465: removes the retired pre-save local history store (`file-history.sqlite3` and its
/// `SQLite` side files) from the state root. Only regular files are removed; links and failures are
/// left alone and never block Service startup.
pub(super) fn remove_retired_file_history(state_root: &std::path::Path) {
    for name in [
        "file-history.sqlite3",
        "file-history.sqlite3-wal",
        "file-history.sqlite3-shm",
        "file-history.sqlite3-journal",
    ] {
        let path = state_root.join(name);
        if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Whether an existing shell-first terminal still occupies one of the 32 slots.
///
/// Only a Host that is provably gone frees its slot. An unverified Host inspection stays
/// occupied so a transient platform error can never be used to over-admit terminals.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellFirstCapacitySlot {
    Occupied,
    Reclaimable,
}

pub(super) fn shell_first_capacity_slot(
    state: TerminalState,
    liveness: HostLiveness,
) -> ShellFirstCapacitySlot {
    match state {
        TerminalState::Creating | TerminalState::Unknown => ShellFirstCapacitySlot::Occupied,
        TerminalState::Running => match liveness {
            HostLiveness::Gone => ShellFirstCapacitySlot::Reclaimable,
            HostLiveness::Alive | HostLiveness::Unverified => ShellFirstCapacitySlot::Occupied,
        },
        TerminalState::Ended => ShellFirstCapacitySlot::Reclaimable,
    }
}

pub(super) fn shell_first_capacity_exceeded(existing: usize) -> bool {
    existing >= SHELL_FIRST_TERMINAL_LIMIT
}

/// Test-only snapshot of one built-in terminal launch plan (ADR0532).
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct RecordedSpawn {
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
    pub tool_home: Option<(vibe_protocol::ToolKind, PathBuf)>,
    pub shell_only: bool,
}

#[cfg(test)]
impl ServiceState {
    /// Launch plans recorded so far, oldest first.
    pub(crate) fn recorded_spawns(&self) -> Vec<RecordedSpawn> {
        self.spawn_log
            .lock()
            .map(|log| log.clone())
            .unwrap_or_default()
    }
}

pub(super) struct TerminalSpawnPlan {
    pub codex_runtime: Option<vibe_protocol::HostCodexRuntimeLaunch>,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
    pub tool_home: Option<(vibe_protocol::ToolKind, PathBuf)>,
    pub workspace: Option<(
        Option<vibe_protocol::ToolKind>,
        Option<vibe_protocol::ToolSessionId>,
    )>,
    /// Whether the PTY root is a user shell with the tool as a foreground child.
    pub shell_first: bool,
    /// When true the shell-first helper authenticates and exits without starting an AI tool.
    pub shell_only: bool,
    /// User shell executable for a shell-first launch.
    pub shell: Option<PathBuf>,
}

#[allow(clippy::too_many_lines)] // One local workspace method registry.
pub(super) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_terminal_client(peer) {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "workspace.list" => match require_empty_params(request) {
            Ok(()) => match state.workspace_list().await {
                Ok(list) => list
                    .terminals
                    .iter()
                    .try_for_each(|t| t.integration.require_client(peer))
                    .and_then(|()| serialize_result(list)),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        },
        "workspace.operation" => {
            decode_params::<vibe_protocol::ConversationLaunchStatusRequest>(request)
                .and_then(|params| state.workspace_operation(params.operation_id))
                .and_then(|operation| {
                    if let Some(terminal) = &operation.terminal {
                        terminal.integration.require_client(peer)?;
                    }
                    Ok(operation)
                })
                .and_then(serialize_result)
        }
        "workspace.launch" | "workspace.shell" | "workspace.shell_launch" => {
            let operation = if request.method.as_str() == "workspace.launch" {
                decode_params::<ConversationLaunchRequest>(request).map(WorkspaceCreate::Ai)
            } else if request.method.as_str() == "workspace.shell" {
                decode_params::<WorkspaceShellRequest>(request).map(WorkspaceCreate::Shell)
            } else {
                decode_params::<ShellLaunchRequest>(request).map(WorkspaceCreate::ShellDirectory)
            };
            let operation = operation
                .and_then(|operation| require_creation_route_client(state, peer, operation));
            match operation {
                Ok(operation) => match state.self_weak.upgrade() {
                    Some(owned) => {
                        tokio::spawn(async move { owned.workspace_create(operation).await })
                            .await
                            .map_err(|_| {
                                ApiError::outcome_unknown(
                                    "embedded terminal launch was interrupted",
                                )
                            })
                            .and_then(std::convert::identity)
                            .and_then(serialize_result)
                    }
                    None => Err(internal_error()),
                },
                Err(error) => Err(error),
            }
        }
        "workspace.status" => match decode_params::<WorkspaceStatusRequest>(request) {
            Ok(params) => state
                .workspace_status(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "workspace.git_diff" => match decode_params::<vibe_protocol::GitDiffRequest>(request) {
            Ok(params) => state
                .workspace_git_diff(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "workspace.files" => match decode_params::<WorkspaceFileRequest>(request) {
            Ok(params) => state
                .workspace_files(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "workspace.open_file" => match decode_params::<WorkspaceFileRequest>(request) {
            Ok(params) => state
                .workspace_open_file(params)
                .await
                .map(|()| serde_json::json!({"accepted":true})),
            Err(error) => Err(error),
        },
        "workspace.open_file_with" => match decode_params::<WorkspaceFileRequest>(request) {
            Ok(params) => state
                .workspace_open_file_with(params)
                .await
                .map(|accepted| serde_json::json!({"accepted":accepted,"cancelled":!accepted})),
            Err(error) => Err(error),
        },
        "workspace.reveal_file" => match decode_params::<WorkspaceFileRequest>(request) {
            Ok(params) => state
                .workspace_reveal_file(params)
                .await
                .map(|()| serde_json::json!({"accepted":true})),
            Err(error) => Err(error),
        },
        "workspace.read_file" => {
            match decode_params::<vibe_protocol::WorkspaceReadFileRequest>(request) {
                Ok(params) => state
                    .workspace_read_file(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.create_entry" => {
            match decode_params::<vibe_protocol::WorkspaceCreateEntryRequest>(request) {
                Ok(params) => state
                    .workspace_create_entry(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.write_file" => {
            match decode_params::<vibe_protocol::WorkspaceWriteFileRequest>(request) {
                Ok(params) => state
                    .workspace_write_file(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        // ADR0444: delete (to the Trash) and rename below a root.
        "workspace.delete_entry" => {
            match decode_params::<vibe_protocol::WorkspaceDeleteEntryRequest>(request) {
                Ok(params) => state
                    .workspace_delete_entry(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.rename_entry" => {
            match decode_params::<vibe_protocol::WorkspaceRenameEntryRequest>(request) {
                Ok(params) => state
                    .workspace_rename_entry(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.move_entry" => {
            match decode_params::<vibe_protocol::WorkspaceMoveEntryRequest>(request) {
                Ok(params) => state
                    .workspace_move_entry(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.copy_entry" => {
            match decode_params::<vibe_protocol::WorkspaceCopyEntryRequest>(request) {
                Ok(params) => state
                    .workspace_copy_entry(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.find_files" => {
            match decode_params::<vibe_protocol::WorkspaceFindFilesRequest>(request) {
                Ok(params) => state
                    .workspace_find_files(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.search_text" => {
            match decode_params::<vibe_protocol::WorkspaceSearchTextRequest>(request) {
                Ok(params) => state
                    .workspace_search_text(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.replace_text" => {
            match decode_params::<vibe_protocol::WorkspaceReplaceTextRequest>(request) {
                Ok(params) => state
                    .workspace_replace_text(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.undo_replace" => {
            match decode_params::<vibe_protocol::WorkspaceUndoReplaceRequest>(request) {
                Ok(params) => state
                    .workspace_undo_replace(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.path_stamps" => {
            match decode_params::<vibe_protocol::WorkspacePathStampsRequest>(request) {
                Ok(params) => state
                    .workspace_path_stamps(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.file_stat" => {
            match decode_params::<vibe_protocol::WorkspaceFileStatRequest>(request) {
                Ok(params) => state
                    .workspace_file_stat(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.format_file" => {
            match decode_params::<vibe_protocol::WorkspaceFormatFileRequest>(request) {
                Ok(params) => state
                    .workspace_format_file(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.read_file_window" => {
            match decode_params::<vibe_protocol::WorkspaceReadFileWindowRequest>(request) {
                Ok(params) => state
                    .workspace_read_file_window(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.search_file_lines" => {
            match decode_params::<vibe_protocol::WorkspaceSearchFileLinesRequest>(request) {
                Ok(params) => state
                    .workspace_search_file_lines(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        // ADR0439: scratch texts in the application directory and "save as".
        "scratch.list" => match require_empty_params(request) {
            Ok(()) => state.scratch_list().await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "scratch.read" => match decode_params::<vibe_protocol::ScratchRequest>(request) {
            Ok(params) => state.scratch_read(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "scratch.write" => match decode_params::<vibe_protocol::ScratchWriteRequest>(request) {
            Ok(params) => state.scratch_write(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "scratch.delete" => match decode_params::<vibe_protocol::ScratchRequest>(request) {
            Ok(params) => state
                .scratch_delete(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "workspace.save_as" => {
            match decode_params::<vibe_protocol::WorkspaceSaveAsRequest>(request) {
                Ok(params) => state
                    .workspace_save_as(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "workspace.roots.list" => match require_empty_params(request) {
            Ok(()) => state.workspace_roots().and_then(serialize_result),
            Err(error) => Err(error),
        },
        "workspace.roots.add" => match decode_params::<WorkspaceRootAddRequest>(request) {
            Ok(params) => state
                .workspace_root_add(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "workspace.roots.remove" => match decode_params::<WorkspaceRootRemoveRequest>(request) {
            Ok(params) => state
                .workspace_root_remove(params.root_id)
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        _ => Err(invalid_request("unknown workspace method")),
    };
    match result {
        Ok(value) => success(request, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

enum WorkspaceCreate {
    Ai(ConversationLaunchRequest),
    Shell(WorkspaceShellRequest),
    ShellDirectory(ShellLaunchRequest),
}

fn require_creation_route_client(
    state: &ServiceState,
    peer: Option<&Hello>,
    operation: WorkspaceCreate,
) -> Result<WorkspaceCreate, ApiError> {
    if state.codex_post_prompt_trial
        && matches!(&operation, WorkspaceCreate::Ai(r) if r.tool == vibe_protocol::ToolKind::Codex)
        && !peer
            .and_then(|p| {
                p.capabilities
                    .get(vibe_protocol::CapabilityId::CodexPostPromptV1)
            })
            .is_some_and(|c| c.available)
    {
        return Err(ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "client must support codex.post_prompt_v1",
            false,
        ));
    }
    Ok(operation)
}

fn projection(terminal: TerminalSummary, metadata: WorkspaceTerminalRecord) -> WorkspaceTerminal {
    WorkspaceTerminal {
        current_model_config: None,
        integration: metadata.integration,
        terminal,
        tool: metadata.tool,
        context_session_id: metadata.context_session_id,
        linked_session_id: metadata.linked_session_id,
        shell_first: metadata.shell_first,
        active_session_id: metadata.active_session_id,
        associated_session_ids: metadata.associated_session_ids,
        title_session_id: None,
        foreground_tool: None,
    }
}

/// ADR0566: display-only; an unreadable process table leaves the launch tool on show.
async fn apply_foreground_tools(
    terminals: &mut [WorkspaceTerminal],
    shells: Vec<(usize, vibe_platform::ProcessIdentity)>,
) {
    if shells.is_empty() {
        return;
    }
    let (rows, shells): (Vec<_>, Vec<_>) = shells.into_iter().unzip();
    if let Ok(tools) = vibe_platform::foreground_tools(shells).await {
        for (row, tool) in rows.into_iter().zip(tools) {
            terminals[row].foreground_tool = tool;
        }
    }
}

fn ai_terminal_name(plan: &vibe_platform::NativeSessionLaunch) -> String {
    format!(
        "{} · {}",
        plan.tool.label(),
        plan.directory
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
    )
}

/// Builds the shell-first plan for a selected AI tool launched by the bootstrap helper.
pub(super) fn ai_spawn_plan(
    executable: PathBuf,
    arguments: Vec<String>,
    working_directory: PathBuf,
    tool: vibe_protocol::ToolKind,
    home: PathBuf,
    shell: PathBuf,
) -> TerminalSpawnPlan {
    TerminalSpawnPlan {
        codex_runtime: None,
        executable,
        arguments,
        working_directory,
        tool_home: Some((tool, home)),
        workspace: Some((Some(tool), None)),
        shell_first: true,
        shell_only: false,
        shell: Some(shell),
    }
}

/// Builds the shell-first plan for a plain interactive shell that starts no AI tool.
fn shell_spawn_plan(
    directory: PathBuf,
    home: Option<(vibe_protocol::ToolKind, PathBuf)>,
    context: Option<vibe_protocol::ToolSessionId>,
    shell: PathBuf,
) -> TerminalSpawnPlan {
    TerminalSpawnPlan {
        codex_runtime: None,
        // `executable`/`arguments` are unused for a shell-only helper; the PTY root is `shell`.
        executable: shell.clone(),
        arguments: Vec::new(),
        working_directory: directory,
        tool_home: home,
        workspace: Some((None, context)),
        shell_first: true,
        shell_only: true,
        shell: Some(shell),
    }
}

/// One live shell-first terminal generation joined with its workspace metadata.
struct ShellFirstTerminal {
    record: TerminalRecord,
    metadata: WorkspaceTerminalRecord,
}

impl ServiceState {
    /// Uses the ordinary native launch path for both new sessions and explicit continuations.
    /// Supported stock Codex TUIs keep the no-daemon boundary so their writer remains inside
    /// the exact Host process tree (ADR0357 removed the wrapper launcher).
    pub(super) fn native_ai_spawn_plan(
        &self,
        plan: vibe_platform::NativeSessionLaunch,
    ) -> TerminalSpawnPlan {
        let mut arguments = if plan.tool == vibe_protocol::ToolKind::Codex
            && vibe_integrations::CodexAdapter::new(&plan.executable, &plan.home)
                .is_ok_and(|adapter| adapter.supports_no_daemon())
        {
            vec!["--no-daemon".to_owned()]
        } else {
            Vec::new()
        };
        arguments.extend(plan.arguments);
        ai_spawn_plan(
            plan.executable,
            arguments,
            plan.directory,
            plan.tool,
            plan.home,
            self.terminal_executable.clone(),
        )
    }

    async fn post_prompt_spawn_plan(
        &self,
        plan: vibe_platform::NativeSessionLaunch,
        name: String,
    ) -> Result<(TerminalSpawnPlan, String), ApiError> {
        // Do not reinterpret old ambiguous/terminal-scoped guard intent in a shared Home.
        {
            let db = self.database.lock().map_err(|_| internal_error())?;
            let adapter = vibe_integrations::CodexAdapter::new(&plan.executable, &plan.home)
                .map_err(|_| internal_error())?;
            let conflict = vibe_storage::ConversationGuardRepository::new(&db)
                .list()
                .map_err(storage_api_error)?
                .iter()
                .any(|g| {
                    adapter.owns_session(&g.tool_session_id)
                        && matches!(
                            g.source,
                            vibe_storage::GuardSource::LegacyAmbiguous
                                | vibe_storage::GuardSource::TerminalDefault
                        )
                });
            if conflict {
                return Err(ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "post_prompt_guard_source_conflict",
                    false,
                ));
            }
        }
        let (executable, home, cwd) = (plan.executable, plan.home, plan.directory);
        let selected = executable.clone();
        let selected_home = home.clone();
        let selected_cwd = cwd.clone();
        let executable = tokio::task::spawn_blocking(move || {
            vibe_integrations::prepare_owned_codex(&selected, &selected_home, &selected_cwd)
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(|reason| ApiError::new(ErrorCode::CapabilityUnavailable, reason, false))?;
        let mut spawn = ai_spawn_plan(
            executable,
            Vec::new(),
            cwd,
            vibe_protocol::ToolKind::Codex,
            home.clone(),
            self.terminal_executable.clone(),
        );
        spawn.codex_runtime = Some(vibe_protocol::HostCodexRuntimeLaunch {
            runtime_generation: uuid::Uuid::new_v4(),
            home,
        });
        Ok((spawn, name))
    }
    /// Collects live shell-first terminal generations with their workspace metadata.
    ///
    /// The database lock is released before any asynchronous Host or platform probe so capacity
    /// checks and idle sweeps never hold `SQLite` across an await.
    fn shell_first_terminals(&self) -> Result<Vec<ShellFirstTerminal>, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let metadata_repository = WorkspaceRepository::new(&database);
        let mut terminals = Vec::new();
        for record in TerminalRepository::new(&database)
            .list()
            .map_err(storage_api_error)?
        {
            if record.backend != TerminalBackend::ManagedHost
                || record.state == TerminalState::Ended
            {
                continue;
            }
            let Some(metadata) = metadata_repository
                .get(record.terminal_id)
                .map_err(storage_api_error)?
            else {
                continue;
            };
            if metadata.host_generation != record.host_generation || !metadata.shell_first {
                continue;
            }
            terminals.push(ShellFirstTerminal { record, metadata });
        }
        Ok(terminals)
    }

    /// Enforces the hard 32-terminal cap for simultaneously live shell-first terminals.
    ///
    /// A provably gone Host frees its slot; every other state stays occupied. Reaching the cap
    /// rejects the new launch and never evicts an existing user shell.
    pub(super) async fn ensure_shell_first_capacity(&self) -> Result<(), ApiError> {
        let mut occupied = 0usize;
        for terminal in self.shell_first_terminals()? {
            if !terminal.metadata.integration.is_legacy() {
                // Host death alone does not prove that its separately owned engine exited.
                occupied += 1;
                continue;
            }
            let slot = if terminal.record.state == TerminalState::Running {
                shell_first_capacity_slot(
                    terminal.record.state,
                    host_liveness(&terminal.record).await,
                )
            } else {
                shell_first_capacity_slot(terminal.record.state, HostLiveness::Alive)
            };
            match slot {
                ShellFirstCapacitySlot::Occupied => occupied += 1,
                ShellFirstCapacitySlot::Reclaimable => {
                    if terminal.record.state == TerminalState::Running
                        && !self.complete_tree_termination(&terminal.record).await
                    {
                        // If the gone Host cannot be retired, keep the slot conservatively.
                        occupied += 1;
                    }
                }
            }
        }
        if shell_first_capacity_exceeded(occupied) {
            return Err(ApiError::new(
                ErrorCode::CapacityExceeded,
                "built-in terminal limit reached (64); close a terminal and retry",
                false,
            ));
        }
        Ok(())
    }

    /// Reclaims only fully idle shell-first terminals; every ambiguous probe skips the terminal.
    pub(super) async fn sweep_idle_shell_first_terminals(&self) {
        let Ok(terminals) = self.shell_first_terminals() else {
            return;
        };
        for terminal in terminals {
            let record = &terminal.record;
            if !terminal.metadata.integration.is_legacy() {
                continue;
            }
            // Only a Running generation can be auto-reclaimed. Creating is an in-flight launch,
            // and Unknown means an earlier delivery could not be confirmed; both stay untouched.
            if record.state != TerminalState::Running {
                continue;
            }
            match host_liveness(record).await {
                HostLiveness::Gone => {
                    let _ = self.complete_tree_termination(record).await;
                    continue;
                }
                HostLiveness::Unverified => continue,
                HostLiveness::Alive => {}
            }
            let Some(snapshot) =
                self.terminal_activity_snapshot(record.terminal_id, record.host_generation)
            else {
                // Never observed: start a fresh full idle window and skip this sweep.
                self.note_terminal_contact(record.terminal_id, record.host_generation);
                continue;
            };
            let service_uptime = self.started_at.elapsed();
            if snapshot.reclaim_unknown
                || service_uptime < SHELL_FIRST_IDLE_RECLAIM_AFTER
                || snapshot.client_idle < SHELL_FIRST_IDLE_RECLAIM_AFTER
                || snapshot.io_idle < SHELL_FIRST_IDLE_RECLAIM_AFTER
            {
                continue;
            }
            let Ok(client) = self.control_client(record).await else {
                continue;
            };
            let Ok(status) = client.status().await else {
                self.invalidate_host_session(record);
                continue;
            };
            if status.foreground != HostForeground::Shell {
                continue;
            }
            let associated_ai_live = self.associated_ai_live(&terminal.metadata);
            // Re-read after the probes: any activity since the first snapshot cancels reclamation.
            let Some(latest) =
                self.terminal_activity_snapshot(record.terminal_id, record.host_generation)
            else {
                continue;
            };
            let evidence = ReclaimEvidence {
                service_uptime,
                client_idle: Some(latest.client_idle),
                io_idle: Some(latest.io_idle),
                foreground: Some(status.foreground),
                associated_ai_live,
                prior_outcome_unknown: latest.reclaim_unknown,
            };
            if reclaim_decision(&evidence) != ReclaimDecision::Reclaim {
                continue;
            }
            match client.terminate().await {
                Ok(result) => match result.outcome {
                    vibe_protocol::HostTerminateOutcome::Confirmed => {
                        let _ = self.complete_tree_termination(record).await;
                    }
                    vibe_protocol::HostTerminateOutcome::OutcomeUnknown => {
                        self.mark_terminal_reclaim_unknown(
                            record.terminal_id,
                            record.host_generation,
                        );
                    }
                },
                Err(TerminalHostClientError::Remote(_)) => {}
                Err(_) => {
                    // The request may have been delivered before the transport failed. Treat this
                    // generation as an unconfirmed outcome and never auto-retry it; the user can
                    // still end it explicitly after inspecting the Host.
                    self.invalidate_host_session(record);
                    self.mark_terminal_reclaim_unknown(record.terminal_id, record.host_generation);
                }
            }
        }
    }

    pub(super) fn workspace_metadata(
        &self,
        id: vibe_protocol::TerminalId,
        generation: vibe_protocol::HostGeneration,
    ) -> Result<WorkspaceTerminalRecord, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let record = WorkspaceRepository::new(&database)
            .get(id)
            .map_err(storage_api_error)?
            .filter(|metadata| metadata.host_generation == generation)
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::StaleTarget,
                    "embedded terminal is unavailable",
                    false,
                )
            })?;
        Ok(self.post_prompt.overlay(record))
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn workspace_list(&self) -> Result<WorkspaceList, ApiError> {
        let records = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let metadata = WorkspaceRepository::new(&database);
            let mut records = Vec::new();
            for record in TerminalRepository::new(&database)
                .list()
                .map_err(storage_api_error)?
            {
                if record.backend != TerminalBackend::ManagedHost
                    || record.state == TerminalState::Ended
                {
                    continue;
                }
                let meta = metadata
                    .get(record.terminal_id)
                    .map_err(storage_api_error)?
                    .filter(|meta| meta.host_generation == record.host_generation);
                records.push((record, meta));
            }
            records
        };
        let mut terminals = Vec::new();
        let mut ended = Vec::new();
        let mut hosts = Vec::new();
        let mut shells = Vec::new();
        let mut host_unknown = false;
        for (record, meta) in records {
            if meta.as_ref().is_some_and(|m| !m.integration.is_legacy())
                && host_liveness(&record).await != HostLiveness::Alive
            {
                host_unknown = true;
                let _ = self.mark_terminal_state(record.terminal_id, TerminalState::Unknown);
                let mut summary = terminal_summary(&record);
                summary.state = vibe_protocol::TerminalRuntimeState::Unknown;
                summary.connected = false;
                if let Some(meta) = meta {
                    terminals.push(projection(summary, self.post_prompt.overlay(meta)));
                }
                continue;
            }
            let alive = if let (Some(process_id), Some(started_at)) =
                (record.process_id, record.process_started_at)
            {
                match vibe_platform::process_identity(process_id).await {
                    Ok(identity) if identity.started_at == started_at => true,
                    Ok(_) => {
                        ended.push(record.clone());
                        false
                    }
                    Err(error) => {
                        if error.code == vibe_platform::PlatformErrorCode::NotFound {
                            ended.push(record.clone());
                        } else {
                            host_unknown = true;
                        }
                        continue;
                    }
                }
            } else {
                host_unknown = true;
                false
            };
            if alive {
                hosts.push(vibe_platform::ProcessIdentity {
                    process_id: record.process_id.unwrap(),
                    started_at: record.process_started_at.unwrap(),
                });
                if let Some(meta) = meta {
                    if meta.shell_first {
                        self.note_terminal_contact(record.terminal_id, record.host_generation);
                        if let (Some(process_id), Some(started_at)) =
                            (meta.child_process_id, meta.child_process_started_at)
                        {
                            shells.push((
                                terminals.len(),
                                vibe_platform::ProcessIdentity {
                                    process_id,
                                    started_at,
                                },
                            ));
                        }
                    }
                    terminals.push(projection(
                        terminal_summary(&record),
                        self.post_prompt.overlay(meta),
                    ));
                }
            }
        }
        if !ended.is_empty() {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let repository = TerminalRepository::new(&database);
            for record in ended {
                if repository
                    .update_state(record.terminal_id, record.revision, TerminalState::Ended)
                    .is_ok()
                {
                    self.forget_terminal_activity(record.terminal_id, record.host_generation);
                }
            }
        }
        let external_terminals = if self.codex.is_none() {
            Some(Vec::new())
        } else if host_unknown {
            None
        } else {
            Self::external_codex_terminals(&hosts).await
        };
        self.apply_title_hints(&mut terminals);
        apply_foreground_tools(&mut terminals, shells).await;
        {
            let db = self.database.lock().map_err(|_| internal_error())?;
            for entry in &mut terminals {
                entry.current_model_config = ReceiptRepository::new(&db)
                    .native_config_for_terminal(
                        entry.terminal.terminal_id,
                        entry.terminal.host_generation,
                    )
                    .map_err(storage_api_error)?;
            }
        }
        Ok(WorkspaceList {
            terminals,
            external_terminals,
        })
    }

    async fn external_codex_terminals(
        hosts: &[vibe_platform::ProcessIdentity],
    ) -> Option<Vec<vibe_protocol::ExternalTerminal>> {
        let processes = vibe_platform::interactive_codex_processes(hosts)
            .await
            .ok()?;
        Some(
            processes
                .into_iter()
                .map(|process| vibe_protocol::ExternalTerminal {
                    id: process.instance_id,
                    tool: vibe_protocol::ToolKind::Codex,
                    working_directory: process.working_directory,
                    linked_session_id: None,
                })
                .collect(),
        )
    }

    async fn workspace_status(
        &self,
        request: WorkspaceStatusRequest,
    ) -> Result<WorkspaceStatusResult, ApiError> {
        let metadata = self.workspace_metadata(request.terminal_id, request.host_generation)?;
        let record = self.running_terminal(request.terminal_id, request.host_generation)?;
        let host = if metadata.shell_first {
            self.note_terminal_contact(request.terminal_id, request.host_generation);
            let client = self.control_client(&record).await?;
            match client.status().await {
                Ok(status) => Some(status),
                Err(error) => {
                    self.invalidate_host_session(&record);
                    return Err(host_api_error(error));
                }
            }
        } else {
            None
        };
        Ok(WorkspaceStatusResult {
            terminal_id: request.terminal_id,
            host_generation: request.host_generation,
            shell_first: metadata.shell_first,
            host,
        })
    }

    pub(crate) fn workspace_operation(
        &self,
        id: vibe_protocol::OperationId,
    ) -> Result<WorkspaceOperation, ApiError> {
        let receipt = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            match ReceiptRepository::new(&database).get(id) {
                Ok(receipt)
                    if matches!(
                        receipt.method.as_str(),
                        "workspace.launch"
                            | "workspace.shell"
                            | "workspace.shell_launch"
                            | "workspace.routing.launch"
                    ) =>
                {
                    Some(receipt)
                }
                Ok(_) | Err(StorageError::NotFound) => None,
                Err(error) => return Err(storage_api_error(error)),
            }
        };
        let mut result = WorkspaceOperation {
            operation_id: id,
            state: ConversationLaunchState::NotFound,
            terminal: None,
            error: None,
        };
        if let Some(receipt) = receipt {
            result.state = match receipt.state {
                ReceiptState::Succeeded => {
                    let created: TerminalCreateResult =
                        serde_json::from_value(receipt.result.ok_or_else(internal_error)?)
                            .map_err(|_| internal_error())?;
                    let metadata = self.workspace_metadata(
                        created.terminal.terminal_id,
                        created.terminal.host_generation,
                    )?;
                    result.terminal = Some(projection(created.terminal, metadata));
                    ConversationLaunchState::Opened
                }
                ReceiptState::Failed => {
                    result.error.clone_from(&receipt.error_code);
                    ConversationLaunchState::Failed
                }
                ReceiptState::Pending
                    if receipt.created_at_ms
                        >= i64::try_from(self.started_at_ms).unwrap_or(i64::MAX) =>
                {
                    ConversationLaunchState::Pending
                }
                ReceiptState::Pending | ReceiptState::OutcomeUnknown => {
                    ConversationLaunchState::OutcomeUnknown
                }
            };
        }
        Ok(result)
    }

    async fn workspace_create(
        &self,
        operation: WorkspaceCreate,
    ) -> Result<WorkspaceOperation, ApiError> {
        let _gate = self.project_operations.lock().await;
        let (id, method, fingerprint) = match &operation {
            WorkspaceCreate::Ai(request) => (
                request.operation_id,
                "workspace.launch",
                serde_json::json!(request),
            ),
            WorkspaceCreate::Shell(request) => (
                request.operation_id,
                "workspace.shell",
                serde_json::json!(request),
            ),
            WorkspaceCreate::ShellDirectory(request) => (
                request.operation_id,
                "workspace.shell_launch",
                serde_json::json!(request),
            ),
        };
        if self
            .begin_or_replay(method, method, None, id, &fingerprint)?
            .is_some()
        {
            return self.workspace_operation(id);
        }
        let mut host_attempted = false;
        let outcome = async {
            self.ensure_shell_first_capacity().await?;
            let (plan, mut name) = self.workspace_plan(operation).await?;
            while name.len() > 160 {
                name.pop();
            }
            host_attempted = true;
            let created = self
                .spawn_terminal(
                    TerminalCreateRequest {
                        operation_id: id,
                        display_name: Some(name),
                        working_directory: Some(plan.working_directory.clone()),
                        initial_size: HostResizeRequest {
                            rows: 30,
                            columns: 100,
                            pixel_width: 0,
                            pixel_height: 0,
                        },
                    },
                    plan,
                )
                .await?;
            let meta = self.workspace_metadata(
                created.terminal.terminal_id,
                created.terminal.host_generation,
            )?;
            Ok(projection(created.terminal, meta))
        }
        .await;
        match outcome {
            Ok(terminal) => {
                self.remember_directory(std::path::Path::new(
                    &terminal.terminal.working_directory,
                ))?;
                Ok(WorkspaceOperation {
                    operation_id: id,
                    state: ConversationLaunchState::Opened,
                    terminal: Some(terminal),
                    error: None,
                })
            }
            Err(error) => {
                // A Host may already have been submitted: retain unknown receipt semantics.
                let status = self.workspace_operation(id)?;
                if status.state == ConversationLaunchState::Pending {
                    if host_attempted {
                        self.resolve_unknown(id)?;
                    } else {
                        self.resolve_failed(id, error_code_text(&error))?;
                    }
                }
                // A capacity refusal is a definitive, pre-side-effect failure. Return it as a
                // failed operation so clients can show the actionable reason instead of treating
                // it as an unconfirmed launch.
                if error.code == ErrorCode::CapacityExceeded {
                    return self.workspace_operation(id);
                }
                Err(error)
            }
        }
    }

    /// Terminal plan and display name for a prepared AI launch, shared by desktop and phone.
    async fn ai_terminal_spawn_plan(
        &self,
        plan: vibe_platform::NativeSessionLaunch,
    ) -> Result<(TerminalSpawnPlan, String), ApiError> {
        let name = ai_terminal_name(&plan);
        if plan.tool == vibe_protocol::ToolKind::Codex && self.codex_post_prompt_trial {
            return self.post_prompt_spawn_plan(plan, name).await;
        }
        Ok((self.native_ai_spawn_plan(plan), name))
    }

    /// ADR0530/ADR0555: opens a phone-requested session in a built-in terminal and returns
    /// its created `TerminalId` plus immediate `ToolSessionId` when known (e.g. unstarted agy).
    pub(super) async fn open_owned_ai_terminal(
        &self,
        plan: vibe_platform::NativeSessionLaunch,
    ) -> Result<
        (
            vibe_protocol::TerminalId,
            Option<vibe_protocol::ToolSessionId>,
        ),
        vibe_protocol::ConversationLaunchError,
    > {
        let tool = plan.tool;
        self.ensure_built_in_capacity().await?;
        let (spawn, name) = self
            .ai_terminal_spawn_plan(plan)
            .await
            .map_err(|_| vibe_protocol::ConversationLaunchError::LaunchFailed)?;
        let terminal_id = self.open_built_in_terminal(spawn, name).await?;
        let session_id = if tool == vibe_protocol::ToolKind::Antigravity {
            self.agy_home().ok().and_then(|home| {
                crate::agy_integration::agy_session_id(&home, terminal_id.as_uuid()).ok()
            })
        } else {
            None
        };
        Ok((terminal_id, session_id))
    }

    /// ADR0581: reopens a past conversation. The plan already carries the tool's own resume
    /// arguments, so it never goes through the first-prompt start of a new session.
    pub(super) async fn open_resumed_ai_terminal(
        &self,
        plan: vibe_platform::NativeSessionLaunch,
    ) -> Result<vibe_protocol::TerminalId, vibe_protocol::ConversationLaunchError> {
        self.ensure_built_in_capacity().await?;
        let name = ai_terminal_name(&plan);
        self.open_built_in_terminal(self.native_ai_spawn_plan(plan), name)
            .await
    }

    /// ADR0531: a plain shell in a session's directory with that session's tool home.
    pub(super) async fn open_owned_directory_shell(
        &self,
        target: vibe_platform::NativeDirectoryTerminal,
        context: vibe_protocol::ToolSessionId,
    ) -> Result<vibe_protocol::TerminalId, vibe_protocol::ConversationLaunchError> {
        self.ensure_built_in_capacity().await?;
        let spawn = self.directory_shell_plan(target, context);
        self.open_built_in_terminal(spawn, "Shell".into()).await
    }

    /// Same plan as the desktop's same-directory shell from a session target.
    pub(super) fn directory_shell_plan(
        &self,
        target: vibe_platform::NativeDirectoryTerminal,
        context: vibe_protocol::ToolSessionId,
    ) -> TerminalSpawnPlan {
        shell_spawn_plan(
            target.directory,
            Some((target.tool, target.home)),
            Some(context),
            self.terminal_executable.clone(),
        )
    }

    async fn ensure_built_in_capacity(&self) -> Result<(), vibe_protocol::ConversationLaunchError> {
        self.ensure_shell_first_capacity()
            .await
            .map_err(|error| match error.code {
                ErrorCode::CapacityExceeded => {
                    vibe_protocol::ConversationLaunchError::CapacityExceeded
                }
                _ => vibe_protocol::ConversationLaunchError::LaunchFailed,
            })
    }

    /// The caller owns the device-scoped launch receipt; the Host gets its own
    /// `terminal.create` one. Once a Host may have been submitted, any error is reported as
    /// unknown and never retried.
    async fn open_built_in_terminal(
        &self,
        spawn: TerminalSpawnPlan,
        mut name: String,
    ) -> Result<vibe_protocol::TerminalId, vibe_protocol::ConversationLaunchError> {
        use vibe_protocol::ConversationLaunchError as LaunchError;
        while name.len() > 160 {
            name.pop();
        }
        let operation_id = vibe_protocol::OperationId::new();
        let create = TerminalCreateRequest {
            operation_id,
            display_name: Some(name),
            working_directory: Some(spawn.working_directory.clone()),
            initial_size: HostResizeRequest {
                rows: 30,
                columns: 100,
                pixel_width: 0,
                pixel_height: 0,
            },
        };
        self.begin_or_replay(
            "terminal.create",
            "terminal.create",
            None,
            operation_id,
            &create,
        )
        .map_err(|_| LaunchError::LaunchFailed)?;
        match self.spawn_terminal(create, spawn).await {
            Ok(created) => {
                self.discovery_reads.invalidate();
                Ok(created.terminal.terminal_id)
            }
            Err(_) => Err(LaunchError::OutcomeUnknown),
        }
    }

    async fn workspace_plan(
        &self,
        operation: WorkspaceCreate,
    ) -> Result<(TerminalSpawnPlan, String), ApiError> {
        match operation {
            WorkspaceCreate::Ai(request) => {
                let plan = self.project_launch_plan(&request).await.map_err(|_| ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "project, tool or selected model configuration is unavailable; refresh and retry",
                    false,
                ))?;
                self.ai_terminal_spawn_plan(plan).await
            }
            WorkspaceCreate::ShellDirectory(request) => {
                let directory = super::projects::local_launch_directory(&request.directory)
                    .map_err(|_| invalid_request("shell directory is unavailable"))?;
                Ok((
                    shell_spawn_plan(directory, None, None, self.terminal_executable.clone()),
                    "Shell".into(),
                ))
            }
            WorkspaceCreate::Shell(request) => {
                let (mut directory, home) = self.workspace_target(&request.target).await?;
                // ADR0428: a directory below the verified root, checked for the same link boundary.
                if let Some(relative) = request.relative_path.as_deref().filter(|r| !r.is_empty()) {
                    directory = vibe_platform::workspace_file_path(&directory, relative)
                        .map_err(platform_api_error)?;
                    if !directory.is_dir() {
                        return Err(invalid_request("shell directory is not a directory"));
                    }
                }
                let context = match request.target {
                    WorkspaceTarget::Session { session_id, .. } => Some(session_id),
                    WorkspaceTarget::Terminal { .. }
                    | WorkspaceTarget::Root { .. }
                    | WorkspaceTarget::LocalFile { .. } => None,
                };
                Ok((
                    shell_spawn_plan(directory, home, context, self.terminal_executable.clone()),
                    "Shell".into(),
                ))
            }
        }
    }

    pub(super) async fn workspace_target(
        &self,
        target: &WorkspaceTarget,
    ) -> Result<(PathBuf, Option<(vibe_protocol::ToolKind, PathBuf)>), ApiError> {
        match target {
            WorkspaceTarget::Session {
                session_id,
                expected_directory,
            } => {
                let target = self.active_terminal_target(session_id.clone()).await?;
                if &target.directory != expected_directory {
                    return Err(ApiError::new(
                        ErrorCode::StaleTarget,
                        "session directory changed",
                        false,
                    ));
                }
                let root = target.directory.canonicalize().map_err(|_| {
                    platform_api_error(vibe_platform::PlatformError::unavailable(
                        "session directory is unavailable",
                    ))
                })?;
                let root =
                    vibe_platform::workspace_file_path(&root, "").map_err(platform_api_error)?;
                Ok((root, Some((target.tool, target.home))))
            }
            WorkspaceTarget::Terminal {
                terminal_id,
                host_generation,
            } => {
                let metadata = self.workspace_metadata(*terminal_id, *host_generation)?;
                let record = self.running_terminal(*terminal_id, *host_generation)?;
                if metadata.shell_first {
                    self.note_terminal_contact(*terminal_id, *host_generation);
                }
                let root = terminal_file_root(&record.working_directory)?;
                Ok((root, metadata.tool_home))
            }
            WorkspaceTarget::Root { root_id } => Ok((self.workspace_root_path(*root_id)?, None)),
            WorkspaceTarget::LocalFile { .. } => Err(local_file_only()),
        }
    }

    async fn workspace_file_root(&self, target: &WorkspaceTarget) -> Result<PathBuf, ApiError> {
        match target {
            WorkspaceTarget::Session {
                session_id,
                expected_directory,
            } => {
                let target = self.active_terminal_target(session_id.clone()).await?;
                if &target.directory != expected_directory {
                    return Err(ApiError::new(
                        ErrorCode::StaleTarget,
                        "session directory changed",
                        false,
                    ));
                }
                let root = target.directory.canonicalize().map_err(|_| {
                    platform_api_error(vibe_platform::PlatformError::unavailable(
                        "session directory is unavailable",
                    ))
                })?;
                vibe_platform::workspace_file_path(&root, "").map_err(platform_api_error)
            }
            WorkspaceTarget::Terminal {
                terminal_id,
                host_generation,
            } => {
                let metadata = self.workspace_metadata(*terminal_id, *host_generation)?;
                let record = {
                    let database = self.database.lock().map_err(|_| internal_error())?;
                    TerminalRepository::new(&database)
                        .get(*terminal_id)
                        .map_err(storage_api_error)?
                };
                if record.host_generation != *host_generation {
                    return Err(ApiError::new(
                        ErrorCode::StaleTarget,
                        "terminal generation does not match",
                        false,
                    ));
                }
                if metadata.shell_first && record.state != TerminalState::Ended {
                    self.note_terminal_contact(*terminal_id, *host_generation);
                }
                terminal_file_root(&record.working_directory)
            }
            WorkspaceTarget::Root { root_id } => self.workspace_root_path(*root_id),
            WorkspaceTarget::LocalFile { .. } => Err(local_file_only()),
        }
    }

    /// ADR0428: resolve a user-added root on every request; a replaced or removed directory
    /// is refused instead of following it.
    pub(super) fn workspace_root_path(
        &self,
        root_id: WorkspaceRootId,
    ) -> Result<PathBuf, ApiError> {
        if root_id == vibe_protocol::SCRATCH_ROOT_ID {
            return self.scratch_root_path();
        }
        let stored = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRootRepository::new(&database)
                .get(root_id)
                .map_err(storage_api_error)?
        }
        .ok_or_else(|| {
            ApiError::new(ErrorCode::StaleTarget, "workspace root was removed", false)
        })?;
        let canonical = stored.path.canonicalize().map_err(|_| {
            platform_api_error(vibe_platform::PlatformError::unavailable(
                "workspace root is unavailable",
            ))
        })?;
        if canonical != stored.path {
            return Err(ApiError::new(
                ErrorCode::StaleTarget,
                "workspace root no longer resolves to the added directory",
                false,
            ));
        }
        vibe_platform::workspace_file_path(&canonical, "").map_err(platform_api_error)
    }

    /// ADR0440: the built-in scratch folder is always listed first.
    fn workspace_root_projection(&self, stored: StoredWorkspaceRoots) -> WorkspaceRoots {
        WorkspaceRoots {
            roots: std::iter::once(self.scratch_root())
                .chain(stored.roots.into_iter().map(|root| {
                    let available = root
                        .path
                        .canonicalize()
                        .is_ok_and(|canonical| canonical == root.path && canonical.is_dir());
                    WorkspaceRoot {
                        id: root.id,
                        path: root.path,
                        added_at_ms: root.added_at_ms,
                        available,
                        scratch: false,
                    }
                }))
                .collect(),
            revision: stored.revision,
        }
    }

    pub(super) fn workspace_roots(&self) -> Result<WorkspaceRoots, ApiError> {
        let stored = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRootRepository::new(&database)
                .list()
                .map_err(storage_api_error)?
        };
        Ok(self.workspace_root_projection(stored))
    }

    pub(super) async fn workspace_root_add(
        &self,
        request: WorkspaceRootAddRequest,
    ) -> Result<WorkspaceRootAddResult, ApiError> {
        let directory = match request.source {
            WorkspaceRootSource::Directory { path } => {
                if !path.is_absolute() {
                    return Err(invalid_request("workspace root must be an absolute path"));
                }
                let canonical = path
                    .canonicalize()
                    .map_err(|_| invalid_request("workspace root directory is unavailable"))?;
                vibe_platform::workspace_file_path(&canonical, "")
                    .map_err(|_| invalid_request("workspace root must be a directory"))?
            }
            WorkspaceRootSource::Target { target } => {
                if matches!(target, WorkspaceTarget::Root { .. }) {
                    return Err(invalid_request(
                        "a workspace root cannot be added from a root",
                    ));
                }
                self.workspace_file_root(&target).await?
            }
        };
        let (root, added, roots) = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRootRepository::new(&database)
                .add(&directory)
                .map_err(|error| match error {
                    StorageError::Invariant("workspace root limit reached") => ApiError::new(
                        ErrorCode::CapacityExceeded,
                        "workspace root limit reached",
                        false,
                    ),
                    StorageError::Invariant(_) => invalid_request("workspace root path is invalid"),
                    error => storage_api_error(error),
                })?
        };
        let roots = self.workspace_root_projection(roots);
        let root = roots
            .roots
            .iter()
            .find(|candidate| candidate.id == root.id)
            .cloned()
            .ok_or_else(internal_error)?;
        Ok(WorkspaceRootAddResult { root, added, roots })
    }

    fn workspace_root_remove(
        &self,
        root_id: WorkspaceRootId,
    ) -> Result<WorkspaceRootRemoveResult, ApiError> {
        if root_id == vibe_protocol::SCRATCH_ROOT_ID {
            return Err(invalid_request("the scratch folder cannot be removed"));
        }
        let (removed, roots) = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRootRepository::new(&database)
                .remove(root_id)
                .map_err(storage_api_error)?
        };
        Ok(WorkspaceRootRemoveResult {
            removed,
            roots: self.workspace_root_projection(roots),
        })
    }

    async fn workspace_git_diff(
        &self,
        request: vibe_protocol::GitDiffRequest,
    ) -> Result<vibe_protocol::GitDiff, ApiError> {
        let root = self.workspace_file_root(&request.target).await?;
        vibe_platform::git_diff(&root, request.relative_path.as_deref())
            .await
            .map_err(|error| {
                use vibe_platform::GitWorkspaceError as E;
                let code = match error {
                    E::Invalid => ErrorCode::InvalidRequest,
                    E::Stale => ErrorCode::StaleTarget,
                    E::Unavailable => ErrorCode::CapabilityUnavailable,
                    E::Unknown => ErrorCode::OutcomeUnknown,
                };
                ApiError::new(code, error.to_string(), false)
            })
    }

    async fn workspace_files(
        &self,
        request: WorkspaceFileRequest,
    ) -> Result<WorkspaceFiles, ApiError> {
        let root = self.workspace_file_root(&request.target).await?;
        let cache = std::sync::Arc::clone(&self.file_snapshots);
        tokio::task::spawn_blocking(move || {
            cache
                .lock()
                .map_err(|_| internal_error())?
                .read_at(&root, &request, Instant::now())
        })
        .await
        .map_err(|_| internal_error())?
    }

    /// ADR0583: a file that may be viewed or handed to the system, but not necessarily written.
    async fn viewable_file_path(
        &self,
        target: &WorkspaceTarget,
        relative_path: &str,
    ) -> Result<PathBuf, ApiError> {
        let WorkspaceTarget::LocalFile { directory } = target else {
            return self.root_file_path(target, relative_path).await;
        };
        local_file_path(directory, relative_path)
    }

    /// Opening, choosing an application and revealing also accept session and terminal targets.
    async fn system_file_path(&self, request: &WorkspaceFileRequest) -> Result<PathBuf, ApiError> {
        if let WorkspaceTarget::LocalFile { directory } = &request.target {
            return local_file_path(directory, &request.relative_path);
        }
        let root = self.workspace_file_root(&request.target).await?;
        vibe_platform::workspace_file_path(&root, &request.relative_path)
            .map_err(platform_api_error)
    }

    async fn root_file_path(
        &self,
        target: &WorkspaceTarget,
        relative_path: &str,
    ) -> Result<PathBuf, ApiError> {
        if !matches!(target, WorkspaceTarget::Root { .. }) {
            return Err(invalid_request("only workspace root files can be edited"));
        }
        if relative_path.is_empty() {
            return Err(invalid_request("a file path is required"));
        }
        let root = self.workspace_file_root(target).await?;
        vibe_platform::workspace_file_path(&root, relative_path).map_err(platform_api_error)
    }

    /// ADR0449: file names of one root for quick open, within fixed budgets.
    async fn workspace_find_files(
        &self,
        request: vibe_protocol::WorkspaceFindFilesRequest,
    ) -> Result<vibe_protocol::WorkspaceFoundFiles, ApiError> {
        if !matches!(request.target, WorkspaceTarget::Root { .. }) {
            return Err(invalid_request("only workspace roots can be searched"));
        }
        let root = self.workspace_file_root(&request.target).await?;
        tokio::task::spawn_blocking(move || {
            find_files(
                &root,
                vibe_protocol::WORKSPACE_FIND_FILES_MAX,
                200_000,
                Duration::from_secs(2),
            )
        })
        .await
        .map_err(|_| internal_error())
    }

    /// ADR0451: matching lines of the text files of one root, within fixed budgets.
    async fn workspace_search_text(
        &self,
        request: vibe_protocol::WorkspaceSearchTextRequest,
    ) -> Result<vibe_protocol::WorkspaceTextMatches, ApiError> {
        if !matches!(request.target, WorkspaceTarget::Root { .. }) {
            return Err(invalid_request("only workspace roots can be searched"));
        }
        let pattern = text_search::search_pattern(
            &request.query,
            request.match_case,
            request.whole_word,
            request.regex,
        )
        .map_err(invalid_request)?;
        let filter = text_search::PathFilter::parse(
            request.include_glob.as_deref(),
            request.exclude_glob.as_deref(),
            request.relative_dir.as_deref(),
        )
        .map_err(invalid_request)?;
        let root = self.workspace_file_root(&request.target).await?;
        tokio::task::spawn_blocking(move || {
            text_search::search_text(
                &root,
                &pattern,
                &filter,
                vibe_protocol::WORKSPACE_SEARCH_MAX_MATCHES,
                Duration::from_secs(5),
            )
        })
        .await
        .map_err(|_| internal_error())
    }

    /// ADR0461 (M12-T08): atomic multi-file text replace with single-step undo snapshot.
    async fn workspace_replace_text(
        &self,
        request: vibe_protocol::WorkspaceReplaceTextRequest,
    ) -> Result<vibe_protocol::WorkspaceReplaceTextResult, ApiError> {
        if !matches!(request.target, WorkspaceTarget::Root { .. }) {
            return Err(invalid_request("only workspace roots can be replaced"));
        }
        let pattern = text_search::search_pattern(
            &request.query,
            request.match_case,
            request.whole_word,
            request.regex,
        )
        .map_err(invalid_request)?;
        let root = self.workspace_file_root(&request.target).await?;
        let _writing = FILE_WRITES.lock().await;
        let replacement = request.replacement;
        let regex_mode = request.regex;
        let paths = request.relative_paths;
        tokio::task::spawn_blocking(move || {
            text_search::replace_text_in_files(&root, &pattern, &replacement, regex_mode, &paths)
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(invalid_request)
    }

    /// ADR0461 (M12-T08): undo a previous `workspace.replace_text` batch when files did not diverge.
    async fn workspace_undo_replace(
        &self,
        request: vibe_protocol::WorkspaceUndoReplaceRequest,
    ) -> Result<vibe_protocol::WorkspaceUndoReplaceResult, ApiError> {
        if !matches!(request.target, WorkspaceTarget::Root { .. }) {
            return Err(invalid_request("only workspace roots can undo replace"));
        }
        let root = self.workspace_file_root(&request.target).await?;
        let _writing = FILE_WRITES.lock().await;
        let token = request.undo_token;
        tokio::task::spawn_blocking(move || text_search::undo_replace_batch(&root, &token))
            .await
            .map_err(|_| internal_error())?
            .map_err(invalid_request)
    }

    /// ADR0448: modification markers for visible folders and files of one root. Each path is
    /// checked like any other root path (no symlinks, never outside the root); only metadata is
    /// read, so polling stays cheap.
    async fn workspace_path_stamps(
        &self,
        request: vibe_protocol::WorkspacePathStampsRequest,
    ) -> Result<vibe_protocol::WorkspacePathStamps, ApiError> {
        if !matches!(request.target, WorkspaceTarget::Root { .. }) {
            return Err(invalid_request("only workspace root paths can be checked"));
        }
        if request.relative_paths.len() > vibe_protocol::WORKSPACE_STAMPS_MAX_PATHS {
            return Err(invalid_request("too many paths in one check"));
        }
        let root = self.workspace_file_root(&request.target).await?;
        tokio::task::spawn_blocking(move || vibe_protocol::WorkspacePathStamps {
            stamps: request
                .relative_paths
                .iter()
                .map(|relative| path_stamp(&root, relative))
                .collect(),
        })
        .await
        .map_err(|_| internal_error())
    }

    /// ADR0431: the same revision the viewer received, recomputed from disk.
    async fn workspace_file_stat(
        &self,
        request: vibe_protocol::WorkspaceFileStatRequest,
    ) -> Result<vibe_protocol::WorkspaceFileStat, ApiError> {
        let path = self
            .viewable_file_path(&request.target, &request.relative_path)
            .await?;
        let file = tokio::task::spawn_blocking(move || file_read::read_file(&path))
            .await
            .map_err(|_| internal_error())??;
        Ok(vibe_protocol::WorkspaceFileStat {
            revision: file.revision,
            size: file.size,
        })
    }

    /// ADR0462 (M12-T17): formats one workspace file via project/system formatter without a shell.
    async fn workspace_format_file(
        &self,
        request: vibe_protocol::WorkspaceFormatFileRequest,
    ) -> Result<vibe_protocol::WorkspaceFormatFileResult, ApiError> {
        use base64::Engine as _;
        let content = base64::engine::general_purpose::STANDARD
            .decode(&request.content_base64)
            .map_err(|_| invalid_request("content is not valid base64"))?;
        if content.len() > vibe_protocol::WORKSPACE_WRITE_MAX_BYTES
            || content.contains(&0)
            || std::str::from_utf8(&content).is_err()
        {
            return Err(invalid_request(
                "content must be UTF-8 within the save limit",
            ));
        }
        let _verified = self
            .root_file_path(&request.target, &request.relative_path)
            .await?;
        let root = self.workspace_file_root(&request.target).await?;
        let relative = request.relative_path;
        let login = self.git_write_environment();
        tokio::task::spawn_blocking(move || {
            let outcome = vibe_platform::format_workspace_text(&root, &relative, &content, &login)
                .map_err(platform_api_error)?;
            Ok(vibe_protocol::WorkspaceFormatFileResult {
                content_base64: base64::engine::general_purpose::STANDARD.encode(&outcome.content),
                formatter: outcome.formatter,
                changed: outcome.changed,
            })
        })
        .await
        .map_err(|_| internal_error())?
    }

    /// ADR0462 (M12-T18): read one line window from a large workspace text file.
    async fn workspace_read_file_window(
        &self,
        request: vibe_protocol::WorkspaceReadFileWindowRequest,
    ) -> Result<vibe_protocol::WorkspaceFileWindow, ApiError> {
        let path = self
            .viewable_file_path(&request.target, &request.relative_path)
            .await?;
        let start = request.start_line;
        let max = request.max_lines;
        tokio::task::spawn_blocking(move || file_read::read_file_window(&path, start, max))
            .await
            .map_err(|_| internal_error())?
    }

    /// ADR0462 (M12-T18): stream-search lines of one large workspace text file.
    async fn workspace_search_file_lines(
        &self,
        request: vibe_protocol::WorkspaceSearchFileLinesRequest,
    ) -> Result<vibe_protocol::WorkspaceSearchFileLinesResult, ApiError> {
        let pattern =
            text_search::search_pattern(&request.query, request.match_case, false, request.regex)
                .map_err(invalid_request)?;
        let path = self
            .viewable_file_path(&request.target, &request.relative_path)
            .await?;
        let cap = usize::try_from(request.max_matches.unwrap_or(200).clamp(1, 500)).unwrap_or(200);
        tokio::task::spawn_blocking(move || {
            file_read::search_file_lines(&path, &pattern, cap, Duration::from_secs(5))
        })
        .await
        .map_err(|_| internal_error())?
    }

    /// ADR0431: replace a text file atomically when it still has the revision the edit began
    /// from; any other content on disk is reported as a conflict and never overwritten.
    async fn workspace_write_file(
        &self,
        request: vibe_protocol::WorkspaceWriteFileRequest,
    ) -> Result<vibe_protocol::WorkspaceWriteFileResult, ApiError> {
        use base64::Engine as _;
        let content = base64::engine::general_purpose::STANDARD
            .decode(&request.content_base64)
            .map_err(|_| invalid_request("content is not valid base64"))?;
        if content.len() > vibe_protocol::WORKSPACE_WRITE_MAX_BYTES
            || content.contains(&0)
            || std::str::from_utf8(&content).is_err()
        {
            return Err(invalid_request(
                "content must be UTF-8 text within the save limit",
            ));
        }
        let path = self
            .root_file_path(&request.target, &request.relative_path)
            .await?;
        let _writing = FILE_WRITES.lock().await;
        let expected = request.expected_revision;
        let encoding = request.encoding;
        tokio::task::spawn_blocking(move || {
            let current = file_read::read_file(&path)?;
            if current.kind != vibe_protocol::WorkspaceFileKind::Text {
                return Err(invalid_request("only text files can be saved"));
            }
            if current.revision != expected {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "file changed on disk since it was opened",
                    false,
                ));
            }
            let mut bytes = Vec::with_capacity(content.len() + 3);
            if encoding == vibe_protocol::WorkspaceTextEncoding::Utf8Bom {
                bytes.extend_from_slice(b"\xEF\xBB\xBF");
            }
            bytes.extend_from_slice(&content);
            vibe_platform::write_workspace_file_atomic(&path, &bytes)
                .map_err(platform_api_error)?;
            Ok(vibe_protocol::WorkspaceWriteFileResult {
                revision: file_read::revision_of(&bytes),
                size: bytes.len() as u64,
            })
        })
        .await
        .map_err(|_| internal_error())?
    }

    /// ADR0430: create an empty file or folder inside a workspace root, never replacing one.
    async fn workspace_create_entry(
        &self,
        request: vibe_protocol::WorkspaceCreateEntryRequest,
    ) -> Result<vibe_protocol::WorkspaceCreateEntryResult, ApiError> {
        if !matches!(request.target, WorkspaceTarget::Root { .. }) {
            return Err(invalid_request(
                "entries can only be created in workspace roots",
            ));
        }
        vibe_platform::validate_workspace_entry_name(&request.name).map_err(platform_api_error)?;
        let root = self.workspace_file_root(&request.target).await?;
        let parent = vibe_platform::workspace_file_path(&root, &request.parent_relative_path)
            .map_err(platform_api_error)?;
        let (name, kind) = (request.name.clone(), request.kind);
        let directory = kind == vibe_protocol::WorkspaceEntryKind::Directory;
        tokio::task::spawn_blocking(move || {
            vibe_platform::create_workspace_entry(&parent, &name, directory)
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(platform_api_error)?;
        let relative_path = if request.parent_relative_path.is_empty() {
            request.name
        } else {
            format!("{}/{}", request.parent_relative_path, request.name)
        };
        Ok(vibe_protocol::WorkspaceCreateEntryResult {
            relative_path,
            kind,
        })
    }

    /// ADR0444: move an entry below a root to the system Trash/Recycle Bin.
    async fn workspace_delete_entry(
        &self,
        request: vibe_protocol::WorkspaceDeleteEntryRequest,
    ) -> Result<vibe_protocol::WorkspaceEntryChangeResult, ApiError> {
        let path = self
            .root_file_path(&request.target, &request.relative_path)
            .await?;
        let _writing = FILE_WRITES.lock().await;
        tokio::task::spawn_blocking(move || {
            // Tests never touch the user's Trash.
            #[cfg(not(test))]
            let moved = vibe_platform::move_workspace_entry_to_trash(&path);
            #[cfg(test)]
            let moved = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            }
            .map_err(|_| vibe_platform::PlatformError::unavailable("entry is unavailable"));
            moved
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(platform_api_error)?;
        Ok(vibe_protocol::WorkspaceEntryChangeResult {
            relative_path: request.relative_path,
        })
    }

    /// ADR0444: rename an entry below a root within its folder, never replacing another.
    async fn workspace_rename_entry(
        &self,
        request: vibe_protocol::WorkspaceRenameEntryRequest,
    ) -> Result<vibe_protocol::WorkspaceEntryChangeResult, ApiError> {
        vibe_platform::validate_workspace_entry_name(&request.new_name)
            .map_err(platform_api_error)?;
        let path = self
            .root_file_path(&request.target, &request.relative_path)
            .await?;
        let _writing = FILE_WRITES.lock().await;
        let new_name = request.new_name.clone();
        tokio::task::spawn_blocking(move || {
            vibe_platform::rename_workspace_entry(&path, &new_name)
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(platform_api_error)?;
        let relative_path = match request.relative_path.rsplit_once('/') {
            Some((parent, _)) => format!("{parent}/{}", request.new_name),
            None => request.new_name,
        };
        Ok(vibe_protocol::WorkspaceEntryChangeResult { relative_path })
    }

    /// ADR0461 (M12-T12): move an entry to another folder below the same workspace root.
    async fn workspace_move_entry(
        &self,
        request: vibe_protocol::WorkspaceMoveEntryRequest,
    ) -> Result<vibe_protocol::WorkspaceEntryChangeResult, ApiError> {
        let source = self
            .root_file_path(&request.target, &request.relative_path)
            .await?;
        let root = self.workspace_file_root(&request.target).await?;
        let dest_parent = vibe_platform::workspace_file_path(&root, &request.destination_dir)
            .map_err(platform_api_error)?;
        let name = match request.new_name {
            Some(explicit) => explicit,
            None => request
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_owned(),
        };
        vibe_platform::validate_workspace_entry_name(&name).map_err(platform_api_error)?;
        let _writing = FILE_WRITES.lock().await;
        let moved_name = name.clone();
        tokio::task::spawn_blocking(move || {
            vibe_platform::move_workspace_entry(&source, &dest_parent, &moved_name)
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(platform_api_error)?;
        let relative_path = if request.destination_dir.is_empty() {
            name
        } else {
            format!("{}/{name}", request.destination_dir.trim_end_matches('/'))
        };
        Ok(vibe_protocol::WorkspaceEntryChangeResult { relative_path })
    }

    /// ADR0461 (M12-T12): copy an entry to a folder below the same workspace root.
    async fn workspace_copy_entry(
        &self,
        request: vibe_protocol::WorkspaceCopyEntryRequest,
    ) -> Result<vibe_protocol::WorkspaceEntryChangeResult, ApiError> {
        let source = self
            .root_file_path(&request.target, &request.relative_path)
            .await?;
        let root = self.workspace_file_root(&request.target).await?;
        let dest_parent = vibe_platform::workspace_file_path(&root, &request.destination_dir)
            .map_err(platform_api_error)?;
        let name = match request.new_name {
            Some(explicit) => explicit,
            None => request
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_owned(),
        };
        vibe_platform::validate_workspace_entry_name(&name).map_err(platform_api_error)?;
        let _writing = FILE_WRITES.lock().await;
        let copied_name = name.clone();
        tokio::task::spawn_blocking(move || {
            vibe_platform::copy_workspace_entry(&source, &dest_parent, &copied_name)
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(platform_api_error)?;
        let relative_path = if request.destination_dir.is_empty() {
            name
        } else {
            format!("{}/{name}", request.destination_dir.trim_end_matches('/'))
        };
        Ok(vibe_protocol::WorkspaceEntryChangeResult { relative_path })
    }

    /// ADR0429: read-only content for the built-in viewer, workspace roots only.
    async fn workspace_read_file(
        &self,
        request: vibe_protocol::WorkspaceReadFileRequest,
    ) -> Result<vibe_protocol::WorkspaceFileChunk, ApiError> {
        // The root is re-verified for every chunk, not only the first.
        let path = self
            .viewable_file_path(&request.target, &request.relative_path)
            .await?;
        let key = serde_json::to_string(&(&request.target, &request.relative_path))
            .map_err(|_| internal_error())?;
        let cache = std::sync::Arc::clone(&self.file_reads);
        if let Some(snapshot_id) = request.snapshot_id {
            return cache.lock().map_err(|_| internal_error())?.next_chunk(
                &key,
                &snapshot_id,
                request.offset.unwrap_or(0),
                Instant::now(),
            );
        }
        if request.offset.is_some_and(|offset| offset != 0) {
            return Err(invalid_request("a later chunk requires its snapshot"));
        }
        let file = tokio::task::spawn_blocking(move || file_read::read_file(&path))
            .await
            .map_err(|_| internal_error())??;
        cache
            .lock()
            .map_err(|_| internal_error())?
            .first_chunk(key, file, Instant::now())
    }

    async fn workspace_open_file(&self, request: WorkspaceFileRequest) -> Result<(), ApiError> {
        let path = self.system_file_path(&request).await?;
        vibe_platform::open_workspace_file(&path)
            .await
            .map_err(platform_api_error)
    }

    async fn workspace_openable_path(
        &self,
        request: &WorkspaceFileRequest,
    ) -> Result<PathBuf, ApiError> {
        let path = self.system_file_path(request).await?;
        if !vibe_platform::workspace_file_openable(&path) {
            return Err(platform_api_error(
                vibe_platform::PlatformError::unavailable("regular file is unavailable"),
            ));
        }
        Ok(path)
    }

    async fn workspace_open_file_with(
        &self,
        request: WorkspaceFileRequest,
    ) -> Result<bool, ApiError> {
        let _choosing = FILE_APPLICATION_PICKER.try_lock().map_err(|_| {
            platform_api_error(vibe_platform::PlatformError::unavailable(
                "application selection is already active",
            ))
        })?;
        let initial_path = self.workspace_openable_path(&request).await?;
        let Some(opener) = vibe_platform::choose_workspace_file_opener()
            .await
            .map_err(platform_api_error)?
        else {
            return Ok(false);
        };
        let path = self.workspace_openable_path(&request).await?;
        if path != initial_path {
            return Err(ApiError::new(
                ErrorCode::StaleTarget,
                "project file root changed",
                false,
            ));
        }
        vibe_platform::open_workspace_file_with(&path, opener)
            .await
            .map_err(platform_api_error)
    }

    async fn workspace_reveal_file(&self, request: WorkspaceFileRequest) -> Result<(), ApiError> {
        let path = self.system_file_path(&request).await?;
        vibe_platform::reveal_workspace_file(&path)
            .await
            .map_err(platform_api_error)
    }
}

fn local_file_only() -> ApiError {
    invalid_request("a local file target can only be viewed or opened")
}

/// ADR0583: resolves one regular file directly inside `directory` (absolute or `~/`).
fn local_file_path(directory: &std::path::Path, name: &str) -> Result<PathBuf, ApiError> {
    if name.is_empty() || name.contains('/') {
        return Err(local_file_only());
    }
    let directory = directory
        .to_str()
        .ok_or_else(|| invalid_request("directory is not valid UTF-8"))?;
    let root = vibe_platform::resolve_terminal_path(directory, None).map_err(platform_api_error)?;
    let path = vibe_platform::workspace_file_path(&root, name).map_err(platform_api_error)?;
    if !vibe_platform::workspace_file_openable(&path) {
        return Err(platform_api_error(
            vibe_platform::PlatformError::unavailable("regular file is unavailable"),
        ));
    }
    Ok(path)
}

fn terminal_file_root(working_directory: &str) -> Result<PathBuf, ApiError> {
    let root = PathBuf::from(working_directory)
        .canonicalize()
        .map_err(|_| {
            platform_api_error(vibe_platform::PlatformError::unavailable(
                "terminal working directory is unavailable",
            ))
        })?;
    vibe_platform::workspace_file_path(&root, "").map_err(platform_api_error)
}

/// Normalize pagination inputs: omitted values use the defaults and `limit` is
/// clamped to a positive, bounded page size.
fn file_page(offset: Option<u32>, limit: Option<u32>) -> (u32, u32) {
    (
        offset.unwrap_or(0),
        limit
            .unwrap_or(WORKSPACE_FILES_DEFAULT_LIMIT)
            .clamp(1, WORKSPACE_FILES_MAX_LIMIT),
    )
}

#[cfg(test)]
fn read_files(
    root: &std::path::Path,
    relative: &str,
    offset: u32,
    limit: u32,
) -> Result<WorkspaceFiles, ApiError> {
    Ok(file_snapshot_page(
        &scan_files(root, relative, false)?,
        offset,
        limit,
        None,
    ))
}

/// Folders skipped by quick open, the same set the file tree can hide.
pub(super) const NOISE_DIRECTORIES: [&str; 7] = [
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".turbo",
];

/// ADR0449: breadth-first walk of a canonical root. Symbolic links (and other reparse points
/// reported as links) are never followed or listed; names that are not UTF-8 or contain
/// control characters are skipped. Stops at `max_files` files, `max_entries` entries or
/// `budget` time and reports that as `truncated`.
fn find_files(
    root: &std::path::Path,
    max_files: usize,
    max_entries: usize,
    budget: Duration,
) -> vibe_protocol::WorkspaceFoundFiles {
    let started = Instant::now();
    let mut files = Vec::new();
    let mut scanned = 0_usize;
    let mut queue = VecDeque::from([(root.to_path_buf(), String::new())]);
    while let Some((directory, relative)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut children = Vec::new();
        for entry in entries.flatten() {
            scanned += 1;
            if scanned > max_entries || started.elapsed() > budget {
                return vibe_protocol::WorkspaceFoundFiles {
                    files,
                    truncated: true,
                };
            }
            children.push(entry);
        }
        children.sort_by_key(std::fs::DirEntry::file_name);
        for entry in children {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if kind.is_symlink() || name.chars().any(char::is_control) {
                continue;
            }
            let child = if relative.is_empty() {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            if kind.is_dir() {
                if !NOISE_DIRECTORIES.contains(&name.as_str()) {
                    queue.push_back((entry.path(), child));
                }
            } else if kind.is_file() {
                if files.len() == max_files {
                    return vibe_protocol::WorkspaceFoundFiles {
                        files,
                        truncated: true,
                    };
                }
                files.push(child);
            }
        }
    }
    vibe_protocol::WorkspaceFoundFiles {
        files,
        truncated: false,
    }
}

/// ADR0448: `d|f:<modified nanoseconds>:<size>` for a path below the root, or `None`.
fn path_stamp(root: &std::path::Path, relative: &str) -> Option<String> {
    let path = vibe_platform::workspace_file_path(root, relative).ok()?;
    let metadata = std::fs::metadata(&path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let kind = if metadata.is_dir() { 'd' } else { 'f' };
    Some(format!("{kind}:{modified}:{}", metadata.len()))
}

fn scan_files(
    root: &std::path::Path,
    relative: &str,
    hide_noise: bool,
) -> Result<Vec<WorkspaceFile>, ApiError> {
    let directory =
        vibe_platform::workspace_file_path(root, relative).map_err(platform_api_error)?;
    let mut entries = Vec::new();
    let started = Instant::now();
    let mut bytes = 0;
    for (index, entry) in std::fs::read_dir(&directory)
        .map_err(|_| invalid_request("directory cannot be read"))?
        .enumerate()
    {
        check_file_scan_budget(index + 1, entries.len(), bytes, started.elapsed())?;
        let Ok(entry) = entry else {
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.chars().any(char::is_control) {
            continue;
        }
        let child = if relative.is_empty() {
            name.clone()
        } else {
            format!("{relative}/{name}")
        };
        let Ok(path) = vibe_platform::workspace_file_path(root, &child) else {
            continue;
        };
        let is_directory = path.is_dir();
        if hide_noise && is_directory && NOISE_DIRECTORIES.contains(&name.as_str()) {
            continue;
        }
        if !is_directory && !path.is_file() {
            continue;
        }
        bytes += name.len() + child.len();
        entries.push(WorkspaceFile {
            name,
            relative_path: child,
            directory: is_directory,
            openable: !is_directory,
        });
        check_file_scan_budget(index + 1, entries.len(), bytes, started.elapsed())?;
    }
    entries.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(entries)
}

fn check_file_scan_budget(
    scanned: usize,
    entries: usize,
    bytes: usize,
    elapsed: Duration,
) -> Result<(), ApiError> {
    if scanned > 20_000
        || entries > 10_000
        || bytes > 2 * 1024 * 1024
        || elapsed > Duration::from_secs(2)
    {
        return Err(invalid_request(
            "directory scan budget exceeded; use the system file manager",
        ));
    }
    Ok(())
}

fn file_snapshot_page(
    entries: &[WorkspaceFile],
    offset: u32,
    limit: u32,
    snapshot_id: Option<String>,
) -> WorkspaceFiles {
    let offset = offset as usize;
    let limit = limit as usize;
    let has_more = offset.saturating_add(limit) < entries.len();
    let page = entries.iter().skip(offset).take(limit).cloned().collect();
    WorkspaceFiles {
        entries: page,
        truncated: has_more,
        has_more,
        snapshot_id,
    }
}

struct FileSnapshot {
    key: String,
    root: PathBuf,
    relative: String,
    hide_noise: bool,
    id: String,
    created: Instant,
    entries: Vec<WorkspaceFile>,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct FileSnapshotCache {
    snapshots: VecDeque<FileSnapshot>,
}

impl FileSnapshotCache {
    fn read_at(
        &mut self,
        root: &std::path::Path,
        request: &WorkspaceFileRequest,
        now: Instant,
    ) -> Result<WorkspaceFiles, ApiError> {
        vibe_platform::workspace_file_path(root, &request.relative_path)
            .map_err(platform_api_error)?;
        let key = serde_json::to_string(&request.target).map_err(|_| internal_error())?;
        let hide_noise = request.hide_noise.unwrap_or(false);
        let (offset, limit) = file_page(request.offset, request.limit);
        self.snapshots.retain(|snapshot| {
            now.saturating_duration_since(snapshot.created) < Duration::from_secs(15)
        });
        let matches = |snapshot: &FileSnapshot| {
            snapshot.key == key
                && snapshot.root == root
                && snapshot.relative == request.relative_path
                && snapshot.hide_noise == hide_noise
        };
        if request.refresh.unwrap_or(false) {
            if request.snapshot_id.is_some() {
                return Err(invalid_request("refresh cannot reuse a directory snapshot"));
            }
            self.snapshots.retain(|snapshot| !matches(snapshot));
        }
        let existing = self.snapshots.iter().find(|snapshot| {
            matches(snapshot)
                && request
                    .snapshot_id
                    .as_ref()
                    .is_none_or(|id| id == &snapshot.id)
        });
        if let Some(snapshot) = existing {
            return Ok(file_snapshot_page(
                &snapshot.entries,
                offset,
                limit,
                Some(snapshot.id.clone()),
            ));
        }
        if request.snapshot_id.is_some() {
            return Err(invalid_request(
                "directory snapshot expired or changed; refresh before continuing",
            ));
        }
        let entries = scan_files(root, &request.relative_path, hide_noise)?;
        let bytes = entries
            .iter()
            .map(|entry| entry.name.len() + entry.relative_path.len())
            .sum::<usize>();
        while self.snapshots.len() >= 16
            || self
                .snapshots
                .iter()
                .map(|snapshot| snapshot.bytes)
                .sum::<usize>()
                + bytes
                > 8 * 1024 * 1024
        {
            self.snapshots.pop_front();
        }
        let id = uuid::Uuid::new_v4().to_string();
        let page = file_snapshot_page(&entries, offset, limit, Some(id.clone()));
        self.snapshots.push_back(FileSnapshot {
            key,
            root: root.to_path_buf(),
            relative: request.relative_path.clone(),
            hide_noise,
            id,
            created: now,
            entries,
            bytes,
        });
        Ok(page)
    }
}

mod file_read;
pub(super) use file_read::FileReadCache;
pub(crate) use file_read::{locate_remote_file, read_remote_file, read_remote_media};
mod scratch;
mod text_search;

#[cfg(test)]
mod tests;
