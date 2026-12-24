//! Shared writer fixtures only; never operate on a user's Codex daemon.
use super::*;
use vibe_protocol::{
    AutomationConfig, AutomationSchedule, ConversationCloseRequest, ToolSessionId,
};

struct Fixture {
    _directory: tempfile::TempDir,
    locks: Vec<std::fs::File>,
    server: ServiceServer,
    adapter: CodexAdapter,
    ids: [ToolSessionId; 2],
    natives: [Uuid; 2],
}

async fn fixture(busy: bool) -> Fixture {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("close-home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::create_dir_all(home.join("thread-writer-locks")).unwrap();
    let natives = [Uuid::new_v4(), Uuid::new_v4()];
    let mut locks = Vec::new();
    for id in natives {
        let path = home.join("thread-writer-locks").join(format!("{id}.lock"));
        #[cfg(unix)]
        locks.push(std::fs::File::create(&path).unwrap());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::OpenOptionsExt;
            locks.push(
                std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .share_mode(7)
                    .open(&path)
                    .unwrap(),
            );
        }
        std::fs::write(
            home.join("sessions").join(format!("rollout-{id}.jsonl")),
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":id,
                "cwd":directory.path(),"source":"cli"}})
            ),
        )
        .unwrap();
    }
    std::fs::write(
        home.join("test-cli-metadata.json"),
        json!({"live":true,"close":true}).to_string(),
    )
    .unwrap();
    std::fs::write(home.join("test-turn.json"),json!({"id":"close-turn",
        "status":if busy {"inProgress"} else {"completed"},"completedAt":if busy {Value::Null} else {json!(123)}}).to_string()).unwrap();
    let executable = scripted_codex(directory.path());
    let adapter = CodexAdapter::new(&executable, &home).unwrap();
    let ids = natives.map(|id| {
        ToolSessionId::parse(format!(
            "codex:{}:{id}",
            vibe_integrations::session_home_digest(adapter.home())
        ))
        .unwrap()
    });
    let config = config.with_tool_programs(Some((executable, home)), None);
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let summaries = server.state.list_conversations().await.unwrap();
    server
        .state
        .ensure_default_guards(&summaries.conversations)
        .await
        .unwrap();
    assert_eq!(server.state.list_guards().unwrap().guards.len(), 2);
    seed_tasks(&server, &ids).await;
    Fixture {
        _directory: directory,
        locks,
        server,
        adapter,
        ids,
        natives,
    }
}

async fn seed_tasks(server: &ServiceServer, ids: &[ToolSessionId; 2]) {
    // Seed both task kinds for the selected session and an unrelated task for the other session.
    for (index, session) in [ids[0].clone(), ids[0].clone(), ids[1].clone()]
        .into_iter()
        .enumerate()
    {
        let config = AutomationConfig {
            id: Uuid::new_v4(),
            session_id: session,
            schedule: if index == 0 {
                AutomationSchedule::Once {
                    at_ms: 4_102_444_800_000,
                }
            } else {
                AutomationSchedule::Interval {
                    start_at_ms: 0,
                    every_ms: 60_000,
                }
            },
            text: "owned test task".into(),
            max_sends: None,
            builtin_target: None,
        };
        let entry = super::super::automation::Entry {
            revision: Revision::new(0),
            job: vibe_core::automation::AutomationJob::new(
                config,
                true,
                unix_time_millis().unwrap(),
            ),
        };
        server.state.persist_automation(&entry, None).unwrap();
        server
            .state
            .automations
            .lock()
            .await
            .jobs
            .insert(entry.job.config.id, entry);
    }
}

fn request(f: &Fixture) -> ConversationCloseRequest {
    ConversationCloseRequest {
        session_id: f.ids[0].clone(),
        operation_id: OperationId::new(),
    }
}

#[tokio::test]
async fn missing_empty_metadata_preserves_guard_until_the_writer_lock_is_confirmed_gone() {
    let mut f = fixture(false).await;
    std::fs::remove_file(
        f.adapter
            .home()
            .join("sessions")
            .join(format!("rollout-{}.jsonl", f.natives[0])),
    )
    .unwrap();
    let source = f.ids[0].as_str().rsplit_once(':').unwrap().0.to_owned();
    let missing = vibe_protocol::ConversationListResult {
        hidden_session_ids: Vec::new(),
        conversations: Vec::new(),
        sources: vec![vibe_protocol::ConversationSourceStatus {
            tool: vibe_protocol::ToolKind::Codex,
            source_id: source,
            available: true,
            error_code: None,
        }],
    };
    let before = f.server.state.guard_record(&f.ids[0]).unwrap();
    f.server
        .state
        .reconcile_and_observe_native_guards(&missing)
        .await;
    f.server.state.tick_active_guards(&HashSet::new()).await;
    assert_eq!(f.server.state.guard_record(&f.ids[0]).unwrap(), before);
    assert!(!f.adapter.home().join("test-sends").exists());
    f.locks.clear();
    f.server
        .state
        .reconcile_and_observe_native_guards(&missing)
        .await;
    assert!(f.server.state.guard_record(&f.ids[0]).is_err());
}

