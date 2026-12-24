//! Native registry/peer plus authenticated Hook and exact-pane stop integration.
use super::*;
use std::os::unix::fs::PermissionsExt;
use vibe_platform::{
    WindowApplicationKind, WindowControlLevel, WindowDescriptor, testing::FakePlatform,
};
use vibe_protocol::OperationId;

async fn spawn_native_peer(
    socket: &std::path::Path,
    capture: &std::path::Path,
    transcript: &std::path::Path,
    session_id: Uuid,
) -> (tokio::process::Child, u32) {
    let mut child = tokio::process::Command::new("python3")
        .args([
            "-u",
            "-c",
            "import datetime,json,socket,sys,subprocess\ns=socket.socket(socket.AF_UNIX);s.bind(sys.argv[1]);s.listen()\np=subprocess.Popen(['sleep','90']);print(p.pid,flush=True)\nwhile True:\n c,_=s.accept();r=c.makefile('rb');auth=r.readline();line=r.readline()\n if line:\n  msg=json.loads(line);open(sys.argv[2],'w').write(json.dumps(msg))\n  body='Another Claude session sent a message:\\n'+msg['message']['content']+'\\n\\nThis came from another Claude session — not typed by your user, but working on their behalf.'\n  rec={'type':'user','sessionId':sys.argv[4],'uuid':msg['uuid'],'origin':{'kind':'peer','from':msg['from'],'msg_id':msg['msg_id']},'message':{'content':body},'timestamp':datetime.datetime.now(datetime.timezone.utc).isoformat()}\n  open(sys.argv[3],'a').write(json.dumps(rec)+'\\n')\n c.close()",
        ])
        .arg(socket)
        .arg(capture)
        .arg(transcript)
        .arg(session_id.to_string())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .await
        .unwrap();
    (child, line.trim().parse().unwrap())
}

pub(super) async fn native_fixture() -> (Fixture, FakePlatform, PathBuf, Value, tempfile::TempDir) {
    native_fixture_with_window(|platform| Arc::new(platform)).await
}

