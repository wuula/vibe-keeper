//! Recent-directory authority and idempotent phone launches into built-in terminals.
use super::{
    ApiError, Hello, Path, ReceiptRepository, ReceiptState, Request, Response, ServiceState,
    StorageError, Value, decode_params, internal_error, invalid_request, require_business_client,
    require_empty_params, serialize_result, storage_api_error, success,
};
use vibe_protocol::{
    ConversationLaunchError as LaunchError, ConversationLaunchRequest,
    ConversationLaunchState as LaunchState, ConversationLaunchStatus,
    ConversationOpenTerminalRequest, LaunchToolAvailability, LaunchWorkspaceRoot,
    ProjectAvailability, ProjectDirectory, ProjectListResult, RecentDirectoryForgetRequest,
    SCRATCH_ROOT_ID, ToolKind,
};
use vibe_storage::{ProjectRepository, WorkspaceRootRepository};

pub(super) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_business_client(peer, "manage projects and launch sessions") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "project.list" => match require_empty_params(request) {
            Ok(()) => state.list_projects(None).and_then(serialize_result),
            Err(error) => Err(error),
        },
        "session.directory_forget" => {
            match decode_params::<RecentDirectoryForgetRequest>(request) {
                Ok(params) => state
                    .forget_directory(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        _ => Err(invalid_request("unknown project method")),
    };
    match result {
        Ok(value) => success(request, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

/// ADR0387: a launch-only tool home is used as-is when the value passed in its environment
/// variable is an absolute canonical directory, or does not exist yet (the tool creates it).
/// ADR0388: Antigravity CLI exports nothing, so its recorded home is informational only.
fn launch_only_home(tool: ToolKind, home: &Path) -> Result<std::path::PathBuf, ()> {
    if tool.native_integration() || !home.is_absolute() {
        return Err(());
    }
    let Some((_, value)) = tool.home_environment(home) else {
        return Ok(home.to_path_buf());
    };
    match std::fs::symlink_metadata(&value) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(home.to_path_buf()),
        Ok(_)
            if value.canonicalize().ok().as_deref() == Some(value.as_path()) && value.is_dir() =>
        {
            Ok(home.to_path_buf())
        }
        _ => Err(()),
    }
}

/// The adapter-verified home for Codex/Claude, or the checked home of a launch-only tool.
fn verified_tool_home(
    tool: ToolKind,
    executable: &Path,
    home: &Path,
) -> Result<std::path::PathBuf, ()> {
    match tool {
        ToolKind::Codex => vibe_integrations::CodexAdapter::new(executable, home)
            .map(|adapter| adapter.home().to_path_buf())
            .map_err(|_| ()),
        ToolKind::Claude => vibe_integrations::ClaudeAdapter::new(executable, home)
            .map(|adapter| adapter.home().to_path_buf())
            .map_err(|_| ()),
        ToolKind::Antigravity | ToolKind::Pi => launch_only_home(tool, home),
    }
}

pub(super) fn owner_prefix(owner: Option<uuid::Uuid>) -> String {
    owner.map_or_else(
        || "local:project:".into(),
        |id| format!("device:{id}:project:"),
    )
}

fn valid_directory(path: &Path) -> bool {
    path.is_dir() && path.canonicalize().is_ok_and(|current| current == path)
}

pub(super) fn local_launch_directory(path: &Path) -> Result<std::path::PathBuf, LaunchError> {
    if !path.is_absolute()
        || path
            .to_str()
            .is_none_or(|text| text.len() > 32768 || text.chars().any(char::is_control))
    {
        return Err(LaunchError::ProjectUnavailable);
    }
    path.canonicalize()
        .ok()
        .filter(|path| {
            valid_directory(path)
                && path
                    .to_str()
                    .is_some_and(|text| text.len() <= 32768 && !text.chars().any(char::is_control))
        })
        .ok_or(LaunchError::ProjectUnavailable)
}

impl ServiceState {
    pub(super) fn check_launch_owner(&self, owner: Option<uuid::Uuid>) -> Result<(), ApiError> {
        if let Some(device) = owner {
            self.check_interaction_device(device)?;
        }
        Ok(())
    }

    pub(super) fn list_projects(
        &self,
        owner: Option<uuid::Uuid>,
    ) -> Result<ProjectListResult, ApiError> {
        self.check_launch_owner(owner)?;
        // ADR0567: a tool installed since the last look is selectable without a restart.
        self.detect_installed_tools();
        let (catalog, workspace_roots) = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let catalog = ProjectRepository::recent(&database)
                .get()
                .map_err(storage_api_error)?;
            // ADR0550: expose only user-added workspace roots (never the built-in scratch root).
            let roots = WorkspaceRootRepository::new(&database)
                .list()
                .map_err(storage_api_error)?;
            (catalog, roots)
        };
        let model_configs = self.list_model_configs()?;
        Ok(ProjectListResult {
            recent_only: true,
            model_configs: model_configs.configs,
            revision: catalog.revision,
            projects: catalog
                .projects
                .into_iter()
                .map(|project| ProjectAvailability {
                    available: valid_directory(&project.path),
                    project,
                })
                .collect(),
            workspace_roots: workspace_roots
                .roots
                .into_iter()
                .filter(|root| root.id != SCRATCH_ROOT_ID)
                .map(|root| LaunchWorkspaceRoot {
                    available: valid_directory(&root.path),
                    name: root
                        .path
                        .file_name()
                        .unwrap_or(root.path.as_os_str())
                        .to_string_lossy()
                        .into_owned(),
                    root_id: root.id,
                    path: root.path,
                })
                .collect(),
            tools: ToolKind::ALL
                .into_iter()
                .map(|tool| {
                    let available = self.tool_runtime(tool).is_some_and(|runtime| {
                        vibe_platform::launch_executable_available(&runtime.executable)
                    });
                    LaunchToolAvailability {
                        tool,
                        available,
                        install_command: (!available && owner.is_none())
                            .then(|| vibe_platform::tool_install_command(tool).to_owned()),
                    }
                })
                .collect(),
        })
    }

    pub(super) fn remember_directory(&self, directory: &Path) -> Result<(), ApiError> {
        if !valid_directory(directory) {
            return Err(invalid_request("recent directory unavailable"));
        }
        let database = self.database.lock().map_err(|_| internal_error())?;
        let repository = ProjectRepository::recent(&database);
        let mut catalog = repository.get().map_err(storage_api_error)?;
        let project = catalog
            .projects
            .iter()
            .find(|row| row.path == directory)
            .cloned()
            .unwrap_or_else(|| ProjectDirectory {
                project_id: uuid::Uuid::new_v4(),
                name: directory
                    .file_name()
                    .unwrap_or(directory.as_os_str())
                    .to_string_lossy()
                    .into_owned(),
                path: directory.into(),
            });
        catalog.projects.retain(|row| row.path != directory);
        catalog.projects.insert(0, project);
        catalog.projects.truncate(20);
        repository
            .save(catalog.revision, catalog)
            .map_err(storage_api_error)?;
        Ok(())
    }

    async fn forget_directory(
        &self,
        request: RecentDirectoryForgetRequest,
    ) -> Result<ProjectListResult, ApiError> {
        let _gate = self.project_operations.lock().await;
        {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let repository = ProjectRepository::recent(&database);
            let mut catalog = repository.get().map_err(storage_api_error)?;
            let previous = catalog.projects.len();
            catalog.projects.retain(|row| row.path != request.directory);
            if catalog.projects.len() != previous {
                repository
                    .save(catalog.revision, catalog)
                    .map_err(storage_api_error)?;
            }
        }
        self.list_projects(None)
    }

    /// Phone "new terminal with the same configuration": a built-in plain shell in the
    /// session directory with that session's tool home (ADR0531/ADR0532).
    pub(super) async fn open_directory_terminal(
        &self,
        request: ConversationOpenTerminalRequest,
        owner: uuid::Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        self.check_launch_owner(Some(owner))?;
        let state = self.self_weak.upgrade().ok_or_else(internal_error)?;
        tokio::spawn(async move { state.open_directory_terminal_inner(request, owner).await })
            .await
            .map_err(|_| ApiError::outcome_unknown("terminal launch task was interrupted"))?
    }

    async fn open_directory_terminal_inner(
        &self,
        request: ConversationOpenTerminalRequest,
        owner: uuid::Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        let _gate = self.project_operations.lock().await;
        self.check_launch_owner(Some(owner))?;
        let target = format!("{}{}", owner_prefix(Some(owner)), request.session_id);
        if self
            .begin_or_replay(
                "conversation.open_terminal",
                &target,
                None,
                request.operation_id,
                &request,
            )?
            .is_some()
        {
            return self.launch_status(request.operation_id, owner);
        }
        let terminal = self
            .active_terminal_target(request.session_id.clone())
            .await
            .ok()
            .filter(|target| {
                target.directory == request.expected_directory && target.directory.is_absolute()
            })
            // Native Windows paths need not already use Rust's canonical extended-path form.
            // Resolve only the Service-owned native path, then recheck that exact target.
            .and_then(|mut target| {
                target.directory = target.directory.canonicalize().ok()?;
                Some(target)
            })
            .filter(|target| {
                valid_directory(&target.directory)
                    && target
                        .directory
                        .to_str()
                        .is_some_and(|text| !text.chars().any(char::is_control))
            });
        if let Err(error) = self.check_launch_owner(Some(owner)) {
            self.resolve_failed(request.operation_id, "permission_denied")?;
            return Err(error);
        }
        // A phone may only open directories in the computer's recent list or user-added workspace roots.
        let terminal = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let catalog = ProjectRepository::recent(&database)
                .get()
                .map_err(storage_api_error)?;
            let roots = WorkspaceRootRepository::new(&database)
                .list()
                .map_err(storage_api_error)?;
            terminal.filter(|target| {
                catalog
                    .projects
                    .iter()
                    .any(|row| row.path == target.directory)
                    || roots
                        .roots
                        .iter()
                        .any(|root| root.id != SCRATCH_ROOT_ID && root.path == target.directory)
            })
        };
        let outcome = match terminal {
            Some(target) => self
                .open_owned_directory_shell(target, request.session_id.clone())
                .await
                .map(|terminal_id| (terminal_id, None)),
            None => Err(LaunchError::ProjectUnavailable),
        };
        let result = self.record_launch_outcome(request.operation_id, outcome)?;
        self.check_launch_owner(Some(owner))?;
        Ok(result)
    }

    /// Phone "new session": a built-in terminal on the computer (ADR0530/ADR0532).
    pub(super) async fn launch_conversation(
        &self,
        request: ConversationLaunchRequest,
        owner: uuid::Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        self.check_launch_owner(Some(owner))?;
        let state = self.self_weak.upgrade().ok_or_else(internal_error)?;
        // The Service owns the side effect even when the requesting HTTP client disconnects.
        tokio::spawn(async move { state.launch_conversation_inner(request, owner).await })
            .await
            .map_err(|_| ApiError::outcome_unknown("terminal launch task was interrupted"))?
    }

    async fn launch_conversation_inner(
        &self,
        request: ConversationLaunchRequest,
        owner: uuid::Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        self.check_launch_owner(Some(owner))?;
        let _gate = self.project_operations.lock().await;
        self.check_launch_owner(Some(owner))?;
        if request.directory.is_some() || request.config_source.is_some() {
            return Err(invalid_request(
                "remote launches require a workspace root or recent directory and configuration selection",
            ));
        }
        let target = match (request.project_id, request.workspace_root_id) {
            (Some(project_id), None) => format!("{}{project_id}", owner_prefix(Some(owner))),
            (None, Some(root_id)) => {
                format!("{}workspace-root:{root_id}", owner_prefix(Some(owner)))
            }
            _ => {
                return Err(invalid_request(
                    "remote launches require exactly one project_id or workspace_root_id",
                ));
            }
        };
        if self
            .begin_or_replay(
                "conversation.launch",
                &target,
                None,
                request.operation_id,
                &request,
            )?
            .is_some()
        {
            return self.launch_status(request.operation_id, owner);
        }
        let outcome = match self.project_launch_plan(&request).await {
            Ok(plan) => {
                if let Err(error) = self.check_launch_owner(Some(owner)) {
                    self.resolve_failed(request.operation_id, "permission_denied")?;
                    return Err(error);
                }
                self.open_owned_ai_terminal(plan).await
            }
            Err(error) => Err(error),
        };
        let result = self.record_launch_outcome(request.operation_id, outcome)?;
        self.check_launch_owner(Some(owner))?;
        Ok(result)
    }

    /// Resolves the device-scoped receipt; unknown stays query-only and is never retried.
    pub(super) fn record_launch_outcome(
        &self,
        operation_id: vibe_protocol::OperationId,
        outcome: Result<
            (
                vibe_protocol::TerminalId,
                Option<vibe_protocol::ToolSessionId>,
            ),
            LaunchError,
        >,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        let (state, error, terminal_id, session_id) = match outcome {
            Ok((terminal_id, session_id)) => {
                (LaunchState::Opened, None, Some(terminal_id), session_id)
            }
            Err(LaunchError::OutcomeUnknown) => (
                LaunchState::OutcomeUnknown,
                Some(LaunchError::OutcomeUnknown),
                None,
                None,
            ),
            Err(error) => (LaunchState::Failed, Some(error), None, None),
        };
        let result = ConversationLaunchStatus {
            operation_id,
            state,
            error,
            terminal_id,
            session_id,
        };
        match result.state {
            LaunchState::Opened => self.resolve_succeeded(operation_id, &result)?,
            LaunchState::OutcomeUnknown => self.resolve_unknown(operation_id)?,
            _ => {
                let code = serde_json::to_value(result.error).map_err(|_| internal_error())?;
                self.resolve_failed(operation_id, code.as_str().ok_or_else(internal_error)?)?;
            }
        }
        Ok(result)
    }

    fn project_launch_directory(
        &self,
        request: &ConversationLaunchRequest,
    ) -> Result<std::path::PathBuf, LaunchError> {
        let directory = match (
            &request.directory,
            request.project_id,
            request.workspace_root_id,
        ) {
            (Some(path), None, None) => {
                if !path.is_absolute()
                    || path
                        .to_str()
                        .is_none_or(|text| text.len() > 32768 || text.chars().any(char::is_control))
                {
                    return Err(LaunchError::ProjectUnavailable);
                }
                path.canonicalize()
                    .ok()
                    .filter(|path| valid_directory(path))
                    .ok_or(LaunchError::ProjectUnavailable)?
            }
            (None, Some(project_id), None) => {
                let database = self
                    .database
                    .lock()
                    .map_err(|_| LaunchError::LaunchFailed)?;
                ProjectRepository::recent(&database)
                    .get()
                    .map_err(|_| LaunchError::LaunchFailed)?
                    .projects
                    .into_iter()
                    .find(|project| project.project_id == project_id)
                    .filter(|project| valid_directory(&project.path))
                    .ok_or(LaunchError::ProjectUnavailable)?
                    .path
            }
            (None, None, Some(root_id)) => {
                if root_id == SCRATCH_ROOT_ID {
                    return Err(LaunchError::ProjectUnavailable);
                }
                let database = self
                    .database
                    .lock()
                    .map_err(|_| LaunchError::LaunchFailed)?;
                WorkspaceRootRepository::new(&database)
                    .get(root_id)
                    .map_err(|_| LaunchError::LaunchFailed)?
                    .filter(|root| root.id != SCRATCH_ROOT_ID && valid_directory(&root.path))
                    .ok_or(LaunchError::ProjectUnavailable)?
                    .path
            }
            _ => return Err(LaunchError::ProjectUnavailable),
        };
        Ok(directory)
    }

    pub(super) async fn project_launch_plan(
        &self,
        request: &ConversationLaunchRequest,
    ) -> Result<vibe_platform::NativeSessionLaunch, LaunchError> {
        let directory = self.project_launch_directory(request)?;
        if request.config_source.is_some() && request.model_config.is_some() {
            return Err(LaunchError::ModelConfigUnavailable);
        }
        let runtime = self
            .tool_runtime(request.tool)
            .filter(|runtime| vibe_platform::launch_executable_available(&runtime.executable))
            .ok_or(LaunchError::ToolUnavailable)?;
        // ADR0395: a saved pi configuration adds launch arguments, never a private home.
        let mut model_arguments = Vec::new();
        // ADR0404: a saved agy configuration starts through its private launcher script.
        let mut executable = runtime.executable.clone();
        // Use the same home validation/identity as native discovery and terminal.launch.
        let home = if let Some(source) = &request.config_source {
            let (_, home) = self
                .workspace_target(source)
                .await
                .map_err(|_| LaunchError::ModelConfigUnavailable)?;
            let (tool, home) = home
                .filter(|(tool, _)| *tool == request.tool)
                .ok_or(LaunchError::ModelConfigUnavailable)?;
            verified_tool_home(tool, &runtime.executable, &home)
                .map_err(|()| LaunchError::ModelConfigUnavailable)?
        } else if let Some(selection) = &request.model_config {
            let record = self
                .model_config_record(selection.config_id)
                .map_err(|_| LaunchError::ModelConfigUnavailable)?;
            if record.summary.tool != request.tool {
                return Err(LaunchError::ModelConfigUnavailable);
            }
            if record.summary.revision != selection.revision {
                return Err(LaunchError::ModelConfigChanged);
            }
            let config = self
                .model_config_files
                .read(record.content_id)
                .map_err(|_| LaunchError::ModelConfigUnavailable)?;
            vibe_integrations::preview_model_config(&vibe_protocol::ModelConfigPreviewRequest {
                tool: request.tool,
                config: config.clone(),
                simple: None,
            })
            .map_err(|_| LaunchError::ModelConfigUnavailable)?;
            if request.tool == ToolKind::Pi {
                model_arguments = self
                    .pi_model_config_arguments(selection.config_id, &config)
                    .await
                    .ok_or(LaunchError::ModelConfigUnavailable)?;
                verified_tool_home(request.tool, &runtime.executable, &runtime.home)
                    .map_err(|()| LaunchError::ToolUnavailable)?
            } else if request.tool == ToolKind::Antigravity {
                executable = self
                    .agy_model_config_launcher(selection.config_id, &config, &runtime.executable)
                    .await
                    .ok_or(LaunchError::ModelConfigUnavailable)?;
                verified_tool_home(request.tool, &runtime.executable, &runtime.home)
                    .map_err(|()| LaunchError::ToolUnavailable)?
            } else {
                let home = if request.tool == ToolKind::Claude {
                    self.materialize_claude_launch_home(
                        request.operation_id,
                        selection.config_id,
                        &config,
                        &directory,
                    )
                    .await?
                } else {
                    self.materialize_codex_launch_home(
                        request.operation_id,
                        selection.config_id,
                        &config,
                        &directory,
                    )
                    .await?
                };
                if request.tool == ToolKind::Claude {
                    self.prepare_claude_launch_home(&home).await;
                }
                self.remember_model_config_launch(&home, record.summary)
                    .await
                    .map_err(|_| LaunchError::ModelConfigUnavailable)?;
                home
            }
        } else {
            verified_tool_home(request.tool, &runtime.executable, &runtime.home)
                .map_err(|()| LaunchError::ToolUnavailable)?
        };
        let mut launch = vibe_platform::NativeSessionLaunch {
            arguments: model_arguments,
            tool: request.tool,
            executable,
            home,
            directory,
        };
        // Vibe-started Claude carries its own Hooks, independent of ~/.claude (ADR0381).
        self.inject_claude_launch_hooks(&mut launch).await;
        // Vibe-started pi reports its lifecycle through a per-launch extension (ADR0389).
        self.inject_pi_launch_extension(&mut launch).await;
        // Vibe-started agy loads a private Hook directory when it sorts safely (ADR0401).
        self.inject_agy_launch_hooks(&mut launch).await;
        Ok(launch)
    }

    pub(super) fn launch_status(
        &self,
        operation_id: vibe_protocol::OperationId,
        owner: uuid::Uuid,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        self.check_launch_owner(Some(owner))?;
        let database = self.database.lock().map_err(|_| internal_error())?;
        let receipt = match ReceiptRepository::new(&database).get(operation_id) {
            Ok(receipt)
                if matches!(
                    receipt.method.as_str(),
                    "conversation.launch"
                        | "conversation.open_terminal"
                        | super::conversation_switch::SWITCH_METHOD
                        | super::past_sessions::RESUME_METHOD
                        | super::branching::BRANCH_METHOD
                ) && receipt.target_id.starts_with(&owner_prefix(Some(owner))) =>
            {
                Some(receipt)
            }
            Ok(_) | Err(StorageError::NotFound) => None,
            Err(error) => return Err(storage_api_error(error)),
        };
        let mut result = ConversationLaunchStatus {
            operation_id,
            state: LaunchState::NotFound,
            error: None,
            terminal_id: None,
            session_id: None,
        };
        if let Some(receipt) = receipt {
            match receipt.state {
                ReceiptState::Succeeded => {
                    result = serde_json::from_value(receipt.result.ok_or_else(internal_error)?)
                        .map_err(|_| internal_error())?;
                }
                ReceiptState::Failed => {
                    result.state = LaunchState::Failed;
                    result.error = receipt
                        .error_code
                        .and_then(|code| serde_json::from_value(Value::String(code)).ok())
                        .or(Some(LaunchError::LaunchFailed));
                }
                ReceiptState::Pending
                    if receipt.created_at_ms
                        >= i64::try_from(self.started_at_ms).unwrap_or(i64::MAX) =>
                {
                    result.state = LaunchState::Pending;
                }
                ReceiptState::Pending | ReceiptState::OutcomeUnknown => {
                    result.state = LaunchState::OutcomeUnknown;
                    result.error = Some(LaunchError::OutcomeUnknown);
                }
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
