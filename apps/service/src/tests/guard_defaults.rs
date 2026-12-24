//! Real isolated Hook/process fixture, native policy and persisted stop intent.
use super::*;
use vibe_protocol::{GuardRetryPolicy, OperationId, ToolSessionId};

fn window_control_count(platform: &vibe_platform::testing::FakePlatform) -> usize {
    platform
        .calls()
        .iter()
        .filter(|call| matches!(call, vibe_platform::testing::PlatformCall::Window(_, _)))
        .count()
}

async fn due_failure(f: &mut Fixture, session: &ToolSessionId) -> OperationId {
    f.event(ClaudeHookEventName::StopFailure).await;
    f.server.state.observe_native_guards().await;
    let record = f.server.state.guard_record(session).unwrap();
    let mut snapshot = ServiceState::restore_guard(&record)
        .unwrap()
        .snapshot()
        .clone();
    let GuardState::Waiting {
        due_at_ms,
        failure_id,
        ..
    } = &mut snapshot.state
    else {
        panic!("expected failure");
    };
    let failure = *failure_id;
    *due_at_ms = 0;
    f.server
        .state
        .save_guard_snapshot(session, &snapshot, Some(record.revision))
        .unwrap();
    failure
}

async fn claim(f: &Fixture, event: Uuid) -> Value {
    let request = Request::new(
        "claude.hook.poll",
        json!({
            "session_id": f.event.session_id, "event_id": event,
            "hook_process": f.event.hook_process,
        }),
    )
    .unwrap();
    serde_json::to_value(
        dispatch_claude_hook(
            &request,
            Some(&client_hello(ComponentKind::Cli)),
            &f.server.state,
        )
        .await,
    )
    .unwrap()
}

#[tokio::test]
async fn claude_hook_rejects_stale_failure_and_new_turn_without_window_input() {
    let (mut f, platform, _, _, short) = super::claude_stop::native_fixture().await;
    let session = f.summary().await.session_id;
    let failure = due_failure(&mut f, &session).await;
    assert!(
        f.server
            .state
            .submit_claude_guard(&session, "继续", OperationId::new())
            .await
            .is_err()
    );
    assert_eq!(
        claim(&f, f.event.event_id).await["error"]["code"],
        "not_found"
    );
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    assert!(
        f.server
            .state
            .submit_claude_guard(&session, "继续", failure)
            .await
            .is_err()
    );
    assert_eq!(window_control_count(&platform), 0);
    assert!(!short.path().join("capture.json").exists());
    super::claude_stop::finish_native(f).await;
}

#[tokio::test]
async fn claude_hook_unknown_is_durable_and_never_replayed() {
    let (mut f, platform, _, _, short) = super::claude_stop::native_fixture().await;
    let session = f.summary().await.session_id;
    due_failure(&mut f, &session).await;
    let record = f.server.state.guard_record(&session).unwrap();
    let mut snapshot = ServiceState::restore_guard(&record)
        .unwrap()
        .snapshot()
        .clone();
    snapshot.state = GuardState::Paused {
        failure_id: None,
        attempts: 1,
        reason: GuardPauseReason::OutcomeUnknown,
    };
    let paused = f
        .server
        .state
        .save_guard_snapshot(&session, &snapshot, Some(record.revision))
        .unwrap();
    for _ in 0..3 {
        f.summary().await;
        f.server.state.observe_native_guards().await;
        f.server.state.tick_guards().await;
    }
    assert_eq!(f.server.state.guard_record(&session).unwrap(), paused);
    let root = f.event.home.parent().unwrap();
    let ipc = root.join("state/ipc");
    let transport = vibe_platform::macos::MacOsLocalTransport::new(&ipc).unwrap();
    let endpoint = LocalEndpoint::parse(ipc.join(SERVICE_ENDPOINT_NAME).to_string_lossy()).unwrap();
    let config = ServiceConfig::isolated(root.join("state"), endpoint)
        .with_tool_programs(None, Some((scripted_claude(root), f.event.home.clone())));
    drop(f.server);
    f.server = ServiceServer::bind_with_window_platform(
        Arc::new(transport),
        &config,
        Arc::new(platform.clone()),
    )
    .await
    .unwrap();
    f.replay().await;
    f.summary().await;
    f.server.state.observe_native_guards().await;
    f.server.state.tick_guards().await;
    assert_eq!(f.server.state.guard_record(&session).unwrap(), paused);
    assert_eq!(
        claim(&f, f.event.event_id).await["error"]["code"],
        "not_found"
    );
    assert_eq!(window_control_count(&platform), 0);
    assert!(!short.path().join("capture.json").exists());
    super::claude_stop::finish_native(f).await;
}

