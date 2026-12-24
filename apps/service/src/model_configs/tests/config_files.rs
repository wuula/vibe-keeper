use super::*;
use std::{fs, path::Path};
use vibe_protocol::{ConversationReadRequest, ConversationSessionConfig as State, ToolSessionId};
use vibe_storage::ConfigBaselineRepository;

async fn assert_states(state: &ServiceState, expected: &[(ToolSessionId, State)]) {
    state.discovery_reads.invalidate();
    let list = state.list_conversations().await.unwrap();
    for (id, expected) in expected {
        let listed = list
            .conversations
            .iter()
            .find(|entry| &entry.session_id == id)
            .unwrap();
        assert_eq!(listed.session_config, Some(expected.clone()));
        assert_eq!(listed.config_file_state, None);
        let detail = state
            .read_conversation(ConversationReadRequest {
                session_id: id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(detail.conversation.session_config, Some(expected.clone()));
        assert_eq!(detail.conversation.config_file_state, None);
        for value in [
            serde_json::to_string(listed).unwrap(),
            serde_json::to_string(&detail).unwrap(),
        ] {
            for private in [
                "sha256",
                "config_fingerprint",
                "private-test-credential",
                "ANTHROPIC_AUTH_TOKEN",
            ] {
                assert!(!value.contains(private));
            }
        }
    }
}

async fn reopen(config: &ServiceConfig) -> ServiceServer {
    let platform = Arc::new(FakePlatform::new());
    ServiceServer::bind_with_platforms(platform.clone(), config, platform)
        .await
        .unwrap()
}

fn default_home(config: &ServiceConfig, tool: ToolKind) -> &Path {
    match tool {
        ToolKind::Codex => config.codex.as_ref(),
        ToolKind::Claude => config.claude.as_ref(),
        _ => unreachable!(),
    }
    .unwrap()
    .home
    .as_path()
}

#[tokio::test]
async fn config_files_default_sessions_keep_independent_baselines_after_restart() {
    let (dir, config, server, _owner, _) = fixture().await;
    let mut expected = Vec::new();
    let mut locks = Vec::new();
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let home = default_home(&config, tool);
        let (id, lock) = native_history(tool, home, dir.path());
        locks.push(lock);
        expected.push((id, State::Launch));
    }
    assert_states(&server.state, &expected).await;
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let home = default_home(&config, tool);
        fs::write(
            home.join(vibe_platform::config_filename(tool)),
            "changed on disk",
        )
        .unwrap();
        let (id, lock) = native_history(tool, home, dir.path());
        locks.push(lock);
        expected.push((
            id,
            State::External {
                switched_after_creation: true,
            },
        ));
        assert_states(&server.state, &expected).await;
        let (id, lock) = native_history(tool, home, dir.path());
        locks.push(lock);
        expected.push((
            id,
            State::External {
                switched_after_creation: false,
            },
        ));
    }
    assert_states(&server.state, &expected).await;
    drop(server);
    let server = reopen(&config).await;
    assert_states(&server.state, &expected).await;
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        fs::write(
            default_home(&config, tool).join(vibe_platform::config_filename(tool)),
            "default content must not change",
        )
        .unwrap();
    }
    // Rewriting the file cannot mutate any already-bound native session.
    assert_states(&server.state, &expected).await;
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let (id, lock) = native_history(tool, default_home(&config, tool), dir.path());
        locks.push(lock);
        expected.push((
            id,
            State::External {
                switched_after_creation: true,
            },
        ));
    }
    assert_states(&server.state, &expected).await;
    drop(locks);
}

