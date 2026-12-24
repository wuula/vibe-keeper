use super::*;
use crate::{LocalEndpoint, ServiceConfig, ServiceServer};
use std::sync::Arc;

const ID: &str = "a0000002-0002-4000-8000-000000000002";

struct ChannelConnection {
    tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    rx: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>>,
}

#[async_trait::async_trait]
impl vibe_platform::LocalConnection for ChannelConnection {
    async fn send(&self, message: &[u8]) -> Result<(), vibe_platform::PlatformError> {
        self.tx
            .send(message.to_vec())
            .map_err(|_| vibe_platform::PlatformError::unavailable("channel closed"))
    }

    async fn receive(&self) -> Result<Vec<u8>, vibe_platform::PlatformError> {
        self.rx
            .lock()
            .await
            .recv()
            .await
            .ok_or_else(|| vibe_platform::PlatformError::unavailable("channel closed"))
    }
}

struct ChannelListener {
    endpoint: LocalEndpoint,
    rx: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<ChannelConnection>>,
}

#[async_trait::async_trait]
impl vibe_platform::LocalListener for ChannelListener {
    fn endpoint(&self) -> &LocalEndpoint {
        &self.endpoint
    }

    async fn accept(
        &self,
    ) -> Result<Box<dyn vibe_platform::LocalConnection>, vibe_platform::PlatformError> {
        self.rx
            .lock()
            .await
            .recv()
            .await
            .map(|conn| Box::new(conn) as Box<dyn vibe_platform::LocalConnection>)
            .ok_or_else(|| vibe_platform::PlatformError::unavailable("listener closed"))
    }
}

#[derive(Default)]
struct ChannelTransport {
    listeners:
        std::sync::Mutex<HashMap<String, tokio::sync::mpsc::UnboundedSender<ChannelConnection>>>,
}

#[async_trait::async_trait]
impl vibe_platform::LocalTransport for ChannelTransport {
    async fn bind(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn vibe_platform::LocalListener>, vibe_platform::PlatformError> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.listeners
            .lock()
            .unwrap()
            .insert(endpoint.as_str().to_owned(), tx);
        Ok(Box::new(ChannelListener {
            endpoint: endpoint.clone(),
            rx: tokio::sync::Mutex::new(rx),
        }))
    }

    async fn connect(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn vibe_platform::LocalConnection>, vibe_platform::PlatformError> {
        let server_tx = self
            .listeners
            .lock()
            .unwrap()
            .get(endpoint.as_str())
            .cloned()
            .ok_or_else(|| vibe_platform::PlatformError::unavailable("no listener"))?;
        let (c2s_tx, c2s_rx) = tokio::sync::mpsc::unbounded_channel();
        let (s2c_tx, s2c_rx) = tokio::sync::mpsc::unbounded_channel();
        server_tx
            .send(ChannelConnection {
                tx: s2c_tx,
                rx: tokio::sync::Mutex::new(c2s_rx),
            })
            .map_err(|_| vibe_platform::PlatformError::unavailable("listener gone"))?;
        Ok(Box::new(ChannelConnection {
            tx: c2s_tx,
            rx: tokio::sync::Mutex::new(s2c_rx),
        }))
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    platform: Arc<ChannelTransport>,
    server: ServiceServer,
    home: PathBuf,
    file: PathBuf,
    agy: ProcessIdentity,
    hook: ProcessIdentity,
    _child: std::process::Child,
}

async fn fixture() -> Fixture {
    fixture_with(false).await
}

/// `hook_helper` stages a release-checked fake helper so per-launch Hooks can be injected; the
/// terminal Host it names does not exist, so built-in terminals fail to start definitively.
async fn fixture_with(hook_helper: bool) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let home = base.join("antigravity-cli");
    std::fs::create_dir_all(&home).unwrap();
    let program = base.join("agy");
    std::fs::write(&program, "#!/bin/sh\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut config = ServiceConfig::isolated(
        base.join("state"),
        LocalEndpoint::parse("agy-hooks").unwrap(),
    )
    .with_launch_only_programs(Some((program, home.clone())), None);
    if hook_helper {
        use std::os::unix::fs::PermissionsExt;
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let metadata = serde_json::to_string(&vibe_protocol::ReleaseMetadata::current(
            vibe_protocol::ComponentKind::Cli,
            env!("CARGO_PKG_VERSION"),
        ))
        .unwrap();
        let helper = bin.join(vibe_platform::bundled_hook_name());
        std::fs::write(&helper, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        config.terminal_host_executable = bin.join("vibe-terminal-host");
    }
    let platform = Arc::new(ChannelTransport::default());
    let transport: Arc<dyn vibe_platform::LocalTransport> = platform.clone();
    let server = ServiceServer::bind(transport, &config).await.unwrap();
    // The test process stands in for agy; a real child stands in for the Hook it ran.
    let child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let agy = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let hook = vibe_platform::process_identity(child.id()).await.unwrap();
    Fixture {
        _root: root,
        platform,
        server,
        file: home
            .join("brain")
            .join(ID)
            .join(".system_generated")
            .join("logs")
            .join("transcript_full.jsonl"),
        home,
        agy,
        hook,
        _child: child,
    }
}

fn event(f: &Fixture, event: &str, reason: Option<&str>) -> AgyHookEventRequest {
    AgyHookEventRequest {
        event: event.to_owned(),
        conversation_id: Uuid::parse_str(ID).unwrap(),
        transcript_path: f.file.clone(),
        working_directory: PathBuf::from("/work"),
        agy_process: f.agy,
        hook_process: f.hook,
        termination_reason: reason.map(str::to_owned),
        failed: false,
        fully_idle: None,
        model_config: None,
    }
}

async fn row(f: &Fixture) -> Option<ConversationSummary> {
    f.server
        .state
        .discover_agy_conversations()
        .await
        .unwrap()
        .into_iter()
        .next()
}

fn write_transcript(f: &Fixture, lines: &[serde_json::Value]) {
    std::fs::create_dir_all(f.file.parent().unwrap()).unwrap();
    std::fs::write(
        &f.file,
        lines.iter().fold(String::new(), |mut out, line| {
            out.push_str(&line.to_string());
            out.push('\n');
            out
        }),
    )
    .unwrap();
}

fn session(f: &Fixture) -> ToolSessionId {
    let digest = vibe_integrations::session_home_digest(&f.home);
    ToolSessionId::parse(format!("antigravity:{digest}:{ID}")).unwrap()
}

#[tokio::test]
async fn verified_hooks_drive_status_and_one_turn_per_reply() {
    let f = fixture().await;
    let state = &f.server.state;
    assert!(row(&f).await.is_none());
    assert_eq!(
        state
            .agy_hook_event(event(&f, "SessionStart", None))
            .await
            .unwrap(),
        "Accepted"
    );
    let started = row(&f).await.unwrap();
    assert!(started.not_started);
    assert_eq!(started.status, ConversationRuntimeStatus::Idle);
    assert_eq!(started.native_turn_id, None);
    assert_eq!(started.working_directory, PathBuf::from("/work"));
    assert_eq!(started.session_id, session(&f));
    // ADR0405: guards are available; sending and forks are not, stopping needs a reply.
    assert!(
        !started.actions.send
            && !started.actions.stop
            && started.actions.guard
            && !started.actions.fork
    );
    let digest = vibe_integrations::session_home_digest(&f.home);
    assert_eq!(state.agy_source_id(), Some(format!("antigravity:{digest}")));

    // Several model calls in one reply are one turn.
    for _ in 0..3 {
        state
            .agy_hook_event(event(&f, "PreInvocation", None))
            .await
            .unwrap();
    }
    write_transcript(
        &f,
        &[
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-23T01:56:36Z","content":"<USER_REQUEST>\nfix the bug\n</USER_REQUEST>"}),
        ],
    );
    let working = row(&f).await.unwrap();
    let turn = format!("agy-hook:{}:{}:1", f.agy.process_id, f.agy.started_at);
    assert_eq!(working.status, ConversationRuntimeStatus::InProgress);
    assert_eq!(working.native_turn_id.as_deref(), Some(turn.as_str()));
    assert!(!working.not_started);
    assert_eq!(working.preview, "fix the bug");

    state
        .agy_hook_event(event(&f, "Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    let done = row(&f).await.unwrap();
    assert_eq!(done.status, ConversationRuntimeStatus::Completed);
    assert_eq!(done.native_turn_id.as_deref(), Some(turn.as_str()));

    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    state
        .agy_hook_event(event(&f, "Stop", Some("ERROR")))
        .await
        .unwrap();
    let failed = row(&f).await.unwrap();
    assert_eq!(failed.status, ConversationRuntimeStatus::Failed);
    assert!(failed.native_turn_id.unwrap().ends_with(":2"));

    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    let mut errored = event(&f, "Stop", Some("NO_TOOL_CALL"));
    errored.failed = true;
    state.agy_hook_event(errored).await.unwrap();
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::Failed
    );

    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    state
        .agy_hook_event(event(&f, "Stop", Some("USER_CANCELED")))
        .await
        .unwrap();
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::Idle
    );
}

#[tokio::test]
async fn stop_with_background_work_still_running_stays_in_progress_on_same_turn() {
    // ADR0419: agy emits Stop(fullyIdle=false) when ending a turn to wait for background
    // commands/subagents. It must not mark Completed or advance the turn until fullyIdle=true.
    let f = fixture().await;
    let state = &f.server.state;
    state
        .agy_hook_event(event(&f, "SessionStart", None))
        .await
        .unwrap();
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    let turn = format!("agy-hook:{}:{}:1", f.agy.process_id, f.agy.started_at);

    let mut waiting = event(&f, "Stop", Some("NO_TOOL_CALL"));
    waiting.fully_idle = Some(false);
    state.agy_hook_event(waiting).await.unwrap();
    let mid = row(&f).await.unwrap();
    assert_eq!(mid.status, ConversationRuntimeStatus::InProgress);
    assert_eq!(mid.native_turn_id.as_deref(), Some(turn.as_str()));

    // EARLY_CONTINUE is also non-terminal even if fullyIdle is omitted or true.
    let mut continuing = event(&f, "Stop", Some("EARLY_CONTINUE"));
    continuing.fully_idle = Some(true);
    state.agy_hook_event(continuing).await.unwrap();
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::InProgress
    );

    // Reactive wakeup runs PreInvocation again under the same turn, then completes on fullyIdle=true.
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    let mut finished = event(&f, "Stop", Some("NO_TOOL_CALL"));
    finished.fully_idle = Some(true);
    state.agy_hook_event(finished).await.unwrap();
    let done = row(&f).await.unwrap();
    assert_eq!(done.status, ConversationRuntimeStatus::Completed);
    assert_eq!(done.native_turn_id.as_deref(), Some(turn.as_str()));

    // Explicit ERROR / USER_CANCELED / TERMINAL_CUSTOM_HOOK still end the turn when fullyIdle=false.
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    let mut err_stop = event(&f, "Stop", Some("ERROR"));
    err_stop.fully_idle = Some(false);
    state.agy_hook_event(err_stop).await.unwrap();
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::Failed
    );

    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    let mut canceled = event(&f, "Stop", Some("USER_CANCELED"));
    canceled.fully_idle = Some(false);
    state.agy_hook_event(canceled).await.unwrap();
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::Idle
    );
}

#[tokio::test]
async fn stop_with_fully_idle_false_after_restart_marks_working_and_keeps_stop_request_armed() {
    let f = fixture().await;
    let state = &f.server.state;
    // First event seen after a Service restart is an intermediate Stop(fullyIdle=false).
    let mut first = event(&f, "Stop", Some("NO_TOOL_CALL"));
    first.fully_idle = Some(false);
    state.agy_hook_event(first).await.unwrap();
    let active = row(&f).await.unwrap();
    assert_eq!(active.status, ConversationRuntimeStatus::InProgress);
    let turn = active.native_turn_id.clone().expect("turn assigned");

    // An armed hook stop is not aborted by a subsequent intermediate Stop(fullyIdle=false),
    // and still claims the next PreInvocation when background work wakes agy up.
    let stop_request = vibe_protocol::ConversationStopRequest {
        operation_id: vibe_protocol::OperationId::new(),
        session_id: session(&f),
        native_turn_id: turn,
    };
    let server = f.server.state.clone();
    let stopping =
        tokio::spawn(async move { server.stop_agy_conversation(&stop_request, None).await });
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let mut mid_stop = event(&f, "Stop", Some("NO_TOOL_CALL"));
    mid_stop.fully_idle = Some(false);
    state.agy_hook_event(mid_stop).await.unwrap();
    let answer = state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    assert_eq!(answer, serde_json::json!({ "terminate": true }));
    let mut hook_terminated = event(&f, "Stop", Some("TERMINAL_CUSTOM_HOOK"));
    hook_terminated.fully_idle = Some(false);
    state.agy_hook_event(hook_terminated).await.unwrap();
    assert!(stopping.await.unwrap().unwrap().accepted);
}