async fn native_fixture_with_window(
    wrap: impl FnOnce(FakePlatform) -> Arc<dyn vibe_platform::WindowPlatform>,
) -> (Fixture, FakePlatform, PathBuf, Value, tempfile::TempDir) {
    use sha2::{Digest, Sha256};
    let platform = FakePlatform::new();
    let mut f = Fixture::with_platform(Some(wrap(platform.clone()))).await;
    f.finish().await;
    let short = tempfile::Builder::new()
        .prefix("vs-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = short.path().canonicalize().unwrap().join("native.sock");
    let capture = short.path().join("capture.json");
    let transcript = f
        .event
        .home
        .join("projects/test")
        .join(format!("{}.jsonl", f.event.session_id));
    let (child, hook_pid) =
        spawn_native_peer(&socket, &capture, &transcript, f.event.session_id).await;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    f.event.claude_process = vibe_platform::process_identity(child.id().unwrap())
        .await
        .unwrap();
    f.event.hook_process = vibe_platform::process_identity(hook_pid).await.unwrap();
    f.process = child;
    let pid = f.event.claude_process.process_id;
    std::fs::write(
        f.event.home.join("active-agents.json"),
        json!([{"sessionId":f.event.session_id,
        "pid":pid,"cwd":f.event.working_directory,"kind":"interactive"}])
        .to_string(),
    )
    .unwrap();
    let start = tokio::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .env("TZ", "UTC")
        .env("LC_ALL", "C")
        .output()
        .await
        .unwrap();
    let start = String::from_utf8(start.stdout).unwrap().trim().to_owned();
    let sessions = f.event.home.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let registry = sessions.join(format!("{pid}.json"));
    let value = json!({"pid":pid,"sessionId":f.event.session_id,"version":"2.1.272","peerProtocol":1,
        "cwd":f.event.working_directory,"kind":"interactive","messagingSocketPath":socket,"status":"busy","statusUpdatedAt":1,"procStart":start});
    std::fs::write(&registry, value.to_string()).unwrap();
    let digest = Sha256::digest(socket.to_str().unwrap().as_bytes());
    let key = sessions.join(format!("{pid}.{digest:x}.key"));
    std::fs::write(
        &key,
        json!({"peerToken":"0123456789abcdef0123456789abcdef","procStart":start}).to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    platform.add_process(f.event.claude_process);
    let window = WindowDescriptor {
        window_id: WindowId::new(),
        owner: f.event.claude_process,
        native_window_id: 77,
        application_id: "test.terminal".into(),
        application_kind: WindowApplicationKind::Terminal,
        control_level: WindowControlLevel::TextAndKeys,
    };
    platform.add_window(window.clone());
    platform.set_terminal_pane(window.window_id, f.event.claude_process, "pane-a");
    let mut preferences = f.server.state.workspace_preferences().unwrap();
    preferences.enhanced_guard_enabled = true;
    f.server
        .state
        .save_workspace_preferences(vibe_protocol::WorkspacePreferencesSaveRequest {
            operation_id: OperationId::new(),
            expected_revision: preferences.revision,
            preferences,
        })
        .await
        .unwrap();
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    let session = f.summary().await.session_id;
    crate::conversations::claude_adapter(
        &f.server
            .state
            .session_runtime(vibe_protocol::ToolKind::Claude, &session)
            .unwrap()
            .unwrap(),
    )
    .unwrap()
    .native_status(&session)
    .await
    .expect("native status fixture");
    (f, platform, registry, value, short)
}

pub(super) async fn finish_native(mut f: Fixture) {
    let _ = vibe_platform::terminate_process(f.event.hook_process).await;
    f.process.kill().await.unwrap();
    f.process.wait().await.unwrap();
}

#[tokio::test]
async fn native_idle_after_active_hook_disables_guard_but_old_idle_and_success_do_not() {
    let (mut f, _, path, mut registry, _short) = native_fixture().await;
    let session = f.summary().await.session_id;
    registry["status"] = json!("idle");
    write_registry(&path, &registry);
    assert_eq!(
        f.summary().await.status,
        ConversationRuntimeStatus::InProgress
    );
    f.server.state.observe_native_guards().await;
    assert!(f.server.state.guard_record(&session).is_ok());
    tokio::time::sleep(Duration::from_millis(5)).await;
    registry["statusUpdatedAt"] = json!(unix_time_millis().unwrap());
    write_registry(&path, &registry);
    // Allow ordinary terminal Hook delivery to settle before treating the unmatched idle as stop.
    assert_eq!(
        f.summary().await.status,
        ConversationRuntimeStatus::InProgress
    );
    tokio::time::sleep(Duration::from_millis(1050)).await;
    assert_eq!(f.summary().await.status, ConversationRuntimeStatus::Idle);
    f.server.state.observe_native_guards().await;
    assert!(f.server.state.guard_record(&session).is_err());
    f.summary().await;
    assert!(f.server.state.guard_record(&session).is_err());
    f.server
        .state
        .configure_guard(super::guard_defaults::toggle(&session, true))
        .await
        .unwrap();
    f.server.state.observe_native_guards().await;
    assert!(f.server.state.guard_record(&session).is_ok());
    f.event(ClaudeHookEventName::Stop).await;
    f.server.state.observe_native_guards().await;
    assert_eq!(
        f.summary().await.status,
        ConversationRuntimeStatus::Completed
    );
    assert!(f.server.state.guard_record(&session).is_ok());
    finish_native(f).await;
}

#[tokio::test]
async fn claude_stop_rechecks_turn_and_confirms_one_escape_without_losing_guard_intent() {
    let (f, platform, path, mut registry, _short) = native_fixture().await;
    let summary = f.summary().await;
    assert!(summary.actions.stop);
    let request = ConversationStopRequest {
        session_id: summary.session_id.clone(),
        operation_id: OperationId::new(),
        native_turn_id: summary.native_turn_id.unwrap(),
    };
    let stale = ConversationStopRequest {
        native_turn_id: "old-turn".into(),
        operation_id: OperationId::new(),
        ..request.clone()
    };
    assert_eq!(
        f.server
            .state
            .stop_conversation(stale)
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    assert!(f.server.state.guard_record(&summary.session_id).is_ok());
    let observe_input = async {
        loop {
            if platform.calls().iter().any(|call| {
                matches!(
                    call,
                    vibe_platform::testing::PlatformCall::Window(
                        vibe_platform::testing::PlatformOperation::SendKey,
                        _
                    )
                )
            }) {
                registry["status"] = json!("idle");
                registry["statusUpdatedAt"] = json!(unix_time_millis().unwrap());
                write_registry(&path, &registry);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(
            f.server.state.stop_conversation(request.clone()),
            observe_input
        )
    })
    .await
    .unwrap();
    assert!(result.unwrap().accepted);
    assert!(f.server.state.guard_record(&summary.session_id).is_err());
    assert!(
        f.server
            .state
            .stop_conversation(request)
            .await
            .unwrap()
            .accepted
    );
    assert_eq!(
        platform
            .calls()
            .iter()
            .filter(|call| matches!(
                call,
                vibe_platform::testing::PlatformCall::Window(
                    vibe_platform::testing::PlatformOperation::SendKey,
                    _
                )
            ))
            .count(),
        1
    );
    finish_native(f).await;
}

pub(super) fn write_registry(path: &std::path::Path, registry: &Value) {
    let pending = path.with_extension("pending");
    std::fs::write(&pending, registry.to_string()).unwrap();
    std::fs::rename(pending, path).unwrap();
}

#[tokio::test]
async fn empty_claude_association_marks_the_first_catalog_without_enabling_guard_or_writing() {
    use vibe_storage::{
        NewTerminal, TerminalBackend, TerminalRepository, WorkspaceRepository,
        WorkspaceTerminalRecord,
    };
    let (f, _, path, mut registry, short) = native_fixture().await;
    let session = f.summary().await.session_id;
    let transcript = f
        .event
        .home
        .join("projects/test")
        .join(format!("{}.jsonl", f.event.session_id));
    std::fs::remove_file(&transcript).unwrap();
    registry["status"] = json!("idle");
    write_registry(&path, &registry);
    let terminal_id = vibe_protocol::TerminalId::new();
    let generation = vibe_protocol::HostGeneration::new();
    let host = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    {
        let db = f.server.state.database.lock().unwrap();
        let guards = ConversationGuardRepository::new(&db);
        let guard = guards.get(&session).unwrap();
        guards.delete(&session, guard.revision).unwrap();
        let terminals = TerminalRepository::new(&db);
        let record = terminals
            .create_with_host(&NewTerminal {
                terminal_id,
                host_generation: generation,
                backend: TerminalBackend::ManagedHost,
                endpoint: "owned-empty-claude".into(),
                process_id: Some(host.process_id),
                process_started_at: Some(host.started_at),
                display_name: "Owned Claude".into(),
                working_directory: f.event.working_directory.to_string_lossy().into_owned(),
                command: "claude".into(),
            })
            .unwrap();
        terminals
            .update_state(
                terminal_id,
                record.revision,
                vibe_storage::TerminalState::Running,
            )
            .unwrap();
        WorkspaceRepository::new(&db)
            .save(&WorkspaceTerminalRecord {
                integration: vibe_protocol::TerminalIntegration::Legacy,
                terminal_id,
                host_generation: generation,
                tool: Some(vibe_protocol::ToolKind::Claude),
                tool_home: Some((vibe_protocol::ToolKind::Claude, f.event.home.clone())),
                context_session_id: None,
                child_process_id: Some(f.event.claude_process.process_id),
                child_process_started_at: Some(f.event.claude_process.started_at),
                linked_session_id: None,
                shell_first: false,
                active_session_id: None,
                associated_session_ids: Vec::new(),
            })
            .unwrap();
    }
    f.server.state.discovery_reads.invalidate();
    let rows = f.server.state.list_conversations().await.unwrap();
    let row = rows
        .conversations
        .iter()
        .find(|r| r.session_id == session)
        .unwrap();
    assert!(
        row.not_started && row.embedded_terminal,
        "first catalog must use its new association"
    );
    assert!(f.server.state.guard_record(&session).is_err());
    assert_eq!(
        f.server
            .state
            .guard_association_process(&session)
            .await
            .unwrap(),
        f.event.claude_process
    );
    assert!(
        f.server.state.conversation_process(session).await.is_err(),
        "association evidence must not grant action authority"
    );
    assert!(!transcript.exists() && !short.path().join("capture.json").exists());
    finish_native(f).await;
}

#[tokio::test]
async fn empty_claude_association_preserves_external_and_rejects_bad_native_identity() {
    let (f, _, path, mut registry, short) = native_fixture().await;
    let session = f.summary().await.session_id;
    let transcript = f
        .event
        .home
        .join("projects/test")
        .join(format!("{}.jsonl", f.event.session_id));
    std::fs::remove_file(&transcript).unwrap();
    registry["status"] = json!("idle");
    write_registry(&path, &registry);
    f.server.state.discovery_reads.invalidate();
    let row = f.summary().await;
    assert!(
        row.not_started && !row.embedded_terminal,
        "a real external peer has no Host association"
    );
    assert_eq!(
        f.server
            .state
            .guard_association_process(&session)
            .await
            .unwrap(),
        f.event.claude_process
    );
    let agents_path = f.event.home.join("active-agents.json");
    let agent = json!({"sessionId":f.event.session_id,"pid":f.event.claude_process.process_id,
        "cwd":f.event.working_directory,"kind":"interactive"});
    let mut background = agent.clone();
    background["kind"] = json!("background");
    let mut other = agent.clone();
    other["sessionId"] = json!(Uuid::new_v4());
    for agents in [json!([background]), json!([agent, other])] {
        std::fs::write(&agents_path, agents.to_string()).unwrap();
        assert!(
            f.server
                .state
                .guard_association_process(&session)
                .await
                .is_err()
        );
    }
    std::fs::write(&agents_path, json!([agent]).to_string()).unwrap();
    for (key, value) in [
        ("sessionId", json!(Uuid::new_v4())),
        ("procStart", json!("invalid-start")),
        ("status", json!("busy")),
    ] {
        let mut changed = registry.clone();
        changed[key] = value;
        write_registry(&path, &changed);
        assert!(
            f.server
                .state
                .guard_association_process(&session)
                .await
                .is_err()
        );
    }
    write_registry(&path, &registry);
    std::fs::write(&transcript, "malformed native record\n").unwrap();
    assert!(
        f.server
            .state
            .guard_association_process(&session)
            .await
            .is_err(),
        "damaged records cannot become empty identity"
    );
    assert!(!short.path().join("capture.json").exists());
    finish_native(f).await;
}

type WindowReadGate = Arc<
    std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
>;

struct GatedWindows {
    platform: FakePlatform,
    gate: WindowReadGate,
}

#[async_trait::async_trait]
impl vibe_platform::WindowPlatform for GatedWindows {
    async fn capabilities(&self) -> vibe_platform::WindowCapabilities {
        self.platform.capabilities().await
    }

    async fn windows(&self) -> Result<Vec<WindowDescriptor>, vibe_platform::PlatformError> {
        let gate = self.gate.lock().unwrap().take();
        if let Some((arrived, resume)) = gate {
            let _ = arrived.send(());
            let _ = resume.await;
        }
        self.platform.windows().await
    }

    async fn terminal_pane(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
    ) -> Result<String, vibe_platform::PlatformError> {
        self.platform.terminal_pane(window, process).await
    }

    async fn send_terminal_escape(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
    ) -> Result<(), vibe_platform::PlatformError> {
        self.platform
            .send_terminal_escape(window, process, pane)
            .await
    }

    async fn focus(&self, window: &WindowDescriptor) -> Result<(), vibe_platform::PlatformError> {
        self.platform.focus(window).await
    }

    async fn send_text(
        &self,
        window: &WindowDescriptor,
        text: &str,
    ) -> Result<(), vibe_platform::PlatformError> {
        self.platform.send_text(window, text).await
    }

    async fn send_key(
        &self,
        window: &WindowDescriptor,
        key: &vibe_platform::KeyInput,
    ) -> Result<(), vibe_platform::PlatformError> {
        self.platform.send_key(window, key).await
    }
}

#[tokio::test]
async fn claude_stop_allows_same_turn_hook_activity_but_rejects_replacement_or_completion() {
    for event_name in [
        ClaudeHookEventName::PreToolUse,
        ClaudeHookEventName::PostToolUse,
        ClaudeHookEventName::Notification,
        ClaudeHookEventName::UserPromptSubmit,
        ClaudeHookEventName::Stop,
    ] {
        stop_during_hook_event(event_name).await;
    }
}

async fn stop_during_hook_event(event_name: ClaudeHookEventName) {
    let same_turn = !matches!(
        event_name,
        ClaudeHookEventName::UserPromptSubmit | ClaudeHookEventName::Stop
    );
    let gate = WindowReadGate::default();
    let (f, platform, path, mut registry, _short) = native_fixture_with_window(|platform| {
        Arc::new(GatedWindows {
            platform,
            gate: gate.clone(),
        })
    })
    .await;
    let summary = f.summary().await;
    let request = ConversationStopRequest {
        session_id: summary.session_id.clone(),
        operation_id: OperationId::new(),
        native_turn_id: summary.native_turn_id.unwrap(),
    };
    let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
    *gate.lock().unwrap() = Some((arrived_tx, resume_rx));
    let mut event = f.event.clone();
    event.event = event_name;
    event.event_id = Uuid::new_v4();
    let (finished_tx, mut finished_rx) = tokio::sync::watch::channel(false);
    let advance = async {
        // A barrier guarantees that the new event lands after the stop's first Hook read,
        // during window preflight. No timing guess controls the race under test.
        arrived_rx.await.unwrap();
        f.server
            .state
            .claude_hooks
            .lock()
            .await
            .get_mut(&event.home)
            .unwrap()
            .event(&event, &f.server.state.hook_processes)
            .await
            .unwrap();
        resume_tx.send(()).unwrap();
        loop {
            if platform.calls().iter().any(|call| {
                matches!(
                    call,
                    vibe_platform::testing::PlatformCall::Window(
                        vibe_platform::testing::PlatformOperation::SendKey,
                        _
                    )
                )
            }) {
                registry["status"] = json!("idle");
                registry["statusUpdatedAt"] = json!(unix_time_millis().unwrap());
                write_registry(&path, &registry);
                break;
            }
            tokio::select! {
                _ = finished_rx.changed() => break,
                () = tokio::time::sleep(Duration::from_millis(5)) => {},
            }
        }
    };
    let stop = async {
        let result = f.server.state.stop_conversation(request.clone()).await;
        let _ = finished_tx.send(true);
        result
    };
    let outcome = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(stop, advance).0
    })
    .await;
    let input_count = platform
        .calls()
        .iter()
        .filter(|call| {
            matches!(
                call,
                vibe_platform::testing::PlatformCall::Window(
                    vibe_platform::testing::PlatformOperation::SendKey,
                    _
                )
            )
        })
        .count();
    let guard_enabled = f.server.state.guard_record(&summary.session_id).is_ok();
    finish_native(f).await;
    let result = outcome.expect("stop race must terminate");
    if same_turn {
        assert!(result.unwrap().accepted, "{event_name:?}");
        assert_eq!(input_count, 1, "{event_name:?}");
        assert!(!guard_enabled);
    } else {
        assert!(result.is_err(), "{event_name:?}");
        assert_eq!(input_count, 0, "{event_name:?}");
        assert!(guard_enabled);
    }
}

#[tokio::test]
async fn revoked_device_does_not_input_and_unknown_escape_is_never_replayed() {
    let (f, platform, _, _, _short) = native_fixture().await;
    let summary = f.summary().await;
    let request = ConversationStopRequest {
        session_id: summary.session_id.clone(),
        operation_id: OperationId::new(),
        native_turn_id: summary.native_turn_id.unwrap(),
    };
    assert_eq!(
        f.server
            .state
            .stop_conversation_owned(request.clone(), Some(Uuid::new_v4()))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthorized
    );
    assert!(f.server.state.guard_record(&summary.session_id).is_ok());
    platform.fail_next(
        vibe_platform::testing::PlatformOperation::SendKey,
        vibe_platform::PlatformError::unavailable("test interrupted input"),
    );
    assert_eq!(
        f.server
            .state
            .stop_conversation(request.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::OutcomeUnknown
    );
    assert!(f.server.state.guard_record(&summary.session_id).is_err());
    let calls = platform.calls();
    assert_eq!(
        f.server
            .state
            .stop_conversation(request)
            .await
            .unwrap_err()
            .code,
        ErrorCode::OutcomeUnknown
    );
    assert_eq!(platform.calls(), calls);
    finish_native(f).await;
}

/// Associates the session with a running built-in terminal whose Host cannot be reached.
fn associate_unreachable_host(f: &Fixture, session: &vibe_protocol::ToolSessionId) {
    associate_unreachable_host_in(&f.server, &f.event.working_directory, session);
}

pub(in crate::tests) fn associate_unreachable_host_in(
    server: &ServiceServer,
    working_directory: &std::path::Path,
    session: &vibe_protocol::ToolSessionId,
) {
    let database = server.state.database.lock().unwrap();
    let terminals = vibe_storage::TerminalRepository::new(&database);
    let terminal_id = vibe_protocol::TerminalId::new();
    let host_generation = vibe_protocol::HostGeneration::new();
    let created = terminals
        .create_with_host(&vibe_storage::NewTerminal {
            terminal_id,
            host_generation,
            backend: vibe_storage::TerminalBackend::ManagedHost,
            endpoint: format!("unreachable-host-{terminal_id}"),
            process_id: None,
            process_started_at: None,
            display_name: "Shell".into(),
            working_directory: working_directory.to_string_lossy().into_owned(),
            command: "sh".into(),
        })
        .unwrap();
    terminals
        .update_state(
            terminal_id,
            created.revision,
            vibe_storage::TerminalState::Running,
        )
        .unwrap();
    vibe_storage::WorkspaceRepository::new(&database)
        .save(&vibe_storage::WorkspaceTerminalRecord {
            integration: vibe_protocol::TerminalIntegration::Legacy,
            terminal_id,
            host_generation,
            tool: Some(vibe_protocol::ToolKind::Claude),
            tool_home: None,
            context_session_id: None,
            child_process_id: None,
            child_process_started_at: None,
            linked_session_id: None,
            shell_first: true,
            active_session_id: Some(session.clone()),
            associated_session_ids: vec![session.clone()],
        })
        .unwrap();
}

fn window_keys(platform: &FakePlatform) -> usize {
    platform
        .calls()
        .iter()
        .filter(|call| {
            matches!(
                call,
                vibe_platform::testing::PlatformCall::Window(
                    vibe_platform::testing::PlatformOperation::SendKey,
                    _
                )
            )
        })
        .count()
}

#[tokio::test]
async fn unreachable_built_in_host_falls_back_to_one_window_escape() {
    let (f, platform, path, mut registry, _short) = native_fixture().await;
    let summary = f.summary().await;
    associate_unreachable_host(&f, &summary.session_id);
    let summary = f.summary().await;
    assert!(summary.actions.stop);
    let request = ConversationStopRequest {
        session_id: summary.session_id.clone(),
        operation_id: OperationId::new(),
        native_turn_id: summary.native_turn_id.unwrap(),
    };
    let observe_input = async {
        while window_keys(&platform) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        registry["status"] = json!("idle");
        registry["statusUpdatedAt"] = json!(unix_time_millis().unwrap());
        write_registry(&path, &registry);
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(f.server.state.stop_conversation(request), observe_input)
    })
    .await
    .unwrap();
    assert!(result.unwrap().accepted);
    assert_eq!(window_keys(&platform), 1);
    finish_native(f).await;
}

#[tokio::test]
async fn unverified_built_in_host_without_other_route_keeps_guard_and_writes_nothing() {
    let (f, platform, _, _, _short) = native_fixture().await;
    let mut preferences = f.server.state.workspace_preferences().unwrap();
    preferences.enhanced_guard_enabled = false;
    f.server
        .state
        .save_workspace_preferences(vibe_protocol::WorkspacePreferencesSaveRequest {
            operation_id: OperationId::new(),
            expected_revision: preferences.revision,
            preferences,
        })
        .await
        .unwrap();
    let summary = f.summary().await;
    assert!(
        !summary.actions.stop,
        "no route before the built-in association"
    );
    associate_unreachable_host(&f, &summary.session_id);
    let summary = f.summary().await;
    // Projection trusts the stored association without calling the Host on every refresh.
    assert!(summary.actions.stop);
    let error = f
        .server
        .state
        .stop_conversation(ConversationStopRequest {
            session_id: summary.session_id.clone(),
            operation_id: OperationId::new(),
            native_turn_id: summary.native_turn_id.unwrap(),
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::CapabilityUnavailable);
    assert!(f.server.state.guard_record(&summary.session_id).is_ok());
    assert_eq!(window_keys(&platform), 0);
    finish_native(f).await;
}

#[path = "claude_console_stop.rs"]
mod console;
