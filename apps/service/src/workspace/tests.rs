use super::*;
use crate::{LocalEndpoint, ServiceConfig, ServiceServer};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use vibe_protocol::TerminalEndRequest;
use vibe_storage::NewTerminal;

#[tokio::test]
async fn owned_route_host_loss_keeps_unknown_card_capacity_and_end_receipt() {
    let root = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        root.path().join("state"),
        LocalEndpoint::parse("owned-orphan-state").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let mut first = None;
    for _ in 0..SHELL_FIRST_TERMINAL_LIMIT {
        let (id, host) = insert_workspace_terminal(&server, true, None, root.path());
        first.get_or_insert((id, host));
        let db = server.state.database.lock().unwrap();
        let repo = WorkspaceRepository::new(&db);
        let mut record = repo.get(id).unwrap().unwrap();
        record.tool = Some(vibe_protocol::ToolKind::Codex);
        record.tool_home = Some((
            vibe_protocol::ToolKind::Codex,
            root.path().canonicalize().unwrap(),
        ));
        record.integration = vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
            runtime_generation: uuid::Uuid::new_v4(),
            capabilities: vibe_protocol::PostPromptCapabilities::default(),
            recent: None,
            origins: vec![],
        };
        repo.save(&record).unwrap();
    }
    let list = server.state.workspace_list().await.unwrap();
    assert_eq!(list.terminals.len(), SHELL_FIRST_TERMINAL_LIMIT);
    assert!(list.terminals.iter().all(|t| t.terminal.state
        == vibe_protocol::TerminalRuntimeState::Unknown
        && !t.terminal.connected));
    assert_eq!(
        server
            .state
            .ensure_shell_first_capacity()
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapacityExceeded
    );
    server.state.sweep_idle_shell_first_terminals().await;
    let (id, host) = first.unwrap();
    let operation_id = vibe_protocol::OperationId::new();
    assert_eq!(
        server
            .state
            .end_terminal(TerminalEndRequest {
                terminal_id: id,
                host_generation: host,
                operation_id
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::OutcomeUnknown
    );
    let db = server.state.database.lock().unwrap();
    assert_eq!(
        ReceiptRepository::new(&db).get(operation_id).unwrap().state,
        ReceiptState::OutcomeUnknown
    );
    assert_ne!(
        TerminalRepository::new(&db).get(id).unwrap().state,
        TerminalState::Ended
    );
}

#[tokio::test]
async fn owned_route_preserves_disabled_preference_and_rejects_ambiguous_guard_home_before_exec() {
    let root = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        root.path().join("state"),
        LocalEndpoint::parse("owned-route-preflight").unwrap(),
    )
    .with_codex_post_prompt_trial(true);
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let executable = std::env::current_exe().unwrap();
    let home = root.path().join("codex");
    let adapter = vibe_integrations::CodexAdapter::new(&executable, &home).unwrap();
    let plan = vibe_platform::NativeSessionLaunch {
        arguments: Vec::new(),
        executable,
        home: adapter.home().to_path_buf(),
        directory: root.path().canonicalize().unwrap(),
        tool: vibe_protocol::ToolKind::Codex,
    };
    {
        let db = server.state.database.lock().unwrap();
        let digest = Sha256::digest(plan.home.as_os_str().as_encoded_bytes());
        let prefix = digest[..6].iter().fold(String::new(), |mut text, byte| {
            use std::fmt::Write as _;
            write!(text, "{byte:02x}").unwrap();
            text
        });
        let session =
            vibe_protocol::ToolSessionId::parse(format!("codex:{prefix}:{}", uuid::Uuid::new_v4()))
                .unwrap();
        vibe_storage::ConversationGuardRepository::new(&db)
            .save(&session, "{\"outcome\":\"unknown\"}", None)
            .unwrap();
    }
    let error = server
        .state
        .post_prompt_spawn_plan(plan, "Codex".into())
        .await
        .err()
        .unwrap();
    assert_eq!(error.message, "post_prompt_guard_source_conflict");
    assert!(server.state.list_terminals().unwrap().terminals.is_empty());
}

#[tokio::test]
async fn post_prompt_metadata_cannot_authorize_legacy_scan_daemon_or_pty() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("post-prompt-fence").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let (id, host) = insert_workspace_terminal(&server, true, None, temporary.path());
    let home = temporary.path().join("codex-home");
    let adapter =
        vibe_integrations::CodexAdapter::new(std::env::current_exe().unwrap(), &home).unwrap();
    // Obtain the namespace using the same native identity contract as the integration.
    let home = adapter.home().to_path_buf();
    let digest = Sha256::digest(home.as_os_str().as_encoded_bytes());
    let prefix = digest[..6].iter().fold(String::new(), |mut text, byte| {
        use std::fmt::Write as _;
        write!(text, "{byte:02x}").expect("string write");
        text
    });
    let session =
        vibe_protocol::ToolSessionId::parse(format!("codex:{prefix}:{}", uuid::Uuid::new_v4()))
            .unwrap();
    assert!(adapter.owns_session(&session));
    let runtime = uuid::Uuid::new_v4();
    let record = {
        let db = server.state.database.lock().unwrap();
        let repository = WorkspaceRepository::new(&db);
        let mut record = repository.get(id).unwrap().unwrap();
        record.tool = Some(vibe_protocol::ToolKind::Codex);
        record.tool_home = Some((vibe_protocol::ToolKind::Codex, home));
        record.integration = vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
            runtime_generation: runtime,
            capabilities: vibe_protocol::PostPromptCapabilities::default(),
            recent: None,
            origins: vec![vibe_protocol::SessionOrigin {
                session_id: session.clone(),
                runtime_generation: runtime,
            }],
        };
        repository.save(&record).unwrap();
        record
    };
    let _ = &record;
    let error = server
        .state
        .session_runtime(vibe_protocol::ToolKind::Codex, &session)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::CapabilityUnavailable);
    let error = server
        .state
        .submit_managed_terminal_guard(
            vibe_core::ManagedTerminalTarget {
                terminal_id: id,
                host_generation: host,
            },
            "never delivered",
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::CapabilityUnavailable);
    let db = server.state.database.lock().unwrap();
    let loaded = WorkspaceRepository::new(&db).get(id).unwrap().unwrap();
    assert!(loaded.active_session_id.is_none());
    assert!(loaded.linked_session_id.is_none());
    assert!(loaded.authenticated_session_ids().is_empty());
}

#[tokio::test]
#[cfg(unix)]
#[allow(
    clippy::too_many_lines,
    reason = "One integration transaction keeps its fault and recovery assertions together"
)]
async fn unobserved_owned_home_cannot_fall_through_any_default_native_action() {
    use std::os::unix::fs::PermissionsExt as _;
    use vibe_protocol::*;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex-home");
    std::fs::create_dir(&home).unwrap();
    let program = root.path().join("codex-fixture.sh");
    // Any legacy native connection would execute this marker program.
    std::fs::write(
        &program,
        "#!/bin/sh\nprintf called >> \"$CODEX_HOME/UNEXPECTED_DEFAULT_CONNECTION\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = ServiceConfig::isolated(
        root.path().join("state"),
        LocalEndpoint::parse("unobserved-owned-owner").unwrap(),
    )
    .with_tool_programs(Some((program.clone(), home.clone())), None);
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let (terminal_id, host_generation) =
        insert_workspace_terminal(&server, true, None, root.path());
    let adapter = vibe_integrations::CodexAdapter::new(&program, &home).unwrap();
    let session_id = ToolSessionId::parse(format!(
        "codex:{}:{}",
        vibe_integrations::session_home_digest(adapter.home()),
        uuid::Uuid::new_v4()
    ))
    .unwrap();
    {
        let db = server.state.database.lock().unwrap();
        let repo = WorkspaceRepository::new(&db);
        let mut record = repo.get(terminal_id).unwrap().unwrap();
        record.tool = Some(ToolKind::Codex);
        record.tool_home = Some((ToolKind::Codex, adapter.home().to_path_buf()));
        record.integration = TerminalIntegration::CodexPostPromptV1 {
            runtime_generation: uuid::Uuid::new_v4(),
            capabilities: PostPromptCapabilities::default(),
            recent: None,
            origins: vec![],
        };
        repo.save(&record).unwrap();
    }
    assert!(
        server
            .state
            .read_conversation(ConversationReadRequest {
                session_id: session_id.clone()
            })
            .await
            .is_err()
    );
    assert!(
        server
            .state
            .send_conversation(ConversationSendRequest {
                session_id: session_id.clone(),
                operation_id: OperationId::new(),
                text: "never sent".into()
            })
            .await
            .is_err()
    );
    assert!(
        server
            .state
            .stop_codex_conversation(
                &ConversationStopRequest {
                    session_id: session_id.clone(),
                    operation_id: OperationId::new(),
                    native_turn_id: "turn".into()
                },
                None
            )
            .await
            .is_err()
    );
    assert!(
        server
            .state
            .close_conversation(ConversationCloseRequest {
                session_id: session_id.clone(),
                operation_id: OperationId::new()
            })
            .await
            .is_err()
    );
    assert!(
        server
            .state
            .fork_conversation(ConversationForkRequest {
                session_id: session_id.clone(),
                operation_id: OperationId::new(),
                native_turn_id: "turn".into(),
                before: false
            })
            .await
            .is_err()
    );
    assert!(
        server
            .state
            .conversation_process(session_id.clone())
            .await
            .is_err()
    );
    assert!(server.state.native_guard_turn(&session_id).await.is_err());
    assert!(
        server
            .state
            .submit_native_guard(&session_id, "never sent", OperationId::new())
            .await
            .is_err()
    );
    assert!(
        server
            .state
            .configure_guard(GuardConfigureRequest {
                session_id: session_id.clone(),
                operation_id: OperationId::new(),
                enabled: true,
                managed_terminal: Some(GuardManagedTerminalTarget {
                    terminal_id,
                    host_generation
                }),
                continuation: None,
                retry_delay_ms: 1000,
                max_attempts: 1,
                retry_policy: None
            })
            .await
            .is_err()
    );
    assert!(matches!(
        server.state.automation_observation(&session_id).await,
        vibe_core::automation::Observation::Unknown
    ));
    assert!(
        !server
            .state
            .pending_interactions(session_id)
            .await
            .unwrap()
            .available
    );
    assert!(!home.join("UNEXPECTED_DEFAULT_CONNECTION").exists());
}

#[tokio::test]
async fn isolated_workspace_has_verified_empty_external_catalog_without_native_probe() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("external-catalog-empty").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let listing = server.state.workspace_list().await.unwrap();
    assert!(listing.terminals.is_empty());
    assert!(listing.external_terminals.unwrap().is_empty());
}

