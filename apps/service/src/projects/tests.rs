use super::*;
use crate::{ErrorCode, LocalEndpoint, ServiceConfig, ServiceServer, ToolRuntimeConfig, json};
use std::path::PathBuf;
use std::sync::Arc;
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
use vibe_platform::NativeSessionLaunch;
use vibe_platform::testing::FakePlatform;
use vibe_protocol::{Revision, ShellLaunchRequest};

// ADR0532: launches go to built-in terminals only. Tests have no Host binary, so a launch that
// reaches the Host is `outcome_unknown`; `recorded_spawns` shows the exact plan it would run.
async fn fixture() -> (tempfile::TempDir, ServiceConfig, ServiceServer) {
    fixture_configured(|_, _| {}).await
}

async fn fixture_configured(
    edit: impl FnOnce(&mut ServiceConfig, &std::path::Path),
) -> (tempfile::TempDir, ServiceConfig, ServiceServer) {
    let directory = tempfile::tempdir().unwrap();
    let platform = Arc::new(FakePlatform::new());
    let mut config = ServiceConfig::isolated(
        directory.path().join("state"),
        LocalEndpoint::parse("test-project-launch").unwrap(),
    );
    let executable = directory.path().join("fake-tool.exe");
    std::fs::write(&executable, "fake tool never executed").unwrap();
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let runtime = ToolRuntimeConfig {
        executable,
        home: directory.path().join("tool-home"),
    };
    config.codex = Some(runtime.clone());
    config.claude = Some(runtime);
    edit(&mut config, directory.path());
    let server = ServiceServer::bind_with_platforms(platform.clone(), &config, platform)
        .await
        .unwrap();
    (directory, config, server)
}

#[test]
fn plain_shell_contract_rejects_tool_configuration_commands_and_invalid_directory_shapes() {
    let temporary = tempfile::tempdir().unwrap();
    assert_eq!(
        local_launch_directory(temporary.path()).unwrap(),
        temporary.path().canonicalize().unwrap()
    );
    assert!(local_launch_directory(Path::new("relative")).is_err());
    assert!(local_launch_directory(&temporary.path().join("missing")).is_err());
    assert!(local_launch_directory(Path::new(&format!("/{}", "x".repeat(32768)))).is_err());
    for field in ["tool", "model_config", "config_source", "command", "env"] {
        let mut request = json!({"operation_id": vibe_protocol::OperationId::new(), "directory": temporary.path()});
        request[field] = json!("untrusted");
        assert!(serde_json::from_value::<ShellLaunchRequest>(request).is_err());
    }
}

fn add(state: &ServiceState, path: &Path) -> uuid::Uuid {
    state
        .remember_directory(&path.canonicalize().unwrap())
        .unwrap();
    state.list_projects(None).unwrap().projects[0]
        .project
        .project_id
}

fn request(project_id: uuid::Uuid, tool: ToolKind) -> ConversationLaunchRequest {
    ConversationLaunchRequest {
        operation_id: vibe_protocol::OperationId::new(),
        project_id: Some(project_id),
        workspace_root_id: None,
        directory: None,
        tool,
        model_config: None,
        config_source: None,
    }
}

fn pair(state: &ServiceState, salt: u8) -> uuid::Uuid {
    let id = uuid::Uuid::new_v4();
    let database = state.database.lock().unwrap();
    vibe_storage::DeviceRepository::new(&database)
        .pair(&vibe_storage::NewPairedDevice {
            device_id: id,
            display_name: "test phone".into(),
            credential_digest: vibe_storage::CredentialDigest::new([salt; 32]),
            paired_at_ms: 1,
            expires_at_ms: None,
        })
        .unwrap();
    id
}

#[tokio::test]
async fn phone_launch_opens_a_built_in_terminal_and_reports_capacity_before_side_effects() {
    // ADR0530: a phone launch never opens a system terminal window, even when one is
    // unavailable, and a full built-in terminal set is a definite, replayable refusal.
    let (directory, _, server) = fixture().await;
    let state = &server.state;
    let project_id = add(state, directory.path());
    let owner = pair(state, 81);
    for _ in 0..crate::workspace::SHELL_FIRST_TERMINAL_LIMIT {
        let id = vibe_protocol::TerminalId::new();
        let generation = vibe_protocol::HostGeneration::new();
        let database = state.database.lock().unwrap();
        let terminals = vibe_storage::TerminalRepository::new(&database);
        let created = terminals
            .create_with_host(&vibe_storage::NewTerminal {
                terminal_id: id,
                host_generation: generation,
                backend: vibe_storage::TerminalBackend::ManagedHost,
                endpoint: format!("test-host-{id}"),
                process_id: None,
                process_started_at: None,
                display_name: "Shell".into(),
                working_directory: directory.path().to_string_lossy().into_owned(),
                command: "sh".into(),
            })
            .unwrap();
        terminals
            .update_state(id, created.revision, vibe_storage::TerminalState::Running)
            .unwrap();
        vibe_storage::WorkspaceRepository::new(&database)
            .save(&vibe_storage::WorkspaceTerminalRecord {
                // A separately owned engine keeps its slot without a Host liveness probe.
                integration: vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
                    runtime_generation: uuid::Uuid::new_v4(),
                    capabilities: vibe_protocol::PostPromptCapabilities::default(),
                    recent: None,
                    origins: vec![],
                },
                terminal_id: id,
                host_generation: generation,
                tool: Some(ToolKind::Codex),
                tool_home: Some((ToolKind::Codex, directory.path().canonicalize().unwrap())),
                context_session_id: None,
                child_process_id: None,
                child_process_started_at: None,
                linked_session_id: None,
                shell_first: true,
                active_session_id: None,
                associated_session_ids: Vec::new(),
            })
            .unwrap();
    }
    let full = request(project_id, ToolKind::Claude);
    let result = state
        .launch_conversation(full.clone(), owner)
        .await
        .unwrap();
    assert_eq!(result.state, LaunchState::Failed);
    assert_eq!(result.error, Some(LaunchError::CapacityExceeded));
    assert_eq!(
        state.launch_status(full.operation_id, owner).unwrap(),
        result
    );
    assert_eq!(
        state.launch_conversation(full, owner).await.unwrap(),
        result
    );
    assert!(state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn recent_history_is_bounded_stable_and_forgetting_revokes_only_future_remote_launches() {
    let (directory, _, server) = fixture().await;
    let owner = pair(&server.state, 90);
    let mut first = None;
    for index in 0..21 {
        let path = directory.path().join(format!("recent-{index}"));
        std::fs::create_dir(&path).unwrap();
        let id = add(&server.state, &path);
        first.get_or_insert(id);
    }
    let catalog = server.state.list_projects(Some(owner)).unwrap();
    assert!(catalog.recent_only);
    assert_eq!(catalog.projects.len(), 20);
    assert_eq!(
        catalog.projects[0].project.path.file_name().unwrap(),
        "recent-20"
    );
    assert_eq!(
        server
            .state
            .launch_conversation(request(first.unwrap(), ToolKind::Codex), owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ProjectUnavailable)
    );
    let last = catalog.projects[19].project.clone();
    server
        .state
        .launch_conversation(request(last.project_id, ToolKind::Codex), owner)
        .await
        .unwrap();
    // A phone launch never reorders the computer's recent directories.
    assert_eq!(
        server.state.list_projects(None).unwrap().projects[0],
        catalog.projects[0]
    );
    server
        .state
        .forget_directory(RecentDirectoryForgetRequest {
            directory: last.path.clone(),
        })
        .await
        .unwrap();
    assert!(last.path.is_dir());
    assert_eq!(
        server
            .state
            .launch_conversation(request(last.project_id, ToolKind::Codex), owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ProjectUnavailable)
    );
    let spawns = server.state.recorded_spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].working_directory, last.path);
}