#[tokio::test]
async fn unverifiable_or_misplaced_events_change_nothing() {
    let f = fixture().await;
    let state = &f.server.state;
    let error = state
        .agy_hook_event(event(&f, "PostToolUse", None))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
    let mut outside = event(&f, "SessionStart", None);
    outside.transcript_path = f.home.join("transcript_full.jsonl");
    assert!(state.agy_hook_event(outside).await.is_err());
    let mut other = event(&f, "SessionStart", None);
    other.conversation_id = Uuid::new_v4();
    assert!(state.agy_hook_event(other).await.is_err());
    // agy picked the private Hook directory as its working directory: never accepted.
    let mut private = event(&f, "SessionStart", None);
    private.working_directory =
        PathBuf::from("/var/folders/x/T").join(vibe_integrations::AGY_HOOKS_DIRECTORY);
    assert!(state.agy_hook_event(private).await.is_err());
    let mut relative = event(&f, "SessionStart", None);
    relative.working_directory = PathBuf::from("work");
    assert!(state.agy_hook_event(relative).await.is_err());
    // The Hook must be a live descendant of the live agy process.
    let mut swapped = event(&f, "SessionStart", None);
    swapped.agy_process = f.hook;
    swapped.hook_process = f.agy;
    assert_eq!(
        state.agy_hook_event(swapped).await.unwrap_err().code,
        ErrorCode::StaleTarget
    );
    let mut forged = event(&f, "SessionStart", None);
    forged.agy_process.started_at += 1;
    assert_eq!(
        state.agy_hook_event(forged).await.unwrap_err().code,
        ErrorCode::StaleTarget
    );
    assert!(row(&f).await.is_none());
}

#[tokio::test]
async fn a_new_conversation_in_the_same_process_replaces_the_row() {
    let f = fixture().await;
    let state = &f.server.state;
    state
        .agy_hook_event(event(&f, "SessionStart", None))
        .await
        .unwrap();
    let next = Uuid::new_v4();
    let mut start = event(&f, "SessionStart", None);
    start.conversation_id = next;
    start.transcript_path = f
        .home
        .join("brain")
        .join(next.to_string())
        .join(".system_generated/logs/transcript_full.jsonl");
    state.agy_hook_event(start).await.unwrap();
    let rows = state.discover_agy_conversations().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].session_id.as_str().ends_with(&next.to_string()));
}