#[tokio::test]
async fn uncertain_host_exclusion_disables_external_probe_without_hiding_verified_embedded_shell() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("external-catalog-uncertain-host").unwrap(),
    )
    .with_tool_programs(
        Some((
            temporary.path().join("never-run-codex"),
            temporary.path().join("codex-home"),
        )),
        None,
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let current = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let (visible, _) = insert_workspace_terminal(
        &server,
        true,
        Some((current.process_id, current.started_at)),
        temporary.path(),
    );
    insert_workspace_terminal(&server, true, None, temporary.path());
    let listing = server.state.workspace_list().await.unwrap();
    assert!(listing.external_terminals.is_none());
    assert_eq!(listing.terminals.len(), 1);
    assert_eq!(listing.terminals[0].terminal.terminal_id, visible);
}

#[tokio::test]
async fn plain_shell_directory_plan_has_no_ai_home_and_invalid_requests_are_definitive() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("plain-shell-plan").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let request = ShellLaunchRequest {
        operation_id: vibe_protocol::OperationId::new(),
        directory: temporary.path().into(),
    };
    let (plan, name) = server
        .state
        .workspace_plan(WorkspaceCreate::ShellDirectory(request.clone()))
        .await
        .unwrap();
    assert_eq!(name, "Shell");
    assert!(plan.shell_first && plan.shell_only);
    assert_eq!(
        plan.working_directory,
        temporary.path().canonicalize().unwrap()
    );
    assert_eq!(plan.workspace, Some((None, None)));
    assert!(plan.tool_home.is_none());
    assert!(plan.arguments.is_empty());
    assert_eq!(plan.shell.as_ref(), Some(&plan.executable));
    let mut invalid = request;
    invalid.directory = PathBuf::from("relative");
    assert!(
        server
            .state
            .workspace_create(WorkspaceCreate::ShellDirectory(invalid.clone()))
            .await
            .is_err()
    );
    assert_eq!(
        server
            .state
            .workspace_operation(invalid.operation_id)
            .unwrap()
            .state,
        ConversationLaunchState::Failed
    );
    assert_eq!(
        server
            .state
            .workspace_create(WorkspaceCreate::ShellDirectory(invalid))
            .await
            .unwrap()
            .state,
        ConversationLaunchState::Failed
    );
    assert!(
        server
            .state
            .list_projects(None)
            .unwrap()
            .projects
            .is_empty()
    );
}

#[tokio::test]
async fn antigravity_and_pi_launch_in_the_builtin_terminal_with_their_native_home() {
    // ADR0387: launch-only tools start shell-first with their own home variable and no
    // Codex/Claude-specific arguments, and a saved model configuration is rejected.
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let program = |name: &str| {
        let path = root.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        path
    };
    let agy_home = root.join(".gemini").join("antigravity-cli");
    let pi_home = root.join("pi-agent");
    std::fs::create_dir(&pi_home).unwrap();
    let config = ServiceConfig::isolated(
        root.join("state"),
        LocalEndpoint::parse("launch-only-plan").unwrap(),
    )
    .with_launch_only_programs(
        Some((program("agy"), agy_home.clone())),
        Some((program("pi"), pi_home.clone())),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let tools = server.state.list_projects(None).unwrap().tools;
    assert_eq!(
        tools
            .iter()
            .map(|t| (t.tool, t.available))
            .collect::<Vec<_>>(),
        vec![
            (vibe_protocol::ToolKind::Codex, false),
            (vibe_protocol::ToolKind::Claude, false),
            (vibe_protocol::ToolKind::Antigravity, true),
            (vibe_protocol::ToolKind::Pi, true),
        ]
    );
    for (tool, home, label) in [
        (
            vibe_protocol::ToolKind::Antigravity,
            &agy_home,
            "Antigravity CLI",
        ),
        (vibe_protocol::ToolKind::Pi, &pi_home, "pi"),
    ] {
        let request = ConversationLaunchRequest {
            operation_id: vibe_protocol::OperationId::new(),
            project_id: None,
            workspace_root_id: None,
            directory: Some(root.clone()),
            tool,
            model_config: None,
            config_source: None,
        };
        let (plan, name) = server
            .state
            .workspace_plan(WorkspaceCreate::Ai(request.clone()))
            .await
            .unwrap();
        assert_eq!(
            name,
            format!("{label} · {}", root.file_name().unwrap().to_string_lossy())
        );
        assert!(plan.shell_first && !plan.shell_only);
        assert!(plan.arguments.is_empty());
        assert_eq!(plan.tool_home, Some((tool, (*home).clone())));
        assert_eq!(plan.workspace, Some((Some(tool), None)));
        let mut saved = request;
        saved.operation_id = vibe_protocol::OperationId::new();
        saved.model_config = Some(vibe_protocol::ModelConfigSelection {
            config_id: uuid::Uuid::new_v4(),
            revision: vibe_protocol::Revision::new(1),
        });
        assert!(
            server
                .state
                .workspace_plan(WorkspaceCreate::Ai(saved))
                .await
                .is_err()
        );
    }
    assert!(
        server
            .state
            .tool_runtimes(vibe_protocol::ToolKind::Antigravity)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn unassociated_plain_shell_stays_in_workspace_list_across_database_reopen() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("plain-shell-list").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let current = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let (terminal_id, generation) = insert_workspace_terminal(
        &server,
        true,
        Some((current.process_id, current.started_at)),
        temporary.path(),
    );
    for listing in [
        server.state.workspace_list().await.unwrap(),
        server.state.workspace_list().await.unwrap(),
    ] {
        let terminal = listing
            .terminals
            .iter()
            .find(|row| row.terminal.terminal_id == terminal_id)
            .unwrap();
        assert_eq!(terminal.terminal.host_generation, generation);
        assert!(terminal.tool.is_none());
        assert!(terminal.linked_session_id.is_none());
        assert!(terminal.active_session_id.is_none());
    }
    let reopened = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let listing = reopened.state.workspace_list().await.unwrap();
    assert!(
        listing
            .terminals
            .iter()
            .any(|row| row.terminal.terminal_id == terminal_id
                && row.terminal.host_generation == generation
                && row.tool.is_none())
    );
}

#[test]
fn files_are_sorted_bounded_and_open_any_regular_file_without_following_links() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("README.md"), "example").unwrap();
    std::fs::write(root.join("danger.cmd"), "never run").unwrap();
    for name in [".gitignore", ".DS_Store", "Dockerfile", "unknown.custom"] {
        std::fs::write(root.join(name), "example").unwrap();
    }
    #[cfg(target_os = "macos")]
    std::os::unix::fs::symlink("/", root.join("outside")).unwrap();
    let result = read_files(&root, "", 0, WORKSPACE_FILES_DEFAULT_LIMIT).unwrap();
    assert_eq!(result.entries[0].name, "src");
    assert!(
        result
            .entries
            .iter()
            .any(|entry| entry.name == "README.md" && entry.openable)
    );
    assert!(
        result
            .entries
            .iter()
            .any(|entry| entry.name == "danger.cmd" && entry.openable)
    );
    assert!(
        result
            .entries
            .iter()
            .all(|entry| entry.directory || entry.openable)
    );
    for name in [".gitignore", ".DS_Store", "Dockerfile", "unknown.custom"] {
        assert!(
            result
                .entries
                .iter()
                .any(|entry| entry.name == name && entry.openable)
        );
    }
    assert!(!result.entries.iter().any(|entry| entry.name == "outside"));
    assert!(!result.has_more);
    assert!(!result.truncated);
    assert!(read_files(&root, "../", 0, 200).is_err());
    assert!(read_files(&root, "README.md", 0, 200).is_err());
}

#[test]
fn files_paginate_in_stable_sorted_order_and_cover_edge_offsets() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    for number in 0..1005 {
        std::fs::write(root.join(format!("{number:04}.txt")), "").unwrap();
    }

    let first = read_files(&root, "", 0, WORKSPACE_FILES_DEFAULT_LIMIT).unwrap();
    assert_eq!(first.entries.len(), 200);
    assert_eq!(first.entries[0].name, "0000.txt");
    assert_eq!(first.entries[199].name, "0199.txt");
    assert!(first.has_more && first.truncated);

    let second = read_files(&root, "", 200, 200).unwrap();
    assert_eq!(second.entries.len(), 200);
    assert_eq!(second.entries[0].name, "0200.txt");
    assert!(second.has_more);

    let tail = read_files(&root, "", 1000, 200).unwrap();
    assert_eq!(tail.entries.len(), 5);
    assert!(!tail.has_more && !tail.truncated);

    let beyond = read_files(&root, "", 5000, 200).unwrap();
    assert!(beyond.entries.is_empty());
    assert!(!beyond.has_more);
}

#[test]
fn file_page_normalizes_defaults_and_caps_limit() {
    assert_eq!(file_page(None, None), (0, WORKSPACE_FILES_DEFAULT_LIMIT));
    assert_eq!(
        file_page(None, Some(WORKSPACE_FILES_MAX_LIMIT + 10_000)),
        (0, WORKSPACE_FILES_MAX_LIMIT)
    );
    assert_eq!(file_page(Some(7), Some(0)), (7, 1));
    assert_eq!(file_page(Some(7), Some(10)), (7, 10));
}

fn file_request(path: &str) -> WorkspaceFileRequest {
    serde_json::from_value(serde_json::json!({
        "target": { "kind": "terminal", "terminal_id": vibe_protocol::TerminalId::new(), "host_generation": vibe_protocol::HostGeneration::new() },
        "relative_path": path
    })).unwrap()
}

#[test]
fn directory_snapshot_reuses_pages_refreshes_and_rejects_expired_or_foreign_ids() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    std::fs::write(root.join("a.txt"), "").unwrap();
    std::fs::write(root.join("c.txt"), "").unwrap();
    let mut request = file_request("");
    request.limit = Some(1);
    let mut cache = FileSnapshotCache::default();
    let now = std::time::Instant::now();
    let first = cache.read_at(&root, &request, now).unwrap();
    assert_eq!(first.entries[0].name, "a.txt");
    std::fs::write(root.join("b.txt"), "").unwrap();
    request.offset = Some(1);
    request.snapshot_id.clone_from(&first.snapshot_id);
    let second = cache.read_at(&root, &request, now).unwrap();
    assert_eq!(second.entries[0].name, "c.txt");
    assert!(!second.has_more);
    assert!(cache.read_at(&root, &file_request(""), now).is_ok());
    let mut foreign = file_request("");
    foreign.snapshot_id.clone_from(&first.snapshot_id);
    assert!(cache.read_at(&root, &foreign, now).is_err());
    assert!(
        cache
            .read_at(&root, &request, now + Duration::from_secs(16))
            .is_err()
    );
    request.snapshot_id = None;
    request.refresh = Some(true);
    let refreshed = cache
        .read_at(&root, &request, now + Duration::from_secs(16))
        .unwrap();
    assert_eq!(refreshed.entries[0].name, "b.txt");
    assert_ne!(refreshed.snapshot_id, first.snapshot_id);
}