#[tokio::test]
async fn claude_hook_enqueue_is_awaiting_not_completion_and_no_duplicate_retry() {
    let mut f = Fixture::new().await;
    let session = f.summary().await.session_id;
    due_failure(&mut f, &session).await;
    let event = f.event.event_id;
    f.server.state.tick_guards().await;
    let submitted = f.server.state.guard_record(&session).unwrap();
    assert!(matches!(
        ServiceState::restore_guard(&submitted)
            .unwrap()
            .snapshot()
            .state,
        GuardState::AwaitingResult { .. }
    ));
    // A wrong event cannot claim the message; no false consumption confirmation.
    assert_eq!(claim(&f, Uuid::new_v4()).await["ok"], false);
    for _ in 0..3 {
        f.server.state.observe_native_guards().await;
        f.server.state.tick_guards().await;
    }
    assert_eq!(f.server.state.guard_record(&session).unwrap(), submitted);
    assert_eq!(claim(&f, event).await["result"]["text"], "继续");
    f.finish().await;
}

pub(super) fn toggle(session: &ToolSessionId, enabled: bool) -> GuardConfigureRequest {
    GuardConfigureRequest {
        operation_id: OperationId::new(),
        session_id: session.clone(),
        enabled,
        managed_terminal: None,
        continuation: Some("custom continuation".into()),
        retry_delay_ms: 1000,
        max_attempts: 3,
        retry_policy: Some(GuardRetryPolicy::default()),
    }
}

#[tokio::test]
async fn discovered_guard_defaults_on_and_manual_stop_survives_refresh() {
    let mut f = Fixture::new().await;
    let session = f.summary().await.session_id;
    let record = f.server.state.guard_record(&session).unwrap();
    let snapshot = ServiceState::restore_guard(&record)
        .unwrap()
        .snapshot()
        .clone();
    assert_eq!(snapshot.config.executor, GuardExecutorKind::NativeTool);
    assert_eq!(snapshot.config.continuation, "继续");
    assert_eq!(
        snapshot.config.retry_policy,
        Some(GuardRetryPolicy::default())
    );
    assert_eq!(snapshot.state, GuardState::Armed { attempts: 0 });
    f.summary().await;
    assert_eq!(f.server.state.guard_record(&session).unwrap(), record);
    f.server
        .state
        .configure_guard(toggle(&session, false))
        .await
        .unwrap();
    f.summary().await;
    assert!(f.server.state.guard_record(&session).is_err());
    f.server
        .state
        .configure_guard(toggle(&session, true))
        .await
        .unwrap();
    let enabled = f.server.state.guard_record(&session).unwrap();
    let mut paused = ServiceState::restore_guard(&enabled)
        .unwrap()
        .snapshot()
        .clone();
    paused.state = GuardState::Paused {
        failure_id: None,
        attempts: 0,
        reason: GuardPauseReason::OutcomeUnknown,
    };
    let saved = f
        .server
        .state
        .save_guard_snapshot(&session, &paused, Some(enabled.revision))
        .unwrap();
    f.summary().await;
    f.server.state.observe_native_guards().await;
    assert_eq!(f.server.state.guard_record(&session).unwrap(), saved);
    f.finish().await;
}

