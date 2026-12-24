//! Real isolated process identities and Hook registry → Service summaries → attention events.
use super::*;
use tokio::io::{AsyncBufReadExt, BufReader};
use vibe_core::attention::{AttentionKind, AttentionObservation, AttentionTracker};

struct Fixture {
    directory: tempfile::TempDir,
    process: tokio::process::Child,
    server: ServiceServer,
    event: ClaudeHookEvent,
    config: ServiceConfig,
    transport: Arc<dyn LocalTransport>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_platform(None).await
    }

    async fn with_platform(platform: Option<Arc<dyn vibe_platform::WindowPlatform>>) -> Self {
        let (directory, transport, config) = isolated_transport_and_config();
        let home = directory.path().join("claude-attention");
        std::fs::create_dir_all(home.join("projects/test")).unwrap();
        let home = home.canonicalize().unwrap();
        // Only this owned shell and its child are used; no real AI session is touched.
        let mut process = tokio::process::Command::new("/bin/sh")
            .args([
                "-c",
                "trap 'kill $child 2>/dev/null' EXIT; sleep 60 & child=$!; echo $child; wait",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap())
            .read_line(&mut line)
            .await
            .unwrap();
        let event = ClaudeHookEvent {
            event: ClaudeHookEventName::SessionStart,
            event_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            claude_process: vibe_platform::process_identity(process.id().unwrap())
                .await
                .unwrap(),
            hook_process: vibe_platform::process_identity(line.trim().parse().unwrap())
                .await
                .unwrap(),
            home: home.clone(),
            working_directory: directory.path().into(),
            automatic_message_id: None,
        };
        std::fs::write(
            home.join("projects/test")
                .join(format!("{}.jsonl", event.session_id)),
            format!(
                "{}\n",
                json!({"sessionId":event.session_id,"cwd":directory.path(),
            "timestamp":"2026-10-01T00:00:00Z","type":"user","message":{"content":"fixture"}})
            ),
        )
        .unwrap();
        std::fs::write(
            home.join("active-agents.json"),
            json!([{"sessionId":event.session_id,
            "pid":event.claude_process.process_id,"cwd":directory.path(),"kind":"interactive"}])
            .to_string(),
        )
        .unwrap();
        let config =
            config.with_tool_programs(None, Some((scripted_claude(directory.path()), home)));
        let transport: Arc<dyn LocalTransport> = Arc::new(transport);
        let server = if let Some(platform) = platform {
            ServiceServer::bind_with_window_platform(Arc::clone(&transport), &config, platform)
                .await
                .unwrap()
        } else {
            ServiceServer::bind(Arc::clone(&transport), &config)
                .await
                .unwrap()
        };
        Self {
            directory,
            process,
            server,
            event,
            config,
            transport,
        }
    }

    async fn restart(self) -> Self {
        let Self {
            directory,
            process,
            server,
            event,
            config,
            transport,
        } = self;
        drop(server);
        let server = ServiceServer::bind(Arc::clone(&transport), &config)
            .await
            .unwrap();
        Self {
            directory,
            process,
            server,
            event,
            config,
            transport,
        }
    }

    async fn event(&mut self, name: ClaudeHookEventName) {
        self.event.event = name;
        self.event.event_id = Uuid::new_v4();
        self.replay().await;
    }

    async fn replay(&self) {
        let mut registries = self.server.state.claude_hooks.lock().await;
        let registry = registries
            .entry(self.event.home.clone())
            .or_insert_with(|| ClaudeHookRegistry::new(&self.event.home).unwrap());
        registry
            .event(&self.event, &self.server.state.hook_processes)
            .await
            .unwrap();
    }

    async fn summary(&self) -> ConversationSummary {
        let mut list = self.server.state.list_conversations().await.unwrap();
        assert_eq!(list.conversations.len(), 1);
        list.conversations.remove(0)
    }

    async fn finish(&mut self) {
        // Terminate only the exact child identity created by this fixture, then reap its parent.
        vibe_platform::terminate_process(self.event.hook_process)
            .await
            .unwrap();
        self.process.wait().await.unwrap();
    }

    async fn observe(
        &self,
        tracker: &mut AttentionTracker,
    ) -> Vec<vibe_core::attention::AttentionEvent> {
        let row = self.summary().await;
        tracker.observe(
            vec![AttentionObservation {
                session_id: row.session_id.to_string(),
                status: row.status,
                turn_id: row.native_turn_id,
                guard_state: None,
            }],
            1,
        )
    }
}