#[test]
fn directory_noise_is_filtered_before_pagination_without_hiding_dotfiles() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    for directory in [".git", "node_modules", "target", "src", ".github"] {
        std::fs::create_dir(root.join(directory)).unwrap();
    }
    std::fs::write(root.join(".gitignore"), "").unwrap();
    let mut request = file_request("");
    request.hide_noise = Some(true);
    request.limit = Some(2);
    let mut cache = FileSnapshotCache::default();
    let first = cache
        .read_at(&root, &request, std::time::Instant::now())
        .unwrap();
    assert_eq!(
        first
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        [".github", "src"]
    );
    assert!(first.has_more);
    request.snapshot_id = first.snapshot_id;
    request.offset = Some(2);
    let tail = cache
        .read_at(&root, &request, std::time::Instant::now())
        .unwrap();
    assert_eq!(tail.entries[0].name, ".gitignore");
    assert!(!tail.has_more);
    request.snapshot_id = None;
    request.hide_noise = Some(false);
    request.offset = None;
    request.limit = Some(200);
    assert_eq!(
        cache
            .read_at(&root, &request, std::time::Instant::now())
            .unwrap()
            .entries
            .len(),
        6
    );
}

#[test]
fn directory_cache_capacity_and_scan_budgets_are_bounded() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let mut cache = FileSnapshotCache::default();
    for _index in 0..20 {
        cache
            .read_at(&root, &file_request(""), std::time::Instant::now())
            .unwrap();
    }
    assert_eq!(cache.snapshots.len(), 16);
    assert!(check_file_scan_budget(20_001, 0, 0, Duration::ZERO).is_err());
    assert!(check_file_scan_budget(1, 10_001, 0, Duration::ZERO).is_err());
    assert!(check_file_scan_budget(1, 1, 2 * 1024 * 1024 + 1, Duration::ZERO).is_err());
    assert!(check_file_scan_budget(1, 1, 0, Duration::from_secs(3)).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn cached_directory_never_bypasses_link_revalidation() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    let mut request = file_request("src");
    let mut cache = FileSnapshotCache::default();
    let first = cache
        .read_at(&root, &request, std::time::Instant::now())
        .unwrap();
    std::fs::remove_dir(root.join("src")).unwrap();
    std::os::unix::fs::symlink("/", root.join("src")).unwrap();
    request.snapshot_id = first.snapshot_id;
    assert!(
        cache
            .read_at(&root, &request, std::time::Instant::now())
            .is_err()
    );
}

#[tokio::test]
async fn metadata_and_receipts_survive_reopen_and_failed_launch_never_replays() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-test").unwrap(),
    );
    let platform = Arc::new(vibe_platform::testing::FakePlatform::new());
    let server = ServiceServer::bind(platform, &config).await.unwrap();
    let request = ConversationLaunchRequest {
        operation_id: vibe_protocol::OperationId::new(),
        project_id: Some(uuid::Uuid::new_v4()),
        workspace_root_id: None,
        directory: None,
        tool: vibe_protocol::ToolKind::Codex,
        model_config: None,
        config_source: None,
    };
    assert!(
        server
            .state
            .workspace_create(WorkspaceCreate::Ai(request.clone()))
            .await
            .is_err()
    );
    assert_eq!(
        server
            .state
            .workspace_operation(request.operation_id)
            .unwrap()
            .state,
        ConversationLaunchState::Failed
    );
    assert!(
        server
            .state
            .workspace_list()
            .await
            .unwrap()
            .terminals
            .is_empty()
    );
    assert_eq!(
        server
            .state
            .workspace_create(WorkspaceCreate::Ai(request.clone()))
            .await
            .unwrap()
            .state,
        ConversationLaunchState::Failed
    );
    let mut changed = request.clone();
    changed.tool = vibe_protocol::ToolKind::Claude;
    assert!(
        server
            .state
            .workspace_create(WorkspaceCreate::Ai(changed))
            .await
            .is_err()
    );
    let id = vibe_protocol::TerminalId::new();
    let generation = vibe_protocol::HostGeneration::new();
    {
        let database = server.state.database.lock().unwrap();
        WorkspaceRepository::new(&database)
            .save(&WorkspaceTerminalRecord {
                integration: vibe_protocol::TerminalIntegration::Legacy,
                terminal_id: id,
                host_generation: generation,
                tool: Some(vibe_protocol::ToolKind::Codex),
                tool_home: None,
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
    drop(server);
    let platform = Arc::new(vibe_platform::testing::FakePlatform::new());
    let restarted = ServiceServer::bind(platform, &config).await.unwrap();
    assert_eq!(
        restarted
            .state
            .workspace_operation(request.operation_id)
            .unwrap()
            .state,
        ConversationLaunchState::Failed
    );
    assert!(restarted.state.workspace_metadata(id, generation).is_ok());
    assert!(
        restarted
            .state
            .workspace_metadata(id, vibe_protocol::HostGeneration::new())
            .is_err()
    );
}

#[tokio::test]
async fn unknown_create_receipt_is_query_only_and_never_spawns() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-unknown").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let request = ConversationLaunchRequest {
        operation_id: vibe_protocol::OperationId::new(),
        project_id: Some(uuid::Uuid::new_v4()),
        workspace_root_id: None,
        directory: None,
        tool: vibe_protocol::ToolKind::Codex,
        model_config: None,
        config_source: None,
    };
    server
        .state
        .begin_or_replay(
            "workspace.launch",
            "workspace.launch",
            None,
            request.operation_id,
            &request,
        )
        .unwrap();
    server.state.resolve_unknown(request.operation_id).unwrap();
    assert_eq!(
        server
            .state
            .workspace_create(WorkspaceCreate::Ai(request))
            .await
            .unwrap()
            .state,
        ConversationLaunchState::OutcomeUnknown
    );
    assert!(
        server
            .state
            .workspace_list()
            .await
            .unwrap()
            .terminals
            .is_empty()
    );
}

#[tokio::test]
async fn local_workspace_requires_a_business_client() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-auth").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let request = Request::new("workspace.list", serde_json::json!({})).unwrap();
    assert!(matches!(
        dispatch(&request, None, &server.state).await,
        Response::Failure(_)
    ));
    let reveal = Request::new(
        "workspace.reveal_file",
        serde_json::to_value(file_request("")).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        dispatch(&reveal, None, &server.state).await,
        Response::Failure(_)
    ));
    let open_with = Request::new(
        "workspace.open_file_with",
        serde_json::to_value(file_request("README.md")).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        dispatch(&open_with, None, &server.state).await,
        Response::Failure(_)
    ));
}

async fn assert_open_with_guards(
    state: &ServiceState,
    target: WorkspaceTarget,
    project: &std::path::Path,
) {
    let mut request = file_request("README.md");
    request.target = target;
    let path = state.workspace_openable_path(&request).await.unwrap();
    for relative in ["script.sh", ".gitignore", "Dockerfile", "unknown.custom"] {
        std::fs::write(project.join(relative), "never launch during tests").unwrap();
        let mut allowed = request.clone();
        allowed.relative_path = relative.into();
        assert!(state.workspace_openable_path(&allowed).await.is_ok());
    }
    for relative in ["", "../README.md", "missing.md"] {
        let mut rejected = request.clone();
        rejected.relative_path = relative.into();
        assert!(state.workspace_open_file_with(rejected).await.is_err());
    }
    let mut outdated = request.clone();
    match &mut outdated.target {
        WorkspaceTarget::Terminal {
            host_generation, ..
        } => *host_generation = vibe_protocol::HostGeneration::new(),
        WorkspaceTarget::Root { root_id } => *root_id = WorkspaceRootId::new(),
        WorkspaceTarget::Session { .. } | WorkspaceTarget::LocalFile { .. } => {}
    }
    assert!(state.workspace_open_file_with(outdated).await.is_err());
    {
        let _active = FILE_APPLICATION_PICKER.try_lock().unwrap();
        assert!(
            state
                .workspace_open_file_with(request.clone())
                .await
                .is_err()
        );
    }
    let mut injected = serde_json::to_value(&request).unwrap();
    injected["application"] = serde_json::json!("/arbitrary/program");
    assert!(serde_json::from_value::<WorkspaceFileRequest>(injected).is_err());
    std::fs::remove_file(&path).unwrap();
    assert!(state.workspace_openable_path(&request).await.is_err());
    #[cfg(target_os = "macos")]
    {
        std::os::unix::fs::symlink("/etc/hosts", &path).unwrap();
        assert!(state.workspace_openable_path(&request).await.is_err());
    }
}

