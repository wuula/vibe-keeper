//! Isolated transcripts/processes and a fake window: never types into a desktop terminal.
//! ADR0508: Claude scheduled messages go only to a Host-verified built-in terminal.
use super::*;
use vibe_platform::{WindowApplicationKind, WindowControlLevel, WindowDescriptor};
use vibe_protocol::{AutomationConfig, AutomationSchedule, OperationId, Revision};

struct ClaudeFixture {
    _directory: tempfile::TempDir,
    /// Keeps the authenticated Hook process (and its identity) alive for the fixture.
    _hook: tokio::process::Child,
    server: ServiceServer,
    platform: FakePlatform,
    event: ClaudeHookEvent,
    config: AutomationConfig,
}

fn fake_pane(process: ProcessIdentity) -> FakePlatform {
    let platform = FakePlatform::new();
    platform.add_process(process);
    let window = WindowDescriptor {
        window_id: WindowId::new(),
        owner: process,
        native_window_id: 9,
        application_id: "test.terminal".into(),
        application_kind: WindowApplicationKind::Terminal,
        control_level: WindowControlLevel::TextAndKeys,
    };
    platform.add_window(window.clone());
    platform.set_terminal_pane(window.window_id, process, "isolated-pane");
    platform
}

async fn fixture() -> ClaudeFixture {
    let (directory, transport, config) = isolated_transport_and_config();
    enable_enhanced_guard(&config);
    let home = directory.path().join("claude-automation");
    std::fs::create_dir_all(home.join("projects/test")).unwrap();
    let home = home.canonicalize().unwrap();
    let native = Uuid::new_v4();
    let transcript = home.join("projects/test").join(format!("{native}.jsonl"));
    std::fs::write(
        &transcript,
        format!(
            "{}\n",
            json!({"sessionId":native,"cwd":directory.path(),
        "timestamp":"2026-09-30T00:00:00Z","type":"user","message":{"content":"earlier"}})
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("active-agents.json"),
        json!([{"sessionId":native,
        "pid":std::process::id(),"cwd":directory.path(),"kind":"interactive"}])
        .to_string(),
    )
    .unwrap();
    let executable = scripted_claude(directory.path());
    let session_id = ClaudeAdapter::new(&executable, &home)
        .unwrap()
        .discover_sessions()
        .unwrap()[0]
        .id
        .clone();
    let config = config.with_tool_programs(None, Some((executable, home.clone())));
    let process = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let platform = fake_pane(process);
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport),
        &config,
        Arc::new(platform.clone()),
    )
    .await
    .unwrap();
    let hook = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let event = ClaudeHookEvent {
        event: ClaudeHookEventName::Stop,
        event_id: Uuid::new_v4(),
        session_id: native,
        claude_process: process,
        hook_process: vibe_platform::process_identity(hook.id().unwrap())
            .await
            .unwrap(),
        home: home.clone(),
        working_directory: directory.path().into(),
        automatic_message_id: None,
    };
    let mut registry = ClaudeHookRegistry::new(&home).unwrap();
    registry
        .event(&event, &server.state.hook_processes)
        .await
        .unwrap();
    server
        .state
        .claude_hooks
        .lock()
        .await
        .insert(home, registry);
    let config = AutomationConfig {
        id: Uuid::new_v4(),
        session_id,
        schedule: AutomationSchedule::Once {
            at_ms: unix_time_millis().unwrap() + 60_000,
        },
        text: "private isolated heartbeat".into(),
        max_sends: None,
        builtin_target: None,
    };
    ClaudeFixture {
        _directory: directory,
        _hook: hook,
        server,
        platform,
        event,
        config,
    }
}

fn disable_windows(f: &ClaudeFixture) {
    let database = f.server.state.database.lock().unwrap();
    let repository = vibe_storage::WorkspacePreferencesRepository::new(&database);
    let mut preferences = repository.get().unwrap();
    preferences.enhanced_guard_enabled = false;
    repository.save(preferences.revision, preferences).unwrap();
}

