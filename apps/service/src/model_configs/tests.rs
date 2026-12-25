use super::*;
use crate::{LocalEndpoint, ServiceConfig, ServiceServer, ToolRuntimeConfig};
use std::{path::PathBuf, sync::Arc};
use vibe_platform::testing::FakePlatform;
use vibe_protocol::{
    ConversationLaunchError, ConversationLaunchRequest, ConversationLaunchState,
    ModelConfigSelection, OperationId, ProjectCatalog, ProjectDirectory, SimpleModelConfig,
    ToolKind,
};

mod config_files;
mod gateway;

#[tokio::test]
async fn diagnostics_reject_stale_configuration_and_non_desktop_peers() {
    let (_dir, _config, server, _owner, _) = fixture().await;
    let saved = server
        .state
        .save_model_config(draft(ToolKind::Codex))
        .await
        .unwrap();
    let request = vibe_protocol::ModelConfigDiagnosticRequest {
        config_id: saved.summary.config_id,
        expected_revision: Revision::new(saved.summary.revision.get() + 1),
        network: vibe_protocol::DiagnosticNetwork::Direct {},
    };
    assert_eq!(
        server
            .state
            .diagnose_model_config(request.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    let call = Request::new(
        "model_config.diagnose",
        serde_json::to_value(&request).unwrap(),
    )
    .unwrap();
    // No handshake identity must never initiate network access.
    let result = dispatch(&call, None, &server.state).await;
    assert!(
        serde_json::to_string(&result)
            .unwrap()
            .contains("forbidden")
    );
    for component in [
        vibe_protocol::ComponentKind::Cli,
        vibe_protocol::ComponentKind::TerminalHost,
    ] {
        let peer = Hello {
            component,
            component_version: "test".into(),
            protocols: vibe_protocol::ProtocolRange::CURRENT,
            capabilities: vibe_protocol::CapabilitySet::new(Vec::new()).unwrap(),
        };
        let result = dispatch(&call, Some(&peer), &server.state).await;
        assert!(
            serde_json::to_string(&result)
                .unwrap()
                .contains("forbidden")
        );
    }
}

#[tokio::test]
async fn diagnostics_discard_success_if_the_configuration_changes_during_the_request() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_dir, _config, server, _owner, _) = fixture().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut draft = draft(ToolKind::Claude);
    draft.content.simple.as_mut().unwrap().url =
        format!("http://{}", listener.local_addr().unwrap());
    let saved = server.state.save_model_config(draft.clone()).await.unwrap();
    let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).await.unwrap();
            request.push(byte[0]);
            assert!(request.len() < 8192);
        }
        arrived_tx.send(()).unwrap();
        release_rx.await.unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    let check = server
        .state
        .diagnose_model_config(vibe_protocol::ModelConfigDiagnosticRequest {
            config_id: saved.summary.config_id,
            expected_revision: saved.summary.revision,
            network: vibe_protocol::DiagnosticNetwork::Direct {},
        });
    let change = async {
        arrived_rx.await.unwrap();
        draft.expected_revision = Some(saved.summary.revision);
        draft.name = "updated".into();
        server.state.save_model_config(draft).await.unwrap();
        release_tx.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(check, change);
    assert_eq!(result.unwrap_err().code, ErrorCode::StaleTarget);
    task.await.unwrap();
}