#[tokio::test]
async fn claude_error_history_survives_current_failure_recovery_and_new_turn() {
    let mut f = Fixture::new().await;
    f.event(ClaudeHookEventName::SessionStart).await;
    let id = f.summary().await.session_id;
    let path = f
        .event
        .home
        .join("projects/test")
        .join(format!("{}.jsonl", f.event.session_id));
    let records = [
        json!({"sessionId":f.event.session_id,"cwd":f.event.working_directory,
            "timestamp":"2026-10-18T00:00:00Z","type":"user","message":{"content":"hi"}}),
        json!({"sessionId":f.event.session_id,"cwd":f.event.working_directory,
            "timestamp":"2026-10-18T00:00:01Z","type":"assistant","isApiErrorMessage":true,
            "message":{"content":[{"type":"text","text":"API Error: isolated failure"}]}}),
        json!({"sessionId":f.event.session_id,"cwd":f.event.working_directory,
            "timestamp":"2026-10-18T00:00:02Z","type":"user","message":{"content":"continue"}}),
        json!({"sessionId":f.event.session_id,"cwd":f.event.working_directory,
            "timestamp":"2026-10-18T00:00:03Z","type":"assistant","message":{"content":"recovered"}}),
    ];
    let write = |count| {
        let mut content = String::new();
        for record in &records[..count] {
            content.push_str(&record.to_string());
            content.push('\n');
        }
        std::fs::write(&path, content).unwrap();
    };
    write(2);
    f.event(ClaudeHookEventName::StopFailure).await;
    let read = || ConversationReadRequest {
        session_id: id.clone(),
    };
    let failed = f.server.state.read_conversation(read()).await.unwrap();
    assert_eq!(
        failed.conversation.status,
        ConversationRuntimeStatus::Failed
    );
    assert_eq!(
        failed.error_detail.as_deref(),
        Some("API Error: isolated failure")
    );
    let history = failed.history.unwrap();
    assert_eq!(history.messages.len(), 1);
    assert_eq!(history.diagnostics.len(), 1);
    let diagnostic_id = &history.diagnostics[0].id;
    let anchor_id = &history.messages[0].id;
    assert_eq!(
        history.diagnostics[0].after_message_id.as_ref(),
        Some(anchor_id)
    );
    for (count, event, status) in [
        (
            3,
            ClaudeHookEventName::UserPromptSubmit,
            ConversationRuntimeStatus::InProgress,
        ),
        (
            4,
            ClaudeHookEventName::Stop,
            ConversationRuntimeStatus::Completed,
        ),
    ] {
        write(count);
        f.event(event).await;
        let current = f.server.state.read_conversation(read()).await.unwrap();
        assert_eq!(current.conversation.status, status);
        assert!(current.error_detail.is_none());
        let history = current.history.unwrap();
        assert_eq!(history.messages.len(), count - 1);
        assert_eq!(history.diagnostics.len(), 1);
        assert_eq!(&history.diagnostics[0].id, diagnostic_id);
        assert_eq!(
            history.diagnostics[0].after_message_id.as_ref(),
            Some(anchor_id)
        );
        assert_eq!(history.diagnostics[0].text, "API Error: isolated failure");
    }
    f.finish().await;
}

#[tokio::test]
async fn claude_hook_summary_drives_completion_failure_and_muted_notifications() {
    let mut f = Fixture::new().await;
    let mut tracker = AttentionTracker::default();
    assert_eq!(f.summary().await.status, ConversationRuntimeStatus::Unknown);
    f.event(ClaudeHookEventName::Stop).await;
    let first = f.summary().await;
    assert_eq!(first.status, ConversationRuntimeStatus::Completed);
    assert!(
        first
            .native_turn_id
            .as_ref()
            .unwrap()
            .starts_with("claude-hook:")
    );
    assert!(!first.actions.send && !first.actions.stop && !first.actions.fork);
    assert!(
        f.observe(&mut tracker).await.is_empty(),
        "initial completion is only a baseline"
    );
    let detail = f
        .server
        .state
        .read_conversation(ConversationReadRequest {
            session_id: first.session_id,
        })
        .await
        .unwrap();
    assert_eq!(detail.conversation.status, first.status);
    assert_eq!(detail.conversation.native_turn_id, first.native_turn_id);

    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    assert_eq!(
        f.summary().await.status,
        ConversationRuntimeStatus::InProgress
    );
    assert!(f.observe(&mut tracker).await.is_empty());
    f.event(ClaudeHookEventName::Stop).await;
    assert_eq!(
        f.observe(&mut tracker).await[0].kind,
        AttentionKind::Completed
    );
    f.replay().await;
    assert!(f.observe(&mut tracker).await.is_empty());

    // A complete round can occur between polls; its terminal event still has a unique identity.
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    f.event(ClaudeHookEventName::StopFailure).await;
    assert_eq!(f.observe(&mut tracker).await[0].kind, AttentionKind::Failed);
    assert_eq!(f.summary().await.status, ConversationRuntimeStatus::Failed);
    tracker.set_muted(true);
    f.event(ClaudeHookEventName::Stop).await;
    assert!(f.observe(&mut tracker).await.is_empty());
    assert_eq!(tracker.events().len(), 3);
    tracker.set_muted(false);
    assert!(f.observe(&mut tracker).await.is_empty());

    tracker.disconnected();
    f.event(ClaudeHookEventName::Stop).await;
    assert!(
        f.observe(&mut tracker).await.is_empty(),
        "reconnection never backfills"
    );
    f.event(ClaudeHookEventName::SessionEnd).await;
    assert_eq!(f.summary().await.status, ConversationRuntimeStatus::Closed);
    assert!(f.observe(&mut tracker).await.is_empty());
    f.finish().await;
}