#[tokio::test]
async fn files_use_the_recorded_directory_after_the_host_has_ended() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("README.md"), "still readable").unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-files-ended").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let id = vibe_protocol::TerminalId::new();
    let generation = vibe_protocol::HostGeneration::new();
    {
        let database = server.state.database.lock().unwrap();
        let terminals = TerminalRepository::new(&database);
        let created = terminals
            .create_with_host(&NewTerminal {
                terminal_id: id,
                host_generation: generation,
                backend: TerminalBackend::ManagedHost,
                endpoint: "test-host".into(),
                process_id: Some(4_294_967_000),
                process_started_at: Some(1),
                display_name: "Shell".into(),
                working_directory: project.to_string_lossy().into_owned(),
                command: "sh".into(),
            })
            .unwrap();
        terminals
            .update_state(id, created.revision, TerminalState::Ended)
            .unwrap();
        WorkspaceRepository::new(&database)
            .save(&WorkspaceTerminalRecord {
                integration: vibe_protocol::TerminalIntegration::Legacy,
                terminal_id: id,
                host_generation: generation,
                tool: None,
                tool_home: None,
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

    let files = server
        .state
        .workspace_files(WorkspaceFileRequest {
            target: WorkspaceTarget::Terminal {
                terminal_id: id,
                host_generation: generation,
            },
            relative_path: String::new(),
            offset: None,
            limit: None,
            hide_noise: None,
            refresh: None,
            snapshot_id: None,
        })
        .await
        .unwrap();
    assert!(
        files
            .entries
            .iter()
            .any(|entry| entry.name == "README.md" && entry.openable)
    );
    assert_open_with_guards(
        &server.state,
        WorkspaceTarget::Terminal {
            terminal_id: id,
            host_generation: generation,
        },
        &project,
    )
    .await;
}

#[tokio::test]
async fn list_marks_terminals_ended_when_the_host_process_is_gone_or_changed() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-ended-scan").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let current = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let ids = [
        vibe_protocol::TerminalId::new(),
        vibe_protocol::TerminalId::new(),
    ];
    {
        let database = server.state.database.lock().unwrap();
        let terminals = TerminalRepository::new(&database);
        let metadata = WorkspaceRepository::new(&database);
        for (index, id) in ids.into_iter().enumerate() {
            let generation = vibe_protocol::HostGeneration::new();
            let process = if index == 0 {
                (4_294_967_000, 1)
            } else {
                (current.process_id, current.started_at.saturating_add(1))
            };
            let created = terminals
                .create_with_host(&NewTerminal {
                    terminal_id: id,
                    host_generation: generation,
                    backend: TerminalBackend::ManagedHost,
                    endpoint: format!("test-host-{index}"),
                    process_id: Some(process.0),
                    process_started_at: Some(process.1),
                    display_name: "Shell".into(),
                    working_directory: temporary.path().to_string_lossy().into_owned(),
                    command: "sh".into(),
                })
                .unwrap();
            terminals
                .update_state(id, created.revision, TerminalState::Running)
                .unwrap();
            metadata
                .save(&WorkspaceTerminalRecord {
                    integration: vibe_protocol::TerminalIntegration::Legacy,
                    terminal_id: id,
                    host_generation: generation,
                    tool: None,
                    tool_home: None,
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
    }

    assert!(
        server
            .state
            .workspace_list()
            .await
            .unwrap()
            .terminals
            .is_empty()
    );

    let database = server.state.database.lock().unwrap();
    let terminals = TerminalRepository::new(&database);
    for id in ids {
        assert_eq!(terminals.get(id).unwrap().state, TerminalState::Ended);
    }
}

#[tokio::test]
async fn embedded_terminal_metadata_binds_one_generation_and_rejects_stale_writes() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-link-metadata").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let id = vibe_protocol::TerminalId::new();
    let generation = vibe_protocol::HostGeneration::new();
    let stale = vibe_protocol::HostGeneration::new();
    let session =
        vibe_protocol::ToolSessionId::parse(format!("codex:012345abcdef:{}", uuid::Uuid::new_v4()))
            .unwrap();
    {
        let database = server.state.database.lock().unwrap();
        let metadata = WorkspaceRepository::new(&database);
        metadata
            .save(&WorkspaceTerminalRecord {
                integration: vibe_protocol::TerminalIntegration::Legacy,
                terminal_id: id,
                host_generation: generation,
                tool: Some(vibe_protocol::ToolKind::Codex),
                tool_home: None,
                context_session_id: None,
                child_process_id: None,
                child_process_started_at: None,
                linked_session_id: None,
                shell_first: false,
                active_session_id: None,
                associated_session_ids: Vec::new(),
            })
            .unwrap();
        metadata
            .bind_child_process(id, generation, 42, 1_700_000_000)
            .unwrap();
        metadata.link_session(id, generation, &session).unwrap();
        assert!(metadata.bind_child_process(id, stale, 43, 1).is_err());
        assert!(metadata.link_session(id, stale, &session).is_err());
    }
    let database = server.state.database.lock().unwrap();
    let record = WorkspaceRepository::new(&database)
        .get(id)
        .unwrap()
        .unwrap();
    assert_eq!(record.child_process_id, Some(42));
    assert_eq!(record.child_process_started_at, Some(1_700_000_000));
    assert_eq!(record.linked_session_id, Some(session));
}

#[tokio::test]
async fn end_closes_a_terminal_whose_host_already_exited_and_stays_idempotent() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-end-missing-host").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let id = vibe_protocol::TerminalId::new();
    let generation = vibe_protocol::HostGeneration::new();
    {
        let database = server.state.database.lock().unwrap();
        let terminals = TerminalRepository::new(&database);
        let created = terminals
            .create_with_host(&NewTerminal {
                terminal_id: id,
                host_generation: generation,
                backend: TerminalBackend::ManagedHost,
                endpoint: "missing-host".into(),
                process_id: Some(4_294_967_000),
                process_started_at: Some(1),
                display_name: "Codex".into(),
                working_directory: temporary.path().to_string_lossy().into_owned(),
                command: "codex".into(),
            })
            .unwrap();
        terminals
            .update_state(id, created.revision, TerminalState::Running)
            .unwrap();
        WorkspaceRepository::new(&database)
            .save(&WorkspaceTerminalRecord {
                integration: vibe_protocol::TerminalIntegration::Legacy,
                terminal_id: id,
                host_generation: generation,
                tool: Some(vibe_protocol::ToolKind::Codex),
                tool_home: None,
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

    for _ in 0..2 {
        let ended = server
            .state
            .end_terminal(TerminalEndRequest {
                terminal_id: id,
                host_generation: generation,
                operation_id: vibe_protocol::OperationId::new(),
            })
            .await
            .expect("an exited Host must still be closable");
        assert!(ended.accepted);
        let database = server.state.database.lock().unwrap();
        assert_eq!(
            TerminalRepository::new(&database).get(id).unwrap().state,
            TerminalState::Ended
        );
    }
}

#[tokio::test]
async fn end_rejects_a_terminal_that_is_still_starting() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-end-creating").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let id = vibe_protocol::TerminalId::new();
    let generation = vibe_protocol::HostGeneration::new();
    {
        let database = server.state.database.lock().unwrap();
        TerminalRepository::new(&database)
            .create_with_host(&NewTerminal {
                terminal_id: id,
                host_generation: generation,
                backend: TerminalBackend::ManagedHost,
                endpoint: "starting-host".into(),
                process_id: Some(4_294_967_000),
                process_started_at: Some(1),
                display_name: "Codex".into(),
                working_directory: temporary.path().to_string_lossy().into_owned(),
                command: "codex".into(),
            })
            .unwrap();
    }
    let error = server
        .state
        .end_terminal(TerminalEndRequest {
            terminal_id: id,
            host_generation: generation,
            operation_id: vibe_protocol::OperationId::new(),
        })
        .await
        .expect_err("ending a starting terminal must not race the launch");
    assert_eq!(error.code, ErrorCode::Conflict);
}

#[tokio::test]
async fn workspace_status_projects_legacy_terminals_and_rejects_stale_generations() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-status").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let id = vibe_protocol::TerminalId::new();
    let generation = vibe_protocol::HostGeneration::new();
    {
        let database = server.state.database.lock().unwrap();
        let terminals = TerminalRepository::new(&database);
        let created = terminals
            .create_with_host(&NewTerminal {
                terminal_id: id,
                host_generation: generation,
                backend: TerminalBackend::ManagedHost,
                endpoint: "legacy-host".into(),
                process_id: Some(4_294_967_000),
                process_started_at: Some(1),
                display_name: "Legacy".into(),
                working_directory: temporary.path().to_string_lossy().into_owned(),
                command: "codex".into(),
            })
            .unwrap();
        terminals
            .update_state(id, created.revision, TerminalState::Running)
            .unwrap();
        WorkspaceRepository::new(&database)
            .save(&WorkspaceTerminalRecord {
                integration: vibe_protocol::TerminalIntegration::Legacy,
                terminal_id: id,
                host_generation: generation,
                tool: Some(vibe_protocol::ToolKind::Codex),
                tool_home: None,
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

    let result = server
        .state
        .workspace_status(WorkspaceStatusRequest {
            terminal_id: id,
            host_generation: generation,
        })
        .await
        .unwrap();
    assert_eq!(result.terminal_id, id);
    assert_eq!(result.host_generation, generation);
    assert!(!result.shell_first);
    assert!(result.host.is_none());

    let stale = server
        .state
        .workspace_status(WorkspaceStatusRequest {
            terminal_id: id,
            host_generation: vibe_protocol::HostGeneration::new(),
        })
        .await
        .expect_err("a stale generation must not read another Host");
    assert_eq!(stale.code, ErrorCode::StaleTarget);
}

fn insert_workspace_terminal(
    server: &ServiceServer,
    shell_first: bool,
    process: Option<(u32, u64)>,
    working_directory: &std::path::Path,
) -> (vibe_protocol::TerminalId, vibe_protocol::HostGeneration) {
    let id = vibe_protocol::TerminalId::new();
    let generation = vibe_protocol::HostGeneration::new();
    let (process_id, process_started_at) = match process {
        Some((process_id, started_at)) => (Some(process_id), Some(started_at)),
        None => (None, None),
    };
    let database = server.state.database.lock().unwrap();
    let terminals = TerminalRepository::new(&database);
    let created = terminals
        .create_with_host(&NewTerminal {
            terminal_id: id,
            host_generation: generation,
            backend: TerminalBackend::ManagedHost,
            endpoint: format!("test-host-{id}"),
            process_id,
            process_started_at,
            display_name: "Shell".into(),
            working_directory: working_directory.to_string_lossy().into_owned(),
            command: "sh".into(),
        })
        .unwrap();
    terminals
        .update_state(id, created.revision, TerminalState::Running)
        .unwrap();
    WorkspaceRepository::new(&database)
        .save(&WorkspaceTerminalRecord {
            integration: vibe_protocol::TerminalIntegration::Legacy,
            terminal_id: id,
            host_generation: generation,
            tool: None,
            tool_home: None,
            context_session_id: None,
            child_process_id: None,
            child_process_started_at: None,
            linked_session_id: None,
            shell_first,
            active_session_id: None,
            associated_session_ids: Vec::new(),
        })
        .unwrap();
    (id, generation)
}

#[test]
fn reclaim_policy_requires_every_idle_evidence_and_full_service_grace() {
    let day = SHELL_FIRST_IDLE_RECLAIM_AFTER;
    let base = ReclaimEvidence {
        service_uptime: day,
        client_idle: Some(day),
        io_idle: Some(day),
        foreground: Some(HostForeground::Shell),
        associated_ai_live: Some(false),
        prior_outcome_unknown: false,
    };
    assert_eq!(reclaim_decision(&base), ReclaimDecision::Reclaim);

    let short = Duration::from_secs(day.as_secs() - 1);
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            service_uptime: short,
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::ServiceGrace)
    );
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            client_idle: Some(short),
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::ClientIdle)
    );
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            io_idle: Some(short),
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::IoIdle)
    );
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            client_idle: None,
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::ClientIdle)
    );
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            io_idle: None,
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::IoIdle)
    );
}

#[test]
fn reclaim_policy_never_reclaims_tool_unknown_or_unresolved_identity() {
    let day = SHELL_FIRST_IDLE_RECLAIM_AFTER;
    let base = ReclaimEvidence {
        service_uptime: day,
        client_idle: Some(day),
        io_idle: Some(day),
        foreground: Some(HostForeground::Shell),
        associated_ai_live: Some(false),
        prior_outcome_unknown: false,
    };
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            foreground: Some(HostForeground::Tool),
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::ForegroundTool)
    );
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            foreground: Some(HostForeground::Unknown),
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::ForegroundUnknown)
    );
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            foreground: None,
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::ForegroundUnknown)
    );
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            associated_ai_live: Some(true),
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::AssociatedAiAlive)
    );
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            associated_ai_live: None,
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::AssociatedAiUnknown)
    );
    assert_eq!(
        reclaim_decision(&ReclaimEvidence {
            prior_outcome_unknown: true,
            ..base
        }),
        ReclaimDecision::Skip(ReclaimSkipReason::PriorOutcomeUnknown)
    );
}

