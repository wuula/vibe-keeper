use super::*;
use crate::{CodexTurnStatus, LocalEndpoint, ServiceConfig, ServiceServer};
use std::sync::Arc;

const ID: &str = "01a1f6fa-496c-76d9-8478-576bcf870fc7";

struct Fixture {
    _root: tempfile::TempDir,
    server: ServiceServer,
    home: PathBuf,
    file: PathBuf,
    pi: ProcessIdentity,
    hook: ProcessIdentity,
    _child: std::process::Child,
}

async fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let home = base.join("agent");
    let sessions = home.join("sessions").join("--work--");
    std::fs::create_dir_all(&sessions).unwrap();
    let program = base.join("pi");
    std::fs::write(&program, "#!/bin/sh\n").unwrap();
    let config = ServiceConfig::isolated(
        base.join("state"),
        LocalEndpoint::parse("pi-hooks").unwrap(),
    )
    .with_launch_only_programs(None, Some((program, home.clone())));
    let server = ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap();
    // The test process stands in for pi; a real child stands in for the helper it spawned.
    let child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pi = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let hook = vibe_platform::process_identity(child.id()).await.unwrap();
    Fixture {
        _root: root,
        server,
        file: sessions.join(format!("2026-11-20T03-22-40-364Z_{ID}.jsonl")),
        home,
        pi,
        hook,
        _child: child,
    }
}

fn event(f: &Fixture, event: &str, sequence: u64, stop: Option<&str>) -> PiHookEventRequest {
    PiHookEventRequest {
        event: event.to_owned(),
        sequence,
        session_file: f.file.clone(),
        working_directory: PathBuf::from("/work"),
        pi_process_id: f.pi.process_id,
        pi_process: Some(f.pi),
        hook_process: f.hook,
        stop_reason: stop.map(str::to_owned),
        model_config: None,
    }
}

async fn row(f: &Fixture) -> Option<ConversationSummary> {
    f.server
        .state
        .discover_pi_conversations()
        .await
        .unwrap()
        .into_iter()
        .next()
}

#[tokio::test]
async fn verified_events_drive_status_turn_ids_and_ignore_late_helpers() {
    let f = fixture().await;
    let state = &f.server.state;
    assert!(row(&f).await.is_none());
    assert_eq!(
        state
            .pi_hook_event(event(&f, "session_start", 1, None))
            .await
            .unwrap(),
        "Accepted"
    );
    // pi writes the file only after the first message.
    let started = row(&f).await.unwrap();
    assert!(started.not_started);
    assert_eq!(started.status, ConversationRuntimeStatus::Idle);
    assert_eq!(started.native_turn_id, None);
    assert_eq!(started.working_directory, PathBuf::from("/work"));
    // ADR0390: guards are supported; stopping needs a running reply and a control helper.
    assert!(
        !started.actions.send
            && !started.actions.stop
            && started.actions.guard
            && !started.actions.fork
    );
    let digest = vibe_integrations::session_home_digest(&f.home);
    assert_eq!(started.session_id.as_str(), format!("pi:{digest}:{ID}"));
    assert_eq!(state.pi_source_id(), Some(format!("pi:{digest}")));

    state
        .pi_hook_event(event(&f, "agent_start", 2, None))
        .await
        .unwrap();
    std::fs::write(
        &f.file,
        format!(
            "{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-20T00:00:00.000Z","cwd":"/work"}),
            serde_json::json!({"type":"message","id":"a1","parentId":null,"timestamp":"2026-11-20T00:00:01.000Z","message":{"role":"user","content":"fix the bug"}}),
        ),
    )
    .unwrap();
    let working = row(&f).await.unwrap();
    let turn = format!("pi-hook:{}:{}:1", f.pi.process_id, f.pi.started_at);
    assert_eq!(working.status, ConversationRuntimeStatus::InProgress);
    assert_eq!(working.native_turn_id.as_deref(), Some(turn.as_str()));
    assert!(!working.not_started);
    assert_eq!(working.preview, "fix the bug");

    state
        .pi_hook_event(event(&f, "agent_end", 4, Some("stop")))
        .await
        .unwrap();
    // A helper that started earlier but arrived later never rewinds the state.
    assert_eq!(
        state
            .pi_hook_event(event(&f, "agent_start", 3, None))
            .await
            .unwrap(),
        "Ignored"
    );
    let done = row(&f).await.unwrap();
    assert_eq!(done.status, ConversationRuntimeStatus::Completed);
    assert_eq!(done.native_turn_id.as_deref(), Some(turn.as_str()));

    state
        .pi_hook_event(event(&f, "agent_start", 5, None))
        .await
        .unwrap();
    state
        .pi_hook_event(event(&f, "agent_end", 6, Some("error")))
        .await
        .unwrap();
    let failed = row(&f).await.unwrap();
    assert_eq!(failed.status, ConversationRuntimeStatus::Failed);
    assert!(failed.native_turn_id.unwrap().ends_with(":2"));
    state
        .pi_hook_event(event(&f, "agent_start", 7, None))
        .await
        .unwrap();
    state
        .pi_hook_event(event(&f, "agent_end", 8, Some("aborted")))
        .await
        .unwrap();
    assert_eq!(
        row(&f).await.unwrap().status,
        ConversationRuntimeStatus::Idle
    );
}