#[tokio::test]
async fn new_session_gets_independent_defaults_without_inheriting_old_stop() {
    let mut f = Fixture::new().await;
    let old = f.summary().await.session_id;
    f.server
        .state
        .configure_guard(toggle(&old, false))
        .await
        .unwrap();
    f.event.session_id = Uuid::new_v4();
    std::fs::write(
        f.event
            .home
            .join("projects/test")
            .join(format!("{}.jsonl", f.event.session_id)),
        format!(
            "{}\n",
            json!({"sessionId":f.event.session_id,"cwd":f.event.working_directory,
        "timestamp":"2026-10-03T00:00:00Z","type":"user","message":{"content":"new fixture"}})
        ),
    )
    .unwrap();
    std::fs::write(f.event.home.join("active-agents.json"), json!([{"sessionId":f.event.session_id,
        "pid":f.event.claude_process.process_id,"cwd":f.event.working_directory,"kind":"interactive"}]).to_string()).unwrap();
    f.server.state.discovery_reads.invalidate();
    let new = f.summary().await.session_id;
    assert_ne!(new, old);
    let record = f.server.state.guard_record(&new).unwrap();
    assert_eq!(
        ServiceState::restore_guard(&record)
            .unwrap()
            .snapshot()
            .config
            .continuation,
        "继续"
    );
    assert!(f.server.state.guard_record(&old).is_err());
    f.finish().await;
}

#[tokio::test]
async fn confirmed_missing_session_persistently_disables_default_guard() {
    let mut f = Fixture::new().await;
    let session = f.summary().await.session_id;
    assert!(f.server.state.guard_record(&session).is_ok());

    std::fs::write(f.event.home.join("active-agents.json"), "[]").unwrap();
    f.server.state.discovery_reads.invalidate();
    let discovered = f.server.state.list_conversations().await.unwrap();
    assert!(discovered.conversations.is_empty());
    assert!(discovered.sources.iter().all(|source| source.available));

    f.server
        .state
        .reconcile_and_observe_native_guards(&discovered)
        .await;
    assert!(f.server.state.guard_record(&session).is_err());

    f.server.state.discovery_reads.invalidate();
    let rediscovered = f.server.state.list_conversations().await.unwrap();
    assert!(rediscovered.conversations.is_empty());
    assert!(f.server.state.guard_record(&session).is_err());
    f.finish().await;
}

#[tokio::test]
async fn unavailable_source_never_disables_or_observes_guard() {
    let mut f = Fixture::new().await;
    let session = f.summary().await.session_id;
    let record = f.server.state.guard_record(&session).unwrap();
    let mut snapshot = ServiceState::restore_guard(&record)
        .unwrap()
        .snapshot()
        .clone();
    snapshot.state = GuardState::Waiting {
        failure_id: OperationId::new(),
        attempt: 1,
        due_at_ms: 0,
    };
    let waiting = f
        .server
        .state
        .save_guard_snapshot(&session, &snapshot, Some(record.revision))
        .unwrap();
    std::fs::write(f.event.home.join("active-agents.json"), "{").unwrap();
    f.server.state.discovery_reads.invalidate();
    let discovered = f.server.state.list_conversations().await.unwrap();
    assert!(discovered.conversations.is_empty());
    assert!(discovered.sources.iter().all(|source| !source.available));

    f.server
        .state
        .reconcile_and_observe_native_guards(&discovered)
        .await;
    assert!(f.server.state.guard_record(&session).is_ok());
    let active = HashSet::new();
    f.server.state.tick_active_guards(&active).await;
    assert_eq!(f.server.state.guard_record(&session).unwrap(), waiting);
    f.finish().await;
}