#[test]
fn capacity_slot_only_frees_a_running_host_that_is_provably_gone() {
    use ShellFirstCapacitySlot::{Occupied, Reclaimable};
    assert_eq!(
        shell_first_capacity_slot(TerminalState::Running, HostLiveness::Alive),
        Occupied
    );
    assert_eq!(
        shell_first_capacity_slot(TerminalState::Running, HostLiveness::Unverified),
        Occupied
    );
    assert_eq!(
        shell_first_capacity_slot(TerminalState::Running, HostLiveness::Gone),
        Reclaimable
    );
    assert_eq!(
        shell_first_capacity_slot(TerminalState::Creating, HostLiveness::Gone),
        Occupied
    );
    assert_eq!(
        shell_first_capacity_slot(TerminalState::Unknown, HostLiveness::Gone),
        Occupied
    );
    assert_eq!(
        shell_first_capacity_slot(TerminalState::Ended, HostLiveness::Alive),
        Reclaimable
    );
}

#[test]
fn capacity_limit_is_inclusive_of_thirty_two_live_terminals() {
    assert!(!shell_first_capacity_exceeded(0));
    assert!(!shell_first_capacity_exceeded(
        SHELL_FIRST_TERMINAL_LIMIT - 1
    ));
    assert!(shell_first_capacity_exceeded(SHELL_FIRST_TERMINAL_LIMIT));
    assert!(shell_first_capacity_exceeded(
        SHELL_FIRST_TERMINAL_LIMIT + 1
    ));
}

#[tokio::test]
async fn capacity_allows_the_sixty_fourth_terminal_and_rejects_the_sixty_fifth() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-capacity").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let current = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let process = Some((current.process_id, current.started_at));
    for _ in 0..(SHELL_FIRST_TERMINAL_LIMIT - 1) {
        insert_workspace_terminal(&server, true, process, temporary.path());
    }
    server
        .state
        .ensure_shell_first_capacity()
        .await
        .expect("63 live terminals leave room for one more");
    insert_workspace_terminal(&server, true, process, temporary.path());
    let error = server
        .state
        .ensure_shell_first_capacity()
        .await
        .expect_err("64 live terminals must reject a new one");
    assert_eq!(error.code, ErrorCode::CapacityExceeded);
    assert!(error.message.contains("64"));

    let database = server.state.database.lock().unwrap();
    for record in TerminalRepository::new(&database).list().unwrap() {
        assert_eq!(
            record.state,
            TerminalState::Running,
            "rejecting a launch must never kill an existing shell"
        );
    }
}

#[tokio::test]
async fn capacity_rejection_is_a_failed_operation_with_an_actionable_code() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-capacity-operation").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let current = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let process = Some((current.process_id, current.started_at));
    let mut target = None;
    for _ in 0..SHELL_FIRST_TERMINAL_LIMIT {
        target = Some(insert_workspace_terminal(
            &server,
            true,
            process,
            temporary.path(),
        ));
    }
    let (terminal_id, host_generation) = target.unwrap();
    let operation_id = vibe_protocol::OperationId::new();
    let result = server
        .state
        .workspace_create(WorkspaceCreate::Shell(WorkspaceShellRequest {
            operation_id,
            target: WorkspaceTarget::Terminal {
                terminal_id,
                host_generation,
            },
            relative_path: None,
        }))
        .await
        .expect(
            "a full capacity must surface as a failed operation, not an unknown transport error",
        );
    assert_eq!(result.state, ConversationLaunchState::Failed);
    assert_eq!(result.error.as_deref(), Some("capacity_exceeded"));
    assert!(result.terminal.is_none());

    let queried = server
        .state
        .workspace_operation(operation_id)
        .expect("the failed operation must be replayable");
    assert_eq!(queried.state, ConversationLaunchState::Failed);
    assert_eq!(queried.error.as_deref(), Some("capacity_exceeded"));
}

#[tokio::test]
async fn legacy_terminals_do_not_occupy_shell_first_capacity() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-legacy-capacity").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let current = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let process = Some((current.process_id, current.started_at));
    for _ in 0..SHELL_FIRST_TERMINAL_LIMIT {
        insert_workspace_terminal(&server, false, process, temporary.path());
    }
    server
        .state
        .ensure_shell_first_capacity()
        .await
        .expect("legacy terminals are outside the shell-first cap");
}

#[tokio::test]
async fn a_gone_host_frees_its_slot_and_is_marked_ended() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-gone-capacity").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let current = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let process = Some((current.process_id, current.started_at));
    let gone = insert_workspace_terminal(&server, true, Some((4_294_967_000, 1)), temporary.path());
    for _ in 1..SHELL_FIRST_TERMINAL_LIMIT {
        insert_workspace_terminal(&server, true, process, temporary.path());
    }
    server
        .state
        .ensure_shell_first_capacity()
        .await
        .expect("a provably gone Host frees its slot");
    let database = server.state.database.lock().unwrap();
    assert_eq!(
        TerminalRepository::new(&database)
            .get(gone.0)
            .unwrap()
            .state,
        TerminalState::Ended
    );
}

#[tokio::test]
async fn sweep_retires_a_gone_host_and_forgets_its_activity() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-gone-sweep").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let (id, generation) =
        insert_workspace_terminal(&server, true, Some((4_294_967_000, 1)), temporary.path());
    server.state.note_terminal_contact(id, generation);
    assert!(
        server
            .state
            .terminal_activity_snapshot(id, generation)
            .is_some()
    );
    server.state.sweep_idle_shell_first_terminals().await;
    let database = server.state.database.lock().unwrap();
    assert_eq!(
        TerminalRepository::new(&database).get(id).unwrap().state,
        TerminalState::Ended
    );
    drop(database);
    assert!(
        server
            .state
            .terminal_activity_snapshot(id, generation)
            .is_none()
    );
}

#[tokio::test]
async fn sweep_keeps_a_live_terminal_inside_the_service_grace_period() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-grace-sweep").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let current = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let (id, generation) = insert_workspace_terminal(
        &server,
        true,
        Some((current.process_id, current.started_at)),
        temporary.path(),
    );
    server.state.note_terminal_contact(id, generation);
    server.state.sweep_idle_shell_first_terminals().await;
    let database = server.state.database.lock().unwrap();
    assert_eq!(
        TerminalRepository::new(&database).get(id).unwrap().state,
        TerminalState::Running
    );
    drop(database);
    assert!(
        server
            .state
            .terminal_activity_snapshot(id, generation)
            .is_some()
    );
}

#[tokio::test]
async fn confirmed_whole_tree_termination_marks_ended_and_forgets_activity() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-complete-termination").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let current = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let (id, generation) = insert_workspace_terminal(
        &server,
        true,
        Some((current.process_id, current.started_at)),
        temporary.path(),
    );
    server.state.note_terminal_contact(id, generation);
    let record = {
        let database = server.state.database.lock().unwrap();
        TerminalRepository::new(&database).get(id).unwrap()
    };
    assert!(server.state.complete_tree_termination(&record).await);
    let database = server.state.database.lock().unwrap();
    assert_eq!(
        TerminalRepository::new(&database).get(id).unwrap().state,
        TerminalState::Ended
    );
    drop(database);
    assert!(
        server
            .state
            .terminal_activity_snapshot(id, generation)
            .is_none()
    );
}

#[tokio::test]
async fn associated_ai_probe_treats_unresolved_identity_as_unknown() {
    let temporary = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse("workspace-associated-ai").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let mut record = WorkspaceTerminalRecord {
        integration: vibe_protocol::TerminalIntegration::Legacy,
        terminal_id: vibe_protocol::TerminalId::new(),
        host_generation: vibe_protocol::HostGeneration::new(),
        tool: None,
        tool_home: None,
        context_session_id: None,
        child_process_id: None,
        child_process_started_at: None,
        linked_session_id: None,
        shell_first: true,
        active_session_id: None,
        associated_session_ids: Vec::new(),
    };
    assert_eq!(server.state.associated_ai_live(&record), Some(false));
    record.associated_session_ids = vec![
        vibe_protocol::ToolSessionId::parse(format!("codex:012345abcdef:{}", uuid::Uuid::new_v4()))
            .unwrap(),
    ];
    assert_eq!(
        server.state.associated_ai_live(&record),
        None,
        "an association that cannot be resolved must never be treated as dead"
    );
}

#[tokio::test]
async fn pinned_uuid_history_requires_exact_namespace_origin_and_generations() {
    let root = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        root.path().join("state"),
        LocalEndpoint::parse("pinned-history").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let (terminal_id, host_generation) =
        insert_workspace_terminal(&server, true, None, root.path());
    let session_id = vibe_protocol::ToolSessionId::parse(format!(
        "codex:{}:{}",
        vibe_integrations::session_home_digest(root.path()),
        uuid::Uuid::new_v4()
    ))
    .unwrap();
    let generation = uuid::Uuid::new_v4();
    {
        let db = server.state.database.lock().unwrap();
        let repo = WorkspaceRepository::new(&db);
        let mut record = repo.get(terminal_id).unwrap().unwrap();
        record.tool = Some(vibe_protocol::ToolKind::Codex);
        record.tool_home = Some((
            vibe_protocol::ToolKind::Codex,
            root.path().canonicalize().unwrap(),
        ));
        record.integration = vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
            runtime_generation: generation,
            capabilities: vibe_protocol::PostPromptCapabilities::default(),
            recent: None,
            origins: vec![vibe_protocol::SessionOrigin {
                session_id: session_id.clone(),
                runtime_generation: generation,
            }],
        };
        repo.save(&record).unwrap();
    }
    let request = vibe_protocol::UuidTargetRequest {
        session_id,
        terminal_id,
        host_generation,
        runtime_generation: generation,
    };
    server.state.verify_uuid_read_target(&request).unwrap();
    let mut other = request.clone();
    other.runtime_generation = uuid::Uuid::new_v4();
    assert_eq!(
        server
            .state
            .verify_uuid_read_target(&other)
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    other = request.clone();
    other.host_generation = vibe_protocol::HostGeneration::new();
    assert!(server.state.verify_uuid_read_target(&other).is_err());
    other = request;
    other.session_id =
        vibe_protocol::ToolSessionId::parse(format!("codex:bbbbbbbbbbbb:{}", uuid::Uuid::new_v4()))
            .unwrap();
    assert!(server.state.verify_uuid_read_target(&other).is_err());
}