/// ADR0532: launches go to built-in terminals, so tests launch as a paired phone (the only
/// remaining `conversation.launch` caller) and read the planned home from `recorded_spawns`.
/// No Host binary exists here, so launches that reach the Host are `outcome_unknown`.
async fn fixture() -> (
    tempfile::TempDir,
    ServiceConfig,
    ServiceServer,
    uuid::Uuid,
    uuid::Uuid,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ServiceConfig::isolated(
        dir.path().join("state"),
        LocalEndpoint::parse("model-config-test").unwrap(),
    );
    config.terminal_host_executable = dir.path().join("vibe-terminal-host");
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let executable = match tool {
            ToolKind::Codex => crate::tests::scripted_codex(dir.path()),
            ToolKind::Claude => crate::tests::scripted_claude(dir.path()),
            _ => unreachable!(),
        };
        let home = dir.path().join(if tool == ToolKind::Codex {
            "default-codex"
        } else {
            "default-claude"
        });
        std::fs::create_dir(&home).unwrap();
        std::fs::write(
            home.join(vibe_platform::config_filename(tool)),
            "default content must not change",
        )
        .unwrap();
        let runtime = Some(ToolRuntimeConfig { executable, home });
        match tool {
            ToolKind::Codex => config.codex = runtime,
            ToolKind::Claude => config.claude = runtime,
            _ => unreachable!(),
        }
    }
    let platform = Arc::new(FakePlatform::new());
    let server = ServiceServer::bind_with_platforms(platform.clone(), &config, platform)
        .await
        .unwrap();
    let owner = uuid::Uuid::new_v4();
    {
        let db = server.state.database.lock().unwrap();
        vibe_storage::DeviceRepository::new(&db)
            .pair(&vibe_storage::NewPairedDevice {
                device_id: owner,
                display_name: "test phone".into(),
                credential_digest: vibe_storage::CredentialDigest::new([7; 32]),
                paired_at_ms: 1,
                expires_at_ms: None,
            })
            .unwrap();
    }
    let project_id = uuid::Uuid::new_v4();
    {
        let db = server.state.database.lock().unwrap();
        vibe_storage::ProjectRepository::recent(&db)
            .save(
                Revision::INITIAL,
                ProjectCatalog {
                    revision: Revision::INITIAL,
                    projects: vec![ProjectDirectory {
                        project_id,
                        name: "test".into(),
                        path: dir.path().canonicalize().unwrap(),
                    }],
                },
            )
            .unwrap();
    }
    (dir, config, server, owner, project_id)
}

fn draft(tool: ToolKind) -> ModelConfigSaveRequest {
    ModelConfigSaveRequest {
        config_id: uuid::Uuid::new_v4(),
        expected_revision: None,
        name: "测试配置".into(),
        mode: ModelConfigMode::Simple,
        content: ModelConfigPreviewRequest {
            tool,
            config: String::new(),
            simple: Some(SimpleModelConfig {
                url: "http://127.0.0.1:54321".into(),
                api_key: "private-test-credential".into(),
                model: "test-selected-model".into(),
            }),
        },
    }
}

#[tokio::test]
async fn selected_claude_launch_does_not_inherit_or_write_remote_receive_policy() {
    let (_dir, config, server, owner, project) = fixture().await;
    let home = &config.claude.as_ref().unwrap().home;
    std::fs::write(
        home.join("settings.json"),
        "{\"crossSessionInbound\":\"accept\"}",
    )
    .unwrap();
    let saved = server
        .state
        .save_model_config(draft(ToolKind::Claude))
        .await
        .unwrap();
    let request = launch(project, ToolKind::Claude, Some(&saved.summary));
    assert_eq!(
        server
            .state
            .launch_conversation(request, owner)
            .await
            .unwrap()
            .state,
        vibe_protocol::ConversationLaunchState::OutcomeUnknown
    );
    let launched_home = server
        .state
        .recorded_spawns()
        .last()
        .unwrap()
        .tool_home
        .clone()
        .unwrap()
        .1;
    let prepared: serde_json::Value =
        serde_json::from_slice(&std::fs::read(launched_home.join("settings.json")).unwrap())
            .unwrap();
    assert!(prepared.get("crossSessionInbound").is_none());
    let saved_document: serde_json::Value = serde_json::from_str(&saved.content.config).unwrap();
    assert_eq!(prepared["env"], saved_document["env"]);
    let read = server
        .state
        .read_model_config(saved.summary.config_id)
        .await
        .unwrap();
    assert!(!read.content.config.contains("crossSessionInbound"));
    assert_eq!(
        std::fs::read_to_string(home.join("settings.json")).unwrap(),
        "{\"crossSessionInbound\":\"accept\"}"
    );
}

fn launch(
    project_id: uuid::Uuid,
    tool: ToolKind,
    selection: Option<&ModelConfigSummary>,
) -> ConversationLaunchRequest {
    ConversationLaunchRequest {
        operation_id: OperationId::new(),
        project_id: Some(project_id),
        workspace_root_id: None,
        directory: None,
        tool,
        model_config: selection.map(|s| ModelConfigSelection {
            config_id: s.config_id,
            revision: s.revision,
        }),
        config_source: None,
    }
}