#[tokio::test]
async fn claude_missing_hook_and_dead_process_break_notification_continuity() {
    let mut f = Fixture::new().await;
    let mut tracker = AttentionTracker::default();
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    assert_eq!(
        f.summary().await.status,
        ConversationRuntimeStatus::InProgress
    );
    assert!(f.observe(&mut tracker).await.is_empty());
    f.server.state.claude_hooks.lock().await.clear(); // Service restart / lost Hook state.
    let unknown = f.summary().await;
    assert_eq!(unknown.status, ConversationRuntimeStatus::Unknown);
    assert!(unknown.native_turn_id.is_none());
    assert!(f.observe(&mut tracker).await.is_empty());
    f.event(ClaudeHookEventName::Stop).await;
    assert!(
        f.observe(&mut tracker).await.is_empty(),
        "recovered state is a new baseline"
    );
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    assert!(f.observe(&mut tracker).await.is_empty());
    f.event(ClaudeHookEventName::Stop).await;
    f.finish().await;
    let unknown = f.summary().await;
    assert_eq!(unknown.status, ConversationRuntimeStatus::Unknown);
    assert!(
        unknown.native_turn_id.is_none(),
        "cached files cannot retain trusted state after exit"
    );
    assert!(f.observe(&mut tracker).await.is_empty());
    assert!(tracker.events().is_empty());
}

#[tokio::test]
async fn claude_rejected_automatic_prompt_does_not_create_another_completion() {
    let mut f = Fixture::new().await;
    let mut tracker = AttentionTracker::default();
    f.event(ClaudeHookEventName::SessionStart).await;
    assert_eq!(f.summary().await.status, ConversationRuntimeStatus::Idle);
    assert!(f.observe(&mut tracker).await.is_empty());
    f.event(ClaudeHookEventName::Stop).await;
    assert_eq!(
        f.observe(&mut tracker).await[0].kind,
        AttentionKind::Completed
    );
    let key = f.summary().await.native_turn_id;
    f.event.automatic_message_id = Some("not-a-queued-message".into());
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    let row = f.summary().await;
    assert_eq!(row.status, ConversationRuntimeStatus::Completed);
    assert_eq!(
        row.native_turn_id, key,
        "rejected input cannot change the terminal identity"
    );
    assert!(f.observe(&mut tracker).await.is_empty());
    f.finish().await;
}

#[path = "guard_defaults.rs"]
mod guard_defaults;

#[path = "claude_stop.rs"]
pub(super) mod claude_stop;

#[path = "claude_native_end.rs"]
mod claude_native_end;

#[tokio::test]
async fn service_completion_projection_is_shared_by_parallel_clients_and_survives_runtime_reload() {
    let mut f = Fixture::new().await;
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    assert!(!f.summary().await.completion_pending);
    f.event(ClaudeHookEventName::Stop).await;
    assert!(f.summary().await.completion_pending);
    let source = ServiceRemoteConversationSource {
        state: Arc::downgrade(&f.server.state),
    };
    let lists = futures_util::future::join_all((0..4).map(|_| source.list())).await;
    for list in lists {
        assert!(list.unwrap().conversations[0].completion_pending);
    }
    // The native Hook registry remains live; only durable completion state is reloaded.
    let restored = {
        let database = f.server.state.database.lock().unwrap();
        crate::completion::CompletionRuntime::load(&database)
    };
    *f.server.state.completions.lock().unwrap() = restored;
    assert!(f.summary().await.completion_pending);
    let id = f.summary().await.session_id;
    f.server
        .state
        .read_conversation(ConversationReadRequest { session_id: id })
        .await
        .unwrap();
    assert!(
        f.summary().await.completion_pending,
        "viewing never acknowledges completion"
    );
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    assert!(!f.summary().await.completion_pending);
    f.event(ClaudeHookEventName::Stop).await;
    assert!(f.summary().await.completion_pending);
    f.finish().await;
}