#[tokio::test]
async fn close_empty_codex_uses_native_identity_and_preserves_other_thread() {
    let f = fixture(false).await;
    let path = f
        .adapter
        .home()
        .join("sessions")
        .join(format!("rollout-{}.jsonl", f.natives[0]));
    std::fs::remove_file(&path).unwrap();
    std::fs::write(
        f.adapter.home().join("test-cli-metadata.json"),
        json!({"live":true,"close":true,"empty":true}).to_string(),
    )
    .unwrap();
    f.server
        .state
        .configure_guard(vibe_protocol::GuardConfigureRequest {
            operation_id: OperationId::new(),
            session_id: f.ids[0].clone(),
            enabled: true,
            managed_terminal: None,
            continuation: Some("after a real failure".into()),
            retry_delay_ms: 1000,
            max_attempts: 1,
            retry_policy: None,
        })
        .await
        .expect("configure a verified empty thread");
    let req = request(&f);
    for _ in 0..2 {
        assert!(
            f.server
                .state
                .close_conversation(req.clone())
                .await
                .unwrap()
                .accepted
        );
    }
    assert!(!path.exists());
    assert!(f.adapter.read_session(&f.ids[1]).unwrap().is_some());
    assert_eq!(
        std::fs::read_to_string(f.adapter.home().join("test-close-attempts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(!f.adapter.home().join("test-sends").exists());
    assert_durable_tasks_stopped(&f);
}

#[tokio::test]
async fn empty_codex_corrupt_file_is_not_a_fallback_and_unknown_close_is_not_replayed() {
    for corrupt in [true, false] {
        let f = fixture(false).await;
        let path = f
            .adapter
            .home()
            .join("sessions")
            .join(format!("rollout-{}.jsonl", f.natives[0]));
        if corrupt {
            std::fs::write(&path, "broken\n").unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        std::fs::write(
            f.adapter.home().join("test-cli-metadata.json"),
            json!({"live":true,"close":true,"empty":true}).to_string(),
        )
        .unwrap();
        std::fs::write(f.adapter.home().join("test-close-mode"), "disconnect").unwrap();
        let req = request(&f);
        for _ in 0..2 {
            let error = f
                .server
                .state
                .close_conversation(req.clone())
                .await
                .unwrap_err();
            if !corrupt {
                assert_eq!(error.code, ErrorCode::OutcomeUnknown);
            }
        }
        let attempts = f.adapter.home().join("test-close-attempts");
        if corrupt {
            assert!(!attempts.exists());
            assert!(f.server.state.guard_record(&f.ids[0]).is_ok());
        } else {
            assert_eq!(
                std::fs::read_to_string(attempts).unwrap().lines().count(),
                1
            );
            assert_durable_tasks_stopped(&f);
        }
        assert!(f.adapter.read_session(&f.ids[1]).unwrap().is_some());
        assert!(!f.adapter.home().join("test-sends").exists());
    }
}

fn assert_durable_tasks_stopped(f: &Fixture) {
    let database = f.server.state.database.lock().unwrap();
    let loaded =
        super::super::automation::AutomationRuntime::load(&database, unix_time_millis().unwrap())
            .unwrap();
    for entry in loaded.jobs.values() {
        assert_eq!(entry.job.enabled, entry.job.config.session_id == f.ids[1]);
    }
    let guards = ConversationGuardRepository::new(&database);
    assert!(guards.get(&f.ids[0]).is_err());
    guards.create_default(&f.ids[0], "{}").unwrap();
    assert!(guards.get(&f.ids[0]).is_err());
    assert!(guards.get(&f.ids[1]).is_ok());
}

#[tokio::test]
async fn close_shared_writer_preserves_other_session_history_and_replays_only_receipt() {
    for busy in [false, true] {
        let f = fixture(busy).await;
        assert!(matches!(
            f.adapter.session_process(f.natives[0]),
            Err(vibe_integrations::CodexError::AmbiguousSession)
        ));
        let req = request(&f);
        assert!(
            f.server
                .state
                .close_conversation(req.clone())
                .await
                .unwrap()
                .accepted
        );
        assert!(
            f.server
                .state
                .close_conversation(req)
                .await
                .unwrap()
                .accepted
        );
        assert_durable_tasks_stopped(&f);
        assert!(
            f.adapter
                .home()
                .join("sessions")
                .join(format!("rollout-{}.jsonl", f.natives[1]))
                .exists()
        );
        assert!(
            f.adapter
                .home()
                .join("archived_sessions")
                .join(format!("rollout-{}.jsonl", f.natives[0]))
                .exists()
        );
        assert_eq!(
            std::fs::read_to_string(f.adapter.home().join("test-close-attempts"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        assert_eq!(f.adapter.home().join("test-interrupts").exists(), busy);
        let listed = f.server.state.list_conversations().await.unwrap();
        assert_eq!(listed.conversations.len(), 1);
        assert_eq!(listed.conversations[0].session_id, f.ids[1]);
        // Even a stale default-guard snapshot cannot recreate the explicitly disabled guard.
        f.server
            .state
            .ensure_default_guards(&listed.conversations)
            .await
            .unwrap();
        assert_durable_tasks_stopped(&f);
    }
}

#[tokio::test]
async fn close_unknown_and_rejected_results_are_durable_and_never_redispatched() {
    for mode in ["disconnect", "malformed", "rejected"] {
        let f = fixture(false).await;
        std::fs::write(f.adapter.home().join("test-close-mode"), mode).unwrap();
        let req = request(&f);
        let expected = if mode == "rejected" {
            ErrorCode::Conflict
        } else {
            ErrorCode::OutcomeUnknown
        };
        for _ in 0..2 {
            assert_eq!(
                f.server
                    .state
                    .close_conversation(req.clone())
                    .await
                    .unwrap_err()
                    .code,
                expected
            );
        }
        assert_durable_tasks_stopped(&f);
        assert_eq!(
            std::fs::read_to_string(f.adapter.home().join("test-close-attempts"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        let database = f.server.state.database.lock().unwrap();
        let receipt = ReceiptRepository::new(&database)
            .get(req.operation_id)
            .unwrap();
        assert_eq!(
            receipt.state,
            if mode == "rejected" {
                ReceiptState::Failed
            } else {
                ReceiptState::OutcomeUnknown
            }
        );
    }
}

#[tokio::test]
async fn close_and_late_automation_save_serialize_and_reject_reenabling_archived_target() {
    let f = fixture(false).await;
    let config = f
        .server
        .state
        .automations
        .lock()
        .await
        .jobs
        .values()
        .find(|entry| entry.job.config.session_id == f.ids[0])
        .unwrap()
        .job
        .config
        .clone();
    let operation = f.server.state.session_operation(&f.ids[0]);
    let held = operation.lock().await;
    let state = Arc::clone(&f.server.state);
    let req = request(&f);
    let closing = tokio::spawn(async move { state.close_conversation(req).await });
    tokio::task::yield_now().await;
    let state = Arc::clone(&f.server.state);
    let save = tokio::spawn(async move {
        let request = Request::new(
            "automation.save",
            json!({"operation_id":OperationId::new(),
            "config":config,"expected_revision":0,"enabled":true}),
        )
        .unwrap();
        super::super::automation::dispatch(
            &request,
            Some(&client_hello(ComponentKind::Desktop)),
            &state,
        )
        .await
    });
    let state = Arc::clone(&f.server.state);
    let target = f.ids[0].clone();
    let guard = tokio::spawn(async move {
        state
            .configure_guard(GuardConfigureRequest {
                operation_id: OperationId::new(),
                session_id: target,
                enabled: true,
                managed_terminal: None,
                continuation: None,
                retry_delay_ms: 1000,
                max_attempts: 3,
                retry_policy: None,
            })
            .await
    });
    assert!(!f.adapter.home().join("test-close-attempts").exists());
    drop(held);
    closing.await.unwrap().unwrap();
    assert!(matches!(save.await.unwrap(), Response::Failure(_)));
    assert!(guard.await.unwrap().is_err());
    assert_durable_tasks_stopped(&f);
}

#[tokio::test]
async fn close_rpc_requires_business_client_and_rejects_other_tools_or_missing_targets() {
    let f = fixture(false).await;
    let request = Request::new("conversation.close", json!(request(&f))).unwrap();
    for peer in [None, Some(client_hello(ComponentKind::TerminalHost))] {
        let response = super::super::conversations::dispatch_conversation(
            &request,
            peer.as_ref(),
            &f.server.state,
        )
        .await;
        assert!(matches!(response, Response::Failure(_)));
    }
    for session in [
        format!("claude:012345abcdef:{}", Uuid::new_v4()),
        format!(
            "codex:{}:{}",
            vibe_integrations::session_home_digest(f.adapter.home()),
            Uuid::new_v4()
        ),
    ] {
        assert!(
            f.server
                .state
                .close_conversation(ConversationCloseRequest {
                    session_id: ToolSessionId::parse(session).unwrap(),
                    operation_id: OperationId::new()
                })
                .await
                .is_err()
        );
    }
    assert!(!f.adapter.home().join("test-close-attempts").exists());
}