#[tokio::test]
async fn reads_show_live_and_closed_transcripts_with_failure_detail() {
    let f = fixture().await;
    let state = &f.server.state;
    state
        .agy_hook_event(event(&f, "SessionStart", None))
        .await
        .unwrap();
    // Before the first step the live conversation reads as empty, not as an error.
    let empty = state.read_agy_conversation(&session(&f)).await.unwrap();
    assert!(empty.history.is_none());
    assert_eq!(empty.conversation.status, ConversationRuntimeStatus::Idle);
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    write_transcript(
        &f,
        &[
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>go</USER_REQUEST>"}),
            serde_json::json!({"step_index":1,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","error":"API error: quota"}),
        ],
    );
    state
        .agy_hook_event(event(&f, "Stop", Some("ERROR")))
        .await
        .unwrap();
    let read = state.read_agy_conversation(&session(&f)).await.unwrap();
    assert_eq!(read.conversation.status, ConversationRuntimeStatus::Failed);
    assert_eq!(read.error_detail.as_deref(), Some("API error: quota"));
    assert_eq!(read.history.unwrap().messages[0].text, "go");
    let turn = read.conversation.native_turn_id.clone().unwrap();
    let (history, too_large) = state
        .agy_terminal_history(&session(&f), &turn)
        .await
        .unwrap()
        .unwrap();
    assert!(!too_large && history.messages.len() == 1);
    assert!(
        state
            .agy_terminal_history(&session(&f), "agy-hook:1:1:9")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        state.agy_session_process(&session(&f)).await.unwrap(),
        f.agy
    );

    // The process is gone: the row disappears and the transcript stays readable as closed.
    state
        .agy_sessions
        .lock()
        .unwrap()
        .sessions
        .values_mut()
        .for_each(|live| {
            live.process.started_at += 1;
        });
    assert!(row(&f).await.is_none());
    let closed = state.read_agy_conversation(&session(&f)).await.unwrap();
    assert_eq!(
        closed.conversation.status,
        ConversationRuntimeStatus::Closed
    );
    assert_eq!(closed.conversation.native_turn_id, None);
    assert_eq!(closed.error_detail, None);
    let page = state.agy_history_page(&session(&f), None).await.unwrap();
    assert_eq!(page.history.messages.len(), 1);
    assert_eq!(
        state
            .agy_session_process(&session(&f))
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    let unknown = ToolSessionId::parse(format!(
        "antigravity:{}:{}",
        vibe_integrations::session_home_digest(&f.home),
        Uuid::new_v4()
    ))
    .unwrap();
    assert_eq!(
        state
            .read_agy_conversation(&unknown)
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn a_finished_agy_conversation_is_a_text_handoff_source_only() {
    // ADR0403: agy has no fork and `--conversation` would write the open conversation twice.
    let f = fixture().await;
    let state = &f.server.state;
    let prepare = || vibe_protocol::ContinuationPrepare {
        source: vibe_protocol::ContinuationSource {
            runtime_generation: None,
            session_id: session(&f),
            terminal: None,
        },
        failure_operation_id: None,
        tool: ToolKind::Antigravity,
        directory: f.home.parent().unwrap().to_path_buf(),
        model_config: None,
        config_source: None,
    };
    state
        .agy_hook_event(event(&f, "SessionStart", None))
        .await
        .unwrap();
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    write_transcript(
        &f,
        &[
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>fix the bug</USER_REQUEST>"}),
            serde_json::json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Fixed in parser.rs","thinking":"private plan"}),
        ],
    );
    // A reply in progress is not a stable source.
    let busy = state.prepare_continuation(prepare()).await.unwrap_err();
    assert_eq!(busy.message, "source_busy");
    state
        .agy_hook_event(event(&f, "Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    let plan = state.prepare_continuation(prepare()).await.unwrap();
    let native = plan
        .modes
        .iter()
        .find(|m| m.mode == vibe_protocol::ContinuationMode::NativeFork)
        .unwrap();
    assert!(!native.available);
    assert!(
        plan.modes
            .iter()
            .any(|m| { m.mode == vibe_protocol::ContinuationMode::TextHandoff && m.available })
    );
    assert!(plan.preview.text.contains("fix the bug"));
    assert!(plan.preview.text.contains("Fixed in parser.rs"));
    assert!(!plan.preview.text.contains("private plan"));
    // A step being written leaves no stable boundary.
    let mut text = std::fs::read_to_string(&f.file).unwrap();
    text.push_str("{\"step_index\":2");
    std::fs::write(&f.file, text).unwrap();
    assert!(state.prepare_continuation(prepare()).await.is_err());
}

fn stop_request(f: &Fixture, turn: &str) -> vibe_protocol::ConversationStopRequest {
    vibe_protocol::ConversationStopRequest {
        session_id: session(f),
        operation_id: vibe_protocol::OperationId::new(),
        native_turn_id: turn.to_owned(),
    }
}

async fn working(f: &Fixture) -> String {
    let state = &f.server.state;
    state
        .agy_hook_event(event(f, "SessionStart", None))
        .await
        .unwrap();
    state
        .agy_hook_event(event(f, "PreInvocation", None))
        .await
        .unwrap();
    let row = row(f).await.unwrap();
    assert!(row.actions.stop);
    row.native_turn_id.unwrap()
}

#[tokio::test]
async fn a_stop_is_claimed_by_the_next_model_call_and_confirmed_by_its_stop() {
    let f = Arc::new(fixture().await);
    let turn = working(&f).await;
    let stopper = {
        let f = Arc::clone(&f);
        let request = stop_request(&f, &turn);
        tokio::spawn(async move { f.server.state.stop_conversation(request).await })
    };
    // The next model-call boundary claims it exactly once.
    let mut claimed = serde_json::Value::Null;
    for _ in 0..40 {
        claimed = f
            .server
            .state
            .agy_hook_event(event(&f, "PreInvocation", None))
            .await
            .unwrap();
        if claimed != "Accepted" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(claimed, serde_json::json!({ "terminate": true }));
    assert_eq!(
        f.server
            .state
            .agy_hook_event(event(&f, "PreInvocation", None))
            .await
            .unwrap(),
        "Accepted"
    );
    let mut ended = event(&f, "Stop", Some("TERMINAL_CUSTOM_HOOK"));
    // The injected note makes agy report an error; a Hook-ended reply is still no failure.
    ended.failed = true;
    f.server.state.agy_hook_event(ended).await.unwrap();
    let result = stopper.await.unwrap().unwrap();
    assert!(result.accepted);
    let after = row(&f).await.unwrap();
    assert_eq!(after.status, ConversationRuntimeStatus::Idle);
    assert!(!after.actions.stop);
}

#[tokio::test]
async fn an_unclaimed_stop_is_withdrawn_and_never_runs_later() {
    let f = fixture().await;
    let state = &f.server.state;
    let turn = working(&f).await;
    let error = state
        .stop_agy_conversation(&stop_request(&f, &turn), None)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::CapabilityUnavailable);
    assert!(error.retryable);
    assert_eq!(
        state
            .agy_hook_event(event(&f, "PreInvocation", None))
            .await
            .unwrap(),
        "Accepted"
    );
    // A stale or idle turn is refused before anything is registered.
    assert_eq!(
        state
            .stop_agy_conversation(&stop_request(&f, "agy-hook:1:1:1"), None)
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    state
        .agy_hook_event(event(&f, "Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    assert_eq!(
        state
            .stop_agy_conversation(&stop_request(&f, &turn), None)
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
}

#[tokio::test]
async fn a_reply_that_ends_before_a_model_call_boundary_was_not_stopped() {
    let f = Arc::new(fixture().await);
    let turn = working(&f).await;
    let stopper = {
        let f = Arc::clone(&f);
        let request = stop_request(&f, &turn);
        tokio::spawn(async move { f.server.state.stop_agy_conversation(&request, None).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    f.server
        .state
        .agy_hook_event(event(&f, "Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    assert_eq!(
        stopper.await.unwrap().unwrap_err().code,
        ErrorCode::StaleTarget
    );
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::Completed
    );
}

#[derive(Clone, Copy)]
enum MockInterruptReply {
    Written,
    RefusedOldHost,
    Unknown,
}

#[derive(Clone)]
struct MockHostBehavior {
    interrupt: MockInterruptReply,
    tool_input: vibe_protocol::HostToolWriteOutcome,
    /// When set, `Enter` appends a synthetic user step to this transcript path.
    append_transcript: Option<(PathBuf, String)>,
}

impl MockHostBehavior {
    const fn interrupt(interrupt: MockInterruptReply) -> Self {
        Self {
            interrupt,
            tool_input: vibe_protocol::HostToolWriteOutcome::Written,
            append_transcript: None,
        }
    }
}

struct MockHost {
    interrupt_calls: Arc<std::sync::atomic::AtomicUsize>,
    tool_input_calls: Arc<std::sync::atomic::AtomicUsize>,
    _task: tokio::task::JoinHandle<()>,
}

fn register_mock_host_record(
    f: &Fixture,
    terminal_id: vibe_protocol::TerminalId,
    host_generation: vibe_protocol::HostGeneration,
    endpoint_name: String,
    associated: Option<ToolSessionId>,
) {
    let database = f.server.state.database.lock().unwrap();
    let terminals = vibe_storage::TerminalRepository::new(&database);
    let created = terminals
        .create_with_host(&vibe_storage::NewTerminal {
            terminal_id,
            host_generation,
            backend: vibe_storage::TerminalBackend::ManagedHost,
            endpoint: endpoint_name,
            process_id: Some(f.agy.process_id),
            process_started_at: Some(f.agy.started_at),
            display_name: "agy".into(),
            working_directory: "/work".into(),
            command: "agy".into(),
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
            tool: Some(ToolKind::Antigravity),
            tool_home: Some((ToolKind::Antigravity, f.home.clone())),
            context_session_id: None,
            child_process_id: Some(f.agy.process_id),
            child_process_started_at: Some(f.agy.started_at),
            linked_session_id: associated.clone(),
            shell_first: true,
            active_session_id: associated.clone(),
            associated_session_ids: associated.into_iter().collect(),
        })
        .unwrap();
}

fn mock_host_response(
    request: vibe_protocol::Request<serde_json::Value>,
    status: vibe_protocol::HostStatus,
    behavior: &MockHostBehavior,
    interrupt_calls: &std::sync::atomic::AtomicUsize,
    tool_input_calls: &std::sync::atomic::AtomicUsize,
) -> vibe_protocol::Response<serde_json::Value> {
    use std::sync::atomic::Ordering;
    use vibe_protocol::{
        HostInterruptToolResult, HostObserveToolResult, HostToolInput, HostToolInputRequest,
        HostToolInputResult, HostToolWriteOutcome, Response,
    };
    match request.method.as_str() {
        "host.observe_tool" => Response::success(
            request.request_id,
            serde_json::to_value(HostObserveToolResult {
                verified: true,
                status,
                input_sequence: Some(1),
            })
            .unwrap(),
        ),
        "host.interrupt_tool" => {
            interrupt_calls.fetch_add(1, Ordering::SeqCst);
            match behavior.interrupt {
                MockInterruptReply::Written => Response::success(
                    request.request_id,
                    serde_json::to_value(HostInterruptToolResult {
                        outcome: HostToolWriteOutcome::Written,
                    })
                    .unwrap(),
                ),
                MockInterruptReply::RefusedOldHost => Response::failure(
                    request.request_id,
                    ApiError::new(ErrorCode::InvalidRequest, "unknown host method", false),
                ),
                MockInterruptReply::Unknown => Response::success(
                    request.request_id,
                    serde_json::to_value(HostInterruptToolResult {
                        outcome: HostToolWriteOutcome::OutcomeUnknown,
                    })
                    .unwrap(),
                ),
            }
        }
        "host.tool_input" => {
            tool_input_calls.fetch_add(1, Ordering::SeqCst);
            if let Ok(parsed) = serde_json::from_value::<HostToolInputRequest>(request.params)
                && parsed.input == HostToolInput::Enter
                && behavior.tool_input == HostToolWriteOutcome::Written
                && let Some((path, body)) = &behavior.append_transcript
            {
                use std::io::Write;
                let step = serde_json::json!({
                    "step_index": 99,
                    "source": "USER_EXPLICIT",
                    "type": "USER_INPUT",
                    "status": "DONE",
                    "content": format!("<USER_REQUEST>{body}</USER_REQUEST>")
                });
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .unwrap();
                writeln!(file, "{step}").unwrap();
            }
            Response::success(
                request.request_id,
                serde_json::to_value(HostToolInputResult {
                    outcome: behavior.tool_input,
                })
                .unwrap(),
            )
        }
        _ => Response::failure(
            request.request_id,
            ApiError::new(ErrorCode::InvalidRequest, "unsupported", false),
        ),
    }
}

async fn serve_mock_host_connection(
    connection: Box<dyn vibe_platform::LocalConnection>,
    terminal_id: vibe_protocol::TerminalId,
    host_generation: vibe_protocol::HostGeneration,
    agy: ProcessIdentity,
    behavior: MockHostBehavior,
    interrupt_calls: Arc<std::sync::atomic::AtomicUsize>,
    tool_input_calls: Arc<std::sync::atomic::AtomicUsize>,
) {
    use vibe_protocol::{
        HostAttachHandshake, HostAttachResult, HostForeground, HostStatus, PROTOCOL_VERSION,
        ProtocolRange, Request, Response,
    };

    let Ok(bytes) = connection.receive().await else {
        return;
    };
    let Ok(handshake) = serde_json::from_slice::<HostAttachHandshake>(&bytes) else {
        return;
    };
    let status = HostStatus {
        foreground: HostForeground::Tool,
        input_ready: true,
        tool_exit_count: 0,
        foreground_sequence: 1,
        tool_process: None,
    };
    let attach = Response::success(
        handshake.request_id,
        HostAttachResult {
            terminal_id,
            host_generation,
            host_process_id: agy.process_id,
            child_process_id: agy.process_id,
            next_output_sequence: handshake.attach.resume_from,
            component_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocols: ProtocolRange {
                min: PROTOCOL_VERSION,
                max: PROTOCOL_VERSION,
            },
            status,
        },
    );
    if connection
        .send(&serde_json::to_vec(&attach).unwrap())
        .await
        .is_err()
    {
        return;
    }
    while let Ok(frame) = connection.receive().await {
        let Ok(request) = serde_json::from_slice::<Request<serde_json::Value>>(&frame) else {
            break;
        };
        let response = mock_host_response(
            request,
            status,
            &behavior,
            &interrupt_calls,
            &tool_input_calls,
        );
        if connection
            .send(&serde_json::to_vec(&response).unwrap())
            .await
            .is_err()
        {
            break;
        }
    }
}

async fn attach_mock_host_with(
    f: &Fixture,
    behavior: MockHostBehavior,
    associated: Option<ToolSessionId>,
) -> MockHost {
    use std::sync::atomic::AtomicUsize;
    use vibe_platform::LocalTransport;

    let terminal_id = vibe_protocol::TerminalId::new();
    let host_generation = vibe_protocol::HostGeneration::new();
    let endpoint_name = format!("mock-agy-host-{terminal_id}");
    let endpoint = LocalEndpoint::parse(&endpoint_name).unwrap();
    let secret = crate::terminal_host::generate_host_authentication().unwrap();
    let key = crate::terminal_host::host_authentication_key(host_generation).unwrap();
    f.server
        .state
        .credentials
        .store(&key, &secret)
        .await
        .unwrap();
    register_mock_host_record(f, terminal_id, host_generation, endpoint_name, associated);

    let listener = f.platform.bind(&endpoint).await.unwrap();
    let interrupt_calls = Arc::new(AtomicUsize::new(0));
    let tool_input_calls = Arc::new(AtomicUsize::new(0));
    let interrupt_task = Arc::clone(&interrupt_calls);
    let input_task = Arc::clone(&tool_input_calls);
    let agy = f.agy;
    let task = tokio::spawn(async move {
        while let Ok(connection) = listener.accept().await {
            tokio::spawn(serve_mock_host_connection(
                connection,
                terminal_id,
                host_generation,
                agy,
                behavior.clone(),
                Arc::clone(&interrupt_task),
                Arc::clone(&input_task),
            ));
        }
    });
    MockHost {
        interrupt_calls,
        tool_input_calls,
        _task: task,
    }
}

async fn attach_mock_host(
    f: &Fixture,
    reply: MockInterruptReply,
    associated: Option<ToolSessionId>,
) -> MockHost {
    attach_mock_host_with(f, MockHostBehavior::interrupt(reply), associated).await
}

#[tokio::test]
async fn built_in_terminal_stop_sends_escape_and_confirms_user_canceled() {
    use std::sync::atomic::Ordering;
    let f = Arc::new(fixture().await);
    let host = attach_mock_host(&f, MockInterruptReply::Written, None).await;
    let turn = working(&f).await;
    let stopper = {
        let f = Arc::clone(&f);
        let request = stop_request(&f, &turn);
        tokio::spawn(async move { f.server.state.stop_agy_conversation(&request, None).await })
    };
    for _ in 0..40 {
        if host.interrupt_calls.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(host.interrupt_calls.load(Ordering::SeqCst), 1);
    f.server
        .state
        .agy_hook_event(event(&f, "Stop", Some("USER_CANCELED")))
        .await
        .unwrap();
    assert!(stopper.await.unwrap().unwrap().accepted);
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::Idle
    );
}

#[tokio::test]
async fn built_in_terminal_stop_refused_by_old_host_falls_back_to_pre_invocation_hook() {
    use std::sync::atomic::Ordering;
    let f = Arc::new(fixture().await);
    let host = attach_mock_host(&f, MockInterruptReply::RefusedOldHost, None).await;
    let turn = working(&f).await;
    let stopper = {
        let f = Arc::clone(&f);
        let request = stop_request(&f, &turn);
        tokio::spawn(async move { f.server.state.stop_agy_conversation(&request, None).await })
    };
    let mut claimed = serde_json::Value::Null;
    for _ in 0..40 {
        claimed = f
            .server
            .state
            .agy_hook_event(event(&f, "PreInvocation", None))
            .await
            .unwrap();
        if claimed != "Accepted" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(host.interrupt_calls.load(Ordering::SeqCst), 1);
    assert_eq!(claimed, serde_json::json!({ "terminate": true }));
    f.server
        .state
        .agy_hook_event(event(&f, "Stop", Some("TERMINAL_CUSTOM_HOOK")))
        .await
        .unwrap();
    assert!(stopper.await.unwrap().unwrap().accepted);
}

#[tokio::test]
async fn built_in_terminal_stop_unknown_never_falls_back_or_replays() {
    use std::sync::atomic::Ordering;
    let f = fixture().await;
    let host = attach_mock_host(&f, MockInterruptReply::Unknown, None).await;
    let turn = working(&f).await;
    let request = stop_request(&f, &turn);
    let first = f
        .server
        .state
        .stop_conversation(request.clone())
        .await
        .unwrap_err();
    assert_eq!(first.code, ErrorCode::OutcomeUnknown);
    assert_eq!(host.interrupt_calls.load(Ordering::SeqCst), 1);
    // No PreInvocation stop was registered as a fallback.
    assert_eq!(
        f.server
            .state
            .agy_hook_event(event(&f, "PreInvocation", None))
            .await
            .unwrap(),
        "Accepted"
    );
    // Replaying the same operation_id returns the stored unknown receipt without writing again.
    let replay = f.server.state.stop_conversation(request).await.unwrap_err();
    assert_eq!(replay.code, ErrorCode::OutcomeUnknown);
    assert_eq!(host.interrupt_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn built_in_terminal_stop_unconfirmed_or_normal_end_after_escape_is_unknown() {
    let f = Arc::new(fixture().await);
    let _host = attach_mock_host(&f, MockInterruptReply::Written, None).await;
    let turn = working(&f).await;
    // Written, no Stop arrives before timeout -> OutcomeUnknown.
    let timed_out = f
        .server
        .state
        .stop_agy_conversation(&stop_request(&f, &turn), None)
        .await
        .unwrap_err();
    assert_eq!(timed_out.code, ErrorCode::OutcomeUnknown);

    // Written, then reply finishes normally instead of USER_CANCELED -> OutcomeUnknown.
    let stopper = {
        let f = Arc::clone(&f);
        let request = stop_request(&f, &turn);
        tokio::spawn(async move { f.server.state.stop_agy_conversation(&request, None).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    f.server
        .state
        .agy_hook_event(event(&f, "Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    assert_eq!(
        stopper.await.unwrap().unwrap_err().code,
        ErrorCode::OutcomeUnknown
    );
}

/// ADR0422: agy's own summary row for `ID`, with `last_modified_time` offset from now.
fn write_summary(f: &Fixture, status: &str, not_fully_idle: bool, modified_offset_ms: i64) {
    let db = rusqlite::Connection::open(f.home.join("conversation_summaries.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversation_summaries (
            conversation_id text PRIMARY KEY, title text NOT NULL DEFAULT '',
            last_modified_time datetime NOT NULL, workspace_uris text NOT NULL DEFAULT '[]',
            status text NOT NULL DEFAULT '', not_fully_idle numeric NOT NULL DEFAULT false,
            killed numeric NOT NULL DEFAULT false, parent_conversation_id text NOT NULL DEFAULT '');",
    )
    .unwrap();
    let now = i64::try_from(crate::unix_time_millis().unwrap()).unwrap() + modified_offset_ms;
    let seconds = now.div_euclid(1000);
    let stamp = time::OffsetDateTime::from_unix_timestamp(seconds).unwrap();
    let modified = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}000+00:00",
        stamp.year(),
        u8::from(stamp.month()),
        stamp.day(),
        stamp.hour(),
        stamp.minute(),
        stamp.second(),
        now.rem_euclid(1000)
    );
    db.execute(
        "INSERT OR REPLACE INTO conversation_summaries \
         (conversation_id, last_modified_time, status, not_fully_idle) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![ID, modified, status, not_fully_idle],
    )
    .unwrap();
}

#[tokio::test]
async fn an_escape_without_stop_ends_the_reply_once_agy_reports_a_stable_idle() {
    let f = fixture().await;
    let turn = working(&f).await;
    // agy marked the reply idle just now: not yet stable, still working.
    write_summary(&f, "CASCADE_RUN_STATUS_IDLE", false, 0);
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::InProgress
    );
    tokio::time::sleep(INTERRUPT_SETTLE + std::time::Duration::from_millis(50)).await;
    let settled = row(&f).await.unwrap();
    assert_eq!(settled.status, ConversationRuntimeStatus::Idle);
    assert_eq!(settled.native_turn_id.as_deref(), Some(turn.as_str()));
    assert!(!settled.actions.stop);
    // The next reply opens a new turn as usual.
    f.server
        .state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    let next = row(&f).await.unwrap();
    assert_eq!(next.status, ConversationRuntimeStatus::InProgress);
    assert_ne!(next.native_turn_id.as_deref(), Some(turn.as_str()));
}

#[tokio::test]
async fn an_old_running_or_backgrounded_summary_never_ends_the_reply() {
    let f = fixture().await;
    let settle = INTERRUPT_SETTLE + std::time::Duration::from_millis(50);
    // Idle from before this reply began (the next model call has not updated agy yet).
    write_summary(&f, "CASCADE_RUN_STATUS_IDLE", false, -60_000);
    working(&f).await;
    tokio::time::sleep(settle).await;
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::InProgress
    );
    for (status, background) in [
        ("CASCADE_RUN_STATUS_RUNNING", false),
        ("CASCADE_RUN_STATUS_IDLE", true),
    ] {
        write_summary(&f, status, background, 0);
        tokio::time::sleep(settle).await;
        assert_eq!(
            row(&f).await.unwrap().status,
            ConversationRuntimeStatus::InProgress,
            "{status} background={background}"
        );
    }
}

#[tokio::test]
async fn built_in_terminal_stop_confirms_by_a_stable_idle_when_agy_sends_no_stop() {
    let f = Arc::new(fixture().await);
    let _host = attach_mock_host(&f, MockInterruptReply::Written, None).await;
    let turn = working(&f).await;
    let stopper = {
        let f = Arc::clone(&f);
        let request = stop_request(&f, &turn);
        tokio::spawn(async move { f.server.state.stop_agy_conversation(&request, None).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    write_summary(&f, "CASCADE_RUN_STATUS_IDLE", false, 0);
    assert!(stopper.await.unwrap().unwrap().accepted);
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::Idle
    );
}

#[tokio::test]
async fn a_hook_stop_is_not_confirmed_by_an_inferred_idle() {
    let f = Arc::new(fixture().await);
    let turn = working(&f).await;
    let stopper = {
        let f = Arc::clone(&f);
        let request = stop_request(&f, &turn);
        tokio::spawn(async move { f.server.state.stop_agy_conversation(&request, None).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    // The PreInvocation claim never comes; agy simply went idle on its own.
    write_summary(&f, "CASCADE_RUN_STATUS_IDLE", false, 0);
    // The reply ended on its own before a model-call boundary: nothing was stopped.
    assert_eq!(
        stopper.await.unwrap().unwrap_err().code,
        ErrorCode::StaleTarget
    );
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::Idle
    );
}

#[tokio::test]
async fn agy_automation_observation_and_targets_require_idle_built_in_terminal() {
    use vibe_core::automation::Observation;
    let f = fixture().await;
    let state = &f.server.state;
    let session_id = session(&f);
    assert_eq!(
        state.automation_observation(&session_id).await,
        Observation::Missing
    );
    working(&f).await;
    assert_eq!(
        state.automation_observation(&session_id).await,
        Observation::Busy
    );
    // Failed and interrupted turns stay busy for scheduled messages.
    state
        .agy_hook_event(event(&f, "Stop", Some("ERROR")))
        .await
        .unwrap();
    assert_eq!(
        state.automation_observation(&session_id).await,
        Observation::Busy
    );
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    state
        .agy_hook_event(event(&f, "Stop", Some("USER_CANCELED")))
        .await
        .unwrap();
    assert_eq!(
        state.automation_observation(&session_id).await,
        Observation::Busy
    );
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    state
        .agy_hook_event(event(&f, "Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    let turn = row(&f).await.unwrap().native_turn_id.unwrap();
    assert_eq!(
        state.automation_observation(&session_id).await,
        Observation::Idle(turn)
    );
    // External terminal: unavailable with built_in_terminal_required.
    let external = state.automation_targets(&session_id).await.unwrap();
    assert!(external.builtin.is_none());
    assert_eq!(
        external.unavailable_reason.as_deref(),
        Some("built_in_terminal_required")
    );
    // Verified built-in terminal: builtin target offered with no unavailable reason.
    let _host = attach_mock_host(&f, MockInterruptReply::Written, None).await;
    let builtin = state.automation_targets(&session_id).await.unwrap();
    assert!(builtin.builtin.is_some());
    assert!(builtin.unavailable_reason.is_none());
}

#[tokio::test]
async fn agy_builtin_scheduled_message_validates_delivers_and_never_replays_unknown() {
    use std::sync::atomic::Ordering;
    use vibe_protocol::{AutomationConfig, AutomationSchedule, OperationId};
    let f = fixture().await;
    let state = &f.server.state;
    let session_id = session(&f);
    working(&f).await;
    write_transcript(
        &f,
        &[
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>first</USER_REQUEST>"}),
        ],
    );
    state
        .agy_hook_event(event(&f, "Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    let scheduled_text = "check status\nsecond line";
    let host = attach_mock_host_with(
        &f,
        MockHostBehavior {
            interrupt: MockInterruptReply::Written,
            tool_input: vibe_protocol::HostToolWriteOutcome::Written,
            append_transcript: Some((f.file.clone(), scheduled_text.to_owned())),
        },
        None,
    )
    .await;
    let target = state
        .automation_targets(&session_id)
        .await
        .unwrap()
        .builtin
        .unwrap();
    let config = |text: &str, builtin_target| AutomationConfig {
        id: Uuid::new_v4(),
        session_id: session_id.clone(),
        schedule: AutomationSchedule::Once {
            at_ms: 4_102_444_800_000,
        },
        text: text.to_owned(),
        max_sends: Some(1),
        builtin_target,
    };
    // Control characters and missing builtin target are rejected before writing.
    assert_eq!(
        state
            .validate_automation_target(&config("bad\u{1b}seq", Some(target.clone())))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        state
            .validate_automation_target(&config(scheduled_text, None))
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    let valid = config(scheduled_text, Some(target.clone()));
    state.validate_automation_target(&valid).await.unwrap();
    state
        .send_automation(&valid, OperationId::new())
        .await
        .unwrap();
    // Paste + Enter = 2 host.tool_input calls.
    assert_eq!(host.tool_input_calls.load(Ordering::SeqCst), 2);

    // Mismatched transcript text (e.g. leftover draft merged in) becomes OutcomeUnknown
    // and replaying the same operation_id does not write again.
    let mismatch = config("different text", Some(target));
    let operation = OperationId::new();
    let calls_before = host.tool_input_calls.load(Ordering::SeqCst);
    assert_eq!(
        state
            .send_automation(&mismatch, operation)
            .await
            .unwrap_err()
            .code,
        ErrorCode::OutcomeUnknown
    );
    let calls_after = host.tool_input_calls.load(Ordering::SeqCst);
    assert_eq!(calls_after, calls_before + 2);
    assert_eq!(
        state
            .send_automation(&mismatch, operation)
            .await
            .unwrap_err()
            .code,
        ErrorCode::OutcomeUnknown
    );
    assert_eq!(host.tool_input_calls.load(Ordering::SeqCst), calls_after);
}

async fn export_fixture() -> (
    tempfile::TempDir,
    PathBuf,
    ServiceServer,
    PathBuf,
    ToolSessionId,
    std::process::Child,
) {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let mk_bin = |name: &str, version: &str| {
        let path = base.join(name);
        std::fs::write(&path, format!("#!/bin/sh\necho '{version}'\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    };
    let agy_home = base.join("antigravity-cli");
    let pi_home = base.join("pi-agent");
    let codex_home = base.join("codex-home");
    let claude_home = base.join("claude-home");
    for dir in [&agy_home, &pi_home, &codex_home, &claude_home] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let config = ServiceConfig::isolated(
        base.join("state"),
        LocalEndpoint::parse("agy-export").unwrap(),
    )
    .with_tool_programs(
        Some((mk_bin("codex", "0.170.0"), codex_home)),
        Some((mk_bin("claude", "2.1.321"), claude_home)),
    )
    .with_launch_only_programs(
        Some((mk_bin("agy", "1.5.15"), agy_home.clone())),
        Some((mk_bin("pi", "0.74.2"), pi_home)),
    );
    let transport: Arc<dyn vibe_platform::LocalTransport> = Arc::new(ChannelTransport::default());
    let server = ServiceServer::bind(transport, &config).await.unwrap();
    let child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let agy = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let hook = vibe_platform::process_identity(child.id()).await.unwrap();
    let file = agy_home
        .join("brain")
        .join(ID)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let session_id = ToolSessionId::parse(format!(
        "antigravity:{}:{ID}",
        vibe_integrations::session_home_digest(&agy_home)
    ))
    .unwrap();
    let send_event = |name: &str, reason: Option<&str>| AgyHookEventRequest {
        event: name.to_owned(),
        conversation_id: Uuid::parse_str(ID).unwrap(),
        transcript_path: file.clone(),
        working_directory: base.clone(),
        agy_process: agy,
        hook_process: hook,
        termination_reason: reason.map(str::to_owned),
        failed: false,
        fully_idle: None,
        model_config: None,
    };
    server
        .state
        .agy_hook_event(send_event("SessionStart", None))
        .await
        .unwrap();
    server
        .state
        .agy_hook_event(send_event("PreInvocation", None))
        .await
        .unwrap();
    std::fs::write(
        &file,
        [
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-24T01:00:00Z","content":"<USER_REQUEST>carry me</USER_REQUEST>"}),
            serde_json::json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-24T01:00:01Z","content":"Sure thing."}),
        ]
        .iter()
        .map(|row| row.to_string() + "\n")
        .collect::<String>(),
    )
    .unwrap();
    server
        .state
        .agy_hook_event(send_event("Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    (root, base, server, file, session_id, child)
}

#[tokio::test]
async fn agy_continuation_exports_natively_into_claude_codex_and_pi_only() {
    use vibe_protocol::{ContinuationDiscard, ContinuationFailure, ContinuationMode};
    let (_root, base, server, file, session_id, _child) = export_fixture().await;
    let check = |tool: ToolKind| {
        let prepare = vibe_protocol::ContinuationPrepare {
            source: vibe_protocol::ContinuationSource {
                runtime_generation: None,
                session_id: session_id.clone(),
                terminal: None,
            },
            failure_operation_id: None,
            tool,
            directory: base.clone(),
            model_config: None,
            config_source: None,
        };
        let state = &server.state;
        async move {
            let plan = state.prepare_continuation(prepare).await.unwrap();
            let native = plan
                .modes
                .iter()
                .find(|m| m.mode == ContinuationMode::NativeFork)
                .cloned()
                .unwrap();
            state
                .discard_continuation(ContinuationDiscard {
                    plan_id: plan.plan_id,
                    expected_revision: plan.revision,
                })
                .await
                .unwrap();
            native
        }
    };
    for target in [ToolKind::Claude, ToolKind::Codex, ToolKind::Pi] {
        let native = check(target).await;
        assert!(native.available, "agy -> {target:?} embedded");
        assert!(native.reason.is_none());
    }
    let same = check(ToolKind::Antigravity).await;
    assert!(!same.available);
    assert_eq!(
        same.reason,
        Some(ContinuationFailure::NativeContinuationUnavailable)
    );
    std::fs::write(
        &file,
        [
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-24T01:00:00Z","content":"<USER_REQUEST>carry me</USER_REQUEST>"}),
            serde_json::json!({"step_index":1,"source":"SYSTEM","type":"CONTEXT_COMPACTION","status":"DONE","created_at":"2026-11-24T01:00:01Z","content":"summary"}),
        ]
        .iter()
        .map(|row| row.to_string() + "\n")
        .collect::<String>(),
    )
    .unwrap();
    let compacted = check(ToolKind::Pi).await;
    assert!(!compacted.available);
    assert_eq!(
        compacted.reason,
        Some(ContinuationFailure::HistoryCompacted)
    );
}

#[tokio::test]
async fn a_saved_configuration_starts_through_its_private_launcher_and_names_the_row() {
    // ADR0404: the key lives only in Vibe's private state; nothing in the agy home changes.
    use std::os::unix::fs::PermissionsExt;
    let f = fixture().await;
    let state = &f.server.state;
    let saved = state
        .save_model_config(vibe_protocol::ModelConfigSaveRequest {
            config_id: Uuid::new_v4(),
            expected_revision: None,
            name: "gemini gateway".into(),
            mode: vibe_protocol::ModelConfigMode::Simple,
            content: vibe_protocol::ModelConfigPreviewRequest {
                tool: ToolKind::Antigravity,
                config: String::new(),
                simple: Some(vibe_protocol::SimpleModelConfig {
                    url: "https://gw.example/v1".into(),
                    api_key: "sk-agy".into(),
                    model: "gemini-4-carbon-high".into(),
                }),
            },
        })
        .await
        .unwrap();
    let before = std::fs::read_dir(&f.home).unwrap().count();
    let launch = state
        .project_launch_plan(&vibe_protocol::ConversationLaunchRequest {
            operation_id: vibe_protocol::OperationId::new(),
            project_id: None,
            workspace_root_id: None,
            directory: Some(f.home.parent().unwrap().to_path_buf()),
            tool: ToolKind::Antigravity,
            model_config: Some(vibe_protocol::ModelConfigSelection {
                config_id: saved.summary.config_id,
                revision: saved.summary.revision,
            }),
            config_source: None,
        })
        .await
        .unwrap_or_else(|_| panic!("launch plan"));
    let launcher = launch.executable.clone();
    assert!(launcher.starts_with(state.state_root.as_path()));
    assert_eq!(launcher.file_name().unwrap(), "agy");
    assert_eq!(
        std::fs::metadata(&launcher).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let script = std::fs::read_to_string(&launcher).unwrap();
    assert!(script.contains("GEMINI_API_KEY='sk-agy'"));
    assert!(script.contains(&format!(
        "VIBE_AGY_MODEL_CONFIG='{}'",
        saved.summary.config_id.simple()
    )));
    assert!(script.contains("--settings"));
    assert!(
        !launch
            .arguments
            .iter()
            .any(|argument| argument.contains("sk-agy"))
    );
    let settings = launcher.with_file_name("settings.json");
    assert_eq!(
        std::fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&settings).unwrap()).unwrap(),
        serde_json::json!({"modelProvider": "gemini", "model": "gemini-4-carbon-high"})
    );
    assert_eq!(std::fs::read_dir(&f.home).unwrap().count(), before);

    let mut start = event(&f, "SessionStart", None);
    start.model_config = Some(saved.summary.config_id);
    state.agy_hook_event(start).await.unwrap();
    assert_eq!(
        row(&f).await.unwrap().launch_config,
        Some(vibe_protocol::ConversationLaunchConfig::Saved {
            config_id: saved.summary.config_id,
            revision: saved.summary.revision,
            name: "gemini gateway".into(),
        })
    );
}

fn guard_wait(f: &Fixture) -> AgyGuardWaitRequest {
    AgyGuardWaitRequest {
        conversation_id: Uuid::parse_str(ID).unwrap(),
        transcript_path: f.file.clone(),
        agy_process: f.agy,
        hook_process: f.hook,
    }
}

#[tokio::test]
async fn a_failed_stop_waits_only_with_a_guard_and_hands_the_exact_turn_its_continuation() {
    use crate::CodexTurnStatus;
    let f = Arc::new(fixture().await);
    let state = &f.server.state;
    working(&f).await;
    write_transcript(
        &f,
        &[
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>go</USER_REQUEST>"}),
            serde_json::json!({"step_index":1,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","error":"429 rate limited"}),
        ],
    );
    let row_now = row(&f).await.unwrap();
    assert!(row_now.actions.guard);
    // No guard yet: a failed Stop ends normally.
    assert_eq!(
        state
            .agy_hook_event(event(&f, "Stop", Some("ERROR")))
            .await
            .unwrap(),
        "Accepted"
    );
    let failed = state.agy_guard_turn(&session(&f)).await.unwrap().unwrap();
    assert_eq!(failed.status, CodexTurnStatus::Failed);
    assert_eq!(failed.error_detail.as_deref(), Some("429 rate limited"));
    state
        .ensure_default_guards(&[row(&f).await.unwrap()])
        .await
        .unwrap();
    assert!(state.guard_record(&session(&f)).is_ok());
    // The next failed turn waits for its continuation.
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    assert_eq!(
        state
            .agy_hook_event(event(&f, "Stop", Some("ERROR")))
            .await
            .unwrap(),
        serde_json::json!({ "await_guard": true })
    );
    let turn = row(&f).await.unwrap().native_turn_id.unwrap();
    let failure = crate::guards::native_failure_id(&session(&f), &turn);
    // Another turn's failure is never continued.
    let other_turn = crate::guards::native_failure_id(&session(&f), "agy-hook:1:1:1");
    let waiter = {
        let f = Arc::clone(&f);
        tokio::spawn(async move { f.server.state.agy_guard_wait(guard_wait(&f)).await })
    };
    let submitter = {
        let f = Arc::clone(&f);
        tokio::spawn(async move {
            for _ in 0..40 {
                if f.server
                    .state
                    .submit_agy_guard(&session(&f), "please continue", other_turn)
                    .await
                    .is_ok()
                {
                    panic!("a stale failure must never be continued");
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            loop {
                match f
                    .server
                    .state
                    .submit_agy_guard(&session(&f), "please continue", failure)
                    .await
                {
                    Err(error) if error.code == ErrorCode::CapabilityUnavailable => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    other => return other,
                }
            }
        })
    };
    assert_eq!(
        waiter.await.unwrap().unwrap(),
        serde_json::json!({ "continue": "please continue" })
    );
    // agy calls the model again: that is the delivery confirmation.
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    submitter.await.unwrap().unwrap();
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::InProgress
    );
}

#[tokio::test]
async fn without_a_waiting_hook_nothing_is_delivered_and_waits_end_empty() {
    let f = fixture().await;
    let state = &f.server.state;
    working(&f).await;
    state
        .agy_hook_event(event(&f, "Stop", Some("ERROR")))
        .await
        .unwrap();
    let turn = row(&f).await.unwrap().native_turn_id.unwrap();
    let failure = crate::guards::native_failure_id(&session(&f), &turn);
    assert_eq!(
        state
            .submit_agy_guard(&session(&f), "continue", failure)
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    assert_eq!(
        state.agy_guard_wait(guard_wait(&f)).await.unwrap(),
        serde_json::Value::Null
    );
    // A turn that is not failed has nothing to wait for.
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    assert_eq!(
        state.agy_guard_wait(guard_wait(&f)).await.unwrap_err().code,
        ErrorCode::StaleTarget
    );
}

#[tokio::test]
async fn rows_and_reads_carry_the_title_agy_generated() {
    let f = fixture().await;
    let state = &f.server.state;
    working(&f).await;
    assert_eq!(row(&f).await.unwrap().display_name, None);
    let db = rusqlite::Connection::open(f.home.join("conversation_summaries.db")).unwrap();
    db.execute_batch("CREATE TABLE conversation_summaries (conversation_id text, title text NOT NULL DEFAULT '');")
        .unwrap();
    db.execute(
        "INSERT INTO conversation_summaries VALUES (?1, 'Fix the parser')",
        [ID],
    )
    .unwrap();
    assert_eq!(
        row(&f).await.unwrap().display_name.as_deref(),
        Some("Fix the parser")
    );
    write_transcript(
        &f,
        &[
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"go"}),
        ],
    );
    assert_eq!(
        state
            .read_agy_conversation(&session(&f))
            .await
            .unwrap()
            .conversation
            .display_name
            .as_deref(),
        Some("Fix the parser")
    );
}

#[tokio::test]
async fn phone_sending_needs_an_idle_agy_in_a_built_in_terminal() {
    use vibe_protocol::ConversationSendUnavailableReason as Reason;
    let f = fixture().await;
    let state = &f.server.state;
    let session_id = session(&f);
    let busy = {
        working(&f).await;
        row(&f).await.unwrap()
    };
    assert!(!busy.actions.send);
    assert_eq!(
        busy.actions.send_unavailable_reason,
        Some(Reason::SessionBusy)
    );
    state
        .agy_hook_event(event(&f, "Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    // Idle, but not running in a Vibe built-in terminal: nothing can be typed into it.
    let idle = row(&f).await.unwrap();
    assert!(!idle.actions.send);
    assert_eq!(
        idle.actions.send_unavailable_reason,
        Some(Reason::NativeInputUnavailable)
    );
    let send = |text: &str| vibe_protocol::ConversationSendRequest {
        session_id: session_id.clone(),
        operation_id: vibe_protocol::OperationId::new(),
        text: text.to_owned(),
    };
    assert_eq!(
        state
            .send_agy_conversation(&send("hello"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    for invalid in ["", "   ", "esc\u{1b}[201~"] {
        assert_eq!(
            state
                .send_agy_conversation(&send(invalid))
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest,
            "{invalid:?}"
        );
    }
}

#[test]
fn sent_text_and_its_step_compare_with_unified_line_endings() {
    assert_eq!(normalized("  a\r\nb\rc \n"), "a\nb\nc");
}

mod questions {
    use super::*;
    use crate::agy_integration::question::AgyQuestionEventRequest;
    use vibe_protocol::{
        InteractionAnswer, InteractionRespondRequest, InteractionUnavailableReason,
    };

    fn question(
        f: &Fixture,
        event: &str,
        call: &str,
        arguments: serde_json::Value,
    ) -> AgyQuestionEventRequest {
        let mut value = serde_json::json!({
            "event": event,
            "conversation_id": ID,
            "transcript_path": f.file,
            "working_directory": "/work",
            "agy_process": f.agy,
            "hook_process": f.hook,
            "tool_call_id": call,
            "step_index": 2,
        });
        value["arguments"] = arguments;
        serde_json::from_value(value).unwrap()
    }

    fn plans() -> serde_json::Value {
        serde_json::json!({"questions": [{"question": "Which plan?", "options": ["A", "B"], "is_multi_select": false}]})
    }

    #[tokio::test]
    async fn a_question_outside_a_built_in_terminal_is_shown_but_not_answerable() {
        let f = fixture().await;
        let state = &f.server.state;
        // Not listed yet (no SessionStart): the question is not recorded.
        assert_eq!(
            state
                .agy_question_event(question(&f, "PreToolUse", "c1", plans()))
                .await
                .unwrap_err()
                .code,
            ErrorCode::StaleTarget
        );
        assert_eq!(
            state
                .agy_question_event(question(&f, "Stop", "c1", plans()))
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );
        working(&f).await;
        let empty = state.agy_pending_interactions(&session(&f)).await.unwrap();
        assert!(empty.available && empty.requests.is_empty() && empty.unavailable_reason.is_none());
        state
            .agy_question_event(question(&f, "PreToolUse", "c1", plans()))
            .await
            .unwrap();
        let shown = state.agy_pending_interactions(&session(&f)).await.unwrap();
        assert!(!shown.available);
        assert_eq!(
            shown.unavailable_reason,
            Some(InteractionUnavailableReason::NativeInputUnavailable)
        );
        let request = &shown.requests[0];
        assert_eq!(request.questions[0].text, "Which plan?");
        assert_eq!(request.questions[0].options[1].label, "B");
        let answer = InteractionRespondRequest {
            operation_id: vibe_protocol::OperationId::new(),
            request_id: request.id,
            expected_revision: request.revision,
            decision_id: None,
            answers: vec![InteractionAnswer {
                question_id: "0".into(),
                option_ids: vec!["1".into()],
                text: None,
            }],
        };
        assert_eq!(
            state
                .answer_agy_question(&session(&f), &answer, Uuid::new_v4())
                .await
                .unwrap_err()
                .code,
            ErrorCode::CapabilityUnavailable
        );
        // Nothing was typed, so the question stays waiting with the same revision.
        let still = state.agy_pending_interactions(&session(&f)).await.unwrap();
        assert_eq!(
            still.requests[0].phase,
            vibe_protocol::InteractionPhase::Waiting
        );
        assert_eq!(still.requests[0].revision, 1);
        // Another call finishing does not withdraw it; its own call does.
        state
            .agy_question_event(question(
                &f,
                "PostToolUse",
                "other",
                serde_json::Value::Null,
            ))
            .await
            .unwrap();
        assert_eq!(
            state
                .agy_pending_interactions(&session(&f))
                .await
                .unwrap()
                .requests
                .len(),
            1
        );
        state
            .agy_question_event(question(&f, "PostToolUse", "c1", serde_json::Value::Null))
            .await
            .unwrap();
        assert!(
            state
                .agy_pending_interactions(&session(&f))
                .await
                .unwrap()
                .requests
                .is_empty()
        );
        assert_eq!(
            state
                .answer_agy_question(&session(&f), &answer, Uuid::new_v4())
                .await
                .unwrap_err()
                .code,
            ErrorCode::StaleTarget
        );
    }

    #[tokio::test]
    async fn duplicate_questions_keep_identity_and_a_new_conversation_discards_old_questions() {
        let f = fixture().await;
        let state = &f.server.state;
        working(&f).await;
        state
            .agy_question_event(question(&f, "PreToolUse", "c1", plans()))
            .await
            .unwrap();
        let first = state
            .agy_pending_interactions(&session(&f))
            .await
            .unwrap()
            .requests[0]
            .id;
        state
            .agy_question_event(question(&f, "PreToolUse", "c1", plans()))
            .await
            .unwrap();
        assert_eq!(
            state
                .agy_pending_interactions(&session(&f))
                .await
                .unwrap()
                .requests[0]
                .id,
            first
        );
        let mut next = event(&f, "SessionStart", None);
        next.conversation_id = Uuid::new_v4();
        next.transcript_path = f
            .home
            .join("brain")
            .join(next.conversation_id.to_string())
            .join(".system_generated/logs/transcript_full.jsonl");
        state.agy_hook_event(next).await.unwrap();
        assert!(state.agy_sessions.lock().unwrap().questions.is_empty());
        assert!(
            state
                .agy_pending_interactions(&session(&f))
                .await
                .unwrap()
                .requests
                .is_empty()
        );
    }

    #[tokio::test]
    async fn remote_question_response_rejects_a_revoked_device_before_submission() {
        use vibe_storage::{CredentialDigest, DeviceRepository, NewPairedDevice};
        let f = fixture().await;
        let state = &f.server.state;
        working(&f).await;
        state
            .agy_question_event(question(&f, "PreToolUse", "c1", plans()))
            .await
            .unwrap();
        let shown = state.agy_pending_interactions(&session(&f)).await.unwrap();
        let device = Uuid::new_v4();
        {
            let repository_guard = state.database.lock().unwrap();
            let repository = DeviceRepository::new(&repository_guard);
            repository
                .pair(&NewPairedDevice {
                    device_id: device,
                    display_name: "question test".into(),
                    credential_digest: CredentialDigest::new([7; 32]),
                    paired_at_ms: 1,
                    expires_at_ms: None,
                })
                .unwrap();
            repository
                .revoke(device, vibe_protocol::Revision::INITIAL, 2)
                .unwrap();
        }
        let answer = InteractionRespondRequest {
            operation_id: vibe_protocol::OperationId::new(),
            request_id: shown.requests[0].id,
            expected_revision: 1,
            decision_id: None,
            answers: vec![InteractionAnswer {
                question_id: "0".into(),
                option_ids: vec!["0".into()],
                text: None,
            }],
        };
        assert_eq!(
            state
                .respond_interaction(session(&f), device, answer)
                .await
                .unwrap_err()
                .code,
            ErrorCode::Unauthorized
        );
        assert_eq!(
            state
                .agy_pending_interactions(&session(&f))
                .await
                .unwrap()
                .requests[0]
                .revision,
            1
        );
    }

    #[tokio::test]
    async fn lifecycle_events_withdraw_and_unknown_shapes_are_reported_unsupported() {
        let f = fixture().await;
        let state = &f.server.state;
        working(&f).await;
        state
            .agy_question_event(question(&f, "PreToolUse", "c1", plans()))
            .await
            .unwrap();
        // The next model call means the dialog was closed (answered or skipped) on the computer.
        state
            .agy_hook_event(event(&f, "PreInvocation", None))
            .await
            .unwrap();
        assert!(
            state
                .agy_pending_interactions(&session(&f))
                .await
                .unwrap()
                .requests
                .is_empty()
        );
        let unknown =
            serde_json::json!({"questions": [{"question": "Q", "allow_write_in": false}]});
        state
            .agy_question_event(question(&f, "PreToolUse", "c2", unknown))
            .await
            .unwrap();
        let snapshot = state.agy_pending_interactions(&session(&f)).await.unwrap();
        assert!(snapshot.requests.is_empty());
        assert_eq!(
            snapshot.unavailable_reason,
            Some(InteractionUnavailableReason::UnsupportedRequest)
        );
        state
            .agy_hook_event(event(&f, "Stop", Some("USER_CANCELED")))
            .await
            .unwrap();
        assert!(
            state
                .agy_pending_interactions(&session(&f))
                .await
                .unwrap()
                .unavailable_reason
                .is_none()
        );
    }
}

/// ADR0517: an unchanged lock scan is reused for display; a Hook or a new lock file rescans.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn display_lock_scan_is_reused_until_a_hook_or_directory_change() {
    let f = fixture().await;
    let state = &f.server.state;
    let presence_dir = f.home.join("presence");
    let main = Uuid::parse_str(ID).unwrap();
    // A stale lock file left by an exited agy.
    drop(vibe_platform::acquire_presence_lock(&presence_dir, ID, b"").unwrap());
    // A loaded machine can time `lsof` out; a failed scan is never reused, so retry it.
    let owners = || async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if let Some(owners) = state
                .prefetch_active_locks_reusing(&[], state.agy_presence_dir(), None)
                .await
                .agy_owners
            {
                return owners;
            }
            assert!(std::time::Instant::now() < deadline, "presence scan");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    };
    assert!(owners().await.is_empty());

    // Re-taking the same file changes no directory entry: the previous scan is reused.
    let _held = vibe_platform::acquire_presence_lock(&presence_dir, ID, b"").unwrap();
    assert!(owners().await.is_empty());

    // A Hook makes the next display scan fresh.
    state.note_lock_event();
    assert!(owners().await.contains_key(&main));

    // A new session's lock file changes the directory and is scanned immediately.
    let other = Uuid::new_v4();
    let _other =
        vibe_platform::acquire_presence_lock(&presence_dir, &other.hyphenated().to_string(), b"")
            .unwrap();
    let current = owners().await;
    assert!(current.contains_key(&main) && current.contains_key(&other));

    // An owner that exited is noticed without any directory change or Hook.
    let lock = presence_dir.join(format!("{}.lock", Uuid::new_v4()));
    std::fs::write(&lock, b"").unwrap();
    let mut holder = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("exec 9<\"$0\"; exec sleep 30")
        .arg(&lock)
        .spawn()
        .unwrap();
    let stem = Uuid::parse_str(lock.file_stem().unwrap().to_str().unwrap()).unwrap();
    // The holder opens the file asynchronously; under a loaded test run this can take a while.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        state.note_lock_event();
        if owners().await.contains_key(&stem) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "holder never opened the lock"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert!(!owners().await.contains_key(&stem));
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn presence_lock_discovers_live_agy_immediately_and_merges_with_hooks() {
    let f = fixture().await;
    let state = &f.server.state;
    // Create transcript + summary DB + held presence lock (simulating an already-running agy
    // before any Hook arrives after Service startup).
    std::fs::create_dir_all(f.file.parent().unwrap()).unwrap();
    std::fs::write(
        &f.file,
        format!(
            "{}\n",
            serde_json::json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-11-25T01:00:00Z",
                "content": "<USER_REQUEST>scan me fast</USER_REQUEST>"
            })
        ),
    )
    .unwrap();
    let sub_id = Uuid::new_v4();
    let db = rusqlite::Connection::open(f.home.join("conversation_summaries.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id text PRIMARY KEY,
            title text NOT NULL DEFAULT '',
            workspace_uris text NOT NULL DEFAULT '[]',
            status text NOT NULL DEFAULT '',
            not_fully_idle integer NOT NULL DEFAULT 0,
            killed integer NOT NULL DEFAULT 0,
            parent_conversation_id text NOT NULL DEFAULT ''
        );",
    )
    .unwrap();
    db.execute(
        "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            ID,
            "Fast Agy Title",
            r#"["file:///tmp/vibe-keeper-agy-hooks","file:///work/agy-app"]"#,
            "CASCADE_RUN_STATUS_RUNNING",
            1,
            0,
            ""
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            sub_id.hyphenated().to_string(),
            "Subagent",
            r#"["file:///work/agy-app"]"#,
            "CASCADE_RUN_STATUS_RUNNING",
            1,
            0,
            ID
        ],
    )
    .unwrap();
    drop(db);

    let presence_dir = f.home.join("presence");
    let _main_lock = vibe_platform::acquire_presence_lock(&presence_dir, ID, b"").unwrap();
    let _sub_lock =
        vibe_platform::acquire_presence_lock(&presence_dir, &sub_id.hyphenated().to_string(), b"")
            .unwrap();

    // Immediately listed via list_conversations() batch lock scan; subagent skipped.
    let listed = state.list_conversations().await.unwrap();
    let agy_rows: Vec<_> = listed
        .conversations
        .iter()
        .filter(|c| c.tool == ToolKind::Antigravity)
        .collect();
    assert_eq!(agy_rows.len(), 1);
    let found = agy_rows[0];
    assert_eq!(found.display_name.as_deref(), Some("Fast Agy Title"));
    assert_eq!(found.working_directory, PathBuf::from("/work/agy-app"));
    assert_eq!(found.status, ConversationRuntimeStatus::InProgress);
    assert_eq!(found.preview, "scan me fast");
    // No Hook yet: no synthetic turn_id and no Hook-only controls enabled.
    assert_eq!(found.native_turn_id, None);
    assert!(!found.actions.stop && !found.actions.guard && !found.actions.send);
    // Process identity and detail read resolve from the live presence lock.
    assert_eq!(
        state
            .conversation_process(found.session_id.clone())
            .await
            .unwrap(),
        f.agy
    );
    let read = state
        .read_conversation(vibe_protocol::ConversationReadRequest {
            session_id: found.session_id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(
        read.conversation.status,
        ConversationRuntimeStatus::InProgress
    );
    assert_eq!(
        read.conversation.working_directory,
        PathBuf::from("/work/agy-app")
    );

    // Once a Hook event arrives for the same agy process, it upgrades cleanly with zero duplicates.
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    let upgraded = state.list_conversations().await.unwrap();
    let agy_rows: Vec<_> = upgraded
        .conversations
        .iter()
        .filter(|c| c.tool == ToolKind::Antigravity)
        .collect();
    assert_eq!(agy_rows.len(), 1);
    assert!(agy_rows[0].native_turn_id.is_some());
    assert!(agy_rows[0].actions.stop);
    assert!(agy_rows[0].actions.guard);
}

/// ADR0514: agy's summary rows `(id, title, parent)`; a non-empty parent marks a subagent.
fn write_summaries(f: &Fixture, rows: &[(&str, &str, &str)]) {
    let db = rusqlite::Connection::open(f.home.join("conversation_summaries.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversation_summaries (
            conversation_id text PRIMARY KEY, title text NOT NULL DEFAULT '',
            workspace_uris text NOT NULL DEFAULT '[]', status text NOT NULL DEFAULT '',
            not_fully_idle integer NOT NULL DEFAULT 0, killed integer NOT NULL DEFAULT 0,
            parent_conversation_id text NOT NULL DEFAULT '');",
    )
    .unwrap();
    for (id, title, parent) in rows {
        db.execute(
            "INSERT OR REPLACE INTO conversation_summaries \
             (conversation_id, title, workspace_uris, status, parent_conversation_id) \
             VALUES (?1, ?2, '[\"file:///work\"]', 'CASCADE_RUN_STATUS_IDLE', ?3)",
            rusqlite::params![id, title, parent],
        )
        .unwrap();
    }
}

/// ADR0514: the same agy process reporting a Hook for its subagent conversation.
fn subagent_event(f: &Fixture, sub: Uuid, name: &str, reason: Option<&str>) -> AgyHookEventRequest {
    AgyHookEventRequest {
        conversation_id: sub,
        transcript_path: f
            .home
            .join("brain")
            .join(sub.to_string())
            .join(".system_generated")
            .join("logs")
            .join("transcript_full.jsonl"),
        ..event(f, name, reason)
    }
}

/// ADR0514: subagent Hooks are accepted but never listed, and a subagent's `SessionStart` does
/// not replace the user conversation of the same agy process.
#[tokio::test]
async fn subagent_hooks_are_not_listed_and_do_not_replace_the_parent() {
    let f = fixture().await;
    let state = &f.server.state;
    let sub = Uuid::new_v4();
    write_summaries(&f, &[(ID, "Main", ""), (&sub.to_string(), "", ID)]);
    working(&f).await;
    for (name, reason) in [
        ("SessionStart", None),
        ("PreInvocation", None),
        ("Stop", Some("NO_TOOL_CALL")),
    ] {
        assert_eq!(
            state
                .agy_hook_event(subagent_event(&f, sub, name, reason))
                .await
                .unwrap(),
            serde_json::Value::from("Accepted")
        );
    }
    let rows = state.discover_agy_conversations().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].display_name.as_deref(), Some("Main"));
    assert_eq!(rows[0].status, ConversationRuntimeStatus::InProgress);
    assert!(rows[0].actions.stop);
    assert!(
        !state
            .agy_sessions
            .lock()
            .unwrap()
            .sessions
            .contains_key(&sub)
    );
}

/// ADR0514: a subagent registered before agy wrote its summary row drops out once the row
/// names its parent, and no longer hides the parent's presence-locked row.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_early_subagent_hook_drops_out_and_frees_the_parents_lock_row() {
    let f = fixture().await;
    let state = &f.server.state;
    let sub = Uuid::new_v4();
    let _lock = vibe_platform::acquire_presence_lock(&f.home.join("presence"), ID, b"").unwrap();
    state
        .agy_hook_event(subagent_event(&f, sub, "PreInvocation", None))
        .await
        .unwrap();
    assert!(
        state
            .agy_sessions
            .lock()
            .unwrap()
            .sessions
            .contains_key(&sub)
    );
    write_summaries(&f, &[(ID, "Main", ""), (&sub.to_string(), "", ID)]);
    let listed = state.list_conversations().await.unwrap();
    let rows: Vec<_> = listed
        .conversations
        .iter()
        .filter(|c| c.tool == ToolKind::Antigravity)
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, session(&f));
    assert_eq!(rows[0].display_name.as_deref(), Some("Main"));
    assert!(
        !state
            .agy_sessions
            .lock()
            .unwrap()
            .sessions
            .contains_key(&sub)
    );
}

/// ADR0568: `/resume` moves agy's lock without a `SessionStart`; the conversation left behind
/// must not stay listed next to the one on screen, or the terminal has two candidates.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn resuming_another_conversation_replaces_the_one_left_behind() {
    let f = fixture().await;
    let state = &f.server.state;
    let presence = f.home.join("presence");
    let other = Uuid::new_v4();
    let digest = vibe_integrations::session_home_digest(&f.home);
    let other_session = ToolSessionId::parse(format!("antigravity:{digest}:{other}")).unwrap();
    write_summaries(&f, &[(ID, "First", ""), (&other.to_string(), "Older", "")]);
    let first = vibe_platform::acquire_presence_lock(&presence, ID, b"").unwrap();
    state
        .agy_hook_event(event(&f, "SessionStart", None))
        .await
        .unwrap();
    working(&f).await;
    state
        .agy_hook_event(event(&f, "Stop", Some("NO_TOOL_CALL")))
        .await
        .unwrap();
    let before = row(&f).await.unwrap();
    assert_eq!(before.session_id, session(&f));

    // Switched, nothing sent yet: the lock alone names the conversation on screen.
    drop(first);
    let second = vibe_platform::acquire_presence_lock(&presence, &other.to_string(), b"").unwrap();
    let rows = state.discover_agy_conversations().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, other_session);
    assert!(state.agy_session_process(&session(&f)).await.is_err());
    assert_eq!(
        state.agy_session_process(&other_session).await.unwrap(),
        f.agy
    );

    // The first message there reports only `PreInvocation`.
    state
        .agy_hook_event(subagent_event(&f, other, "PreInvocation", None))
        .await
        .unwrap();
    let rows = state.discover_agy_conversations().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, other_session);
    assert_eq!(rows[0].status, ConversationRuntimeStatus::InProgress);

    // Switching back restores the first conversation, and its next turn gets a new ID.
    drop(second);
    let _first = vibe_platform::acquire_presence_lock(&presence, ID, b"").unwrap();
    let rows = state.discover_agy_conversations().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, session(&f));
    working(&f).await;
    let after = row(&f).await.unwrap();
    assert_eq!(after.session_id, session(&f));
    assert_ne!(after.native_turn_id, before.native_turn_id);
}

/// ADR0568: a scan taken before a new conversation locked itself must not hide it.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_outdated_lock_scan_does_not_hide_a_new_conversation() {
    let f = fixture().await;
    let state = &f.server.state;
    let old = Uuid::new_v4();
    let _lock = vibe_platform::acquire_presence_lock(&f.home.join("presence"), ID, b"").unwrap();
    state
        .agy_hook_event(event(&f, "SessionStart", None))
        .await
        .unwrap();
    let outdated = HashMap::from([(old, vec![f.agy])]);
    let rows = state
        .discover_agy_conversations_with_locks(Some(outdated))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, session(&f));
}

fn pair_device(f: &Fixture) -> Uuid {
    let device = Uuid::new_v4();
    vibe_storage::DeviceRepository::new(&f.server.state.database.lock().unwrap())
        .pair(&vibe_storage::NewPairedDevice {
            device_id: device,
            display_name: "switch phone".into(),
            credential_digest: vibe_storage::CredentialDigest::new([7; 32]),
            paired_at_ms: 1,
            expires_at_ms: None,
        })
        .unwrap();
    device
}

fn switch_request(expected: Option<&str>) -> vibe_remote::RemoteSessionSwitchRequest {
    vibe_remote::RemoteSessionSwitchRequest {
        operation_id: vibe_protocol::OperationId::new(),
        expected_latest_message_id: expected.map(str::to_owned),
    }
}

fn trust(f: &Fixture, directory: &Path) {
    std::fs::write(
        f.home.join("settings.json"),
        serde_json::json!({"trustedWorkspaces": [directory.to_string_lossy()]}).to_string(),
    )
    .unwrap();
}

/// ADR0488 rule 2: only an idle agy outside every built-in terminal on the local default
/// configuration is reported as switchable; busy or unproven states keep their reasons.
#[tokio::test]
async fn an_idle_external_agy_is_reported_as_switchable() {
    use vibe_protocol::ConversationSendUnavailableReason as Reason;
    let f = fixture().await;
    let state = &f.server.state;
    state
        .agy_hook_event(event(&f, "SessionStart", None))
        .await
        .unwrap();
    // No summary row: idleness is unproven.
    let reason = |row: ConversationSummary| row.actions.send_unavailable_reason;
    assert_eq!(
        reason(row(&f).await.unwrap()),
        Some(Reason::NativeInputUnavailable)
    );
    write_summary(&f, "CASCADE_RUN_STATUS_IDLE", false, 0);
    let switchable = row(&f).await.unwrap();
    assert!(!switchable.actions.send);
    assert_eq!(reason(switchable), Some(Reason::ExternalTerminal));
    let read = state.read_agy_conversation(&session(&f)).await.unwrap();
    assert_eq!(
        read.conversation.actions.send_unavailable_reason,
        Some(Reason::ExternalTerminal)
    );
    // Background work or a running reply in agy's own summary is not idle.
    write_summary(&f, "CASCADE_RUN_STATUS_IDLE", true, 0);
    assert_eq!(
        reason(row(&f).await.unwrap()),
        Some(Reason::NativeInputUnavailable)
    );
    write_summary(&f, "CASCADE_RUN_STATUS_RUNNING", false, 0);
    assert_eq!(
        reason(row(&f).await.unwrap()),
        Some(Reason::NativeInputUnavailable)
    );
    write_summary(&f, "CASCADE_RUN_STATUS_IDLE", false, 0);
    state
        .agy_hook_event(event(&f, "PreInvocation", None))
        .await
        .unwrap();
    assert_eq!(reason(row(&f).await.unwrap()), Some(Reason::SessionBusy));
    // A saved configuration is never reopened on the local default.
    let g = fixture().await;
    let mut saved = event(&g, "SessionStart", None);
    saved.model_config = Some(Uuid::new_v4());
    g.server.state.agy_hook_event(saved).await.unwrap();
    write_summary(&g, "CASCADE_RUN_STATUS_IDLE", false, 0);
    assert_eq!(
        reason(row(&g).await.unwrap()),
        Some(Reason::NativeInputUnavailable)
    );
}

/// ADR0546: settled/older agy summary rows often carry an empty text `status` while keeping
/// `CASCADE_RUN_STATUS_IDLE` (`1`) in `raw_summary` field 5; switching must recognize that
/// without relaxing `not_fully_idle`, `killed`, or unknown/corrupt `raw_summary` guards.
#[tokio::test]
async fn external_agy_with_empty_text_status_uses_raw_summary_idle_for_switch() {
    use vibe_protocol::ConversationSendUnavailableReason as Reason;
    let f = fixture().await;
    let state = &f.server.state;
    state
        .agy_hook_event(event(&f, "SessionStart", None))
        .await
        .unwrap();
    let write_raw_summary = |text_status: &str,
                             not_fully_idle: bool,
                             killed: bool,
                             raw: Option<&[u8]>| {
        let db = rusqlite::Connection::open(f.home.join("conversation_summaries.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS conversation_summaries (
                conversation_id text PRIMARY KEY, title text NOT NULL DEFAULT '',
                last_modified_time datetime NOT NULL, workspace_uris text NOT NULL DEFAULT '[]',
                status text NOT NULL DEFAULT '', not_fully_idle numeric NOT NULL DEFAULT false,
                killed numeric NOT NULL DEFAULT false, parent_conversation_id text NOT NULL DEFAULT '',
                raw_summary blob);",
        )
        .unwrap();
        db.execute(
            "INSERT OR REPLACE INTO conversation_summaries \
             (conversation_id, title, last_modified_time, workspace_uris, status, not_fully_idle, killed, raw_summary) \
             VALUES (?1, 'Demo app', '2026-12-19 00:59:41.802481+00:00', '[\"file:///work\"]', ?2, ?3, ?4, ?5)",
            rusqlite::params![ID, text_status, not_fully_idle, killed, raw],
        )
        .unwrap();
    };
    let idle_blob = [0x0a, 0x05, b'H', b'e', b'l', b'l', b'o', 0x28, 0x01];
    let running_blob = [0x0a, 0x05, b'H', b'e', b'l', b'l', b'o', 0x28, 0x02];

    write_raw_summary("", false, false, Some(&idle_blob));
    let listed = row(&f).await.unwrap();
    assert_eq!(
        listed.actions.send_unavailable_reason,
        Some(Reason::ExternalTerminal)
    );
    let read = state.read_agy_conversation(&session(&f)).await.unwrap();
    assert_eq!(
        read.conversation.actions.send_unavailable_reason,
        Some(Reason::ExternalTerminal)
    );

    // Guards still hold: background work, killed, running enum, or missing raw_summary block switch.
    for (nfi, killed, raw) in [
        (true, false, Some(idle_blob.as_slice())),
        (false, true, Some(idle_blob.as_slice())),
        (false, false, Some(running_blob.as_slice())),
        (false, false, None),
    ] {
        write_raw_summary("", nfi, killed, raw);
        assert_eq!(
            row(&f).await.unwrap().actions.send_unavailable_reason,
            Some(Reason::NativeInputUnavailable)
        );
    }
}

/// ADR0488 rule 5: a reopened agy is registered like `SessionStart`, without disturbing a
/// record its own Hooks already made for the same process.
#[tokio::test]
async fn a_reopened_agy_is_registered_idle_for_its_proven_process() {
    let f = fixture().await;
    let state = &f.server.state;
    let id = Uuid::parse_str(ID).unwrap();
    state
        .register_agy_session(id, f.agy, PathBuf::from("/work"))
        .unwrap();
    let registered = row(&f).await.unwrap();
    assert_eq!(registered.status, ConversationRuntimeStatus::Idle);
    assert_eq!(registered.native_turn_id, None);
    assert_eq!(
        state.agy_session_process(&session(&f)).await.unwrap(),
        f.agy
    );
    // Its Hooks continue the same record: the first message opens turn 1.
    let turn = working(&f).await;
    state
        .register_agy_session(id, f.agy, PathBuf::from("/work"))
        .unwrap();
    assert_eq!(
        row(&f).await.unwrap().native_turn_id.as_deref(),
        Some(turn.as_str())
    );
    // Another process replaces it.
    state
        .register_agy_session(id, f.hook, PathBuf::from("/work"))
        .unwrap();
    assert_eq!(
        state.agy_session_process(&session(&f)).await.unwrap(),
        f.hook
    );
    assert_eq!(row(&f).await.unwrap().native_turn_id, None);
}

/// ADR0488 rule 4: every refusal happens before the receipt and leaves the process alone.
#[tokio::test]
async fn switch_refusals_have_no_side_effects() {
    let f = fixture().await;
    let state = &f.server.state;
    let device = pair_device(&f);
    let work = f.home.parent().unwrap().join("a-work");
    std::fs::create_dir_all(&work).unwrap();
    let mut start = event(&f, "SessionStart", None);
    start.working_directory = work.clone();
    state.agy_hook_event(start).await.unwrap();
    let id = session(&f);
    let refuse = |expected: Option<&'static str>| {
        let id = id.clone();
        async move {
            let request = switch_request(expected);
            let operation = request.operation_id;
            let error = state
                .switch_conversation_to_built_in(id, request, device)
                .await
                .unwrap_err();
            assert!(!state.receipt_exists(operation).unwrap());
            error.code
        }
    };
    // Not switchable yet (agy's summary does not prove it idle).
    assert_eq!(refuse(None).await, ErrorCode::StaleTarget);
    write_summary(&f, "CASCADE_RUN_STATUS_IDLE", false, 0);
    // The phone showed a different newest message.
    assert_eq!(refuse(Some("step-9")).await, ErrorCode::StaleTarget);
    // agy has not trusted the directory: reopening would stop at its trust prompt.
    assert_eq!(refuse(None).await, ErrorCode::CapabilityUnavailable);
    // An unknown device is rejected before anything is read.
    trust(&f, &work);
    assert_eq!(
        state
            .switch_conversation_to_built_in(session(&f), switch_request(None), Uuid::new_v4())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthorized
    );
    // Codex and pi are never switched.
    let digest = vibe_integrations::session_home_digest(&f.home);
    let codex = ToolSessionId::parse(format!("codex:{digest}:{ID}")).unwrap();
    assert!(
        state
            .switch_conversation_to_built_in(codex, switch_request(None), device)
            .await
            .is_err()
    );
    // The stand-in agy (this test process) is untouched and still listed.
    assert_eq!(
        state.agy_session_process(&session(&f)).await.unwrap(),
        f.agy
    );
}

/// ADR0488 rules 5–6: an accepted switch ends the exact agy process and confirms its exit
/// before reopening; the receipt is final and a replay never ends anything again.
#[tokio::test]
async fn an_accepted_switch_ends_the_exact_process_before_reopening() {
    use std::io::BufRead as _;
    let f = fixture_with(true).await;
    let state = &f.server.state;
    let device = pair_device(&f);
    let work = f.home.parent().unwrap().join("a-work");
    std::fs::create_dir_all(&work).unwrap();
    // A killable stand-in agy whose child stands in for its Hook.
    let mut agy = std::process::Command::new("/bin/sh")
        .args(["-c", "sleep 30 & echo $!; wait"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(agy.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let hook_pid: u32 = line.trim().parse().unwrap();
    let agy_identity = vibe_platform::process_identity(agy.id()).await.unwrap();
    let hook_identity = vibe_platform::process_identity(hook_pid).await.unwrap();
    // Reap the stand-in as soon as it exits, as a terminal would.
    let reaper = std::thread::spawn(move || agy.wait());
    let mut start = event(&f, "SessionStart", None);
    start.working_directory = work.clone();
    start.agy_process = agy_identity;
    start.hook_process = hook_identity;
    state.agy_hook_event(start).await.unwrap();
    write_summary(&f, "CASCADE_RUN_STATUS_IDLE", false, 0);
    trust(&f, &work);
    let request = switch_request(None);
    let operation = request.operation_id;
    let status = state
        .switch_conversation_to_built_in(session(&f), request.clone(), device)
        .await
        .unwrap();
    assert!(
        reaper.join().unwrap().is_ok(),
        "the exact agy process ended"
    );
    // Ended first; the missing Host then fails the reopening definitively (rule 6).
    assert_eq!(status.state, vibe_protocol::ConversationLaunchState::Failed);
    assert_eq!(
        status.error,
        Some(vibe_protocol::ConversationLaunchError::LaunchFailed)
    );
    assert!(
        row(&f).await.is_none(),
        "the ended conversation is no longer live"
    );
    assert_eq!(state.launch_status(operation, device).unwrap(), status);
    assert!(
        state
            .launch_status(operation, uuid::Uuid::new_v4())
            .is_err(),
        "receipts are scoped to the requesting device"
    );
    // A replay answers from the receipt.
    assert_eq!(
        state
            .switch_conversation_to_built_in(session(&f), request, device)
            .await
            .unwrap(),
        status
    );
}

#[cfg(target_os = "macos")]
struct UnstartedMockHost {
    terminal_id: vibe_protocol::TerminalId,
    status: Arc<std::sync::Mutex<vibe_protocol::HostStatus>>,
    tool_input_calls: Arc<std::sync::atomic::AtomicUsize>,
    _task: tokio::task::JoinHandle<()>,
}

#[cfg(target_os = "macos")]
type EnterCallback = Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(target_os = "macos")]
async fn serve_unstarted_mock_connection(
    connection: Box<dyn vibe_platform::LocalConnection>,
    terminal_id: vibe_protocol::TerminalId,
    host_generation: vibe_protocol::HostGeneration,
    agy: ProcessIdentity,
    status_conn: Arc<std::sync::Mutex<vibe_protocol::HostStatus>>,
    input_conn: Arc<std::sync::atomic::AtomicUsize>,
    on_enter: Option<EnterCallback>,
) {
    use std::sync::atomic::Ordering;
    use vibe_protocol::{
        HostAttachHandshake, HostAttachResult, HostObserveToolResult, HostToolInput,
        HostToolInputRequest, HostToolInputResult, HostToolWriteOutcome, PROTOCOL_VERSION,
        ProtocolRange, Request, Response,
    };

    let Ok(bytes) = connection.receive().await else {
        return;
    };
    let Ok(handshake) = serde_json::from_slice::<HostAttachHandshake>(&bytes) else {
        return;
    };
    let current = *status_conn.lock().unwrap();
    let attach = Response::success(
        handshake.request_id,
        HostAttachResult {
            terminal_id,
            host_generation,
            host_process_id: agy.process_id,
            child_process_id: agy.process_id,
            next_output_sequence: handshake.attach.resume_from,
            component_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocols: ProtocolRange {
                min: PROTOCOL_VERSION,
                max: PROTOCOL_VERSION,
            },
            status: current,
        },
    );
    if connection
        .send(&serde_json::to_vec(&attach).unwrap())
        .await
        .is_err()
    {
        return;
    }
    let mut pasted = String::new();
    while let Ok(frame) = connection.receive().await {
        let Ok(request) = serde_json::from_slice::<Request<serde_json::Value>>(&frame) else {
            break;
        };
        let current = *status_conn.lock().unwrap();
        let response = match request.method.as_str() {
            "host.status" => {
                Response::success(request.request_id, serde_json::to_value(current).unwrap())
            }
            "host.observe_tool" => Response::success(
                request.request_id,
                serde_json::to_value(HostObserveToolResult {
                    verified: true,
                    status: current,
                    input_sequence: Some(1),
                })
                .unwrap(),
            ),
            "host.tool_input" => {
                input_conn.fetch_add(1, Ordering::SeqCst);
                if let Ok(parsed) = serde_json::from_value::<HostToolInputRequest>(request.params) {
                    match parsed.input {
                        HostToolInput::Paste { text } => pasted = text,
                        HostToolInput::Enter => {
                            if let Some(callback) = &on_enter {
                                callback(&pasted);
                            }
                        }
                        _ => {}
                    }
                }
                Response::success(
                    request.request_id,
                    serde_json::to_value(HostToolInputResult {
                        outcome: HostToolWriteOutcome::Written,
                    })
                    .unwrap(),
                )
            }
            _ => Response::failure(
                request.request_id,
                ApiError::new(ErrorCode::InvalidRequest, "unsupported", false),
            ),
        };
        if connection
            .send(&serde_json::to_vec(&response).unwrap())
            .await
            .is_err()
        {
            break;
        }
    }
}

#[cfg(target_os = "macos")]
async fn attach_unstarted_mock_host(
    f: &Fixture,
    working_directory: &Path,
    initial_status: vibe_protocol::HostStatus,
    on_enter: Option<EnterCallback>,
) -> UnstartedMockHost {
    use std::sync::atomic::AtomicUsize;
    use vibe_platform::LocalTransport;
    use vibe_protocol::TerminalId;
    use vibe_storage::TerminalBackend;

    let terminal_id = TerminalId::new();
    let host_generation = vibe_protocol::HostGeneration::new();
    let endpoint_name = format!("mock-unstarted-agy-{terminal_id}");
    let endpoint = LocalEndpoint::parse(&endpoint_name).unwrap();
    let secret = crate::terminal_host::generate_host_authentication().unwrap();
    let key = crate::terminal_host::host_authentication_key(host_generation).unwrap();
    f.server
        .state
        .credentials
        .store(&key, &secret)
        .await
        .unwrap();
    {
        let database = f.server.state.database.lock().unwrap();
        let terminals = vibe_storage::TerminalRepository::new(&database);
        let created = terminals
            .create_with_host(&vibe_storage::NewTerminal {
                terminal_id,
                host_generation,
                backend: TerminalBackend::ManagedHost,
                endpoint: endpoint_name,
                process_id: Some(f.agy.process_id),
                process_started_at: Some(f.agy.started_at),
                display_name: "Antigravity CLI · work".to_owned(),
                working_directory: working_directory.to_string_lossy().into_owned(),
                command: "agy".to_owned(),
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
                tool: Some(ToolKind::Antigravity),
                tool_home: Some((ToolKind::Antigravity, f.home.clone())),
                context_session_id: None,
                child_process_id: Some(f.agy.process_id),
                child_process_started_at: Some(f.agy.started_at),
                linked_session_id: None,
                shell_first: true,
                active_session_id: None,
                associated_session_ids: Vec::new(),
            })
            .unwrap();
    }
    let listener = f.platform.bind(&endpoint).await.unwrap();
    let status = Arc::new(std::sync::Mutex::new(initial_status));
    let tool_input_calls = Arc::new(AtomicUsize::new(0));
    let status_task = Arc::clone(&status);
    let input_task = Arc::clone(&tool_input_calls);
    let agy = f.agy;
    let task = tokio::spawn(async move {
        while let Ok(connection) = listener.accept().await {
            tokio::spawn(serve_unstarted_mock_connection(
                connection,
                terminal_id,
                host_generation,
                agy,
                Arc::clone(&status_task),
                Arc::clone(&input_task),
                on_enter.clone(),
            ));
        }
    });
    UnstartedMockHost {
        terminal_id,
        status,
        tool_input_calls,
        _task: task,
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn unstarted_built_in_agy_lists_only_remotely_and_enforces_trust_and_host_identity() {
    use std::sync::atomic::Ordering;
    use vibe_protocol::{
        ConversationSendRequest, ConversationSendUnavailableReason as Reason, HostForeground,
        HostProcessIdentity, HostStatus, OperationId,
    };

    let f = fixture().await;
    let work = f.home.parent().unwrap().join("a-work");
    std::fs::create_dir_all(&work).unwrap();
    let initial = HostStatus {
        foreground: HostForeground::Tool,
        input_ready: true,
        tool_exit_count: 0,
        foreground_sequence: 1,
        tool_process: Some(HostProcessIdentity {
            process_id: f.agy.process_id,
            started_at: f.agy.started_at,
        }),
    };
    let host = attach_unstarted_mock_host(&f, &work, initial, None).await;
    let placeholder_id = agy_session_id(&f.home, host.terminal_id.as_uuid()).unwrap();

    // Desktop list omits the placeholder so built-in terminals never duplicate in desktop UI.
    assert!(
        f.server
            .state
            .list_conversations()
            .await
            .unwrap()
            .conversations
            .is_empty()
    );

    // Untrusted workspace: listed remotely, blocked with WorkspaceUntrusted and zero writes.
    let rows = f
        .server
        .state
        .unstarted_built_in_agy_conversations()
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, placeholder_id);
    assert!(rows[0].not_started && rows[0].embedded_terminal);
    assert!(!rows[0].actions.send);
    assert_eq!(
        rows[0].actions.send_unavailable_reason,
        Some(Reason::WorkspaceUntrusted)
    );
    let refused = f
        .server
        .state
        .send_agy_conversation(&ConversationSendRequest {
            session_id: placeholder_id.clone(),
            operation_id: OperationId::new(),
            text: "do not type into trust prompt".to_owned(),
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::CapabilityUnavailable);
    assert_eq!(host.tool_input_calls.load(Ordering::SeqCst), 0);

    // Trusted workspace + old Host (no tool_process): still read-only, zero writes.
    trust(&f, &work);
    host.status.lock().unwrap().tool_process = None;
    let rows = f
        .server
        .state
        .unstarted_built_in_agy_conversations()
        .await
        .unwrap();
    assert_eq!(
        rows[0].actions.send_unavailable_reason,
        Some(Reason::NativeInputUnavailable)
    );

    // Starting state (foreground Unknown, exit_count 0): listed as HookNotReady.
    host.status.lock().unwrap().foreground = HostForeground::Unknown;
    let rows = f
        .server
        .state
        .unstarted_built_in_agy_conversations()
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].actions.send_unavailable_reason,
        Some(Reason::HookNotReady)
    );

    // Trusted workspace + verified bootstrap tool_process: sendable and readable.
    *host.status.lock().unwrap() = initial;
    let read = f
        .server
        .state
        .read_unstarted_built_in_agy(&placeholder_id)
        .await
        .unwrap()
        .expect("unstarted read");
    assert!(read.conversation.actions.send);
    assert_eq!(read.conversation.actions.send_unavailable_reason, None);
    assert!(read.history.unwrap().messages.is_empty());

    // Returned to shell: placeholder disappears.
    host.status.lock().unwrap().foreground = HostForeground::Shell;
    assert!(
        f.server
            .state
            .unstarted_built_in_agy_conversations()
            .await
            .unwrap()
            .is_empty()
    );

    // Back in Tool, once real SessionStart arrives for the same agy process, placeholder vanishes.
    *host.status.lock().unwrap() = initial;
    let mut start = event(&f, "SessionStart", None);
    start.working_directory = work;
    f.server.state.agy_hook_event(start).await.unwrap();
    assert!(
        f.server
            .state
            .unstarted_built_in_agy_conversations()
            .await
            .unwrap()
            .is_empty()
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn unstarted_built_in_agy_first_message_promotes_to_real_session_and_replays_receipt() {
    use std::sync::atomic::Ordering;
    use vibe_protocol::{
        ConversationSendRequest, HostForeground, HostProcessIdentity, HostStatus, OperationId,
    };

    let f = Arc::new(fixture().await);
    let work = f.home.parent().unwrap().join("a-work");
    std::fs::create_dir_all(&work).unwrap();
    trust(&f, &work);

    let initial = HostStatus {
        foreground: HostForeground::Tool,
        input_ready: true,
        tool_exit_count: 0,
        foreground_sequence: 1,
        tool_process: Some(HostProcessIdentity {
            process_id: f.agy.process_id,
            started_at: f.agy.started_at,
        }),
    };
    let on_enter_fixture = Arc::clone(&f);
    let on_enter_work = work.clone();
    let on_enter: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |body: &str| {
        let f = Arc::clone(&on_enter_fixture);
        let work = on_enter_work.clone();
        let body = body.to_owned();
        tokio::spawn(async move {
            std::fs::create_dir_all(f.file.parent().unwrap()).unwrap();
            let step = serde_json::json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "content": format!("<USER_REQUEST>{body}</USER_REQUEST>")
            });
            std::fs::write(&f.file, format!("{step}\n")).unwrap();
            let mut start = event(&f, "SessionStart", None);
            start.working_directory = work;
            f.server.state.agy_hook_event(start).await.unwrap();
        });
    });
    let host = attach_unstarted_mock_host(&f, &work, initial, Some(on_enter)).await;
    let placeholder_id = agy_session_id(&f.home, host.terminal_id.as_uuid()).unwrap();
    let real_id = session(&f);
    let device = pair_device(&f);
    let request = ConversationSendRequest {
        session_id: placeholder_id.clone(),
        operation_id: OperationId::new(),
        text: "hello first agy".to_owned(),
    };

    let first = f
        .server
        .state
        .send_conversation_owned(request.clone(), Some(device))
        .await
        .unwrap();
    assert!(first.accepted);
    assert_eq!(first.native_action_id, "agy-0");
    assert_eq!(first.session_id.as_ref(), Some(&real_id));
    assert_eq!(host.tool_input_calls.load(Ordering::SeqCst), 2);

    // Replaying the same operation returns the promoted session ID without writing again.
    let replayed = f
        .server
        .state
        .send_conversation_owned(request.clone(), Some(device))
        .await
        .unwrap();
    assert_eq!(replayed, first);
    assert_eq!(host.tool_input_calls.load(Ordering::SeqCst), 2);

    // Receipt lookup (used by `/operations/{id}`) also carries the promoted session ID.
    let stored = {
        let database = f.server.state.database.lock().unwrap();
        let now = i64::try_from(crate::unix_time_millis().unwrap()).unwrap();
        vibe_storage::ReceiptRepository::new(&database)
            .remote_send(request.operation_id, device, placeholder_id.as_str(), now)
            .unwrap()
            .expect("stored send receipt")
    };
    let decoded: vibe_protocol::ConversationSendResult =
        serde_json::from_value(stored.result.unwrap()).unwrap();
    assert_eq!(decoded.session_id.as_ref(), Some(&real_id));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn ended_built_in_terminal_history_does_not_block_reopened_agy_from_sending() {
    use vibe_protocol::{
        HostForeground, HostGeneration, HostProcessIdentity, HostStatus, TerminalId,
    };
    use vibe_storage::{NewTerminal, TerminalBackend, TerminalState};

    let f = fixture().await;
    let work = f.home.parent().unwrap().join("a-work");
    std::fs::create_dir_all(&work).unwrap();
    let real_id = session(&f);

    // Record an older ended built-in terminal that previously ran the same conversation.
    {
        let old_terminal_id = TerminalId::new();
        let old_generation = HostGeneration::new();
        let database = f.server.state.database.lock().unwrap();
        let terminals = vibe_storage::TerminalRepository::new(&database);
        let created = terminals
            .create_with_host(&NewTerminal {
                terminal_id: old_terminal_id,
                host_generation: old_generation,
                backend: TerminalBackend::ManagedHost,
                endpoint: format!("ended-agy-{old_terminal_id}"),
                process_id: None,
                process_started_at: None,
                display_name: "Antigravity CLI · old".to_owned(),
                working_directory: work.to_string_lossy().into_owned(),
                command: "agy".to_owned(),
            })
            .unwrap();
        terminals
            .update_state(old_terminal_id, created.revision, TerminalState::Ended)
            .unwrap();
        vibe_storage::WorkspaceRepository::new(&database)
            .save(&vibe_storage::WorkspaceTerminalRecord {
                integration: vibe_protocol::TerminalIntegration::Legacy,
                terminal_id: old_terminal_id,
                host_generation: old_generation,
                tool: Some(ToolKind::Antigravity),
                tool_home: Some((ToolKind::Antigravity, f.home.clone())),
                context_session_id: None,
                child_process_id: None,
                child_process_started_at: None,
                linked_session_id: Some(real_id.clone()),
                shell_first: true,
                active_session_id: None,
                associated_session_ids: vec![real_id.clone()],
            })
            .unwrap();
    }

    // Reopen the same conversation in a new running shell-first built-in terminal (as switch does).
    let status = HostStatus {
        foreground: HostForeground::Tool,
        input_ready: true,
        tool_exit_count: 0,
        foreground_sequence: 1,
        tool_process: Some(HostProcessIdentity {
            process_id: f.agy.process_id,
            started_at: f.agy.started_at,
        }),
    };
    let new_host = attach_unstarted_mock_host(&f, &work, status, None).await;
    f.server
        .state
        .register_agy_session(Uuid::parse_str(ID).unwrap(), f.agy, work)
        .unwrap();

    // First list reconciles terminal associations; the new terminal must claim active_session_id.
    let _ = f.server.state.list_conversations().await.unwrap();
    f.server.state.discovery_reads.invalidate();
    let listed = f.server.state.list_conversations().await.unwrap();
    let row = listed
        .conversations
        .iter()
        .find(|row| row.session_id == real_id)
        .expect("reopened agy listed");
    assert!(row.actions.send);
    assert_eq!(row.actions.send_unavailable_reason, None);
    let active_terminal = f
        .server
        .state
        .claude_host_terminal(&real_id)
        .unwrap()
        .expect("new built-in terminal linked");
    assert_eq!(active_terminal.terminal_id, new_host.terminal_id);
}