#[tokio::test]
async fn legacy_catalog_never_authorizes_remote_paths() {
    let (directory, _, server) = fixture().await;
    let legacy_id = uuid::Uuid::new_v4();
    {
        let database = server.state.database.lock().unwrap();
        ProjectRepository::new(&database)
            .save(
                Revision::INITIAL,
                vibe_protocol::ProjectCatalog {
                    revision: Revision::INITIAL,
                    projects: vec![ProjectDirectory {
                        project_id: legacy_id,
                        name: "legacy".into(),
                        path: directory.path().canonicalize().unwrap(),
                    }],
                },
            )
            .unwrap();
    }
    let owner = pair(&server.state, 91);
    assert!(
        server
            .state
            .list_projects(Some(owner))
            .unwrap()
            .projects
            .is_empty()
    );
    assert_eq!(
        server
            .state
            .launch_conversation(request(legacy_id, ToolKind::Codex), owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ProjectUnavailable)
    );
    assert!(server.state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn phone_launch_is_idempotent_and_accepts_only_a_recent_project_and_tool() {
    let (directory, config, server) = fixture().await;
    let selected = directory.path().join("任意 directory ' ; $");
    std::fs::create_dir(&selected).unwrap();
    let project_id = add(&server.state, &selected);
    let owner = pair(&server.state, 79);
    let launch = request(project_id, ToolKind::Codex);
    // This fixture has no Host binary, so the attempted Host is unknown and never retried.
    let result = server
        .state
        .launch_conversation(launch.clone(), owner)
        .await
        .unwrap();
    assert_eq!(result.error, Some(LaunchError::OutcomeUnknown));
    assert_eq!(
        server
            .state
            .launch_conversation(launch, owner)
            .await
            .unwrap(),
        result
    );
    let spawns = server.state.recorded_spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(
        spawns[0].working_directory,
        selected.canonicalize().unwrap()
    );
    assert_eq!(
        spawns[0].tool_home,
        Some((
            ToolKind::Codex,
            config.codex.as_ref().unwrap().home.canonicalize().unwrap()
        ))
    );
    assert!(!spawns[0].shell_only);
    let owner = pair(&server.state, 80);
    for extra in [
        json!({ "directory": selected }),
        json!({ "config_source": { "kind": "terminal", "terminal_id": vibe_protocol::TerminalId::new(), "host_generation": vibe_protocol::HostGeneration::new() } }),
    ] {
        let mut payload = json!({ "operation_id": vibe_protocol::OperationId::new(), "project_id": project_id, "tool": "codex" });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let request = serde_json::from_value(payload).unwrap();
        assert!(
            server
                .state
                .launch_conversation(request, owner)
                .await
                .is_err()
        );
    }
    assert_eq!(server.state.recorded_spawns().len(), 1);
}

#[tokio::test]
async fn local_directory_plan_rejects_ambiguous_relative_missing_and_file_paths() {
    // The desktop's built-in `workspace.launch` plans directories through the same code.
    let (directory, _, server) = fixture().await;
    let project_id = add(&server.state, directory.path());
    let base = request(project_id, ToolKind::Codex);
    for path in [
        None,
        Some(PathBuf::from("relative")),
        Some(directory.path().join("missing")),
        Some(directory.path().join("fake-tool.exe")),
        Some(PathBuf::from("/bad\npath")),
    ] {
        let mut invalid = base.clone();
        invalid.project_id = None;
        invalid.directory = path;
        assert_eq!(
            server
                .state
                .project_launch_plan(&invalid)
                .await
                .unwrap_err(),
            LaunchError::ProjectUnavailable
        );
    }
    let mut ambiguous = base;
    ambiguous.directory = Some(directory.path().into());
    assert_eq!(
        server
            .state
            .project_launch_plan(&ambiguous)
            .await
            .unwrap_err(),
        LaunchError::ProjectUnavailable
    );
}

#[tokio::test]
async fn source_configuration_is_revalidated_and_independent_of_the_new_directory() {
    // Planned by the desktop's built-in `workspace.launch`; phones cannot send a source.
    let (directory, config, server) = fixture().await;
    let source_directory = directory.path().canonicalize().unwrap();
    let (_lock, source, record) = directory_session(&config, &source_directory);
    let selected = source_directory.join("new project");
    std::fs::create_dir(&selected).unwrap();
    let mut launch: ConversationLaunchRequest = serde_json::from_value(json!({
        "operation_id": vibe_protocol::OperationId::new(), "directory": selected,
        "tool": "codex", "config_source": { "kind": "session", "session_id": source.session_id, "expected_directory": source_directory }
    })).unwrap();
    let plan = server.state.project_launch_plan(&launch).await.unwrap();
    assert_eq!(plan.directory, selected);
    assert_eq!(
        plan.home,
        config.codex.as_ref().unwrap().home.canonicalize().unwrap()
    );
    let original_record = std::fs::read(&record).unwrap();
    launch.tool = ToolKind::Claude;
    assert_eq!(
        server.state.project_launch_plan(&launch).await.unwrap_err(),
        LaunchError::ModelConfigUnavailable
    );
    launch.tool = ToolKind::Codex;
    launch.model_config = Some(vibe_protocol::ModelConfigSelection {
        config_id: uuid::Uuid::new_v4(),
        revision: Revision::INITIAL,
    });
    assert_eq!(
        server.state.project_launch_plan(&launch).await.unwrap_err(),
        LaunchError::ModelConfigUnavailable
    );
    launch.model_config = None;
    launch.config_source = Some(vibe_protocol::WorkspaceTarget::Session {
        session_id: source.session_id.clone(),
        expected_directory: selected,
    });
    assert_eq!(
        server.state.project_launch_plan(&launch).await.unwrap_err(),
        LaunchError::ModelConfigUnavailable
    );
    assert_eq!(std::fs::read(&record).unwrap(), original_record);
    std::fs::remove_file(record).unwrap();
    launch.config_source = Some(vibe_protocol::WorkspaceTarget::Session {
        session_id: source.session_id,
        expected_directory: source_directory,
    });
    assert_eq!(
        server.state.project_launch_plan(&launch).await.unwrap_err(),
        LaunchError::ModelConfigUnavailable
    );
    assert!(server.state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn embedded_source_uses_recorded_home_and_rejects_wrong_generation_or_ended_host() {
    use vibe_protocol::{HostGeneration, TerminalId, WorkspaceTarget};
    use vibe_storage::{
        NewTerminal, TerminalBackend, TerminalRepository, TerminalState, WorkspaceRepository,
        WorkspaceTerminalRecord,
    };
    let (directory, _, server) = fixture().await;
    let home = directory.path().join("source-home");
    std::fs::create_dir(&home).unwrap();
    let terminal_id = TerminalId::new();
    let host_generation = HostGeneration::new();
    {
        let database = server.state.database.lock().unwrap();
        let terminals = TerminalRepository::new(&database);
        let created = terminals
            .create_with_host(&NewTerminal {
                terminal_id,
                host_generation,
                backend: TerminalBackend::ManagedHost,
                endpoint: "test-source-only".into(),
                process_id: None,
                process_started_at: None,
                display_name: "Source".into(),
                working_directory: directory.path().to_string_lossy().into_owned(),
                command: "codex".into(),
            })
            .unwrap();
        terminals
            .update_state(terminal_id, created.revision, TerminalState::Running)
            .unwrap();
        WorkspaceRepository::new(&database)
            .save(&WorkspaceTerminalRecord {
                integration: vibe_protocol::TerminalIntegration::Legacy,
                terminal_id,
                host_generation,
                tool: Some(ToolKind::Codex),
                tool_home: Some((ToolKind::Codex, home.clone())),
                context_session_id: None,
                child_process_id: None,
                child_process_started_at: None,
                linked_session_id: None,
                shell_first: false,
                active_session_id: None,
                associated_session_ids: Vec::new(),
            })
            .unwrap();
    }
    let mut launch: ConversationLaunchRequest = serde_json::from_value(json!({ "operation_id": vibe_protocol::OperationId::new(), "directory": directory.path(), "tool": "codex" })).unwrap();
    launch.config_source = Some(WorkspaceTarget::Terminal {
        terminal_id,
        host_generation,
    });
    assert_eq!(
        server
            .state
            .project_launch_plan(&launch)
            .await
            .unwrap()
            .home,
        home.canonicalize().unwrap()
    );
    launch.config_source = Some(WorkspaceTarget::Terminal {
        terminal_id,
        host_generation: HostGeneration::new(),
    });
    assert_eq!(
        server.state.project_launch_plan(&launch).await.unwrap_err(),
        LaunchError::ModelConfigUnavailable
    );
    launch.config_source = Some(WorkspaceTarget::Terminal {
        terminal_id,
        host_generation,
    });
    {
        let database = server.state.database.lock().unwrap();
        let terminals = TerminalRepository::new(&database);
        let current = terminals.get(terminal_id).unwrap();
        terminals
            .update_state(terminal_id, current.revision, TerminalState::Ended)
            .unwrap();
    }
    assert_eq!(
        server.state.project_launch_plan(&launch).await.unwrap_err(),
        LaunchError::ModelConfigUnavailable
    );
    assert!(server.state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn exact_project_and_tool_launch_once_under_replay_concurrency_and_restart() {
    let (dir, config, server) = fixture().await;
    let project = dir.path().join("中文 project ' ; $");
    std::fs::create_dir(&project).unwrap();
    let id = add(&server.state, &project);
    let owner = pair(&server.state, 70);
    let req = request(id, ToolKind::Codex);
    let (a, b) = tokio::join!(
        server.state.launch_conversation(req.clone(), owner),
        server.state.launch_conversation(req.clone(), owner)
    );
    let a = a.unwrap();
    assert_eq!(a.error, Some(LaunchError::OutcomeUnknown));
    assert_eq!(b.unwrap(), a);
    let spawns = server.state.recorded_spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].working_directory, project.canonicalize().unwrap());
    assert_eq!(
        spawns[0].tool_home,
        Some((
            ToolKind::Codex,
            config.codex.as_ref().unwrap().home.canonicalize().unwrap()
        ))
    );
    let mut changed = req.clone();
    changed.tool = ToolKind::Claude;
    assert!(
        server
            .state
            .launch_conversation(changed, owner)
            .await
            .is_err()
    );
    let claude = request(id, ToolKind::Claude);
    assert_eq!(
        server
            .state
            .launch_conversation(claude, owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::OutcomeUnknown)
    );
    assert_eq!(server.state.recorded_spawns().len(), 2);
    drop(server);
    let platform = Arc::new(FakePlatform::new());
    let restarted = ServiceServer::bind_with_platforms(platform.clone(), &config, platform)
        .await
        .unwrap();
    assert_eq!(
        restarted.state.list_projects(None).unwrap().projects.len(),
        1
    );
    // The receipt survives a restart: replay reports it and never starts another Host.
    assert_eq!(
        restarted
            .state
            .launch_conversation(req, owner)
            .await
            .unwrap(),
        a
    );
    assert!(restarted.state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn directory_validation_and_forgotten_or_missing_history_never_launch() {
    let (dir, _, server) = fixture().await;
    let state = &server.state;
    let owner = pair(state, 71);
    assert!(state.remember_directory(Path::new("relative")).is_err());
    let id = add(state, dir.path());
    let req = request(id, ToolKind::Codex);
    state
        .forget_directory(RecentDirectoryForgetRequest {
            directory: dir.path().canonicalize().unwrap(),
        })
        .await
        .unwrap();
    assert_eq!(
        state.launch_conversation(req, owner).await.unwrap().error,
        Some(LaunchError::ProjectUnavailable)
    );
    let path = dir.path().join("gone");
    std::fs::create_dir(&path).unwrap();
    let id = add(state, &path);
    std::fs::remove_dir(path).unwrap();
    assert!(!state.list_projects(None).unwrap().projects[0].available);
    assert_eq!(
        state
            .launch_conversation(request(id, ToolKind::Claude), owner)
            .await
            .unwrap()
            .state,
        LaunchState::Failed
    );
    assert!(state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn remote_receipts_are_owned_and_revocation_is_rechecked_after_wait() {
    let (dir, _, server) = fixture().await;
    let state = &server.state;
    let id = add(state, dir.path());
    let first = pair(state, 1);
    let other = pair(state, 2);
    let req = request(id, ToolKind::Claude);
    state.launch_conversation(req.clone(), first).await.unwrap();
    assert_eq!(
        state.launch_status(req.operation_id, other).unwrap().state,
        LaunchState::NotFound
    );
    assert!(state.launch_conversation(req.clone(), other).await.is_err());
    let gate = state.project_operations.lock().await;
    let state2 = state.clone();
    let waiting = tokio::spawn(async move {
        state2
            .launch_conversation(request(id, ToolKind::Codex), first)
            .await
    });
    tokio::task::yield_now().await;
    {
        let db = state.database.lock().unwrap();
        vibe_storage::DeviceRepository::new(&db)
            .revoke(first, Revision::INITIAL, 2)
            .unwrap();
    }
    drop(gate);
    assert_eq!(
        waiting.await.unwrap().unwrap_err().code,
        ErrorCode::Unauthorized
    );
    assert!(state.launch_status(req.operation_id, first).is_err());
    assert_eq!(state.recorded_spawns().len(), 1);
}

#[tokio::test]
async fn failed_unknown_and_interrupted_receipts_never_reexecute() {
    let (dir, _, server) = fixture().await;
    let state = &server.state;
    let id = add(state, dir.path());
    let owner = pair(state, 72);
    let unknown = request(id, ToolKind::Codex);
    let result = state
        .launch_conversation(unknown.clone(), owner)
        .await
        .unwrap();
    assert_eq!(result.error, Some(LaunchError::OutcomeUnknown));
    assert_eq!(
        state.launch_conversation(unknown, owner).await.unwrap(),
        result
    );
    std::fs::remove_file(dir.path().join("fake-tool.exe")).unwrap();
    let failed = request(id, ToolKind::Codex);
    let result = state
        .launch_conversation(failed.clone(), owner)
        .await
        .unwrap();
    assert_eq!(result.error, Some(LaunchError::ToolUnavailable));
    assert_eq!(
        state.launch_conversation(failed, owner).await.unwrap(),
        result
    );
    let pending = request(id, ToolKind::Codex);
    state
        .begin_or_replay(
            "conversation.launch",
            &format!("device:{owner}:project:{id}"),
            None,
            pending.operation_id,
            &pending,
        )
        .unwrap();
    assert_eq!(
        state
            .launch_conversation(pending, owner)
            .await
            .unwrap()
            .state,
        LaunchState::Pending
    );
    assert_eq!(state.recorded_spawns().len(), 1);
}

#[tokio::test]
async fn missing_tool_and_retired_local_launch_rpcs_cannot_open_terminals() {
    let (dir, _, server) = fixture().await;
    let id = add(&server.state, dir.path());
    let owner = pair(&server.state, 73);
    std::fs::remove_file(dir.path().join("fake-tool.exe")).unwrap();
    assert_eq!(
        server
            .state
            .launch_conversation(request(id, ToolKind::Codex), owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ToolUnavailable)
    );
    let rpc = Request::new("project.list", json!({})).unwrap();
    let response = dispatch(&rpc, None, &server.state).await;
    assert!(matches!(response, Response::Failure(_)));
    let peer = Hello {
        component: vibe_protocol::ComponentKind::Desktop,
        component_version: "test".into(),
        protocols: vibe_protocol::ProtocolRange::CURRENT,
        capabilities: vibe_protocol::CapabilitySet::new(vec![]).unwrap(),
    };
    // ADR0532: the system-window launch methods no longer exist for local clients.
    for method in [
        "project.add",
        "project.remove",
        "conversation.launch",
        "conversation.launch_status",
        "conversation.open_terminal",
        "shell.launch",
    ] {
        let rpc = Request::new(method, json!({})).unwrap();
        assert!(matches!(
            dispatch(&rpc, Some(&peer), &server.state).await,
            Response::Failure(_)
        ));
    }
    assert!(serde_json::from_value::<ConversationLaunchRequest>(json!({ "operation_id": vibe_protocol::OperationId::new(), "project_id": id, "tool": "codex", "path": "/arbitrary" })).is_err());
    assert!(server.state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn disconnected_caller_does_not_cancel_or_duplicate_owned_launch() {
    let (dir, _, server) = fixture().await;
    let id = add(&server.state, dir.path());
    let owner = pair(&server.state, 74);
    let req = request(id, ToolKind::Codex);
    let gate = server.state.project_operations.lock().await;
    let state = server.state.clone();
    let submitting = req.clone();
    let caller = tokio::spawn(async move { state.launch_conversation(submitting, owner).await });
    // Let the Service-owned task start and queue on the gate before the caller goes away.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    caller.abort();
    drop(gate);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while matches!(
            server
                .state
                .launch_status(req.operation_id, owner)
                .unwrap()
                .state,
            LaunchState::NotFound | LaunchState::Pending
        ) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let settled = server.state.launch_status(req.operation_id, owner).unwrap();
    assert_eq!(settled.error, Some(LaunchError::OutcomeUnknown));
    assert_eq!(
        server.state.launch_conversation(req, owner).await.unwrap(),
        settled
    );
    assert_eq!(server.state.recorded_spawns().len(), 1);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn replaced_directory_symlink_is_not_an_authorized_project() {
    let (dir, _, server) = fixture().await;
    let owner = pair(&server.state, 75);
    let project = dir.path().join("project");
    let other = dir.path().join("other");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(&other).unwrap();
    let id = add(&server.state, &project);
    std::fs::remove_dir(&project).unwrap();
    std::os::unix::fs::symlink(&other, &project).unwrap();
    assert!(!server.state.list_projects(None).unwrap().projects[0].available);
    assert_eq!(
        server
            .state
            .launch_conversation(request(id, ToolKind::Claude), owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ProjectUnavailable)
    );
    assert!(server.state.recorded_spawns().is_empty());
}

fn directory_session(
    config: &ServiceConfig,
    project: &Path,
) -> (
    std::fs::File,
    ConversationOpenTerminalRequest,
    std::path::PathBuf,
) {
    let home = &config.codex.as_ref().unwrap().home;
    let native = uuid::Uuid::new_v4();
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::create_dir_all(home.join("thread-writer-locks")).unwrap();
    let lock = std::fs::File::create(
        home.join("thread-writer-locks")
            .join(format!("{native}.lock")),
    )
    .unwrap();
    let record = home
        .join("sessions")
        .join(format!("rollout-{native}.jsonl"));
    std::fs::write(
        &record,
        format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":native,"cwd":project}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"fixture"}})
        ),
    )
    .unwrap();
    let req = ConversationOpenTerminalRequest {
        operation_id: vibe_protocol::OperationId::new(),
        session_id: format!(
            "codex:{}:{native}",
            vibe_integrations::session_home_digest(&home.canonicalize().unwrap())
        )
        .parse()
        .unwrap(),
        expected_directory: project.to_path_buf(),
    };
    (lock, req, record)
}

#[tokio::test]
async fn directory_terminal_validates_active_directory_and_preserves_receipt_ownership() {
    // ADR0531: the same-configuration shell opens in a built-in terminal, never a system window.
    let (dir, config, server) = fixture().await;
    let state = &server.state;
    let project = dir.path().join("中文 ' ; $() `literal`");
    std::fs::create_dir(&project).unwrap();
    let project = project.canonicalize().unwrap();
    let (_lock, req, record) = directory_session(&config, &project);
    let owner = pair(state, 11);
    let other = pair(state, 12);
    let mut unlisted = req.clone();
    unlisted.operation_id = vibe_protocol::OperationId::new();
    assert_eq!(
        state
            .open_directory_terminal(unlisted, owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ProjectUnavailable)
    );
    state.remember_directory(&project).unwrap();
    let target = state
        .active_terminal_target(req.session_id.clone())
        .await
        .unwrap();
    let plan = state.directory_shell_plan(target, req.session_id.clone());
    assert_eq!(plan.working_directory, project);
    assert_eq!(
        plan.tool_home,
        Some((
            ToolKind::Codex,
            config.codex.as_ref().unwrap().home.canonicalize().unwrap()
        ))
    );
    assert_eq!(plan.workspace, Some((None, Some(req.session_id.clone()))));
    assert!(plan.shell_first && plan.shell_only);
    // One receipt, one Host attempt: concurrent duplicates replay the same result. This
    // fixture has no Host binary, so the attempted Host is unknown and never retried.
    let (a, b) = tokio::join!(
        state.open_directory_terminal(req.clone(), owner),
        state.open_directory_terminal(req.clone(), owner)
    );
    let a = a.unwrap();
    assert_eq!(a.error, Some(LaunchError::OutcomeUnknown));
    assert_eq!(b.unwrap(), a);
    assert_eq!(state.launch_status(req.operation_id, owner).unwrap(), a);
    assert_eq!(
        state.launch_status(req.operation_id, other).unwrap().state,
        LaunchState::NotFound
    );
    assert!(
        state
            .open_directory_terminal(req.clone(), other)
            .await
            .is_err()
    );
    let mut changed = req.clone();
    changed.operation_id = vibe_protocol::OperationId::new();
    changed.expected_directory = dir.path().canonicalize().unwrap();
    assert_eq!(
        state
            .open_directory_terminal(changed, owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ProjectUnavailable)
    );
    std::fs::remove_file(record).unwrap();
    let mut missing = req.clone();
    missing.operation_id = vibe_protocol::OperationId::new();
    assert_eq!(
        state
            .open_directory_terminal(missing, owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ProjectUnavailable)
    );
    // Only the first request reached a Host; refusals and replays never spawn.
    assert_eq!(state.recorded_spawns().len(), 1);
    assert!(state.recorded_spawns()[0].shell_only);
    vibe_storage::DeviceRepository::new(&state.database.lock().unwrap())
        .revoke(owner, Revision::INITIAL, 2)
        .unwrap();
    assert!(state.open_directory_terminal(req, owner).await.is_err());
    assert!(serde_json::from_value::<ConversationOpenTerminalRequest>(json!({"operation_id":vibe_protocol::OperationId::new(), "session_id":"codex:012345abcdef:00000000-0000-4000-8000-000000000001","expected_directory":"/tmp","command":"evil"})).is_err());
}

// M09-T15: continuation owns one immutable receipt per plan; it always opens built-in (ADR0532).
#[cfg(unix)]
async fn continuation_fixture() -> (
    tempfile::TempDir,
    ServiceConfig,
    ServiceServer,
    std::fs::File,
    vibe_protocol::ContinuationPrepare,
    PathBuf,
) {
    continuation_fixture_configured(|_, _| {}).await
}

#[cfg(unix)]
async fn continuation_fixture_configured(
    edit: impl FnOnce(&mut ServiceConfig, &std::path::Path),
) -> (
    tempfile::TempDir,
    ServiceConfig,
    ServiceServer,
    std::fs::File,
    vibe_protocol::ContinuationPrepare,
    PathBuf,
) {
    let (directory, config, server) = fixture_configured(edit).await;
    let root = directory.path().canonicalize().unwrap();
    let (lock, source, record) = directory_session(&config, &root);
    let executable = &config.codex.as_ref().unwrap().executable;
    std::fs::write(executable, include_str!("../tests/fixtures/codex.py")).unwrap();
    let prepare = vibe_protocol::ContinuationPrepare {
        source: vibe_protocol::ContinuationSource {
            runtime_generation: None,
            session_id: source.session_id,
            terminal: None,
        },
        failure_operation_id: None,
        tool: ToolKind::Codex,
        directory: root,
        model_config: None,
        config_source: None,
    };
    (directory, config, server, lock, prepare, record)
}
#[cfg(unix)]
#[tokio::test]
async fn continuation_plan_is_single_use_across_distinct_concurrent_operations_and_restart() {
    use vibe_protocol::*;
    let (_dir, config, server, _lock, request, _record) = continuation_fixture().await;
    let plan = server.state.prepare_continuation(request).await.unwrap();
    assert!(server.state.recorded_spawns().is_empty());
    assert!(plan.preview.text.contains("fixture"));
    assert!(
        plan.modes
            .iter()
            .find(|c| c.mode == ContinuationMode::NativeFork)
            .unwrap()
            .available
    );
    let launch = ContinuationLaunch {
        operation_id: OperationId::new(),
        plan_id: plan.plan_id,
        expected_revision: plan.revision,
        mode: ContinuationMode::TextHandoff,
        context_share_confirmed: true,
    };
    let mut other = launch.clone();
    other.operation_id = OperationId::new();
    let (one, two) = tokio::join!(
        server.state.launch_continuation(launch.clone()),
        server.state.launch_continuation(other)
    );
    assert_eq!(one.unwrap().state, ConversationLaunchState::Failed);
    assert_eq!(two.unwrap_err().code, ErrorCode::Conflict);
    assert_eq!(
        server
            .state
            .launch_continuation(launch.clone())
            .await
            .unwrap()
            .state,
        ConversationLaunchState::Failed
    );
    assert_eq!(server.state.recorded_spawns().len(), 1);
    assert!(server.state.recorded_spawns()[0].arguments.is_empty());
    let mut conflict = launch.clone();
    conflict.mode = ContinuationMode::Blank;
    assert_eq!(
        server
            .state
            .launch_continuation(conflict)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    drop(server);
    let platform = Arc::new(FakePlatform::new());
    let reopened = ServiceServer::bind_with_platforms(platform.clone(), &config, platform.clone())
        .await
        .unwrap();
    assert_eq!(
        reopened
            .state
            .launch_continuation(launch)
            .await
            .unwrap()
            .state,
        ConversationLaunchState::Failed
    );
    assert!(reopened.state.recorded_spawns().is_empty());
}
#[cfg(unix)]
#[tokio::test]
async fn continuation_revalidates_source_bytes_and_target_config_without_spawn_or_default_fallback()
{
    use vibe_protocol::*;
    let (_dir, config, server, _lock, request, record) = continuation_fixture().await;
    let original = std::fs::read(&record).unwrap();
    let plan = server
        .state
        .prepare_continuation(request.clone())
        .await
        .unwrap();
    let launch = |plan: &ContinuationPlan| ContinuationLaunch {
        operation_id: OperationId::new(),
        plan_id: plan.plan_id,
        expected_revision: plan.revision,
        mode: ContinuationMode::TextHandoff,
        context_share_confirmed: true,
    };
    let mut bytes = original.clone();
    bytes.extend_from_slice(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"new boundary\"}}\n");
    std::fs::write(&record, bytes).unwrap();
    assert_eq!(
        server
            .state
            .launch_continuation(launch(&plan))
            .await
            .unwrap_err()
            .message,
        "source_changed"
    );
    assert!(server.state.recorded_spawns().is_empty());
    std::fs::write(&record, original).unwrap();
    let plan = server.state.prepare_continuation(request).await.unwrap();
    std::fs::write(
        config.codex.unwrap().home.join("config.toml"),
        "model = 'changed'",
    )
    .unwrap();
    assert_eq!(
        server
            .state
            .launch_continuation(launch(&plan))
            .await
            .unwrap_err()
            .message,
        "config_changed"
    );
    assert!(server.state.recorded_spawns().is_empty());
}
#[cfg(unix)]
#[tokio::test]
async fn continuation_launch_is_single_attempt_and_unresolved_receipts_stay_query_only() {
    use vibe_protocol::*;
    let (_dir, config, server, _lock, request, _record) = continuation_fixture().await;
    let plan = server
        .state
        .prepare_continuation(request.clone())
        .await
        .unwrap();
    let launch = ContinuationLaunch {
        operation_id: OperationId::new(),
        plan_id: plan.plan_id,
        expected_revision: plan.revision,
        mode: ContinuationMode::Blank,
        context_share_confirmed: false,
    };
    // No Host binary in tests: the built-in terminal fails before any process remains.
    let first = server
        .state
        .launch_continuation(launch.clone())
        .await
        .unwrap();
    assert_eq!(first.state, ConversationLaunchState::Failed);
    let replay = server
        .state
        .launch_continuation(launch.clone())
        .await
        .unwrap();
    assert_eq!((replay.state, replay.error), (first.state, first.error));
    let mut other = launch.clone();
    other.operation_id = OperationId::new();
    assert_eq!(
        server
            .state
            .launch_continuation(other)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(server.state.recorded_spawns().len(), 1);
    // A receipt still pending when the Service stopped is unknown and only ever queried.
    let pending = OperationId::new();
    server
        .state
        .begin_or_replay(
            "continuation.launch",
            &format!(
                "local:continuation:{}:{}:blank",
                request.source.session_id, plan.plan_id
            ),
            None,
            pending,
            &ContinuationLaunch {
                operation_id: pending,
                ..launch
            },
        )
        .unwrap();
    drop(server);
    let platform = Arc::new(FakePlatform::new());
    let reopened = ServiceServer::bind_with_platforms(platform.clone(), &config, platform)
        .await
        .unwrap();
    let status = reopened.state.continuation_operation(pending).unwrap();
    assert_eq!(status.state, ConversationLaunchState::OutcomeUnknown);
    assert_eq!(status.error, Some(ContinuationFailure::OutcomeUnknown));
    assert!(reopened.state.recorded_spawns().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_native_codex_allows_any_version_but_invalidates_changed_plans() {
    use vibe_protocol::*;
    for (version, changed_version) in [
        ("0.166.0", "0.167.0"),
        ("0.167.0", "0.166.0"),
        ("0.168.0", "0.168.1"),
        ("0.999.0-beta", "0.999.0"),
        ("unreadable", "0.999.0"),
    ] {
        let (_dir, config, server, _lock, request, record) = continuation_fixture().await;
        let metadata = config
            .codex
            .as_ref()
            .unwrap()
            .home
            .join("test-cli-metadata.json");
        std::fs::write(&metadata, format!(r#"{{"output":"codex-cli {version}"}}"#)).unwrap();
        let original = std::fs::read(&record).unwrap();
        let plan = server
            .state
            .prepare_continuation(request.clone())
            .await
            .unwrap();
        assert!(
            plan.modes
                .iter()
                .any(|c| c.mode == ContinuationMode::NativeFork && c.available)
        );
        let launch = ContinuationLaunch {
            operation_id: OperationId::new(),
            plan_id: plan.plan_id,
            expected_revision: plan.revision,
            mode: ContinuationMode::NativeFork,
            context_share_confirmed: true,
        };
        std::fs::write(
            &metadata,
            format!(r#"{{"output":"codex-cli {changed_version}"}}"#),
        )
        .unwrap();
        assert_eq!(
            server
                .state
                .launch_continuation(launch.clone())
                .await
                .unwrap_err()
                .message,
            "source_changed"
        );
        assert!(server.state.recorded_spawns().is_empty());
        std::fs::write(&metadata, format!(r#"{{"output":"codex-cli {version}"}}"#)).unwrap();
        let result = server.state.launch_continuation(launch).await.unwrap();
        assert_eq!(result.state, ConversationLaunchState::Failed);
        assert_eq!(
            result.session_confirmation,
            ContinuationConfirmation::Unavailable
        );
        let calls = server.state.recorded_spawns();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].arguments,
            [
                "fork",
                request
                    .source
                    .session_id
                    .as_str()
                    .rsplit(':')
                    .next()
                    .unwrap()
            ]
        );
        assert_eq!(
            calls[0].tool_home,
            Some((
                ToolKind::Codex,
                config.codex.as_ref().unwrap().home.canonicalize().unwrap()
            ))
        );
        assert_eq!(std::fs::read(record).unwrap(), original);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_embedded_codex_retains_no_daemon_before_fork_arguments() {
    let (directory, config, server) = fixture().await;
    let runtime = config.codex.unwrap();
    std::fs::write(
        &runtime.executable,
        "#!/bin/sh\nprintf '%s\\n' '--no-daemon'\n",
    )
    .unwrap();
    let source = uuid::Uuid::new_v4().to_string();
    let plan = server.state.native_ai_spawn_plan(NativeSessionLaunch {
        tool: ToolKind::Codex,
        executable: runtime.executable,
        home: runtime.home,
        directory: directory.path().to_path_buf(),
        arguments: vec!["fork".into(), source.clone()],
    });
    assert_eq!(plan.arguments, ["--no-daemon", "fork", &source]);
    assert!(plan.shell_first);
    assert!(plan.codex_runtime.is_none());
}
#[cfg(unix)]
#[tokio::test]
async fn continuation_source_busy_unknown_and_missing_consent_are_fail_closed() {
    use vibe_protocol::*;
    let (_dir, config, server, _lock, request, _record) = continuation_fixture().await;
    let plan = server
        .state
        .prepare_continuation(request.clone())
        .await
        .unwrap();
    let launch = ContinuationLaunch {
        operation_id: OperationId::new(),
        plan_id: plan.plan_id,
        expected_revision: plan.revision,
        mode: ContinuationMode::TextHandoff,
        context_share_confirmed: false,
    };
    assert_eq!(
        server
            .state
            .launch_continuation(launch)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    std::fs::write(
        config.codex.as_ref().unwrap().home.join("test-turn.json"),
        r#"{"id":"t-busy","status":"inProgress"}"#,
    )
    .unwrap();
    assert_eq!(
        server
            .state
            .prepare_continuation(request.clone())
            .await
            .unwrap_err()
            .message,
        "source_busy"
    );
    let id = OperationId::new();
    server
        .state
        .begin_or_replay(
            "conversation.send",
            request.source.session_id.as_str(),
            None,
            id,
            &json!({"operation_id":id}),
        )
        .unwrap();
    server.state.resolve_unknown(id).unwrap();
    assert_eq!(
        server
            .state
            .prepare_continuation(request)
            .await
            .unwrap_err()
            .message,
        "outcome_unknown"
    );
    assert!(server.state.recorded_spawns().is_empty());
}

// M10-T76/ADR0359: a shell-typed `codex` uses the official shared daemon, which holds writer
// locks for several threads. Continuation is a read-only context source, so the unique writer is
// enough; termination-grade identity must still refuse that shared process.
#[cfg(unix)]
#[tokio::test]
async fn continuation_accepts_a_shared_daemon_writer_but_termination_identity_still_refuses() {
    let (_dir, config, server, _lock, request, _record) = continuation_fixture().await;
    let other = config
        .codex
        .as_ref()
        .unwrap()
        .home
        .join("thread-writer-locks")
        .join(format!("{}.lock", uuid::Uuid::new_v4()));
    let _other_lock = std::fs::File::create(other).unwrap();
    assert_eq!(
        server
            .state
            .conversation_process(request.source.session_id.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    let plan = server.state.prepare_continuation(request).await.unwrap();
    assert!(
        plan.modes
            .iter()
            .any(|c| c.mode == vibe_protocol::ContinuationMode::NativeFork && c.available)
    );
    assert!(server.state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn continuation_rejects_non_desktop_before_decoding_or_accessing_source() {
    let (dir, _, server) = fixture().await;
    let peer = |component| Hello {
        component,
        component_version: "test".into(),
        protocols: vibe_protocol::ProtocolRange::CURRENT,
        capabilities: vibe_protocol::CapabilitySet::new(vec![]).unwrap(),
    };
    for component in [
        vibe_protocol::ComponentKind::Cli,
        vibe_protocol::ComponentKind::TerminalHost,
    ] {
        for method in [
            "continuation.prepare",
            "continuation.launch",
            "continuation.operation",
            "continuation.discard",
        ] {
            let request = Request::new(
                method,
                json!({"path":"/untrusted", "text":"must never decode"}),
            )
            .unwrap();
            let response =
                crate::continuation::dispatch(&request, Some(&peer(component)), &server.state)
                    .await;
            let Response::Failure(error) = response else {
                panic!("unauthorized request accepted");
            };
            assert_eq!(error.error.code, ErrorCode::Forbidden);
        }
    }
    assert!(!dir.path().join("state/continuation-snapshots").exists());
    assert!(server.state.recorded_spawns().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_capacity_discard_and_restart_snapshot_references_are_conservative() {
    use vibe_protocol::*;
    let (_dir, config, server, _lock, request, _record) = continuation_fixture().await;
    let mut prepared = Vec::new();
    for _ in 0..8 {
        prepared.push(
            server
                .state
                .prepare_continuation(request.clone())
                .await
                .unwrap(),
        );
    }
    assert_eq!(
        server
            .state
            .prepare_continuation(request.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapacityExceeded
    );
    let peer = Hello {
        component: ComponentKind::Desktop,
        component_version: "test".into(),
        protocols: ProtocolRange::CURRENT,
        capabilities: CapabilitySet::new(vec![]).unwrap(),
    };
    for plan in prepared {
        let rpc = Request::new(
            "continuation.discard",
            json!({"plan_id":plan.plan_id,"expected_revision":plan.revision}),
        )
        .unwrap();
        assert!(matches!(
            crate::continuation::dispatch(&rpc, Some(&peer), &server.state).await,
            Response::Success(_)
        ));
    }
    let snapshot_root = config
        .state_root
        .canonicalize()
        .unwrap()
        .join("continuation-snapshots");
    let unconsumed = uuid::Uuid::new_v4();
    let uncertain = uuid::Uuid::new_v4();
    for id in [unconsumed, uncertain] {
        let path = vibe_platform::stage_continuation_snapshot(&snapshot_root, id, b"{}\n").unwrap();
        std::fs::File::open(path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
            .unwrap();
    }
    let operation = OperationId::new();
    server
        .state
        .begin_or_replay(
            "continuation.launch",
            &format!(
                "local:continuation:claude:012345abcdef:{}:{uncertain}:native_fork",
                uuid::Uuid::new_v4()
            ),
            None,
            operation,
            &json!({"operation_id":operation}),
        )
        .unwrap();
    server.state.resolve_unknown(operation).unwrap();
    // A fresh Service has no in-memory plans. Durable unknown references still prevent deletion.
    drop(server);
    let platform = Arc::new(FakePlatform::new());
    let restored = ServiceServer::bind_with_platforms(platform.clone(), &config, platform.clone())
        .await
        .unwrap();
    restored
        .state
        .prepare_continuation(request.clone())
        .await
        .unwrap();
    assert!(!snapshot_root.join(format!("{unconsumed}.jsonl")).exists());
    assert!(snapshot_root.join(format!("{uncertain}.jsonl")).exists());
    restored
        .state
        .resolve_failed(operation, "launch_preflight_failed")
        .unwrap();
    restored.state.prepare_continuation(request).await.unwrap();
    assert!(!snapshot_root.join(format!("{uncertain}.jsonl")).exists());
    assert!(restored.state.recorded_spawns().is_empty());
}

#[cfg(unix)]
struct SavedForkFixture {
    _directory: tempfile::TempDir,
    config: ServiceConfig,
    server: ServiceServer,
    _lock: std::fs::File,
    request: vibe_protocol::ContinuationPrepare,
    record: PathBuf,
    saved: vibe_protocol::ModelConfigDetail,
    original: Vec<u8>,
}

#[cfg(unix)]
async fn saved_codex_fork_fixture() -> SavedForkFixture {
    use vibe_protocol::*;
    let (directory, config, server, source_lock, mut request, record) =
        continuation_fixture().await;
    std::fs::write(
        config
            .codex
            .as_ref()
            .unwrap()
            .home
            .join("test-cli-metadata.json"),
        r#"{"output":"codex-cli 0.167.0"}"#,
    )
    .unwrap();
    let source = std::fs::read_to_string(&record).unwrap();
    let mut lines = source.lines();
    let mut first: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    first["payload"]["model_provider"] = json!("original");
    std::fs::write(
        &record,
        format!("{first}\n{}\n", lines.collect::<Vec<_>>().join("\n")),
    )
    .unwrap();
    let original = std::fs::read(&record).unwrap();
    let saved = server
        .state
        .save_model_config(ModelConfigSaveRequest {
            config_id: uuid::Uuid::new_v4(),
            expected_revision: None,
            name: "Fork target".into(),
            mode: ModelConfigMode::Simple,
            content: ModelConfigPreviewRequest {
                tool: ToolKind::Codex,
                config: String::new(),
                simple: Some(SimpleModelConfig {
                    url: "http://127.0.0.1:54321/v1".into(),
                    api_key: "private-fork-key".into(),
                    model: "target-model".into(),
                }),
            },
        })
        .await
        .unwrap();
    request.model_config = Some(ModelConfigSelection {
        config_id: saved.summary.config_id,
        revision: saved.summary.revision,
    });
    SavedForkFixture {
        _directory: directory,
        config,
        server,
        _lock: source_lock,
        request,
        record,
        saved,
        original,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_saved_codex_fork_uses_source_home_without_changing_blank_target() {
    use vibe_protocol::*;
    let f = saved_codex_fork_fixture().await;
    let server = &f.server;
    let request = f.request.clone();
    let record = &f.record;
    let original = &f.original;
    // Unknown releases and an unavailable version probe must still prepare saved forks.
    let metadata = f
        .config
        .codex
        .as_ref()
        .unwrap()
        .home
        .join("test-cli-metadata.json");
    for value in [
        json!({"output":"codex-cli 0.167.1"}),
        json!({"output":"codex-cli 9.0.0-beta"}),
        json!({"exit":42}),
    ] {
        std::fs::write(&metadata, value.to_string()).unwrap();
        let plan = server
            .state
            .prepare_continuation(request.clone())
            .await
            .unwrap();
        assert!(
            plan.modes
                .iter()
                .any(|m| m.mode == ContinuationMode::NativeFork && m.available),
            "{:?}",
            plan.modes
        );
        assert!(
            !serde_json::to_string(&plan)
                .unwrap()
                .contains("private-fork-key")
        );
        assert!(server.state.recorded_spawns().is_empty());
        assert_eq!(&std::fs::read(record).unwrap(), original);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_saved_codex_fork_rechecks_source_target_and_consent_before_acceptance() {
    use vibe_protocol::*;
    let f = saved_codex_fork_fixture().await;
    let state = &f.server.state;
    let plan = state.prepare_continuation(f.request.clone()).await.unwrap();
    let launch = || ContinuationLaunch {
        operation_id: OperationId::new(),
        plan_id: plan.plan_id,
        expected_revision: plan.revision,
        mode: ContinuationMode::NativeFork,
        context_share_confirmed: true,
    };
    let no_consent = ContinuationLaunch {
        context_share_confirmed: false,
        ..launch()
    };
    assert_eq!(
        state
            .launch_continuation(no_consent.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert!(!state.receipt_exists(no_consent.operation_id).unwrap());
    let source_config = f.config.codex.as_ref().unwrap().home.join("config.toml");
    std::fs::write(&source_config, "model='changed-source'\n").unwrap();
    let changed = launch();
    assert_eq!(
        state
            .launch_continuation(changed.clone())
            .await
            .unwrap_err()
            .message,
        "config_changed"
    );
    assert!(!state.receipt_exists(changed.operation_id).unwrap());
    std::fs::remove_file(source_config).unwrap();
    let mut bytes = f.original.clone();
    bytes.extend_from_slice(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"new boundary\"}}\n");
    std::fs::write(&f.record, bytes).unwrap();
    let changed = launch();
    assert_eq!(
        state
            .launch_continuation(changed.clone())
            .await
            .unwrap_err()
            .message,
        "source_changed"
    );
    assert!(!state.receipt_exists(changed.operation_id).unwrap());
    std::fs::write(&f.record, &f.original).unwrap();
    assert_eq!(std::fs::read(&f.record).unwrap(), f.original);
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_saved_codex_fork_rejects_changed_or_advanced_targets() {
    use vibe_protocol::*;
    let f = saved_codex_fork_fixture().await;
    let state = &f.server.state;
    let plan = state.prepare_continuation(f.request.clone()).await.unwrap();
    let launch = || ContinuationLaunch {
        operation_id: OperationId::new(),
        plan_id: plan.plan_id,
        expected_revision: plan.revision,
        mode: ContinuationMode::NativeFork,
        context_share_confirmed: true,
    };
    let updated = state
        .save_model_config(ModelConfigSaveRequest {
            config_id: f.saved.summary.config_id,
            expected_revision: Some(f.saved.summary.revision),
            name: f.saved.summary.name.clone(),
            mode: ModelConfigMode::Advanced,
            content: ModelConfigPreviewRequest {
                tool: ToolKind::Codex,
                config: format!("model_reasoning_effort='high'\n{}", f.saved.content.config),
                simple: None,
            },
        })
        .await
        .unwrap();
    let changed = launch();
    assert_eq!(
        state
            .launch_continuation(changed.clone())
            .await
            .unwrap_err()
            .message,
        "config_changed"
    );
    assert!(!state.receipt_exists(changed.operation_id).unwrap());
    let mut advanced = f.request.clone();
    advanced.model_config = Some(ModelConfigSelection {
        config_id: updated.summary.config_id,
        revision: updated.summary.revision,
    });
    let unsupported = state.prepare_continuation(advanced).await.unwrap();
    assert!(
        unsupported
            .modes
            .iter()
            .any(|m| m.mode == ContinuationMode::NativeFork
                && !m.available
                && m.reason == Some(ContinuationFailure::TargetConfigUnsupported))
    );
    assert!(
        unsupported
            .modes
            .iter()
            .filter(|m| m.mode != ContinuationMode::NativeFork)
            .all(|m| m.available)
    );
    assert!(f.server.state.recorded_spawns().is_empty());
    assert_eq!(std::fs::read(&f.record).unwrap(), f.original);
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_saved_codex_fork_rejects_missing_target_content_before_receipt() {
    use vibe_protocol::*;
    let f = saved_codex_fork_fixture().await;
    let state = &f.server.state;
    let plan = state.prepare_continuation(f.request.clone()).await.unwrap();
    let target = state
        .model_config_record(f.saved.summary.config_id)
        .unwrap();
    state.model_config_files.remove(target.content_id).unwrap();
    let launch = ContinuationLaunch {
        operation_id: OperationId::new(),
        plan_id: plan.plan_id,
        expected_revision: plan.revision,
        mode: ContinuationMode::NativeFork,
        context_share_confirmed: true,
    };
    assert_eq!(
        state
            .launch_continuation(launch.clone())
            .await
            .unwrap_err()
            .message,
        "config_unavailable"
    );
    assert!(!state.receipt_exists(launch.operation_id).unwrap());
    assert_eq!(std::fs::read(&f.record).unwrap(), f.original);
}

#[cfg(unix)]
async fn codex_claude_fixture() -> (
    tempfile::TempDir,
    ServiceConfig,
    ServiceServer,
    std::fs::File,
    vibe_protocol::ContinuationPrepare,
    PathBuf,
) {
    use std::io::Write;
    let (directory, config, server, source_lock, mut request, record) =
        continuation_fixture().await;
    let binary = &config.codex.as_ref().unwrap().executable;
    let script = include_str!("../tests/fixtures/codex.py").replace(
        "os.environ['CODEX_HOME']",
        "os.environ.get('CODEX_HOME', os.environ.get('CLAUDE_CONFIG_DIR'))",
    );
    std::fs::write(binary, script).unwrap();
    std::fs::write(
        config
            .codex
            .as_ref()
            .unwrap()
            .home
            .join("test-cli-metadata.json"),
        r#"{"output":"2.1.316 (Claude Code)"}"#,
    )
    .unwrap();
    let mut input = std::fs::OpenOptions::new()
        .append(true)
        .open(&record)
        .unwrap();
    writeln!(input,"{}",json!({"type":"response_item","timestamp":"2026-11-08T00:00:00Z","payload":{"type":"message","role":"user","content":[
        {"type":"input_text","text":"# AGENTS.md instructions for /project\n<INSTRUCTIONS>PROJECT_RULE</INSTRUCTIONS>"},
        {"type":"input_text","text":"<environment_context>OLD_PERMISSIONS</environment_context>"},
        {"type":"input_text","text":"fixture"}
    ]}})).unwrap();
    request.tool = vibe_protocol::ToolKind::Claude;
    (directory, config, server, source_lock, request, record)
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_codex_to_claude_accepts_new_and_unreadable_versions() {
    use vibe_protocol::*;
    let (_directory, config, server, _source_lock, request, record) = codex_claude_fixture().await;
    let metadata = config
        .claude
        .as_ref()
        .unwrap()
        .home
        .join("test-cli-metadata.json");
    let original = std::fs::read(&record).unwrap();
    for (metadata_value, version) in [
        (json!({"output":"2.1.320 (Claude Code)"}), "2.1.320"),
        (json!({"output":"9.0.0-beta (Claude Code)"}), ""),
        (json!({"exit":42}), ""),
    ] {
        std::fs::write(&metadata, metadata_value.to_string()).unwrap();
        let plan = server
            .state
            .prepare_continuation(request.clone())
            .await
            .unwrap();
        assert!(
            plan.modes
                .iter()
                .any(|m| m.mode == ContinuationMode::NativeFork && m.available),
            "{:?}",
            plan.modes
        );
        let snapshot = config
            .state_root
            .join("continuation-snapshots")
            .join(format!("{}.jsonl", plan.plan_id));
        let text = std::fs::read_to_string(snapshot).unwrap();
        assert!(text.contains("fixture"));
        let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(first["version"], version);
        assert!(server.state.recorded_spawns().is_empty());
        assert_eq!(std::fs::read(&record).unwrap(), original);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_codex_to_claude_stages_context_only_for_stock_target() {
    use std::io::Write;
    use vibe_protocol::*;
    let (_directory, config, server, _source_lock, request, record) = codex_claude_fixture().await;
    let original = std::fs::read(&record).unwrap();
    let plan = server
        .state
        .prepare_continuation(request.clone())
        .await
        .unwrap();
    assert!(
        plan.modes
            .iter()
            .any(|m| m.mode == ContinuationMode::NativeFork && m.available)
    );
    let snapshot = config
        .state_root
        .join("continuation-snapshots")
        .join(format!("{}.jsonl", plan.plan_id));
    let imported = std::fs::read_to_string(&snapshot).unwrap();
    assert!(imported.contains("vibeContextImport") && imported.contains("fixture"));
    assert!(imported.contains("PROJECT_RULE") && imported.contains("\"isMeta\":true"));
    assert!(
        ["tool_use", "allowedTools", "OLD_PERMISSIONS"]
            .iter()
            .all(|text| !imported.contains(text))
    );
    assert_eq!(std::fs::read(&record).unwrap(), original);
    let apply = ContinuationLaunch {
        operation_id: OperationId::new(),
        plan_id: plan.plan_id,
        expected_revision: plan.revision,
        mode: ContinuationMode::NativeFork,
        context_share_confirmed: false,
    };
    assert_eq!(
        server
            .state
            .launch_continuation(apply.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert!(server.state.recorded_spawns().is_empty());
    let mut changed = std::fs::OpenOptions::new()
        .append(true)
        .open(&record)
        .unwrap();
    writeln!(
        changed,
        "{}",
        json!({"type":"event_msg","payload":{"type":"token_count"}})
    )
    .unwrap();
    let mut consent = apply;
    consent.context_share_confirmed = true;
    assert_eq!(
        server
            .state
            .launch_continuation(consent)
            .await
            .unwrap_err()
            .message,
        "source_changed"
    );
    let next = server.state.prepare_continuation(request).await.unwrap();
    std::fs::write(
        config.claude.as_ref().unwrap().home.join("settings.json"),
        "{}",
    )
    .unwrap();
    let changed_target = ContinuationLaunch {
        operation_id: OperationId::new(),
        plan_id: next.plan_id,
        expected_revision: next.revision,
        mode: ContinuationMode::NativeFork,
        context_share_confirmed: true,
    };
    assert_eq!(
        server
            .state
            .launch_continuation(changed_target)
            .await
            .unwrap_err()
            .message,
        "config_changed"
    );
}

// ADR0400: a Codex source carried into pi is staged as a private pi session snapshot that
// stock `pi --fork` reads; only the built-in terminal can confirm it, so only it may import.
#[cfg(unix)]
#[tokio::test]
async fn continuation_codex_to_pi_stages_a_private_pi_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    use vibe_protocol::*;
    let (_directory, config, server, _lock, mut request, record) =
        continuation_fixture_configured(|config, root| {
            let pi = root.join("fake-pi");
            std::fs::write(&pi, "#!/bin/sh\necho 0.74.2 >&2\n").unwrap();
            std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o700)).unwrap();
            let home = root.join("pi-agent");
            std::fs::create_dir_all(&home).unwrap();
            config.pi = Some(ToolRuntimeConfig {
                executable: pi,
                home: home.canonicalize().unwrap(),
            });
        })
        .await;
    let mut input = std::fs::OpenOptions::new()
        .append(true)
        .open(&record)
        .unwrap();
    std::io::Write::write_all(
        &mut input,
        format!(
            "{}\n{}\n",
            json!({"type":"response_item","timestamp":"2026-11-08T00:00:00Z","payload":{"type":"message","role":"user","content":[
                {"type":"input_text","text":"# AGENTS.md instructions for /project\n<INSTRUCTIONS>PROJECT_RULE</INSTRUCTIONS>"},
                {"type":"input_text","text":"carry me to pi"}]}}),
            json!({"type":"response_item","timestamp":"2026-11-08T00:00:01Z","payload":{"type":"message","role":"assistant","content":[
                {"type":"output_text","text":"codex answer"}]}}),
        )
        .as_bytes(),
    )
    .unwrap();
    request.tool = ToolKind::Pi;
    let native = |plan: &ContinuationPlan| {
        plan.modes
            .iter()
            .find(|m| m.mode == ContinuationMode::NativeFork)
            .unwrap()
            .clone()
    };
    let original = std::fs::read(&record).unwrap();
    let plan = server
        .state
        .prepare_continuation(request.clone())
        .await
        .unwrap();
    assert!(native(&plan).available, "{:?}", native(&plan).reason);
    let snapshot = config
        .state_root
        .join("continuation-snapshots")
        .join(format!("{}.jsonl", plan.plan_id));
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(&snapshot)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows[0]["type"], "session");
    assert_eq!(rows[0]["id"], plan.plan_id.to_string());
    assert_eq!(rows[1]["type"], "custom_message");
    assert!(
        rows[1]["content"]
            .as_str()
            .unwrap()
            .contains("PROJECT_RULE")
    );
    let text = std::fs::read_to_string(&snapshot).unwrap();
    assert!(text.contains("carry me to pi") && text.contains("codex answer"));
    assert!(text.contains("imported-codex-context"));
    assert_eq!(
        std::fs::read(&record).unwrap(),
        original,
        "the source never changes"
    );
    let piece = |text: &str| {
        let mut changed = original.clone();
        changed.extend_from_slice(text.as_bytes());
        std::fs::write(&record, changed).unwrap();
    };
    // ADR0563: a compacted source carries its compacted content instead of being refused.
    piece(&format!(
        "{}\n",
        json!({"timestamp":"2026-11-08T00:00:02Z","type":"compacted","payload":{"message":"SUMMARY_KEPT","replacement_history":[]}})
    ));
    let compacted = server.state.prepare_continuation(request).await.unwrap();
    assert!(
        native(&compacted).available,
        "{:?}",
        native(&compacted).reason
    );
    let text = std::fs::read_to_string(
        config
            .state_root
            .join("continuation-snapshots")
            .join(format!("{}.jsonl", compacted.plan_id)),
    )
    .unwrap();
    assert!(text.contains("SUMMARY_KEPT") && !text.contains("carry me to pi"));
    assert!(server.state.recorded_spawns().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn continuation_import_failure_keeps_specific_reason_without_snapshot_or_spawn() {
    use vibe_protocol::*;
    let (_directory, config, server, _source_lock, request, record) = codex_claude_fixture().await;
    let original = std::fs::read(&record).unwrap();
    for (payload, expected) in [
        (
            json!({"timestamp":"t","type":"response_item","payload":{"type":"future_item"}}),
            ContinuationFailure::HistoryIncomplete,
        ),
        (
            json!({"type":"response_item","payload":{"type":"message","role":"user"}}),
            ContinuationFailure::HistoryIncomplete,
        ),
    ] {
        let mut bytes = original.clone();
        bytes.extend_from_slice(format!("{payload}\n").as_bytes());
        std::fs::write(&record, &bytes).unwrap();
        let plan = server
            .state
            .prepare_continuation(request.clone())
            .await
            .unwrap();
        let native = plan
            .modes
            .iter()
            .find(|mode| mode.mode == ContinuationMode::NativeFork)
            .unwrap();
        assert!(!native.available);
        assert_eq!(native.reason, Some(expected));
        assert!(
            !config
                .state_root
                .join("continuation-snapshots")
                .join(format!("{}.jsonl", plan.plan_id))
                .exists()
        );
        assert!(
            plan.modes
                .iter()
                .filter(|mode| mode.mode != ContinuationMode::NativeFork)
                .all(|mode| mode.available)
        );
        assert_eq!(std::fs::read(&record).unwrap(), bytes);
    }
    assert!(server.state.recorded_spawns().is_empty());
}

#[test]
fn launch_only_home_accepts_canonical_or_missing_homes_and_rejects_others() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    // ADR0388: Antigravity CLI exports no home variable; only an absolute path is required.
    let agy = root.join("antigravity-cli");
    assert_eq!(
        launch_only_home(ToolKind::Antigravity, &agy),
        Ok(agy.clone())
    );
    assert!(launch_only_home(ToolKind::Antigravity, std::path::Path::new("agy")).is_err());
    let pi = root.join("agent");
    assert_eq!(launch_only_home(ToolKind::Pi, &pi), Ok(pi.clone()));
    std::fs::create_dir(&pi).unwrap();
    assert_eq!(launch_only_home(ToolKind::Pi, &pi), Ok(pi.clone()));
    #[cfg(unix)]
    {
        let link = root.join("link");
        std::os::unix::fs::symlink(&pi, &link).unwrap();
        assert!(launch_only_home(ToolKind::Pi, &link).is_err());
    }
    let file = root.join("file");
    std::fs::write(&file, "").unwrap();
    assert!(launch_only_home(ToolKind::Pi, &file).is_err());
    assert!(launch_only_home(ToolKind::Codex, &pi).is_err());
}

fn workspace_root_request(
    workspace_root_id: Option<vibe_protocol::WorkspaceRootId>,
    project_id: Option<uuid::Uuid>,
) -> ConversationLaunchRequest {
    ConversationLaunchRequest {
        operation_id: vibe_protocol::OperationId::new(),
        project_id,
        workspace_root_id,
        directory: None,
        tool: ToolKind::Codex,
        model_config: None,
        config_source: None,
    }
}

#[tokio::test]
async fn phone_lists_user_workspace_roots_and_rejects_scratch_or_ambiguous_ids() {
    let (dir, _, server) = fixture().await;
    let owner = pair(&server.state, 91);
    let workspace_dir = dir.path().join("my-workspace");
    std::fs::create_dir(&workspace_dir).unwrap();
    let workspace_dir = workspace_dir.canonicalize().unwrap();

    // Built-in scratch root is never exposed in workspace_roots.
    assert!(
        server
            .state
            .list_projects(Some(owner))
            .unwrap()
            .workspace_roots
            .is_empty()
    );

    let added = server
        .state
        .workspace_root_add(vibe_protocol::WorkspaceRootAddRequest {
            source: vibe_protocol::WorkspaceRootSource::Directory {
                path: workspace_dir.clone(),
            },
        })
        .await
        .unwrap();
    let root_id = added.root.id;

    let listed = server.state.list_projects(Some(owner)).unwrap();
    assert!(listed.projects.is_empty());
    assert_eq!(listed.workspace_roots.len(), 1);
    assert_eq!(listed.workspace_roots[0].root_id, root_id);
    assert_eq!(listed.workspace_roots[0].name, "my-workspace");
    assert_eq!(listed.workspace_roots[0].path, workspace_dir);
    assert!(listed.workspace_roots[0].available);
    assert!(
        listed
            .workspace_roots
            .iter()
            .all(|row| row.root_id != SCRATCH_ROOT_ID)
    );

    assert!(
        server
            .state
            .launch_conversation(workspace_root_request(None, None), owner)
            .await
            .is_err()
    );
    assert!(
        server
            .state
            .launch_conversation(
                workspace_root_request(Some(root_id), Some(uuid::Uuid::new_v4())),
                owner,
            )
            .await
            .is_err()
    );
    assert_eq!(
        server
            .state
            .launch_conversation(workspace_root_request(Some(SCRATCH_ROOT_ID), None), owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ProjectUnavailable)
    );
}

#[tokio::test]
async fn phone_launches_and_opens_directory_terminal_for_user_workspace_roots() {
    let (dir, config, server) = fixture().await;
    let owner = pair(&server.state, 93);
    let other = pair(&server.state, 94);
    let workspace_dir = dir.path().join("launch-workspace");
    std::fs::create_dir(&workspace_dir).unwrap();
    let workspace_dir = workspace_dir.canonicalize().unwrap();

    let root_id = server
        .state
        .workspace_root_add(vibe_protocol::WorkspaceRootAddRequest {
            source: vibe_protocol::WorkspaceRootSource::Directory {
                path: workspace_dir.clone(),
            },
        })
        .await
        .unwrap()
        .root
        .id;

    let ws_req = workspace_root_request(Some(root_id), None);
    let plan = server.state.project_launch_plan(&ws_req).await.unwrap();
    assert_eq!(plan.directory, workspace_dir);

    let result = server
        .state
        .launch_conversation(ws_req.clone(), owner)
        .await
        .unwrap();
    assert_eq!(result.error, Some(LaunchError::OutcomeUnknown));
    assert_eq!(
        server
            .state
            .launch_status(ws_req.operation_id, owner)
            .unwrap(),
        result
    );
    assert_eq!(
        server
            .state
            .launch_status(ws_req.operation_id, other)
            .unwrap()
            .state,
        LaunchState::NotFound
    );
    assert_eq!(
        server
            .state
            .launch_conversation(ws_req, owner)
            .await
            .unwrap(),
        result
    );

    let (_lock, dir_req, _record) = directory_session(&config, &workspace_dir);
    let dir_outcome = server
        .state
        .open_directory_terminal(dir_req, owner)
        .await
        .unwrap();
    assert_ne!(dir_outcome.error, Some(LaunchError::ProjectUnavailable));

    std::fs::remove_dir(&workspace_dir).unwrap();
    assert!(
        !server
            .state
            .list_projects(Some(owner))
            .unwrap()
            .workspace_roots[0]
            .available
    );
    assert_eq!(
        server
            .state
            .launch_conversation(workspace_root_request(Some(root_id), None), owner)
            .await
            .unwrap()
            .error,
        Some(LaunchError::ProjectUnavailable)
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_tool_installed_after_startup_becomes_available_without_a_restart() {
    use std::os::unix::fs::PermissionsExt;
    let (directory, _config, server) = fixture_configured(|config, _| {
        config.claude = None;
    })
    .await;
    let state = &server.state;
    let claude = |result: &vibe_protocol::ProjectListResult| {
        result
            .tools
            .iter()
            .find(|row| row.tool == ToolKind::Claude)
            .cloned()
            .unwrap()
    };
    let missing = claude(&state.list_projects(None).unwrap());
    assert!(!missing.available);
    assert!(
        missing
            .install_command
            .unwrap()
            .contains("https://claude.ai/")
    );

    let home = directory.path().join("user");
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join("claude");
    std::fs::write(&program, "never executed").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o600)).unwrap();
    state.fill_missing_tools(&home, bin.as_os_str());
    assert!(!claude(&state.list_projects(None).unwrap()).available);

    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let codex = state.codex.as_ref().cloned();
    state.fill_missing_tools(&home, bin.as_os_str());
    let found = claude(&state.list_projects(None).unwrap());
    assert!(found.available && found.install_command.is_none());
    assert_eq!(state.claude.as_ref().unwrap().executable, program);
    assert_eq!(state.codex.as_ref().cloned(), codex);
}