#[tokio::test]
async fn reads_follow_the_verified_process_and_shutdown_keeps_history_closed() {
    let f = fixture().await;
    let state = &f.server.state;
    state
        .pi_hook_event(event(&f, "session_start", 1, None))
        .await
        .unwrap();
    std::fs::write(
        &f.file,
        format!(
            "{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-20T00:00:00.000Z","cwd":"/work"}),
            serde_json::json!({"type":"message","id":"a1","parentId":null,"timestamp":"2026-11-20T00:00:01.000Z","message":{"role":"user","content":"fix the bug"}}),
        ),
    )
    .unwrap();
    // Association and reads use the same verified process and file.
    let session = row(&f).await.unwrap().session_id;
    assert_eq!(
        state.conversation_process(session.clone()).await.unwrap(),
        f.pi
    );
    let read = state
        .read_conversation(vibe_protocol::ConversationReadRequest {
            session_id: session.clone(),
        })
        .await
        .unwrap();
    assert_eq!(read.history.unwrap().messages[0].text, "fix the bug");
    assert_eq!(read.conversation.status, ConversationRuntimeStatus::Idle);

    let mut shutdown = event(&f, "session_shutdown", 9, None);
    shutdown.pi_process = None;
    state.pi_hook_event(shutdown).await.unwrap();
    assert!(row(&f).await.is_none());
    // History stays readable after pi exits, and is shown as closed.
    let closed = state
        .read_conversation(vibe_protocol::ConversationReadRequest {
            session_id: session.clone(),
        })
        .await
        .unwrap();
    assert_eq!(
        closed.conversation.status,
        ConversationRuntimeStatus::Closed
    );
    assert!(state.conversation_process(session).await.is_err());
}

#[tokio::test]
async fn forged_identities_foreign_files_and_unsupported_actions_are_rejected() {
    let f = fixture().await;
    let state = &f.server.state;
    let mut forged = event(&f, "session_start", 1, None);
    forged.pi_process = Some(ProcessIdentity {
        started_at: f.pi.started_at + 1,
        ..f.pi
    });
    assert_eq!(
        state.pi_hook_event(forged).await.unwrap_err().code,
        ErrorCode::StaleTarget
    );
    // The helper must descend from the claimed pi process.
    let mut reversed = event(&f, "session_start", 1, None);
    reversed.pi_process = Some(f.hook);
    reversed.pi_process_id = f.hook.process_id;
    reversed.hook_process = f.pi;
    assert_eq!(
        state.pi_hook_event(reversed).await.unwrap_err().code,
        ErrorCode::StaleTarget
    );
    let mut missing = event(&f, "agent_start", 1, None);
    missing.pi_process = None;
    assert_eq!(
        state.pi_hook_event(missing).await.unwrap_err().code,
        ErrorCode::StaleTarget
    );
    let mut outside = event(&f, "session_start", 1, None);
    outside.session_file = f.home.join(format!("x_{ID}.jsonl"));
    assert_eq!(
        state.pi_hook_event(outside).await.unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let mut unknown = event(&f, "tool_call", 1, None);
    unknown.event = "tool_call".into();
    assert!(state.pi_hook_event(unknown).await.is_err());
    assert!(row(&f).await.is_none());

    state
        .pi_hook_event(event(&f, "session_start", 2, None))
        .await
        .unwrap();
    let session = row(&f).await.unwrap().session_id;
    let operation = vibe_protocol::OperationId::new();
    // ADR0393: without a bound control helper the message is refused before anything is sent.
    let send = state
        .send_conversation(vibe_protocol::ConversationSendRequest {
            session_id: session.clone(),
            operation_id: operation,
            text: "hi".into(),
        })
        .await;
    assert!(send.is_err() || send.is_ok_and(|r| !r.accepted));
    // A pi session gets a default guard only after its first message, like Claude.
    let listed = state.list_conversations().await.unwrap();
    assert!(listed.conversations.iter().any(|c| c.session_id == session));
    assert!(
        listed
            .sources
            .iter()
            .any(|s| s.tool == ToolKind::Pi && s.available)
    );
    let guards = vibe_storage::ConversationGuardRepository::new(&state.database.lock().unwrap())
        .list()
        .unwrap();
    assert!(guards.iter().all(|g| g.tool_session_id != session));
}

fn control(f: &Fixture, hook: ProcessIdentity) -> serde_json::Value {
    serde_json::json!({"session_file": f.file, "pi_process": f.pi, "hook_process": hook})
}

async fn poll(f: &Fixture, hook: ProcessIdentity) -> Result<serde_json::Value, ApiError> {
    f.server
        .state
        .pi_control_poll(serde_json::from_value(control(f, hook)).unwrap())
        .await
}

async fn ack(
    f: &Fixture,
    hook: ProcessIdentity,
    id: &serde_json::Value,
    outcome: &str,
) -> Result<&'static str, ApiError> {
    let mut params = control(f, hook);
    params["command_id"] = id.clone();
    params["outcome"] = outcome.into();
    f.server
        .state
        .pi_control_ack(serde_json::from_value(params).unwrap())
        .await
}