#[tokio::test]
async fn service_worker_records_completion_without_desktop_or_web_clients() {
    let mut f = Fixture::new().await;
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    let summary = f.summary().await;
    f.server
        .state
        .configure_guard(guard_defaults::toggle(&summary.session_id, false))
        .await
        .unwrap();
    let Fixture {
        directory,
        mut process,
        server,
        mut event,
        ..
    } = f;
    let state = Arc::clone(&server.state);
    let shutdown = server.shutdown_tx.clone();
    let task = tokio::spawn(server.run());
    event.event = ClaudeHookEventName::Stop;
    event.event_id = Uuid::new_v4();
    {
        let mut registries = state.claude_hooks.lock().await;
        registries
            .get_mut(&event.home)
            .unwrap()
            .event(&event, &state.hook_processes)
            .await
            .unwrap();
    }
    // Inspect durable bytes only: invoking list here would itself become a UI observation.
    timeout(Duration::from_secs(10), async {
        loop {
            let pending = {
                let database = state.database.lock().unwrap();
                vibe_storage::CompletionRepository::new(&database)
                    .load()
                    .unwrap()
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    .is_some_and(|value| {
                        value["entries"][summary.session_id.as_str()]["pending"] == true
                    })
            };
            if pending {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    shutdown.send(true).unwrap();
    timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    vibe_platform::terminate_process(event.hook_process)
        .await
        .unwrap();
    process.wait().await.unwrap();
    drop(directory);
}

#[tokio::test]
async fn service_restart_rechecks_live_native_turn_before_restoring_completion() {
    let mut f = Fixture::new().await;
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    assert!(!f.summary().await.completion_pending);
    f.event(ClaudeHookEventName::Stop).await;
    assert!(f.summary().await.completion_pending);
    f = f.restart().await;
    assert!(
        !f.summary().await.completion_pending,
        "lost Hook evidence is unknown, not completed"
    );
    f.replay().await;
    assert!(
        f.summary().await.completion_pending,
        "same verified terminal identity restores"
    );
    f = f.restart().await;
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    assert!(
        !f.summary().await.completion_pending,
        "continued while Desktop was away"
    );
    f.event(ClaudeHookEventName::Stop).await;
    assert!(f.summary().await.completion_pending);
    f = f.restart().await;
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    f.event(ClaudeHookEventName::Stop).await;
    assert!(
        !f.summary().await.completion_pending,
        "offline different completion is only a baseline"
    );
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    assert!(!f.summary().await.completion_pending);
    f.event(ClaudeHookEventName::Stop).await;
    assert!(f.summary().await.completion_pending);
    f.finish().await;
}

/// ADR0526: the list's Hook cross-check shares the recent agent list; actions still probe fresh.
#[cfg(unix)]
#[tokio::test]
async fn display_observation_shares_recent_agent_probes_while_actions_probe_fresh() {
    use crate::claude_stop::Probe;
    let mut f = Fixture::new().await;
    std::fs::create_dir_all(f.event.home.join("sessions")).unwrap();
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    let session = f.summary().await.session_id;
    let log = f.directory.path().join("agent-probes.log");
    std::fs::write(
        f.directory.path().join("claude-test"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.272 (Claude Code)'; exit 0; fi\n\
             if [ \"$1\" = \"agents\" ]; then echo x >> '{}'; cat \"$CLAUDE_CONFIG_DIR/active-agents.json\"; exit 0; fi\nexit 1\n",
            log.display()
        ),
    )
    .unwrap();
    let probes = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count()
    };
    // Past the shared list's lifetime, so display probes at most once from here.
    tokio::time::sleep(Duration::from_millis(1600)).await;
    for _ in 0..5 {
        let observation = f
            .server
            .state
            .claude_observation(&session, Probe::Display)
            .await
            .unwrap();
        assert_eq!(
            observation.status,
            vibe_integrations::ClaudeSessionStatus::InProgress
        );
    }
    assert_eq!(probes(), 1, "display shares one recent agent list");
    for expected in 2..=3 {
        f.server
            .state
            .claude_observation(&session, Probe::Fresh)
            .await
            .unwrap();
        assert_eq!(probes(), expected, "every action probes fresh");
    }
    f.finish().await;
}