#[tokio::test]
async fn persistence_revision_competition_invalid_edits_and_metadata_privacy() {
    let (_dir, config, server, _, _) = fixture().await;
    let request = draft(ToolKind::Codex);
    let saved = server
        .state
        .save_model_config(request.clone())
        .await
        .unwrap();
    assert_eq!(saved.content.simple, request.content.simple);
    assert!(
        server
            .state
            .save_model_config(request.clone())
            .await
            .is_err()
    );
    let mut update = request.clone();
    update.expected_revision = Some(saved.summary.revision);
    update.content.config = saved.content.config.clone();
    update.name = "新名称".into();
    let (a, b) = tokio::join!(
        server.state.save_model_config(update.clone()),
        server.state.save_model_config(update)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let latest = server
        .state
        .read_model_config(request.config_id)
        .await
        .unwrap();
    let mut invalid = request;
    invalid.expected_revision = Some(latest.summary.revision);
    invalid.mode = ModelConfigMode::Advanced;
    invalid.content.simple = None;
    invalid.content.config = "private secret invalid TOML".into();
    assert!(server.state.save_model_config(invalid).await.is_err());
    assert_eq!(
        server
            .state
            .read_model_config(latest.summary.config_id)
            .await
            .unwrap(),
        latest
    );
    let metadata = {
        let db = server.state.database.lock().unwrap();
        serde_json::to_string(&ModelConfigRepository::new(&db).get().unwrap()).unwrap()
    };
    assert!(!metadata.contains("private-test-credential"));
    assert!(!metadata.contains("127.0.0.1"));
    drop(server);
    let platform = Arc::new(FakePlatform::new());
    let reopened = ServiceServer::bind_with_platforms(platform.clone(), &config, platform.clone())
        .await
        .unwrap();
    assert_eq!(
        reopened
            .state
            .read_model_config(latest.summary.config_id)
            .await
            .unwrap(),
        latest
    );
}

#[tokio::test]
async fn saving_editing_and_removing_configs_never_touch_native_tool_homes() {
    let (_dir, config, server, _, _) = fixture().await;
    let native_home = |tool: ToolKind| match tool {
        ToolKind::Codex => config.codex.as_ref().unwrap().home.clone(),
        ToolKind::Claude => config.claude.as_ref().unwrap().home.clone(),
        _ => unreachable!(),
    };
    let read_home = |tool: ToolKind| {
        std::fs::read_to_string(native_home(tool).join(vibe_platform::config_filename(tool)))
            .unwrap()
    };
    let before = [read_home(ToolKind::Codex), read_home(ToolKind::Claude)];

    let mut request = draft(ToolKind::Codex);
    let saved = server
        .state
        .save_model_config(request.clone())
        .await
        .unwrap();
    request.expected_revision = Some(saved.summary.revision);
    request.name = "改名后的配置".into();
    let updated = server.state.save_model_config(request).await.unwrap();
    server
        .state
        .remove_model_config(ModelConfigRemoveRequest {
            config_id: updated.summary.config_id,
            expected_revision: updated.summary.revision,
        })
        .await
        .unwrap();
    server
        .state
        .save_model_config(draft(ToolKind::Claude))
        .await
        .unwrap();

    assert_eq!(read_home(ToolKind::Codex), before[0]);
    assert_eq!(read_home(ToolKind::Claude), before[1]);
    assert_eq!(before[0], "default content must not change");
    assert_eq!(before[1], "default content must not change");
}

async fn selected_round_trip(
    state: &ServiceState,
    owner: uuid::Uuid,
    project: uuid::Uuid,
    tool: ToolKind,
    native_default: &ToolRuntimeConfig,
) -> PathBuf {
    let request = draft(tool);
    let saved = state.save_model_config(request.clone()).await.unwrap();
    let default_request = launch(project, tool, None);
    assert_eq!(
        state
            .launch_conversation(default_request, owner)
            .await
            .unwrap()
            .state,
        ConversationLaunchState::OutcomeUnknown
    );
    let selected = launch(project, tool, Some(&saved.summary));
    let opened = state
        .launch_conversation(selected.clone(), owner)
        .await
        .unwrap();
    assert_eq!(opened.state, ConversationLaunchState::OutcomeUnknown);
    assert_eq!(
        state
            .launch_conversation(selected.clone(), owner)
            .await
            .unwrap(),
        opened
    );
    let calls: Vec<PathBuf> = state
        .recorded_spawns()
        .into_iter()
        .map(|spawn| spawn.tool_home.unwrap().1)
        .collect();
    assert_eq!(
        calls[calls.len() - 2],
        native_default.home.canonicalize().unwrap()
    );
    let home = calls.last().unwrap().clone();
    assert_ne!(home, native_default.home);
    let original =
        std::fs::read_to_string(home.join(vibe_platform::config_filename(tool))).unwrap();
    assert!(original.contains("private-test-credential"));
    assert!(original.contains("test-selected-model"));
    assert!(
        state
            .tool_runtimes(tool)
            .unwrap()
            .iter()
            .any(|r| r.home == home)
    );
    let mut update = request;
    update.expected_revision = Some(saved.summary.revision);
    update.content.simple.as_mut().unwrap().model = "future-model".into();
    let updated = state.save_model_config(update).await.unwrap();
    state
        .remove_model_config(ModelConfigRemoveRequest {
            config_id: updated.summary.config_id,
            expected_revision: updated.summary.revision,
        })
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(home.join(vibe_platform::config_filename(tool))).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read_to_string(
            native_default
                .home
                .join(vibe_platform::config_filename(tool))
        )
        .unwrap(),
        "default content must not change"
    );
    assert!(
        state
            .tool_runtimes(tool)
            .unwrap()
            .iter()
            .any(|r| r.home == home)
    );
    let mut changed = selected;
    changed.model_config = None;
    assert!(state.launch_conversation(changed, owner).await.is_err());
    home
}