#[tokio::test]
async fn config_files_selected_homes_compare_prepared_launch_copy_and_ignore_template_edits() {
    let (dir, config, server, owner, project) = fixture().await;
    let mut expected = Vec::new();
    let mut locks = Vec::new();
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let request = draft(tool);
        let saved = server
            .state
            .save_model_config(request.clone())
            .await
            .unwrap();
        server
            .state
            .launch_conversation(launch(project, tool, Some(&saved.summary)), owner)
            .await
            .unwrap();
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
        expected.push((id, State::Launch));
        assert_states(&server.state, &expected).await;

        fs::write(
            home.join(vibe_platform::config_filename(tool)),
            "external file edit",
        )
        .unwrap();
        // The old session remains launch-bound; only the next native identity crosses generations.
        assert_states(&server.state, &expected).await;
        let (id, lock) = native_history(tool, &home, dir.path());
        locks.push(lock);
        expected.push((
            id,
            State::External {
                switched_after_creation: true,
            },
        ));
        assert_states(&server.state, &expected).await;
        let (id, lock) = native_history(tool, &home, dir.path());
        locks.push(lock);
        expected.push((
            id,
            State::External {
                switched_after_creation: false,
            },
        ));
        // Neither the original template nor another tool home is the running copy.
        fs::write(
            default_home(&config, tool).join(vibe_platform::config_filename(tool)),
            "changed default",
        )
        .unwrap();
        let mut update = request;
        update.expected_revision = Some(saved.summary.revision);
        update.name = "renamed template".into();
        update.content.simple.as_mut().unwrap().model = "new-model".into();
        let saved = server.state.save_model_config(update).await.unwrap();
        server
            .state
            .remove_model_config(ModelConfigRemoveRequest {
                config_id: saved.summary.config_id,
                expected_revision: saved.summary.revision,
            })
            .await
            .unwrap();
    }
    assert_states(&server.state, &expected).await;
    drop(server);
    let server = reopen(&config).await;
    assert_states(&server.state, &expected).await;
    let list = server.state.list_conversations().await.unwrap();
    for (id, _) in expected {
        let item = list
            .conversations
            .iter()
            .find(|item| item.session_id == id)
            .unwrap();
        assert!(
            matches!(&item.launch_config, Some(vibe_protocol::ConversationLaunchConfig::Saved { name, .. }) if name == "测试配置")
        );
    }
    drop(locks);
}

#[tokio::test]
async fn config_files_missing_unreadable_and_restored_files_do_not_reset_baselines() {
    let (dir, config, server, _, _) = fixture().await;
    let mut locks = Vec::new();
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let home = default_home(&config, tool);
        let path = home.join(vibe_platform::config_filename(tool));
        let (id, lock) = native_history(tool, home, dir.path());
        locks.push(lock);
        assert_states(&server.state, &[(id.clone(), State::Launch)]).await;
        fs::remove_file(&path).unwrap();
        assert_states(&server.state, &[(id.clone(), State::Launch)]).await;
        fs::create_dir(&path).unwrap();
        assert_states(&server.state, &[(id.clone(), State::Launch)]).await;
        let (unbound, lock) = native_history(tool, home, dir.path());
        locks.push(lock);
        assert_states(
            &server.state,
            &[
                (id.clone(), State::Launch),
                (unbound.clone(), State::Unavailable),
            ],
        )
        .await;
        fs::remove_dir(&path).unwrap();
        fs::write(&path, vec![0; vibe_protocol::MAX_MODEL_CONFIG_BYTES + 1]).unwrap();
        assert_states(
            &server.state,
            &[
                (id.clone(), State::Launch),
                (unbound.clone(), State::Unavailable),
            ],
        )
        .await;
        fs::write(&path, "default content must not change").unwrap();
        assert_states(
            &server.state,
            &[(id, State::Launch), (unbound, State::Launch)],
        )
        .await;
    }
}

#[tokio::test]
async fn config_files_old_unknown_homes_begin_only_on_successful_observation() {
    let (dir, _, server, _, _) = fixture().await;
    let mut locks = Vec::new();
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let home = server
            .state
            .model_config_files
            .materialize(tool, OperationId::new(), "old config")
            .unwrap();
        let path = home.join(vibe_platform::config_filename(tool));
        let (id, lock) = native_history(tool, &home, dir.path());
        locks.push(lock);
        fs::write(&path, vec![0; vibe_protocol::MAX_MODEL_CONFIG_BYTES + 1]).unwrap();
        assert_states(&server.state, &[(id.clone(), State::Unavailable)]).await;
        assert!(
            ConfigBaselineRepository::new(&server.state.database.lock().unwrap())
                .get(&id)
                .unwrap()
                .is_none()
        );
        fs::remove_file(&path).unwrap();
        assert_states(&server.state, &[(id.clone(), State::Launch)]).await;
        fs::write(&path, "new config").unwrap();
        assert_states(&server.state, &[(id.clone(), State::Launch)]).await;
        let (next, lock) = native_history(tool, &home, dir.path());
        locks.push(lock);
        assert_states(
            &server.state,
            &[
                (id.clone(), State::Launch),
                (
                    next,
                    State::External {
                        switched_after_creation: true,
                    },
                ),
            ],
        )
        .await;
        let read = server
            .state
            .read_conversation(ConversationReadRequest { session_id: id })
            .await
            .unwrap();
        assert!(read.conversation.launch_config.is_none());
    }
}