/// ADR0508: even with enhanced window control on and a matching external pane, Claude scheduled
/// messages are not offered there, and checking never touches the window platform.
#[tokio::test]
async fn external_claude_pane_is_never_a_scheduled_message_target() {
    let f = fixture().await;
    let targets = f
        .server
        .state
        .automation_targets(&f.config.session_id)
        .await
        .unwrap();
    assert_eq!(targets.builtin, None);
    assert_eq!(
        targets.unavailable_reason.as_deref(),
        Some("built_in_terminal_required")
    );
    assert_eq!(
        f.server
            .state
            .validate_automation_target(&f.config)
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    assert_eq!(
        f.server
            .state
            .send_automation(&f.config, OperationId::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    assert!(
        !f.platform
            .calls()
            .iter()
            .any(|call| matches!(call, PlatformCall::Window(..))
                || *call == PlatformCall::Operation(PlatformOperation::ListWindows)),
        "no window discovery or input: {:?}",
        f.platform.calls()
    );
}

/// A saved pane task from an earlier version would fail closed on any send path.
#[tokio::test]
async fn saved_claude_automation_with_a_pane_target_is_rejected() {
    let f = fixture().await;
    let mut value = serde_json::to_value(&f.config).unwrap();
    value["terminal_target"] = json!({"pane_id": "isolated-pane"});
    assert!(serde_json::from_value::<AutomationConfig>(value).is_err());
}

#[tokio::test]
async fn builtin_target_is_offered_only_after_host_verification() {
    let f = fixture().await;
    disable_windows(&f);
    let calls_before = f.platform.calls().len();
    let session = f.config.session_id.clone();
    let forged = vibe_protocol::AutomationBuiltinTarget {
        terminal_id: vibe_protocol::TerminalId::new(),
        host_generation: vibe_protocol::HostGeneration::new(),
        process: vibe_protocol::ConversationProcessIdentity {
            process_id: f.event.claude_process.process_id,
            started_at: f.event.claude_process.started_at.to_string(),
        },
    };
    let mut builtin = f.config.clone();
    builtin.builtin_target = Some(forged.clone());
    let targets = f.server.state.automation_targets(&session).await.unwrap();
    assert_eq!(targets.builtin, None);
    assert_eq!(
        targets.unavailable_reason.as_deref(),
        Some("built_in_terminal_required")
    );
    assert_eq!(
        f.server
            .state
            .validate_automation_target(&builtin)
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    // An association alone is not proof: the Host must verify the foreground tool.
    super::claude_attention::claude_stop::associate_unreachable_host_in(
        &f.server,
        &f.event.working_directory,
        &session,
    );
    let targets = f.server.state.automation_targets(&session).await.unwrap();
    assert_eq!(targets.builtin, None);
    assert_eq!(
        targets.unavailable_reason.as_deref(),
        Some("authenticated_hook_required")
    );
    assert_eq!(
        f.server
            .state
            .send_automation(&builtin, OperationId::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    assert_eq!(
        f.platform.calls().len(),
        calls_before,
        "no window call on any refusal: {:?}",
        f.platform.calls()
    );
}

/// ADR0506: idle heartbeats were removed. Rows left by older versions are deleted at startup,
/// before any snapshot is decoded, and scheduled messages are kept.
#[test]
fn startup_purges_legacy_heartbeats_and_keeps_scheduled_messages() {
    use vibe_storage::{AutomationRepository, Database};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite3");
    let database = Database::open(&path).unwrap();
    let now = unix_time_millis().unwrap();
    let codex = "codex:0123456789ab:22222222-2222-4222-8222-222222222222";
    let scheduled = automation::Entry {
        revision: Revision::new(0),
        job: vibe_core::automation::AutomationJob::new(
            AutomationConfig {
                id: Uuid::new_v4(),
                session_id: codex.parse().unwrap(),
                schedule: AutomationSchedule::Interval {
                    start_at_ms: 4_102_444_800_000,
                    every_ms: 3_600_000,
                },
                text: "scheduled".into(),
                max_sends: Some(5),
                builtin_target: None,
            },
            true,
            now,
        ),
    };
    AutomationRepository::new(&database)
        .save(&scheduled.record().unwrap(), None)
        .unwrap();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute(
            "INSERT INTO automations(id,session_id,heartbeat,revision,snapshot_json) VALUES(?1,?2,1,0,?3)",
            rusqlite::params![
                Uuid::new_v4().to_string(),
                "claude:0123456789ab:11111111-1111-4111-8111-111111111111",
                r#"{"config":{"schedule":{"kind":"heartbeat","idle_ms":180000}}}"#
            ],
        )
    .unwrap();
    let runtime = automation::AutomationRuntime::load(&database, now).unwrap();
    assert_eq!(runtime.jobs.len(), 1);
    assert!(runtime.jobs.contains_key(&scheduled.job.config.id));
    let rows: u64 = raw
        .query_row("SELECT COUNT(*) FROM automations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

/// ADR0508: earlier Claude tasks aimed at an external pane load without the removed field and
/// stay paused until the user picks the built-in terminal; other tasks are untouched.
#[test]
fn startup_drops_pane_targets_and_pauses_those_tasks() {
    use vibe_storage::{AutomationRepository, Database};
    let directory = tempfile::tempdir().unwrap();
    let database = Database::open(directory.path().join("state.sqlite3")).unwrap();
    let now = unix_time_millis().unwrap();
    let job = |session: &str| {
        vibe_core::automation::AutomationJob::new(
            AutomationConfig {
                id: Uuid::new_v4(),
                session_id: session.parse().unwrap(),
                schedule: AutomationSchedule::Interval {
                    start_at_ms: 4_102_444_800_000,
                    every_ms: 3_600_000,
                },
                text: "scheduled".into(),
                max_sends: None,
                builtin_target: None,
            },
            true,
            now,
        )
    };
    let pane = job("claude:0123456789ab:11111111-1111-4111-8111-111111111111");
    let plain = job("claude:0123456789ab:22222222-2222-4222-8222-222222222222");
    for (job, target) in [
        (
            &pane,
            json!({"window": {}, "process": {}, "pane_id": "old-pane"}),
        ),
        (&plain, Value::Null),
    ] {
        let mut snapshot = serde_json::to_value(job).unwrap();
        snapshot["config"]["terminal_target"] = target;
        AutomationRepository::new(&database)
            .save(
                &vibe_storage::AutomationRecord {
                    id: job.config.id,
                    session_id: job.config.session_id.clone(),
                    revision: Revision::new(0),
                    snapshot_json: snapshot.to_string(),
                },
                None,
            )
            .unwrap();
    }
    let runtime = automation::AutomationRuntime::load(&database, now).unwrap();
    let paused = &runtime.jobs[&pane.config.id].job;
    assert_eq!(
        paused.pause_reason.as_deref(),
        Some("built_in_terminal_required")
    );
    assert!(paused.history.is_empty(), "nothing was sent or skipped");
    assert_eq!(runtime.jobs[&plain.config.id].job.pause_reason, None);
    let stored = AutomationRepository::new(&database).list().unwrap();
    assert!(
        stored
            .iter()
            .all(|record| !record.snapshot_json.contains("terminal_target"))
    );
    // A second start keeps the pause; nothing reappears.
    let again = automation::AutomationRuntime::load(&database, now).unwrap();
    assert_eq!(
        again.jobs[&pane.config.id].job.pause_reason.as_deref(),
        Some("built_in_terminal_required")
    );
}