#[tokio::test]
async fn uuid_interface_keeps_preexisting_legacy_guard_receipt_digests() {
    let root = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        root.path().join("state"),
        LocalEndpoint::parse("old-guard-receipt").unwrap(),
    );
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    let request = vibe_protocol::GuardConfigureRequest {
        operation_id: vibe_protocol::OperationId::new(),
        session_id: vibe_protocol::ToolSessionId::parse(format!(
            "codex:aaaaaaaaaaaa:{}",
            uuid::Uuid::new_v4()
        ))
        .unwrap(),
        enabled: false,
        managed_terminal: None,
        continuation: None,
        retry_delay_ms: 1000,
        max_attempts: 1,
        retry_policy: None,
    };
    // Seed exactly the old struct serialization, before UUID-context endpoints existed.
    assert!(
        server
            .state
            .begin_or_replay(
                "guard.configure",
                request.session_id.as_str(),
                None,
                request.operation_id,
                &request
            )
            .unwrap()
            .is_none()
    );
    let result = vibe_protocol::GuardConfigureResult { guard: None };
    server
        .state
        .resolve_succeeded(request.operation_id, &result)
        .unwrap();
    assert_eq!(server.state.configure_guard(request).await.unwrap(), result);
}

async fn roots_server(temporary: &tempfile::TempDir, name: &str) -> ServiceServer {
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse(name).unwrap(),
    );
    ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap()
}

fn directory_source(path: &std::path::Path) -> WorkspaceRootAddRequest {
    WorkspaceRootAddRequest {
        source: WorkspaceRootSource::Directory {
            path: path.to_path_buf(),
        },
    }
}

fn root_files(root_id: WorkspaceRootId, relative: &str) -> WorkspaceFileRequest {
    WorkspaceFileRequest {
        target: WorkspaceTarget::Root { root_id },
        relative_path: relative.into(),
        offset: None,
        limit: None,
        hide_noise: None,
        refresh: Some(true),
        snapshot_id: None,
    }
}

#[tokio::test]
async fn workspace_roots_require_a_business_client() {
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-roots-auth").await;
    for (method, params) in [
        ("workspace.roots.list", serde_json::json!({})),
        (
            "workspace.roots.add",
            serde_json::json!({ "source": { "kind": "directory", "path": temporary.path() } }),
        ),
        (
            "workspace.roots.remove",
            serde_json::json!({ "root_id": WorkspaceRootId::new() }),
        ),
    ] {
        let request = Request::new(method, params).unwrap();
        assert!(matches!(
            dispatch(&request, None, &server.state).await,
            Response::Failure(_)
        ));
    }
    // ADR0440: only the built-in scratch folder is listed.
    let roots = server.state.workspace_roots().unwrap().roots;
    assert_eq!(roots.len(), 1);
    assert!(roots[0].scratch && roots[0].id == vibe_protocol::SCRATCH_ROOT_ID);
}

#[tokio::test]
async fn workspace_roots_add_canonical_directories_once_and_browse_them() {
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-roots-add").await;
    let project = temporary.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("README.md"), "readable").unwrap();
    std::fs::write(project.join("src/main.rs"), "").unwrap();
    let state = &server.state;
    for rejected in [
        std::path::PathBuf::from("relative/project"),
        project.join("README.md"),
        project.join("missing"),
    ] {
        assert!(
            state
                .workspace_root_add(directory_source(&rejected))
                .await
                .is_err()
        );
    }
    // A non-canonical spelling is stored as the canonical directory.
    let first = state
        .workspace_root_add(directory_source(&project.join("src/..")))
        .await
        .unwrap();
    let canonical = project.canonicalize().unwrap();
    assert!(first.added);
    assert_eq!(first.root.path, canonical);
    assert!(first.root.available);
    let again = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap();
    assert!(!again.added);
    assert_eq!(again.root.id, first.root.id);
    assert_eq!(again.roots.roots.len(), 2); // scratch folder + project
    // A root cannot be re-added from itself.
    assert!(
        state
            .workspace_root_add(WorkspaceRootAddRequest {
                source: WorkspaceRootSource::Target {
                    target: WorkspaceTarget::Root {
                        root_id: first.root.id
                    },
                },
            })
            .await
            .is_err()
    );

    let id = first.root.id;
    let files = state.workspace_files(root_files(id, "")).await.unwrap();
    assert!(
        files
            .entries
            .iter()
            .any(|entry| entry.name == "src" && entry.directory)
    );
    let nested = state.workspace_files(root_files(id, "src")).await.unwrap();
    assert_eq!(nested.entries[0].relative_path, "src/main.rs");
    assert!(state.workspace_files(root_files(id, "../")).await.is_err());
    assert_open_with_guards(state, WorkspaceTarget::Root { root_id: id }, &canonical).await;
}

#[tokio::test]
async fn workspace_root_shell_opens_only_directories_inside_the_root() {
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-roots-shell").await;
    let project = temporary.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("README.md"), "").unwrap();
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;
    let shell = |relative: Option<&str>| {
        WorkspaceCreate::Shell(WorkspaceShellRequest {
            operation_id: vibe_protocol::OperationId::new(),
            target: WorkspaceTarget::Root { root_id: root.id },
            relative_path: relative.map(str::to_owned),
        })
    };
    let (plan, _) = state.workspace_plan(shell(None)).await.unwrap();
    assert_eq!(plan.working_directory, root.path);
    assert!(plan.tool_home.is_none());
    assert_eq!(plan.workspace, Some((None, None)));
    let (plan, _) = state.workspace_plan(shell(Some("src"))).await.unwrap();
    assert_eq!(plan.working_directory, root.path.join("src"));
    for rejected in ["README.md", "../", "missing", "/etc"] {
        assert!(state.workspace_plan(shell(Some(rejected))).await.is_err());
    }
}

#[tokio::test]
async fn workspace_roots_refuse_replaced_deleted_and_removed_directories() {
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-roots-stale").await;
    let project = temporary.path().join("project");
    let other = temporary.path().join("other");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;
    let kept = state
        .workspace_root_add(directory_source(&other))
        .await
        .unwrap()
        .root;
    std::fs::remove_dir(&project).unwrap();
    assert!(
        state
            .workspace_files(root_files(root.id, ""))
            .await
            .is_err()
    );
    let listed = state.workspace_roots().unwrap();
    // ADR0440: the scratch folder is listed first.
    assert!(listed.roots[0].scratch);
    assert!(!listed.roots[1].available);
    assert!(listed.roots[2].available);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&other, &project).unwrap();
        let error = state
            .workspace_files(root_files(root.id, ""))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::StaleTarget);
        assert!(!state.workspace_roots().unwrap().roots[1].available);
    }
    let removed = state.workspace_root_remove(root.id).unwrap();
    assert!(removed.removed);
    assert_eq!(
        removed.roots.roots,
        vec![listed.roots[0].clone(), listed.roots[2].clone()]
    );
    assert!(!state.workspace_root_remove(root.id).unwrap().removed);
    assert_eq!(
        state
            .workspace_files(root_files(root.id, ""))
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    // Removing a root never touches the directory on disk.
    assert!(other.is_dir());
    assert!(state.workspace_files(root_files(kept.id, "")).await.is_ok());
}

#[tokio::test]
async fn workspace_root_can_be_added_from_a_terminal_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-roots-terminal").await;
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let (terminal_id, host_generation) = insert_workspace_terminal(&server, false, None, &project);
    let added = server
        .state
        .workspace_root_add(WorkspaceRootAddRequest {
            source: WorkspaceRootSource::Target {
                target: WorkspaceTarget::Terminal {
                    terminal_id,
                    host_generation,
                },
            },
        })
        .await
        .unwrap();
    assert_eq!(added.root.path, project.canonicalize().unwrap());
    assert!(
        server
            .state
            .workspace_root_add(WorkspaceRootAddRequest {
                source: WorkspaceRootSource::Target {
                    target: WorkspaceTarget::Terminal {
                        terminal_id,
                        host_generation: vibe_protocol::HostGeneration::new(),
                    },
                },
            })
            .await
            .is_err()
    );
}

fn read_request(
    root_id: WorkspaceRootId,
    relative: &str,
) -> vibe_protocol::WorkspaceReadFileRequest {
    vibe_protocol::WorkspaceReadFileRequest {
        target: WorkspaceTarget::Root { root_id },
        relative_path: relative.into(),
        offset: None,
        snapshot_id: None,
    }
}

#[tokio::test]
async fn workspace_read_file_serves_root_files_in_chunks_and_refuses_other_targets() {
    use base64::Engine as _;
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-read-file").await;
    let project = temporary.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
    let big: Vec<u8> = (0..vibe_protocol::WORKSPACE_READ_CHUNK_BYTES + 5)
        .map(|index| b'a' + u8::try_from(index % 26).unwrap())
        .collect();
    std::fs::write(project.join("big.txt"), &big).unwrap();
    std::fs::write(temporary.path().join("outside.txt"), "secret").unwrap();
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;

    let small = state
        .workspace_read_file(read_request(root.id, "src/main.rs"))
        .await
        .unwrap();
    assert_eq!(small.kind, vibe_protocol::WorkspaceFileKind::Text);
    assert!(!small.has_more);
    assert!(small.snapshot_id.is_none());
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&small.data_base64)
            .unwrap(),
        b"fn main() {}\n"
    );

    let first = state
        .workspace_read_file(read_request(root.id, "big.txt"))
        .await
        .unwrap();
    assert!(first.has_more);
    let mut later = read_request(root.id, "big.txt");
    later.offset = Some(vibe_protocol::WORKSPACE_READ_CHUNK_BYTES as u64);
    later.snapshot_id = first.snapshot_id.clone();
    let second = state.workspace_read_file(later.clone()).await.unwrap();
    assert!(!second.has_more);
    let joined = base64::engine::general_purpose::STANDARD
        .decode(format!("{}{}", first.data_base64, second.data_base64))
        .unwrap();
    assert_eq!(joined, big);
    // A snapshot belongs to its path; a later chunk without one is refused.
    let mut foreign = later.clone();
    foreign.relative_path = "src/main.rs".into();
    assert!(state.workspace_read_file(foreign).await.is_err());
    let mut orphan = later.clone();
    orphan.snapshot_id = None;
    assert!(state.workspace_read_file(orphan).await.is_err());

    for rejected in ["", "../outside.txt", "src", "missing.txt"] {
        assert!(
            state
                .workspace_read_file(read_request(root.id, rejected))
                .await
                .is_err(),
            "{rejected}"
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            temporary.path().join("outside.txt"),
            project.join("link.txt"),
        )
        .unwrap();
        assert!(
            state
                .workspace_read_file(read_request(root.id, "link.txt"))
                .await
                .is_err()
        );
    }
    let (terminal_id, host_generation) = insert_workspace_terminal(&server, false, None, &project);
    let mut terminal = read_request(root.id, "src/main.rs");
    terminal.target = WorkspaceTarget::Terminal {
        terminal_id,
        host_generation,
    };
    assert!(state.workspace_read_file(terminal).await.is_err());
    // Removing the root stops later chunks as well.
    state.workspace_root_remove(root.id).unwrap();
    assert!(state.workspace_read_file(later).await.is_err());
    let request = Request::new(
        "workspace.read_file",
        serde_json::to_value(read_request(root.id, "src/main.rs")).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        dispatch(&request, None, &server.state).await,
        Response::Failure(_)
    ));
}