#[tokio::test]
async fn config_files_persistence_failure_and_corruption_leave_conversations_available() {
    let (dir, config, server, _, _) = fixture().await;
    let (id, _lock) = native_history(
        ToolKind::Codex,
        default_home(&config, ToolKind::Codex),
        dir.path(),
    );
    let connection = rusqlite::Connection::open(config.database_path()).unwrap();
    connection.execute_batch("CREATE TRIGGER reject_config_baseline BEFORE INSERT ON settings WHEN NEW.key GLOB 'conversation.config_baseline.*' BEGIN SELECT RAISE(FAIL, 'test write failure'); END;").unwrap();
    assert_states(&server.state, &[(id.clone(), State::Unavailable)]).await;
    assert!(
        ConfigBaselineRepository::new(&server.state.database.lock().unwrap())
            .get(&id)
            .unwrap()
            .is_none()
    );
    connection
        .execute_batch("DROP TRIGGER reject_config_baseline")
        .unwrap();
    assert_states(&server.state, &[(id.clone(), State::Launch)]).await;
    connection
        .execute(
            "UPDATE settings SET value_json='{}' WHERE key=?1",
            [format!("conversation.config_baseline.{}", id.as_str())],
        )
        .unwrap();
    assert_states(&server.state, &[(id.clone(), State::Unavailable)]).await;
    assert!(
        ConfigBaselineRepository::new(&server.state.database.lock().unwrap())
            .get(&id)
            .is_err()
    );
}

#[tokio::test]
async fn config_files_mismatched_home_never_seeds_a_session_baseline() {
    let (dir, config, server, _, _) = fixture().await;
    let (id, _lock) = native_history(
        ToolKind::Codex,
        default_home(&config, ToolKind::Codex),
        dir.path(),
    );
    let mut summary =
        crate::conversations::read_codex_conversation(config.codex.as_ref().unwrap(), &id)
            .unwrap()
            .conversation;
    server
        .state
        .refresh_config_file_states(
            ToolKind::Codex,
            default_home(&config, ToolKind::Claude),
            std::slice::from_mut(&mut summary),
        )
        .await;
    assert_eq!(summary.config_file_state, None);
    assert_eq!(summary.session_config, None);
    assert!(
        ConfigBaselineRepository::new(&server.state.database.lock().unwrap())
            .get(&id)
            .unwrap()
            .is_none()
    );
    assert_states(&server.state, &[(id, State::Launch)]).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn config_files_claude_launch_baseline_includes_installed_hooks() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, config, server, owner, project) = fixture().await;
    let metadata = serde_json::to_string(&vibe_protocol::ReleaseMetadata::current(
        vibe_protocol::ComponentKind::Cli,
        env!("CARGO_PKG_VERSION"),
    ))
    .unwrap();
    let helper = config.claude_hook_executable();
    assert!(helper.starts_with(dir.path()));
    fs::write(&helper, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let saved = server
        .state
        .save_model_config(draft(ToolKind::Claude))
        .await
        .unwrap();
    server
        .state
        .launch_conversation(
            launch(project, ToolKind::Claude, Some(&saved.summary)),
            owner,
        )
        .await
        .unwrap();
    let home = server
        .state
        .recorded_spawns()
        .last()
        .unwrap()
        .tool_home
        .clone()
        .unwrap()
        .1;
    let prepared = fs::read_to_string(home.join("settings.json")).unwrap();
    assert!(prepared.contains("claude-hook/"));
    assert_ne!(prepared, saved.content.config);
    let (id, _lock) = native_history(ToolKind::Claude, &home, dir.path());
    assert_states(&server.state, &[(id, State::Launch)]).await;
}