#[tokio::test]
async fn selected_homes_are_exact_independent_discoverable_and_retained_after_removal() {
    let (_dir, config, server, owner, project) = fixture().await;
    let mut retained = Vec::<(ToolKind, PathBuf)>::new();
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let runtime = if tool == ToolKind::Codex {
            &config.codex
        } else {
            &config.claude
        }
        .as_ref()
        .unwrap();
        let home = selected_round_trip(&server.state, owner, project, tool, runtime).await;
        retained.push((tool, home));
    }
    assert_eq!(server.state.recorded_spawns().len(), 4);
    drop(server);
    let platform = Arc::new(FakePlatform::new());
    let reopened = ServiceServer::bind_with_platforms(platform.clone(), &config, platform.clone())
        .await
        .unwrap();
    assert!(
        reopened
            .state
            .list_model_configs()
            .unwrap()
            .configs
            .is_empty()
    );
    for (tool, home) in retained {
        assert!(
            reopened
                .state
                .tool_runtimes(tool)
                .unwrap()
                .iter()
                .any(|r| r.home == home)
        );
    }
}

#[tokio::test]
async fn mismatched_stale_deleted_and_unreadable_selected_configs_never_open() {
    let (_dir, _config, server, owner, project) = fixture().await;
    let request = draft(ToolKind::Codex);
    let saved = server
        .state
        .save_model_config(request.clone())
        .await
        .unwrap();
    assert_eq!(
        server
            .state
            .launch_conversation(
                launch(project, ToolKind::Claude, Some(&saved.summary)),
                owner
            )
            .await
            .unwrap()
            .error,
        Some(ConversationLaunchError::ModelConfigUnavailable)
    );
    let mut update = request;
    update.expected_revision = Some(saved.summary.revision);
    let updated = server.state.save_model_config(update).await.unwrap();
    assert_eq!(
        server
            .state
            .launch_conversation(
                launch(project, ToolKind::Codex, Some(&saved.summary)),
                owner
            )
            .await
            .unwrap()
            .error,
        Some(ConversationLaunchError::ModelConfigChanged)
    );
    let record = server
        .state
        .model_config_record(updated.summary.config_id)
        .unwrap();
    server
        .state
        .model_config_files
        .remove(record.content_id)
        .unwrap();
    assert_eq!(
        server
            .state
            .launch_conversation(
                launch(project, ToolKind::Codex, Some(&updated.summary)),
                owner
            )
            .await
            .unwrap()
            .error,
        Some(ConversationLaunchError::ModelConfigUnavailable)
    );
    server
        .state
        .remove_model_config(ModelConfigRemoveRequest {
            config_id: updated.summary.config_id,
            expected_revision: updated.summary.revision,
        })
        .await
        .unwrap();
    assert_eq!(
        server
            .state
            .launch_conversation(
                launch(project, ToolKind::Codex, Some(&updated.summary)),
                owner
            )
            .await
            .unwrap()
            .error,
        Some(ConversationLaunchError::ModelConfigUnavailable)
    );
    assert!(server.state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn configuration_rpc_authentication_and_project_summaries_exclude_private_content() {
    let (_dir, _config, server, _, _) = fixture().await;
    let saved = server
        .state
        .save_model_config(draft(ToolKind::Claude))
        .await
        .unwrap();
    let summary = serde_json::to_string(&server.state.list_projects(None).unwrap()).unwrap();
    assert!(summary.contains(&saved.summary.config_id.to_string()));
    for private in [
        "private-test-credential",
        "127.0.0.1",
        "ANTHROPIC_AUTH_TOKEN",
        "api_key",
    ] {
        assert!(!summary.contains(private));
    }
    for method in [
        "model_config.list",
        "model_config.read",
        "model_config.preview",
        "model_config.save",
        "model_config.remove",
    ] {
        let request = Request::new(method, serde_json::json!({})).unwrap();
        assert!(matches!(
            dispatch(&request, None, &server.state).await,
            Response::Failure(_)
        ));
    }
    assert!(serde_json::from_value::<ConversationLaunchRequest>(serde_json::json!({ "operation_id": OperationId::new(), "project_id": uuid::Uuid::new_v4(), "tool": "codex", "model_config": {"config_id": saved.summary.config_id, "revision": 0, "api_key": "forbidden"} })).is_err());
}

fn native_history(
    tool: ToolKind,
    home: &std::path::Path,
    cwd: &std::path::Path,
) -> (vibe_protocol::ToolSessionId, Option<std::fs::File>) {
    let native = uuid::Uuid::new_v4();
    let (name, path, record, lock) = match tool {
        ToolKind::Codex => {
            let locks = home.join("thread-writer-locks");
            std::fs::create_dir_all(&locks).unwrap();
            let lock = std::fs::File::create(locks.join(format!("{native}.lock"))).unwrap();
            (
                "codex",
                home.join("sessions")
                    .join(format!("rollout-{native}.jsonl")),
                serde_json::json!({"type":"session_meta", "payload":{"id":native,"cwd":cwd}}),
                Some(lock),
            )
        }
        ToolKind::Claude => {
            let mut active: Vec<serde_json::Value> = std::fs::read(home.join("active-agents.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            active.push(serde_json::json!({"sessionId":native,"pid":std::process::id(),"cwd":cwd,"kind":"interactive"}));
            std::fs::write(
                home.join("active-agents.json"),
                serde_json::to_vec(&active).unwrap(),
            )
            .unwrap();
            (
                "claude",
                home.join("projects/test").join(format!("{native}.jsonl")),
                serde_json::json!({"type":"user","sessionId":native,"cwd":cwd,"message":{"content":"test history"}}),
                None,
            )
        }
        _ => unreachable!(),
    };
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("{record}\n")).unwrap();
    (
        vibe_protocol::ToolSessionId::parse(format!(
            "{name}:{}:{native}",
            vibe_integrations::session_home_digest(home)
        ))
        .unwrap(),
        lock,
    )
}

async fn assert_session_origins(
    state: &ServiceState,
    expected: &[(
        vibe_protocol::ToolSessionId,
        Option<vibe_protocol::ConversationLaunchConfig>,
    )],
) {
    let list = state.list_conversations().await.unwrap();
    for (id, origin) in expected {
        let read = state
            .read_conversation(vibe_protocol::ConversationReadRequest {
                session_id: id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(&read.conversation.launch_config, origin);
        let item = list
            .conversations
            .iter()
            .find(|item| &item.session_id == id)
            .unwrap();
        assert_eq!(&item.launch_config, origin);
    }
}

#[tokio::test]
async fn session_config_labels_survive_rename_removal_and_restart_without_guessing() {
    use vibe_protocol::ConversationLaunchConfig;
    let (dir, config, server, owner, project) = fixture().await;
    let state = &server.state;
    let mut expected = Vec::new();
    let mut locks = Vec::new();
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let request = draft(tool);
        let saved = state.save_model_config(request.clone()).await.unwrap();
        assert_eq!(
            state
                .launch_conversation(launch(project, tool, Some(&saved.summary)), owner)
                .await
                .unwrap()
                .state,
            ConversationLaunchState::OutcomeUnknown
        );
        let home = server
            .state
            .recorded_spawns()
            .last()
            .unwrap()
            .tool_home
            .clone()
            .unwrap()
            .1;
        let (id, lock) = native_history(tool, &home, dir.path());
        locks.push(lock);
        expected.push((
            id,
            Some(ConversationLaunchConfig::Saved {
                config_id: saved.summary.config_id,
                revision: saved.summary.revision,
                name: saved.summary.name.clone(),
            }),
        ));
        let base = if tool == ToolKind::Codex {
            config.codex.as_ref()
        } else {
            config.claude.as_ref()
        }
        .unwrap();
        let (id, lock) = native_history(tool, &base.home, dir.path());
        locks.push(lock);
        expected.push((id, Some(ConversationLaunchConfig::LocalDefault)));
        let unknown = state
            .model_config_files
            .materialize(tool, OperationId::new(), &saved.content.config)
            .unwrap();
        let (id, lock) = native_history(tool, &unknown, dir.path());
        locks.push(lock);
        expected.push((id, None));
        let mut update = request;
        update.expected_revision = Some(saved.summary.revision);
        update.name = "之后修改的名称".into();
        let updated = state.save_model_config(update).await.unwrap();
        state
            .remove_model_config(ModelConfigRemoveRequest {
                config_id: updated.summary.config_id,
                expected_revision: updated.summary.revision,
            })
            .await
            .unwrap();
    }
    assert_session_origins(state, &expected).await;
    drop(server);
    let platform = Arc::new(FakePlatform::new());
    let reopened = ServiceServer::bind_with_platforms(platform.clone(), &config, platform.clone())
        .await
        .unwrap();
    assert_session_origins(&reopened.state, &expected).await;
    assert_eq!(reopened.state.model_config_launches().len(), 2);
    assert!(
        reopened
            .state
            .list_model_configs()
            .unwrap()
            .configs
            .is_empty()
    );
    drop(locks);
}

#[tokio::test]
async fn empty_sessions_outside_home_discovery_keep_their_launch_label() {
    use vibe_protocol::ConversationLaunchConfig;
    let (dir, config, server, owner, project) = fixture().await;
    let state = &server.state;
    let saved = state
        .save_model_config(draft(ToolKind::Codex))
        .await
        .unwrap();
    state
        .launch_conversation(
            launch(project, ToolKind::Codex, Some(&saved.summary)),
            owner,
        )
        .await
        .unwrap();
    let saved_home = server
        .state
        .recorded_spawns()
        .last()
        .unwrap()
        .tool_home
        .clone()
        .unwrap()
        .1;
    let unknown = state
        .model_config_files
        .materialize(ToolKind::Codex, OperationId::new(), &saved.content.config)
        .unwrap();
    let base = config.codex.as_ref().unwrap().home.clone();
    let empty = |home: &std::path::Path| {
        crate::conversations::empty_native_summary(
            ToolKind::Codex,
            home,
            uuid::Uuid::new_v4(),
            dir.path().to_path_buf(),
            true,
        )
    };
    // Built-in terminal Codex before its first prompt: no rollout, listed via embedded probe.
    let mut rows = vec![empty(&saved_home), empty(&base), empty(&unknown)];
    let mut labelled = empty(&base);
    let kept = ConversationLaunchConfig::Saved {
        config_id: saved.summary.config_id,
        revision: saved.summary.revision,
        name: "保留原标签".into(),
    };
    labelled.launch_config = Some(kept.clone());
    rows.push(labelled);
    state.fill_missing_launch_configs(&mut rows);
    assert_eq!(
        rows.iter()
            .map(|row| row.launch_config.clone())
            .collect::<Vec<_>>(),
        vec![
            Some(ConversationLaunchConfig::Saved {
                config_id: saved.summary.config_id,
                revision: saved.summary.revision,
                name: saved.summary.name.clone(),
            }),
            Some(ConversationLaunchConfig::LocalDefault),
            None,
            Some(kept),
        ]
    );
}

#[tokio::test]
async fn plain_terminals_reuse_each_sessions_native_home_after_config_edit_and_removal() {
    let (dir, config, server, owner, project) = fixture().await;
    let state = &server.state;
    let mut locks = Vec::new();
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let draft = draft(tool);
        let saved = state.save_model_config(draft.clone()).await.unwrap();
        state
            .launch_conversation(launch(project, tool, Some(&saved.summary)), owner)
            .await
            .unwrap();
        let selected = server
            .state
            .recorded_spawns()
            .last()
            .unwrap()
            .tool_home
            .clone()
            .unwrap()
            .1;
        let base = match tool {
            ToolKind::Codex => config.codex.as_ref(),
            ToolKind::Claude => config.claude.as_ref(),
            _ => unreachable!(),
        }
        .unwrap();
        let filename = vibe_platform::config_filename(tool);
        let original = std::fs::read(selected.join(filename)).unwrap();
        let system = std::fs::read(base.home.join(filename)).unwrap();
        let mut update = draft;
        update.expected_revision = Some(saved.summary.revision);
        update.content.simple.as_mut().unwrap().model = "different-model".into();
        let updated = state.save_model_config(update).await.unwrap();
        state
            .remove_model_config(ModelConfigRemoveRequest {
                config_id: updated.summary.config_id,
                expected_revision: updated.summary.revision,
            })
            .await
            .unwrap();
        for home in [&selected, &base.home] {
            let home = home.canonicalize().unwrap();
            let (id, lock) = native_history(tool, &home, &dir.path().canonicalize().unwrap());
            locks.push(lock);
            // ADR0531: the plain shell opens in a built-in terminal with the session's own home.
            let target = state.active_terminal_target(id.clone()).await.unwrap();
            let plan = state.directory_shell_plan(target, id);
            assert_eq!(plan.tool_home, Some((tool, home)), "{tool:?}");
            assert_eq!(plan.working_directory, dir.path().canonicalize().unwrap());
        }
        assert_eq!(std::fs::read(selected.join(filename)).unwrap(), original);
        assert_eq!(std::fs::read(base.home.join(filename)).unwrap(), system);
    }
    // Planning ordinary shells never starts another AI terminal.
    assert_eq!(server.state.recorded_spawns().len(), 2);
}

#[tokio::test]
async fn phones_share_the_computers_records_including_native_content() {
    use vibe_remote::{RemoteConversationError, RemoteConversationSource};
    let (_dir, _config, server, _owner, _) = fixture().await;
    let state = &server.state;
    let phone = crate::access::ServiceRemoteConversationSource {
        state: Arc::downgrade(state),
    };
    for tool in [
        ToolKind::Codex,
        ToolKind::Claude,
        ToolKind::Pi,
        ToolKind::Antigravity,
    ] {
        let request = draft(tool);
        let id = request.config_id;
        let created = phone.save_model_config(request.clone()).await.unwrap();
        assert_eq!(
            phone.model_configs().await,
            state
                .list_model_configs()
                .map_err(|_| RemoteConversationError::Unavailable)
        );
        assert_eq!(state.read_model_config(id).await.unwrap(), created);
        assert_eq!(phone.read_model_config(id).await.unwrap(), created);
        // Repeating an unconfirmed create cannot produce a second configuration.
        assert_eq!(
            phone.save_model_config(request).await,
            Err(RemoteConversationError::StaleRequest)
        );
        let native = ModelConfigPreviewRequest {
            tool,
            config: created.content.config.clone(),
            simple: None,
        };
        assert_eq!(
            phone.preview_model_config(native.clone()).await.unwrap(),
            created.content
        );
        let advanced = phone
            .save_model_config(ModelConfigSaveRequest {
                config_id: id,
                expected_revision: Some(created.summary.revision),
                name: "高级".into(),
                mode: ModelConfigMode::Advanced,
                content: native,
            })
            .await
            .unwrap();
        assert_eq!(advanced.summary.mode, ModelConfigMode::Advanced);
        assert_eq!(state.read_model_config(id).await.unwrap(), advanced);
    }
    let invalid = ModelConfigPreviewRequest {
        tool: ToolKind::Claude,
        config: "not json".into(),
        simple: None,
    };
    assert_eq!(
        phone.preview_model_config(invalid).await,
        Err(RemoteConversationError::InvalidRequest)
    );
}