/// Polls until the helper receives a command, as the real helper loop does.
async fn next_command(f: &Fixture) -> serde_json::Value {
    loop {
        let command = poll(f, f.hook).await.unwrap();
        if command.is_object() {
            return command;
        }
    }
}

async fn running(f: &Fixture) -> ToolSessionId {
    let state = &f.server.state;
    state
        .pi_hook_event(event(f, "session_start", 1, None))
        .await
        .unwrap();
    state
        .pi_hook_event(event(f, "agent_start", 2, None))
        .await
        .unwrap();
    row(f).await.unwrap().session_id
}

#[tokio::test]
async fn stop_delivers_one_abort_through_the_bound_helper_and_waits_for_the_reply_end() {
    let f = fixture().await;
    let state = &f.server.state;
    let session = running(&f).await;
    let turn = row(&f).await.unwrap().native_turn_id.unwrap();
    let stop = |native_turn_id: &str| vibe_protocol::ConversationStopRequest {
        session_id: session.clone(),
        operation_id: vibe_protocol::OperationId::new(),
        native_turn_id: native_turn_id.to_owned(),
    };
    // Without a control helper there is no route, and the list says so.
    assert!(!row(&f).await.unwrap().actions.stop);
    assert_eq!(
        state.stop_conversation(stop(&turn)).await.unwrap_err().code,
        ErrorCode::CapabilityUnavailable
    );
    assert_eq!(poll(&f, f.hook).await.unwrap(), serde_json::Value::Null);
    assert!(row(&f).await.unwrap().actions.stop);
    // A second live helper of the same pi cannot take over the bound one.
    let mut other = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let intruder = vibe_platform::process_identity(other.id()).await.unwrap();
    assert_eq!(
        poll(&f, intruder).await.unwrap_err().code,
        ErrorCode::StaleTarget
    );
    other.kill().unwrap();
    other.wait().unwrap();
    // A stale turn is refused before anything is queued.
    assert_eq!(
        state
            .stop_conversation(stop("pi-hook:1:1:9"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    let extension = async {
        let command = next_command(&f).await;
        assert_eq!(command["kind"], "abort");
        // A claimed command is handed out once.
        assert!(!poll(&f, f.hook).await.unwrap().is_object());
        assert_eq!(
            ack(&f, f.hook, &command["id"], "done").await.unwrap(),
            "Accepted"
        );
        assert_eq!(
            ack(&f, f.hook, &command["id"], "done").await.unwrap(),
            "Ignored"
        );
        state
            .pi_hook_event(event(&f, "agent_end", 3, Some("aborted")))
            .await
            .unwrap();
    };
    let (stopped, ()) = tokio::join!(state.stop_conversation(stop(&turn)), extension);
    assert!(stopped.unwrap().accepted);
    let idle = row(&f).await.unwrap();
    assert_eq!(idle.status, ConversationRuntimeStatus::Idle);
    assert!(!idle.actions.stop);
    // The aborted reply is an interrupted turn for guards, never a completion.
    let turn = state.pi_guard_turn(&session).await.unwrap().unwrap();
    assert_eq!(turn.status, CodexTurnStatus::Interrupted);
}

#[tokio::test]
async fn unclaimed_commands_are_withdrawn_and_unconfirmed_claims_are_unknown() {
    let f = fixture().await;
    let state = &f.server.state;
    running(&f).await;
    let (id, process) = {
        let runtime = state.pi_sessions.lock().unwrap();
        let (id, live) = runtime.sessions.iter().next().unwrap();
        (*id, live.process)
    };
    assert_eq!(poll(&f, f.hook).await.unwrap(), serde_json::Value::Null);
    // Nobody polls: the command is withdrawn and provably never ran.
    assert_eq!(
        state
            .deliver_pi_command(id, process, control::Command::Abort)
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    // Taken but never acknowledged: unknown, and the next poll does not see it again.
    let (claimed, command) = tokio::join!(
        state.deliver_pi_command(id, process, control::Command::Abort),
        next_command(&f)
    );
    assert_eq!(claimed.unwrap_err().code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        ack(&f, f.hook, &command["id"], "done").await.unwrap(),
        "Ignored"
    );
    // An explicit refusal is a definite "not run".
    let (refused, ()) = tokio::join!(
        state.deliver_pi_command(id, process, control::Command::Abort),
        async {
            let command = next_command(&f).await;
            ack(&f, f.hook, &command["id"], "refused").await.unwrap();
        }
    );
    assert_eq!(refused.unwrap(), control::Delivery::Refused);
    assert_eq!(
        state
            .deliver_pi_command(id, process, control::Command::Message(" ".into()))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn guard_continuations_go_only_to_the_exact_failed_turn() {
    let f = fixture().await;
    let state = &f.server.state;
    let session = running(&f).await;
    let working = state.pi_guard_turn(&session).await.unwrap().unwrap();
    assert_eq!(working.status, CodexTurnStatus::InProgress);
    std::fs::write(
        &f.file,
        format!(
            "{}\n{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-20T00:00:00.000Z","cwd":"/work"}),
            serde_json::json!({"type":"message","id":"a1","parentId":null,"timestamp":"2026-11-20T00:00:01.000Z","message":{"role":"user","content":"fix the bug"}}),
            serde_json::json!({"type":"message","id":"a2","parentId":"a1","timestamp":"2026-11-20T00:00:02.000Z","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"429 rate limited"}}),
        ),
    )
    .unwrap();
    state
        .pi_hook_event(event(&f, "agent_end", 3, Some("error")))
        .await
        .unwrap();
    let failed = state.pi_guard_turn(&session).await.unwrap().unwrap();
    assert_eq!(failed.status, CodexTurnStatus::Failed);
    assert_eq!(failed.id, working.id);
    assert_eq!(failed.error_detail.as_deref(), Some("429 rate limited"));
    assert!(!state.pi_guard_not_started(&session).await.unwrap());
    assert_eq!(poll(&f, f.hook).await.unwrap(), serde_json::Value::Null);
    let failure = crate::guards::native_failure_id(&session, &failed.id);
    // Another turn's failure identity never sends anything.
    assert_eq!(
        state
            .submit_native_guard(&session, "continue", vibe_protocol::OperationId::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    let (sent, ()) = tokio::join!(
        state.submit_native_guard(&session, "continue", failure),
        async {
            let command = next_command(&f).await;
            assert_eq!(command["kind"], "message");
            assert_eq!(command["text"], "continue");
            ack(&f, f.hook, &command["id"], "done").await.unwrap();
        }
    );
    sent.unwrap();
    // A busy session refuses; the guard pauses instead of trying another route.
    let (refused, ()) = tokio::join!(
        state.submit_native_guard(&session, "continue", failure),
        async {
            let command = next_command(&f).await;
            ack(&f, f.hook, &command["id"], "refused").await.unwrap();
        }
    );
    assert_eq!(refused.unwrap_err().code, ErrorCode::CapabilityUnavailable);
}

#[tokio::test]
async fn live_pi_sessions_are_directory_targets_in_the_canonical_home() {
    let f = fixture().await;
    let state = &f.server.state;
    let session = running(&f).await;
    let target = state.active_terminal_target(session.clone()).await.unwrap();
    assert_eq!(target.tool, ToolKind::Pi);
    assert_eq!(target.home, f.home);
    assert_eq!(target.directory, PathBuf::from("/work"));
    let mut shutdown = event(&f, "session_shutdown", 9, None);
    shutdown.pi_process = None;
    state.pi_hook_event(shutdown).await.unwrap();
    // An exited pi is no longer a target, though its history stays readable.
    assert_eq!(
        state
            .active_terminal_target(session)
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn phone_messages_need_an_idle_session_and_the_extension_receipt_names_the_entry() {
    let f = fixture().await;
    let state = &f.server.state;
    state
        .pi_hook_event(event(&f, "session_start", 1, None))
        .await
        .unwrap();
    let session = row(&f).await.unwrap().session_id;
    let request = |text: &str| vibe_protocol::ConversationSendRequest {
        session_id: session.clone(),
        operation_id: vibe_protocol::OperationId::new(),
        text: text.to_owned(),
    };
    // No control helper yet: the phone is told why, and nothing is sent.
    let waiting = row(&f).await.unwrap();
    assert!(!waiting.actions.send);
    assert_eq!(
        waiting.actions.send_unavailable_reason,
        Some(vibe_protocol::ConversationSendUnavailableReason::NativeInputUnavailable)
    );
    assert_eq!(
        state
            .send_pi_conversation(&request("hi"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    assert_eq!(poll(&f, f.hook).await.unwrap(), serde_json::Value::Null);
    let ready = row(&f).await.unwrap();
    assert!(ready.actions.send);
    assert_eq!(ready.actions.send_unavailable_reason, None);
    assert_eq!(
        state
            .send_pi_conversation(&request("  "))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    let extension = async {
        let command = next_command(&f).await;
        assert_eq!(command["kind"], "message");
        assert_eq!(command["text"], "fix\nthe bug");
        // pi records the message, then the extension confirms it.
        std::fs::write(
            &f.file,
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-20T00:00:00.000Z","cwd":"/work"}),
                serde_json::json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-11-20T00:00:01.000Z","message":{"role":"user","content":"fix\nthe bug"}}),
            ),
        )
        .unwrap();
        ack(&f, f.hook, &command["id"], "done").await.unwrap();
    };
    let message = request("fix\nthe bug");
    let (delivered, ()) = tokio::join!(state.send_pi_conversation(&message), extension);
    let delivered = delivered.unwrap();
    assert!(delivered.accepted);
    assert_eq!(delivered.native_action_id, "pi-u1");
    // While pi replies, sending waits; the reason says so.
    state
        .pi_hook_event(event(&f, "agent_start", 2, None))
        .await
        .unwrap();
    let busy = row(&f).await.unwrap();
    assert!(!busy.actions.send);
    assert_eq!(
        busy.actions.send_unavailable_reason,
        Some(vibe_protocol::ConversationSendUnavailableReason::SessionBusy)
    );
    assert_eq!(
        state
            .send_pi_conversation(&request("more"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    // The full public path (receipts included) routes pi to the same sender.
    state
        .pi_hook_event(event(&f, "agent_end", 3, Some("stop")))
        .await
        .unwrap();
    let (routed, ()) = tokio::join!(state.send_conversation(request("again")), async {
        let command = next_command(&f).await;
        ack(&f, f.hook, &command["id"], "refused").await.unwrap();
    });
    assert_eq!(routed.unwrap_err().code, ErrorCode::CapabilityUnavailable);
}

#[tokio::test]
async fn automation_sees_pi_idle_once_per_completed_reply_and_never_through_a_missing_route() {
    use vibe_core::automation::Observation;
    let f = fixture().await;
    let state = &f.server.state;
    let digest = vibe_integrations::session_home_digest(&f.home);
    let session = ToolSessionId::parse(format!("pi:{digest}:{ID}")).unwrap();
    assert_eq!(
        state.automation_observation(&session).await,
        Observation::Missing
    );
    state
        .pi_hook_event(event(&f, "session_start", 1, None))
        .await
        .unwrap();
    // Without a control helper nothing could be delivered, so nothing is scheduled.
    assert_eq!(
        state.automation_observation(&session).await,
        Observation::Unknown
    );
    assert_eq!(poll(&f, f.hook).await.unwrap(), serde_json::Value::Null);
    let fresh = state.automation_observation(&session).await;
    assert!(matches!(&fresh, Observation::Idle(key) if key.starts_with("pi-start:")));
    state
        .pi_hook_event(event(&f, "agent_start", 2, None))
        .await
        .unwrap();
    assert_eq!(
        state.automation_observation(&session).await,
        Observation::Busy
    );
    state
        .pi_hook_event(event(&f, "agent_end", 3, Some("stop")))
        .await
        .unwrap();
    let turn = format!("pi-hook:{}:{}:1", f.pi.process_id, f.pi.started_at);
    assert_eq!(
        state.automation_observation(&session).await,
        Observation::Idle(turn)
    );
    // A failed reply is the guard's, not a scheduled message's.
    state
        .pi_hook_event(event(&f, "agent_start", 4, None))
        .await
        .unwrap();
    state
        .pi_hook_event(event(&f, "agent_end", 5, Some("error")))
        .await
        .unwrap();
    assert_eq!(
        state.automation_observation(&session).await,
        Observation::Busy
    );
}

/// ADR0538: pi scheduled messages are offered only while the session is in a built-in terminal.
#[tokio::test]
async fn pi_scheduled_messages_require_a_built_in_terminal() {
    let f = fixture().await;
    let state = &f.server.state;
    let digest = vibe_integrations::session_home_digest(&f.home);
    let session = ToolSessionId::parse(format!("pi:{digest}:{ID}")).unwrap();
    let targets = state.automation_targets(&session).await.unwrap();
    assert_eq!(
        targets.unavailable_reason.as_deref(),
        Some("built_in_terminal_required")
    );
    assert_eq!(targets.builtin, None);
    {
        let database = state.database.lock().unwrap();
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
                working_directory: f.home.to_string_lossy().into_owned(),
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
                tool: Some(ToolKind::Pi),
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
    let targets = state.automation_targets(&session).await.unwrap();
    assert_eq!(targets.unavailable_reason, None);
    assert_eq!(targets.builtin, None);
}

#[tokio::test]
async fn a_saved_model_configuration_becomes_private_launch_arguments_only() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture().await;
    let state = &f.server.state;
    let id = Uuid::new_v4();
    let config = r#"{"api":"openai-completions","baseUrl":"https://gw.example/v1","apiKey":"sk-x","model":"m","models":[{"id":"m"}]}"#;
    let arguments = state.pi_model_config_arguments(id, config).await.unwrap();
    assert_eq!(arguments[0], "-e");
    assert_eq!(
        &arguments[2..],
        ["--provider", "vibe-keeper", "--model", "m"]
    );
    let path = PathBuf::from(&arguments[1]);
    assert!(
        path.starts_with(state.state_root.as_path()),
        "the key stays in Vibe's private state"
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"apiKey\":\"sk-x\"")
    );
    // Nothing is written into the pi agent directory.
    assert!(!f.home.join("models.json").exists() && !f.home.join("extensions").exists());
    assert!(
        state.pi_model_config_arguments(id, "{}").await.is_none(),
        "a model is required"
    );
}

#[tokio::test]
async fn completion_notifications_get_the_reply_of_exactly_the_finished_turn() {
    use vibe_protocol::{
        ConversationTerminalReplyRequest, ConversationTerminalReplyResult as Reply,
        ConversationTerminalStatus, TerminalReplyReason,
    };
    let f = fixture().await;
    let state = &f.server.state;
    let session = running(&f).await;
    std::fs::write(
        &f.file,
        format!(
            "{}\n{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-20T00:00:00.000Z","cwd":"/work"}),
            serde_json::json!({"type":"message","id":"a1","parentId":null,"message":{"role":"user","content":"fix the bug"}}),
            serde_json::json!({"type":"message","id":"a2","parentId":"a1","message":{"role":"assistant","content":[{"type":"text","text":"fixed it"}],"stopReason":"stop"}}),
        ),
    )
    .unwrap();
    state
        .pi_hook_event(event(&f, "agent_end", 3, Some("stop")))
        .await
        .unwrap();
    let turn = format!("pi-hook:{}:{}:1", f.pi.process_id, f.pi.started_at);
    let read = || {
        state.read_terminal_reply(ConversationTerminalReplyRequest {
            session_id: session.clone(),
            terminal_turn_id: turn.clone(),
            terminal_status: ConversationTerminalStatus::Completed,
        })
    };
    // Before the list observed the finished turn there is no receipt to read against.
    assert!(matches!(
        read().await.unwrap(),
        Reply::Rejected {
            reason: TerminalReplyReason::BaselineMissing
        }
    ));
    state.list_conversations().await.unwrap();
    match read().await.unwrap() {
        Reply::Confirmed { message } => assert_eq!(message.text, "fixed it"),
        other => panic!("expected the reply, got {other:?}"),
    }
    // Once the next turn starts, that older notification no longer gets any text.
    state
        .pi_hook_event(event(&f, "agent_start", 4, None))
        .await
        .unwrap();
    assert!(matches!(
        read().await.unwrap(),
        Reply::Rejected {
            reason: TerminalReplyReason::SourceUnavailable
        }
    ));
}

#[tokio::test]
async fn older_history_pages_come_from_the_session_file_fifty_at_a_time() {
    let f = fixture().await;
    let state = &f.server.state;
    let session = running(&f).await;
    let mut text = format!(
        "{}\n",
        serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-20T00:00:00.000Z","cwd":"/work"})
    );
    let mut parent = serde_json::Value::Null;
    for index in 0..120 {
        let id = format!("m{index}");
        let role = if index % 2 == 0 { "user" } else { "assistant" };
        text.push_str(&serde_json::json!({"type":"message","id":id,"parentId":parent,"message":{"role":role,"content":format!("text {index}")}}).to_string());
        text.push('\n');
        parent = serde_json::Value::String(id);
    }
    std::fs::write(&f.file, text).unwrap();
    let recent = state
        .conversation_history_page(session.clone(), None)
        .await
        .unwrap();
    assert_eq!(recent.history.messages.len(), 50);
    assert_eq!(recent.history.messages[0].id, "pi-m70");
    let older = state
        .conversation_history_page(session.clone(), recent.next_cursor.clone())
        .await
        .unwrap();
    assert_eq!(
        older.history.messages.first().map(|m| m.id.as_str()),
        Some("pi-m20")
    );
    assert_eq!(
        older.history.messages.last().map(|m| m.id.as_str()),
        Some("pi-m69")
    );
    let oldest = state
        .conversation_history_page(session.clone(), older.next_cursor.clone())
        .await
        .unwrap();
    assert_eq!(oldest.history.messages.len(), 20);
    assert_eq!(oldest.next_cursor, None);
    assert_eq!(
        state
            .conversation_history_page(session, Some("pi-gone".into()))
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
}

#[tokio::test]
async fn phone_images_are_staged_privately_for_the_extension_and_removed_after_delivery() {
    use base64::Engine as _;
    use std::os::unix::fs::PermissionsExt;
    let f = fixture().await;
    let state = &f.server.state;
    state
        .pi_hook_event(event(&f, "session_start", 1, None))
        .await
        .unwrap();
    let session = row(&f).await.unwrap().session_id;
    assert_eq!(poll(&f, f.hook).await.unwrap(), serde_json::Value::Null);
    let png = [b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".as_slice(), &[0; 17]].concat();
    let url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&png)
    );
    let request = vibe_protocol::ConversationSendRequest {
        session_id: session.clone(),
        operation_id: vibe_protocol::OperationId::new(),
        text: String::new(),
    };
    let extension = async {
        let command = next_command(&f).await;
        assert_eq!(command["kind"], "message");
        assert_eq!(command["text"], "");
        let image = &command["images"][0];
        assert_eq!(image["mime"], "image/png");
        let path = PathBuf::from(image["path"].as_str().unwrap());
        assert!(path.starts_with(state.state_root.as_path()));
        assert_eq!(std::fs::read(&path).unwrap(), png);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        ack(&f, f.hook, &command["id"], "done").await.unwrap();
        path
    };
    let (sent, path) = tokio::join!(
        state.send_pi_input(&request, std::slice::from_ref(&url)),
        extension
    );
    assert!(sent.unwrap().accepted, "an image-only message is allowed");
    for _ in 0..50 {
        if !path.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        !path.exists(),
        "staged images are removed once the extension confirmed"
    );
    // Not an image: rejected before anything is staged or sent.
    assert_eq!(
        state
            .send_pi_input(&request, &["data:image/png;base64,AAAA".into()])
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn rows_name_the_saved_configuration_the_extension_saw_in_the_launch_arguments() {
    let f = fixture().await;
    let state = &f.server.state;
    let saved = state
        .save_model_config(vibe_protocol::ModelConfigSaveRequest {
            config_id: Uuid::new_v4(),
            expected_revision: None,
            name: "gateway".into(),
            mode: vibe_protocol::ModelConfigMode::Simple,
            content: vibe_protocol::ModelConfigPreviewRequest {
                tool: ToolKind::Pi,
                config: String::new(),
                simple: Some(vibe_protocol::SimpleModelConfig {
                    url: "https://gw.example/v1".into(),
                    api_key: "k".into(),
                    model: "m".into(),
                }),
            },
        })
        .await
        .unwrap();
    state
        .pi_hook_event(event(&f, "session_start", 1, None))
        .await
        .unwrap();
    assert_eq!(
        row(&f).await.unwrap().launch_config,
        Some(vibe_protocol::ConversationLaunchConfig::LocalDefault)
    );
    let mut with_config = event(&f, "agent_start", 2, None);
    with_config.model_config = Some(saved.summary.config_id);
    state.pi_hook_event(with_config).await.unwrap();
    assert_eq!(
        row(&f).await.unwrap().launch_config,
        Some(vibe_protocol::ConversationLaunchConfig::Saved {
            config_id: saved.summary.config_id,
            revision: saved.summary.revision,
            name: "gateway".into(),
        })
    );
    // An unknown configuration (e.g. deleted since) falls back to the local default.
    let mut unknown = event(&f, "agent_end", 3, Some("stop"));
    unknown.model_config = Some(Uuid::new_v4());
    state.pi_hook_event(unknown).await.unwrap();
    assert_eq!(
        row(&f).await.unwrap().launch_config,
        Some(vibe_protocol::ConversationLaunchConfig::LocalDefault)
    );
}

#[tokio::test]
async fn sessions_of_another_verified_pi_directory_are_listed_under_their_own_source() {
    let f = fixture().await;
    let state = &f.server.state;
    let other = f.home.parent().unwrap().join("other-agent");
    let dir = other.join("sessions").join("--work--");
    std::fs::create_dir_all(&dir).unwrap();
    let other = other.canonicalize().unwrap();
    let mut start = event(&f, "session_start", 1, None);
    start.session_file = dir.join(format!("2026-11-20T03-22-40-364Z_{ID}.jsonl"));
    state.pi_hook_event(start).await.unwrap();
    let listed = row(&f).await.unwrap();
    let digest = vibe_integrations::session_home_digest(&other);
    assert_eq!(listed.session_id.as_str(), format!("pi:{digest}:{ID}"));
    let sources = state.list_conversations().await.unwrap().sources;
    let pi_sources: Vec<_> = sources
        .iter()
        .filter(|s| s.tool == ToolKind::Pi)
        .map(|s| s.source_id.clone())
        .collect();
    assert!(pi_sources.contains(&format!("pi:{digest}")));
    assert!(pi_sources.contains(&format!(
        "pi:{}",
        vibe_integrations::session_home_digest(&f.home)
    )));
    // Identity, directory target and reads all resolve to the other home.
    assert_eq!(
        state
            .conversation_process(listed.session_id.clone())
            .await
            .unwrap(),
        f.pi
    );
    let target = state
        .active_terminal_target(listed.session_id.clone())
        .await
        .unwrap();
    assert_eq!(target.home, other);
    assert!(
        state
            .read_conversation(vibe_protocol::ConversationReadRequest {
                session_id: listed.session_id
            })
            .await
            .is_ok()
    );
    // A path that is not inside any `<home>/sessions/<dir>/` is still rejected.
    let mut stray = event(&f, "session_start", 2, None);
    stray.session_file = f.home.parent().unwrap().join(format!("x_{ID}.jsonl"));
    assert_eq!(
        state.pi_hook_event(stray).await.unwrap_err().code,
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn control_poll_recovers_missing_pi_session_after_service_restart() {
    let f = fixture().await;
    let state = &f.server.state;
    // Write a session file with cwd header; Service starts with empty pi_sessions (no event yet).
    std::fs::write(
        &f.file,
        format!(
            "{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-25T00:00:00Z","cwd":"/work/recovered"}),
            serde_json::json!({"type":"message","id":"m1","parentId":null,"timestamp":"2026-11-25T00:00:01Z","message":{"role":"user","content":"already running"}}),
        ),
    )
    .unwrap();
    assert!(row(&f).await.is_none());

    // Legacy control helper polling without cwd still recovers the session cleanly.
    assert_eq!(poll(&f, f.hook).await.unwrap(), serde_json::Value::Null);
    let recovered = row(&f).await.expect("session recovered by poll");
    assert_eq!(recovered.status, ConversationRuntimeStatus::Idle);
    assert_eq!(
        recovered.working_directory,
        PathBuf::from("/work/recovered")
    );
    assert_eq!(recovered.preview, "already running");
    assert_eq!(recovered.native_turn_id, None);
    // Bound immediately, so phone sending is ready without waiting for another prompt.
    assert!(recovered.actions.send);

    // Subsequent lifecycle event (seq 1) still advances state because recovered sequence is 0.
    state
        .pi_hook_event(event(&f, "agent_start", 1, None))
        .await
        .unwrap();
    let working = row(&f).await.unwrap();
    assert_eq!(working.status, ConversationRuntimeStatus::InProgress);
    assert!(working.native_turn_id.is_some());
    assert!(working.actions.stop);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn pi_presence_lock_discovers_session_immediately_before_any_event_or_poll() {
    let f = fixture().await;
    let state = &f.server.state;
    std::fs::write(
        &f.file,
        format!(
            "{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-25T00:00:00Z","cwd":"/work/fast-pi"}),
            serde_json::json!({"type":"message","id":"m1","parentId":null,"timestamp":"2026-11-25T00:00:01Z","message":{"role":"user","content":"from presence lock"}}),
        ),
    )
    .unwrap();
    // Spawn a real child holding the presence lock so holder == child && is_descendant(child, pi).
    let lock_path = state.pi_presence_dir().join(format!("{ID}.lock"));
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    let mut holder = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "exec 3>\"$1\"; exec /bin/sleep 30",
            "--",
            lock_path.to_str().unwrap(),
        ])
        .spawn()
        .unwrap();
    let holder_identity = vibe_platform::process_identity(holder.id()).await.unwrap();
    let record = vibe_integrations::PiPresenceRecord {
        session_file: f.file.clone(),
        working_directory: PathBuf::from("/work/fast-pi"),
        pi_process: f.pi,
        hook_process: holder_identity,
        model_config: None,
    };
    // Wait briefly until the child opens the lock file, then write the verified metadata.
    for _ in 0..40 {
        if lock_path.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    std::fs::write(&lock_path, serde_json::to_vec(&record).unwrap()).unwrap();

    let listed = state.list_conversations().await.unwrap();
    let pi_rows: Vec<_> = listed
        .conversations
        .iter()
        .filter(|c| c.tool == ToolKind::Pi)
        .collect();
    assert_eq!(pi_rows.len(), 1);
    assert_eq!(pi_rows[0].working_directory, PathBuf::from("/work/fast-pi"));
    assert_eq!(pi_rows[0].preview, "from presence lock");
    assert_eq!(pi_rows[0].status, ConversationRuntimeStatus::Idle);
    // Control channel not connected yet -> send stays unavailable until poll binds it.
    assert!(!pi_rows[0].actions.send);

    // Once that holder connects via pi.hook.poll, send flips ready immediately.
    assert_eq!(
        poll(&f, holder_identity).await.unwrap(),
        serde_json::Value::Null
    );
    assert!(row(&f).await.unwrap().actions.send);

    holder.kill().unwrap();
    holder.wait().unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn adr0577_compaction_runs_once_blocks_sending_and_ends_with_the_native_record() {
    use vibe_remote::RemoteCompactState as State;
    let f = fixture().await;
    let state = &f.server.state;
    let device = Uuid::new_v4();
    vibe_storage::DeviceRepository::new(&state.database.lock().unwrap())
        .pair(&vibe_storage::NewPairedDevice {
            device_id: device,
            display_name: "compact phone".into(),
            credential_digest: vibe_storage::CredentialDigest::new([45; 32]),
            paired_at_ms: 1,
            expires_at_ms: None,
        })
        .unwrap();
    state
        .pi_hook_event(event(&f, "session_start", 1, None))
        .await
        .unwrap();
    std::fs::write(
        &f.file,
        format!(
            "{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-20T00:00:00.000Z","cwd":"/work"}),
            serde_json::json!({"type":"message","id":"a1","parentId":null,"timestamp":"2026-11-20T00:00:01.000Z","message":{"role":"user","content":"hello"}}),
        ),
    )
    .unwrap();
    let session = row(&f).await.unwrap().session_id;
    let operation = vibe_protocol::OperationId::new;
    // No control helper: refused before anything is queued.
    assert_eq!(
        state
            .compact_conversation(session.clone(), operation(), device)
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    poll(&f, f.hook).await.unwrap();
    // An unknown device never reaches the tool.
    assert_eq!(
        state
            .compact_conversation(session.clone(), operation(), Uuid::new_v4())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthorized
    );
    let answer = async |outcome: &str| {
        let command = next_command(&f).await;
        assert_eq!(command["kind"], "compact");
        assert!(command.get("text").is_none());
        ack(&f, f.hook, &command["id"], outcome).await.unwrap();
    };
    let (refused, ()) = tokio::join!(
        state.compact_conversation(session.clone(), operation(), device),
        answer("refused")
    );
    assert_eq!(refused.unwrap().state, State::Failed);

    let id = operation();
    let (started, ()) = tokio::join!(
        state.compact_conversation(session.clone(), id, device),
        answer("done")
    );
    assert_eq!(started.unwrap().state, State::Running);
    // Repeating the request only reads its progress; another one and sending are refused.
    let replay = state.compact_conversation(session.clone(), id, device);
    assert_eq!(replay.await.unwrap().state, State::Running);
    assert_eq!(
        state
            .compact_conversation(session.clone(), operation(), device)
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    let send = vibe_protocol::ConversationSendRequest {
        session_id: session.clone(),
        operation_id: operation(),
        text: "too early".into(),
    };
    assert_eq!(
        state.send_conversation(send).await.unwrap_err().code,
        ErrorCode::StaleTarget
    );
    assert_eq!(
        state
            .compact_status(&session, id, Uuid::new_v4())
            .unwrap()
            .state,
        State::Unknown
    );
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&f.file)
        .unwrap();
    std::io::Write::write_all(
        &mut file,
        b"{\"type\":\"compaction\",\"id\":\"c1\",\"parentId\":\"a1\",\"summary\":\"PRIVATE\"}\n",
    )
    .unwrap();
    for _ in 0..60 {
        if state.compact_status(&session, id, device).unwrap().state != State::Running {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        state.compact_status(&session, id, device).unwrap().state,
        State::Completed
    );
    assert!(state.refuse_while_compacting(&session).is_ok());
}