#[tokio::test]
async fn local_file_targets_only_view_one_regular_file() {
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-local-file").await;
    let outside = temporary.path().join("outside");
    std::fs::create_dir_all(outside.join("sub")).unwrap();
    std::fs::write(outside.join("note.md"), "# hi").unwrap();
    std::fs::write(outside.join("sub/deep.md"), "deep").unwrap();
    let state = &server.state;
    let target = WorkspaceTarget::LocalFile {
        directory: outside.clone(),
    };
    let read = |name: &str| vibe_protocol::WorkspaceReadFileRequest {
        target: target.clone(),
        relative_path: name.into(),
        offset: None,
        snapshot_id: None,
    };
    let chunk = state.workspace_read_file(read("note.md")).await.unwrap();
    assert_eq!(chunk.size, 4);
    assert!(
        state
            .workspace_file_stat(vibe_protocol::WorkspaceFileStatRequest {
                target: target.clone(),
                relative_path: "note.md".into(),
            })
            .await
            .is_ok()
    );
    for name in ["", "sub", "sub/deep.md", "../outside/note.md", "missing.md"] {
        assert!(
            state.workspace_read_file(read(name)).await.is_err(),
            "{name}"
        );
    }
    let mut relative = read("note.md");
    relative.target = WorkspaceTarget::LocalFile {
        directory: "outside".into(),
    };
    assert!(state.workspace_read_file(relative).await.is_err());
    // Listing, editing, Git and terminals all resolve through these and stay closed.
    assert!(state.workspace_file_root(&target).await.is_err());
    assert!(state.root_file_path(&target, "note.md").await.is_err());
    assert!(state.workspace_target(&target).await.is_err());
}

#[tokio::test]
async fn workspace_create_entry_creates_inside_roots_only_and_never_replaces() {
    use vibe_protocol::{WorkspaceCreateEntryRequest, WorkspaceEntryKind};
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-create-entry").await;
    let project = temporary.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("README.md"), "kept").unwrap();
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;
    let create = |parent: &str, name: &str, kind| WorkspaceCreateEntryRequest {
        target: WorkspaceTarget::Root { root_id: root.id },
        parent_relative_path: parent.into(),
        name: name.into(),
        kind,
    };
    let file = state
        .workspace_create_entry(create("src", "lib.rs", WorkspaceEntryKind::File))
        .await
        .unwrap();
    assert_eq!(file.relative_path, "src/lib.rs");
    assert_eq!(std::fs::read(project.join("src/lib.rs")).unwrap(), b"");
    let folder = state
        .workspace_create_entry(create("", "docs", WorkspaceEntryKind::Directory))
        .await
        .unwrap();
    assert_eq!(folder.relative_path, "docs");
    assert!(project.join("docs").is_dir());
    let conflict = state
        .workspace_create_entry(create("", "README.md", WorkspaceEntryKind::File))
        .await
        .unwrap_err();
    assert_eq!(conflict.code, ErrorCode::Conflict);
    assert_eq!(std::fs::read(project.join("README.md")).unwrap(), b"kept");
    for (parent, name) in [
        ("", "a/b"),
        ("", ".."),
        ("", "CON"),
        ("../", "x"),
        ("README.md", "x"),
        ("missing", "x"),
    ] {
        assert!(
            state
                .workspace_create_entry(create(parent, name, WorkspaceEntryKind::File))
                .await
                .is_err(),
            "{parent} {name}"
        );
    }
    assert!(!temporary.path().join("x").exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temporary.path(), project.join("escape")).unwrap();
        assert!(
            state
                .workspace_create_entry(create("escape", "x", WorkspaceEntryKind::File))
                .await
                .is_err()
        );
        assert!(!temporary.path().join("x").exists());
    }
    let (terminal_id, host_generation) = insert_workspace_terminal(&server, false, None, &project);
    let mut terminal = create("", "t.txt", WorkspaceEntryKind::File);
    terminal.target = WorkspaceTarget::Terminal {
        terminal_id,
        host_generation,
    };
    assert!(state.workspace_create_entry(terminal).await.is_err());
    assert!(!project.join("t.txt").exists());
    let request = Request::new(
        "workspace.create_entry",
        serde_json::to_value(create("", "u.txt", WorkspaceEntryKind::File)).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        dispatch(&request, None, &server.state).await,
        Response::Failure(_)
    ));
    assert!(!project.join("u.txt").exists());
}