#[cfg(unix)]
#[tokio::test]
async fn confirmed_process_termination_persistently_disables_guard() {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("terminate-guard-claude");
    std::fs::create_dir_all(home.join("projects/test")).unwrap();
    let home = home.canonicalize().unwrap();
    let native = Uuid::new_v4();
    let process = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exec sleep 60"])
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let identity = vibe_platform::process_identity(process.id().unwrap())
        .await
        .unwrap();
    let waiter = tokio::spawn(async move {
        let mut process = process;
        process.wait().await.unwrap();
    });
    std::fs::write(
        home.join("projects/test").join(format!("{native}.jsonl")),
        format!(
            "{}\n",
            json!({"sessionId":native,"cwd":directory.path(),
            "timestamp":"2026-10-12T00:00:00Z","type":"user","message":{"content":"fixture"}})
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("active-agents.json"),
        json!([{"sessionId":native,"pid":identity.process_id,
        "cwd":directory.path(),"kind":"interactive"}])
        .to_string(),
    )
    .unwrap();
    let config = config.with_tool_programs(
        None,
        Some((scripted_claude(directory.path()), home.clone())),
    );
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let session = server
        .state
        .list_conversations()
        .await
        .unwrap()
        .conversations[0]
        .session_id
        .clone();
    let preview = server
        .state
        .terminate_preview(ConversationTerminatePreviewRequest {
            session_id: session.clone(),
        })
        .await
        .unwrap();
    server
        .state
        .terminate_conversation(ConversationTerminateRequest {
            operation_id: OperationId::new(),
            session_id: session.clone(),
            expected_process: preview.process,
        })
        .await
        .unwrap();

    assert!(server.state.guard_record(&session).is_err());
    waiter.await.unwrap();
}

#[tokio::test]
async fn claude_default_guard_retries_saved_text_without_enhanced_control_or_peer() {
    let (mut f, platform, _, _, short) = super::claude_stop::native_fixture().await;
    let session = f.summary().await.session_id;
    let text = "继续完成剩余任务。\n保留中文与 $() ; 引号。";
    let mut preferences = f.server.state.workspace_preferences().unwrap();
    preferences.enhanced_guard_enabled = false;
    preferences
        .guard_continuations
        .insert(session.to_string(), text.into());
    f.server
        .state
        .save_workspace_preferences(vibe_protocol::WorkspacePreferencesSaveRequest {
            operation_id: OperationId::new(),
            expected_revision: preferences.revision,
            preferences,
        })
        .await
        .unwrap();
    let mut request = toggle(&session, true);
    request.continuation = Some(text.into());
    f.server.state.configure_guard(request).await.unwrap();
    due_failure(&mut f, &session).await;
    let event = f.event.event_id;
    f.server.state.tick_guards().await;
    let submitted = f.server.state.guard_record(&session).unwrap();
    assert!(matches!(
        ServiceState::restore_guard(&submitted)
            .unwrap()
            .snapshot()
            .state,
        GuardState::AwaitingResult { .. }
    ));
    assert_eq!(claim(&f, event).await["result"]["text"], text);
    assert_eq!(window_control_count(&platform), 0);
    assert!(
        !short.path().join("capture.json").exists(),
        "no peer connection"
    );
    f.server.state.observe_native_guards().await;
    f.server.state.tick_guards().await;
    assert_eq!(f.server.state.guard_record(&session).unwrap(), submitted);
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    f.event(ClaudeHookEventName::Stop).await;
    f.server.state.observe_native_guards().await;
    assert_eq!(
        f.server.state.list_guards().unwrap().guards[0].state,
        GuardRuntimeState::Armed
    );
    assert_eq!(claim(&f, event).await["ok"], false);
    super::claude_stop::finish_native(f).await;
}

#[tokio::test]
async fn claude_guard_with_dead_hook_pauses_without_terminal_or_peer_fallback() {
    let mut f = Fixture::new().await;
    let session = f.summary().await.session_id;
    f.event(ClaudeHookEventName::StopFailure).await;
    f.server.state.observe_native_guards().await;
    let record = f.server.state.guard_record(&session).unwrap();
    let mut snapshot = ServiceState::restore_guard(&record)
        .unwrap()
        .snapshot()
        .clone();
    let GuardState::Waiting { due_at_ms, .. } = &mut snapshot.state else {
        panic!("failure must schedule guard")
    };
    *due_at_ms = 0;
    f.server
        .state
        .save_guard_snapshot(&session, &snapshot, Some(record.revision))
        .unwrap();
    vibe_platform::terminate_process(f.event.hook_process)
        .await
        .unwrap();
    f.server.state.tick_guards().await;
    let guard = f.server.state.list_guards().unwrap().guards.remove(0);
    assert_eq!(guard.state, GuardRuntimeState::Paused);
    assert_eq!(
        guard.pause_reason,
        Some(vibe_protocol::GuardRuntimePauseReason::PlatformUnavailable)
    );
    let _ = f.process.wait().await;
}