#[tokio::test]
async fn workspace_find_files_lists_root_files_without_noise_links_or_terminals() {
    use vibe_protocol::WorkspaceFindFilesRequest;
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-find-files").await;
    let project = temporary.path().join("project");
    for directory in ["src/app", "node_modules/pkg", ".git", "docs"] {
        std::fs::create_dir_all(project.join(directory)).unwrap();
    }
    for file in [
        "README.md",
        "src/main.rs",
        "src/app/view.ts",
        "node_modules/pkg/index.js",
        ".git/HEAD",
        "docs/b.md",
        "docs/a.md",
    ] {
        std::fs::write(project.join(file), "x").unwrap();
    }
    std::fs::write(temporary.path().join("outside.txt"), "secret").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            temporary.path().join("outside.txt"),
            project.join("link.txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink(temporary.path(), project.join("up")).unwrap();
    }
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;
    let found = state
        .workspace_find_files(WorkspaceFindFilesRequest {
            target: WorkspaceTarget::Root { root_id: root.id },
        })
        .await
        .unwrap();
    assert_eq!(
        found.files,
        [
            "README.md",
            "docs/a.md",
            "docs/b.md",
            "src/main.rs",
            "src/app/view.ts"
        ]
    );
    assert!(!found.truncated);
    // Budgets end the walk and say so.
    let limited = super::find_files(
        &project.canonicalize().unwrap(),
        2,
        1000,
        Duration::from_secs(2),
    );
    assert_eq!(limited.files, ["README.md", "docs/a.md"]);
    assert!(limited.truncated);
    let (terminal_id, host_generation) = insert_workspace_terminal(&server, false, None, &project);
    assert!(
        state
            .workspace_find_files(WorkspaceFindFilesRequest {
                target: WorkspaceTarget::Terminal {
                    terminal_id,
                    host_generation,
                },
            })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn workspace_search_text_reads_only_root_text_files() {
    use vibe_protocol::{WorkspaceSearchTextRequest, WorkspaceTextMatches};
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-search-text").await;
    let project = temporary.path().join("project");
    for directory in ["src", "node_modules/pkg", ".git"] {
        std::fs::create_dir_all(project.join(directory)).unwrap();
    }
    std::fs::write(project.join("README.md"), "\u{feff}Needle at the start\n").unwrap();
    std::fs::write(
        project.join("src/main.rs"),
        "fn main() {}\n  let needle = 1; // needle\n",
    )
    .unwrap();
    std::fs::write(project.join("src/binary.bin"), b"needle\0needle").unwrap();
    std::fs::write(project.join("src/latin1.txt"), b"needle \xe9").unwrap();
    let mut large = "needle\n".repeat(200_000).into_bytes();
    large.truncate(1024 * 1024 + 1);
    std::fs::write(project.join("src/large.txt"), large).unwrap();
    std::fs::write(project.join("node_modules/pkg/index.js"), "needle").unwrap();
    std::fs::write(project.join(".git/HEAD"), "needle").unwrap();
    std::fs::write(temporary.path().join("outside.txt"), "needle").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            temporary.path().join("outside.txt"),
            project.join("link.txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink(temporary.path(), project.join("up")).unwrap();
    }
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;
    let search = |query: &str, match_case: bool, regex: bool| WorkspaceSearchTextRequest {
        target: WorkspaceTarget::Root { root_id: root.id },
        query: query.to_owned(),
        match_case,
        whole_word: false,
        regex,
        include_glob: None,
        exclude_glob: None,
        relative_dir: None,
    };
    let rows = |found: &WorkspaceTextMatches| {
        found
            .files
            .iter()
            .flat_map(|file| {
                file.matches
                    .iter()
                    .map(|row| (file.relative_path.clone(), row.line, row.column))
            })
            .collect::<Vec<_>>()
    };
    let found = state
        .workspace_search_text(search("needle", false, false))
        .await
        .unwrap();
    assert_eq!(
        rows(&found),
        [
            ("README.md".to_owned(), 1, 1),
            ("src/main.rs".to_owned(), 2, 7),
            ("src/main.rs".to_owned(), 2, 22),
        ]
    );
    assert!(!found.truncated);
    assert_eq!(
        found.files[1].matches[0].preview,
        "let needle = 1; // needle"
    );
    let cased = state
        .workspace_search_text(search("Needle", true, false))
        .await
        .unwrap();
    assert_eq!(rows(&cased), [("README.md".to_owned(), 1, 1)]);
}

#[tokio::test]
async fn workspace_search_text_rejects_bad_queries_and_terminals_and_reports_budgets() {
    use vibe_protocol::WorkspaceSearchTextRequest;
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-search-limits").await;
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("a.txt"), "needle needle").unwrap();
    std::fs::write(project.join("b.txt"), "needle").unwrap();
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;
    let search = |query: &str, regex: bool| WorkspaceSearchTextRequest {
        target: WorkspaceTarget::Root { root_id: root.id },
        query: query.to_owned(),
        match_case: false,
        whole_word: false,
        regex,
        include_glob: None,
        exclude_glob: None,
        relative_dir: None,
    };
    // The match budget ends the search and says so.
    let pattern = super::text_search::search_pattern("needle", false, false, false).unwrap();
    let filter = super::text_search::PathFilter::default();
    let limited = super::text_search::search_text(
        &project.canonicalize().unwrap(),
        &pattern,
        &filter,
        2,
        Duration::from_secs(5),
    );
    assert_eq!(
        limited
            .files
            .iter()
            .map(|file| file.matches.len())
            .sum::<usize>(),
        2
    );
    assert!(limited.truncated);
    for request in [search("", false), search("a\nb", false), search("(", true)] {
        let error = state.workspace_search_text(request).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
    }
    let (terminal_id, host_generation) = insert_workspace_terminal(&server, false, None, &project);
    assert!(
        state
            .workspace_search_text(WorkspaceSearchTextRequest {
                target: WorkspaceTarget::Terminal {
                    terminal_id,
                    host_generation,
                },
                ..search("needle", false)
            })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn workspace_path_stamps_follow_changes_without_leaving_the_root() {
    use vibe_protocol::WorkspacePathStampsRequest;
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-path-stamps").await;
    let project = temporary.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/a.txt"), "one").unwrap();
    std::fs::write(temporary.path().join("outside.txt"), "secret").unwrap();
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;
    let request = |paths: &[&str]| WorkspacePathStampsRequest {
        target: WorkspaceTarget::Root { root_id: root.id },
        relative_paths: paths.iter().map(|path| (*path).to_owned()).collect(),
    };
    let first = state
        .workspace_path_stamps(request(&[
            "",
            "src",
            "src/a.txt",
            "missing",
            "../outside.txt",
        ]))
        .await
        .unwrap()
        .stamps;
    assert!(first[0].as_deref().unwrap().starts_with("d:"));
    assert!(first[1].as_deref().unwrap().starts_with("d:"));
    assert!(first[2].as_deref().unwrap().starts_with("f:"));
    assert!(first[2].as_deref().unwrap().ends_with(":3"));
    assert_eq!(first[3], None);
    assert_eq!(first[4], None);
    // A new entry changes its folder's marker; a longer file changes its own.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(project.join("src/b.txt"), "new").unwrap();
    std::fs::write(project.join("src/a.txt"), "longer").unwrap();
    let second = state
        .workspace_path_stamps(request(&["", "src", "src/a.txt"]))
        .await
        .unwrap()
        .stamps;
    assert_eq!(second[0], first[0]);
    assert_ne!(second[1], first[1]);
    assert_ne!(second[2], first[2]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            temporary.path().join("outside.txt"),
            project.join("link.txt"),
        )
        .unwrap();
        let linked = state
            .workspace_path_stamps(request(&["link.txt"]))
            .await
            .unwrap()
            .stamps;
        assert_eq!(linked, vec![None]);
    }
    let too_many = vec![""; vibe_protocol::WORKSPACE_STAMPS_MAX_PATHS + 1];
    assert_eq!(
        state
            .workspace_path_stamps(request(&too_many))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    let project_target = insert_workspace_terminal(&server, false, None, &project);
    let terminal = WorkspacePathStampsRequest {
        target: WorkspaceTarget::Terminal {
            terminal_id: project_target.0,
            host_generation: project_target.1,
        },
        relative_paths: vec![String::new()],
    };
    assert!(state.workspace_path_stamps(terminal).await.is_err());
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One save scenario from open to conflict to final write.
async fn workspace_write_file_saves_only_the_opened_revision_and_keeps_the_bom() {
    use base64::Engine as _;
    use vibe_protocol::{
        WorkspaceFileStatRequest, WorkspaceTextEncoding, WorkspaceWriteFileRequest,
    };
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-write-file").await;
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("a.txt"), "\u{feff}one\r\n").unwrap();
    std::fs::write(project.join("b.bin"), b"\0\x01").unwrap();
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;
    let target = WorkspaceTarget::Root { root_id: root.id };
    let opened = state
        .workspace_read_file(read_request(root.id, "a.txt"))
        .await
        .unwrap();
    assert_eq!(opened.encoding, Some(WorkspaceTextEncoding::Utf8Bom));
    let stat = |relative: &str| WorkspaceFileStatRequest {
        target: target.clone(),
        relative_path: relative.into(),
    };
    assert_eq!(
        state
            .workspace_file_stat(stat("a.txt"))
            .await
            .unwrap()
            .revision,
        opened.revision
    );
    let write = |expected: &str, text: &str| WorkspaceWriteFileRequest {
        target: target.clone(),
        relative_path: "a.txt".into(),
        expected_revision: expected.into(),
        content_base64: base64::engine::general_purpose::STANDARD.encode(text),
        encoding: WorkspaceTextEncoding::Utf8Bom,
    };
    let saved = state
        .workspace_write_file(write(&opened.revision, "two\r\n"))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(project.join("a.txt")).unwrap(),
        b"\xEF\xBB\xBFtwo\r\n"
    );
    assert_eq!(
        state
            .workspace_file_stat(stat("a.txt"))
            .await
            .unwrap()
            .revision,
        saved.revision
    );
    // The old revision is now stale: a second save from it is a conflict and changes nothing.
    let conflict = state
        .workspace_write_file(write(&opened.revision, "three"))
        .await
        .unwrap_err();
    assert_eq!(conflict.code, ErrorCode::Conflict);
    std::fs::write(project.join("a.txt"), "changed by AI").unwrap();
    assert_eq!(
        state
            .workspace_write_file(write(&saved.revision, "mine"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(
        std::fs::read(project.join("a.txt")).unwrap(),
        b"changed by AI"
    );

    let current = state
        .workspace_file_stat(stat("a.txt"))
        .await
        .unwrap()
        .revision;
    let mut binary = write(&current, "x");
    binary.relative_path = "b.bin".into();
    assert!(state.workspace_write_file(binary).await.is_err());
    let mut invalid = write(&current, "x");
    invalid.content_base64 = base64::engine::general_purpose::STANDARD.encode([0xff_u8, 0xfe]);
    assert!(state.workspace_write_file(invalid).await.is_err());
    let mut oversized = write(&current, "x");
    oversized.content_base64 = base64::engine::general_purpose::STANDARD.encode(vec![
        b'a';
        vibe_protocol::WORKSPACE_WRITE_MAX_BYTES
            + 1
    ]);
    assert!(state.workspace_write_file(oversized).await.is_err());
    let mut escape = write(&current, "x");
    escape.relative_path = "../a.txt".into();
    assert!(state.workspace_write_file(escape).await.is_err());
    #[cfg(unix)]
    {
        std::fs::write(temporary.path().join("outside.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(
            temporary.path().join("outside.txt"),
            project.join("link.txt"),
        )
        .unwrap();
        let mut link = write(&current, "x");
        link.relative_path = "link.txt".into();
        assert!(state.workspace_write_file(link).await.is_err());
        assert_eq!(
            std::fs::read(temporary.path().join("outside.txt")).unwrap(),
            b"outside"
        );
    }
    let (terminal_id, host_generation) = insert_workspace_terminal(&server, false, None, &project);
    let mut terminal = write(&current, "x");
    terminal.target = WorkspaceTarget::Terminal {
        terminal_id,
        host_generation,
    };
    assert!(state.workspace_write_file(terminal).await.is_err());
    let request = Request::new(
        "workspace.write_file",
        serde_json::to_value(write(&current, "remote")).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        dispatch(&request, None, &server.state).await,
        Response::Failure(_)
    ));
    assert_eq!(
        std::fs::read(project.join("a.txt")).unwrap(),
        b"changed by AI"
    );
    // The final content round-trips through a normal save from the current revision.
    let plain = WorkspaceWriteFileRequest {
        encoding: WorkspaceTextEncoding::Utf8,
        ..write(&current, "final\n")
    };
    state.workspace_write_file(plain).await.unwrap();
    assert_eq!(std::fs::read(project.join("a.txt")).unwrap(), b"final\n");
}

#[tokio::test]
async fn workspace_entries_rename_without_replacing_and_delete_only_below_the_root() {
    use vibe_protocol::{WorkspaceDeleteEntryRequest, WorkspaceRenameEntryRequest};
    let temporary = tempfile::tempdir().unwrap();
    let server = roots_server(&temporary, "workspace-delete-rename").await;
    let project = temporary.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("a.txt"), "a").unwrap();
    std::fs::write(project.join("src/b.txt"), "b").unwrap();
    let state = &server.state;
    let root = state
        .workspace_root_add(directory_source(&project))
        .await
        .unwrap()
        .root;
    let target = WorkspaceTarget::Root { root_id: root.id };
    let rename = |relative: &str, name: &str| WorkspaceRenameEntryRequest {
        target: target.clone(),
        relative_path: relative.into(),
        new_name: name.into(),
    };
    let renamed = state
        .workspace_rename_entry(rename("src/b.txt", "c.txt"))
        .await
        .unwrap();
    assert_eq!(renamed.relative_path, "src/c.txt");
    assert_eq!(std::fs::read(project.join("src/c.txt")).unwrap(), b"b");
    assert_eq!(
        state
            .workspace_rename_entry(rename("a.txt", "src"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(std::fs::read(project.join("a.txt")).unwrap(), b"a");
    for (relative, name) in [
        ("", "x"),
        ("../a.txt", "x"),
        ("a.txt", "../x"),
        ("a.txt", "x/y"),
        ("missing", "x"),
    ] {
        assert!(
            state
                .workspace_rename_entry(rename(relative, name))
                .await
                .is_err()
        );
    }
    let delete = |relative: &str| WorkspaceDeleteEntryRequest {
        target: target.clone(),
        relative_path: relative.into(),
    };
    for refused in ["", "../project", "missing"] {
        assert!(state.workspace_delete_entry(delete(refused)).await.is_err());
    }
    assert!(project.is_dir());
    state.workspace_delete_entry(delete("src")).await.unwrap();
    assert!(!project.join("src").exists());
    assert!(project.join("a.txt").is_file());
    // Only root targets may change entries.
    let (terminal_id, host_generation) = insert_workspace_terminal(&server, false, None, &project);
    let terminal = WorkspaceTarget::Terminal {
        terminal_id,
        host_generation,
    };
    assert!(
        state
            .workspace_delete_entry(WorkspaceDeleteEntryRequest {
                target: terminal,
                relative_path: "a.txt".into()
            })
            .await
            .is_err()
    );
    assert!(project.join("a.txt").is_file());
}

#[test]
fn retired_file_history_store_is_removed_without_following_links() {
    let root = tempfile::tempdir().unwrap();
    for name in ["file-history.sqlite3", "file-history.sqlite3-wal"] {
        std::fs::write(root.path().join(name), b"snapshot").unwrap();
    }
    std::fs::write(root.path().join("state.sqlite3"), b"keep").unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target");
    std::fs::write(&target, b"keep").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, root.path().join("file-history.sqlite3-shm")).unwrap();
    super::remove_retired_file_history(root.path());
    assert!(!root.path().join("file-history.sqlite3").exists());
    assert!(!root.path().join("file-history.sqlite3-wal").exists());
    assert!(root.path().join("state.sqlite3").is_file());
    assert!(target.is_file());
    #[cfg(unix)]
    assert!(
        std::fs::symlink_metadata(root.path().join("file-history.sqlite3-shm"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    // A missing store is a no-op.
    super::remove_retired_file_history(root.path());
}
