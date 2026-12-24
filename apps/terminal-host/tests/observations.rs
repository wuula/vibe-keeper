//! Executes the shipped compiled sender with real pipes, native ancestry and local datagrams.
#![cfg(target_os = "macos")]
use std::{process::Stdio, time::Duration};
use tokio::io::AsyncWriteExt as _;
use vibe_platform::{OwnedCodexObserver, native_process_snapshot};
use vibe_protocol::{CodexHookEvent, HostCodexRuntimeIdentity};

#[tokio::test]
async fn compiled_sender_delivers_only_metadata_then_silently_succeeds_offline() {
    let observer = OwnedCodexObserver::stage(uuid::Uuid::new_v4()).unwrap();
    let native = native_process_snapshot(std::process::id())
        .unwrap()
        .identity;
    let runtime = HostCodexRuntimeIdentity {
        runtime_generation: uuid::Uuid::new_v4(),
        process_id: native.process_id,
        started_at: native.started_at_us,
        endpoint: "private-fixture".into(),
        endpoint_identity: None,
    };
    // A context from another generation must fail registration.
    assert!(observer.register(&runtime).is_err());
    observer.cleanup_confirmed().unwrap();
    let observer = OwnedCodexObserver::stage(runtime.runtime_generation).unwrap();
    observer.register(&runtime).unwrap();
    let payload = serde_json::json!({"session_id":uuid::Uuid::new_v4(), "hook_event_name":"UserPromptSubmit",
        "turn_id":"native-fixture-turn", "prompt":"PRIVATE_BODY_MUST_NOT_LEAVE_SENDER"});
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_vibe-terminal-host"));
    command
        .args([vibe_platform::CODEX_OBSERVE_ARGUMENT])
        .arg(observer.context_path())
        .arg("UserPromptSubmit")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    input
        .write_all(&serde_json::to_vec(&payload).unwrap())
        .await
        .unwrap();
    input.shutdown().await.unwrap();
    drop(input);
    let output = tokio::time::timeout(Duration::from_secs(2), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    tokio::time::timeout(Duration::from_secs(1), observer.receive_one())
        .await
        .unwrap();
    let events = observer.drain();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event, CodexHookEvent::UserPromptSubmit);
    assert_eq!(
        events[0].native_session_id.to_string(),
        payload["session_id"].as_str().unwrap()
    );
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("PRIVATE_BODY")
    );
    observer.cleanup_confirmed().unwrap();
    let output = command.output().await.unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}

#[tokio::test]
async fn compiled_sender_never_waits_for_an_unclosed_input_pipe() {
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_vibe-terminal-host"))
        .args([
            vibe_platform::CODEX_OBSERVE_ARGUMENT,
            "/private/tmp/not-an-owned-context",
            "UserPromptSubmit",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut held_input = child.stdin.take().unwrap();
    held_input.write_all(b"{\"session_id\":").await.unwrap();
    // The parent deliberately keeps the writer open. An unbounded read would deadlock here.
    let output = tokio::time::timeout(Duration::from_secs(1), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    drop(held_input);
}

#[tokio::test]
async fn compiled_sender_rejects_oversize_payload_and_foreign_ancestry_without_output() {
    let process = std::process::Command::new("/bin/sleep")
        .arg("10")
        .spawn()
        .unwrap();
    let mut process = process;
    let identity = native_process_snapshot(process.id()).unwrap().identity;
    // The sender is our child, not a descendant of this live sibling engine.
    // Build a valid context first, then verify a valid payload cannot use that capability.
    let generation = uuid::Uuid::new_v4();
    let observer = OwnedCodexObserver::stage(generation).unwrap();
    observer
        .register(&HostCodexRuntimeIdentity {
            runtime_generation: generation,
            process_id: identity.process_id,
            started_at: identity.started_at_us,
            endpoint: "test-only".into(),
            endpoint_identity: None,
        })
        .unwrap();
    for bytes in [
        serde_json::to_vec(&serde_json::json!({"session_id":uuid::Uuid::new_v4(),
        "hook_event_name":"UserPromptSubmit", "turn_id":"native"}))
        .unwrap(),
        vec![b'x'; 70 * 1024],
    ] {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_vibe-terminal-host"))
            .arg(vibe_platform::CODEX_OBSERVE_ARGUMENT)
            .arg(observer.context_path())
            .arg("UserPromptSubmit")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let _ = input.write_all(&bytes).await;
        drop(input);
        let output = tokio::time::timeout(Duration::from_secs(1), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(output.status.success() && output.stdout.is_empty() && output.stderr.is_empty());
        assert!(
            tokio::time::timeout(Duration::from_millis(10), observer.receive_one())
                .await
                .is_err()
        );
    }
    process.kill().unwrap();
    process.wait().unwrap();
    observer.cleanup_confirmed().unwrap();
}

#[tokio::test]
#[ignore = "explicit compiled sender latency sample; set VIBE_OBSERVATION_SENDER_BINARY to release binary"]
async fn compiled_sender_first_warm_and_full_kernel_queue_latency() {
    let generation = uuid::Uuid::new_v4();
    let observer = OwnedCodexObserver::stage(generation).unwrap();
    let identity = native_process_snapshot(std::process::id())
        .unwrap()
        .identity;
    observer
        .register(&HostCodexRuntimeIdentity {
            runtime_generation: generation,
            process_id: identity.process_id,
            started_at: identity.started_at_us,
            endpoint: "test-only".into(),
            endpoint_identity: None,
        })
        .unwrap();
    let binary =
        std::env::var_os("VIBE_OBSERVATION_SENDER_BINARY").expect("selected compiled sender");
    let bytes = serde_json::to_vec(&serde_json::json!({"session_id":uuid::Uuid::new_v4(),
        "hook_event_name":"UserPromptSubmit", "turn_id":"native", "prompt":"synthetic"}))
    .unwrap();
    for mode in ["healthy", "full", "offline"] {
        if mode == "full" {
            let socket = std::os::unix::net::UnixDatagram::unbound().unwrap();
            socket.set_nonblocking(true).unwrap();
            let endpoint = observer
                .context_path()
                .parent()
                .unwrap()
                .join("events.sock");
            let mut full = false;
            for _ in 0..10_000 {
                if socket.send_to(&[b'x'; 4096], &endpoint).is_err() {
                    full = true;
                    break;
                }
            }
            assert!(full, "fixture must actually fill the kernel receive queue");
        }
        if mode == "offline" {
            observer.cleanup_confirmed().unwrap();
        }
        let mut durations = Vec::new();
        for _ in 0..101 {
            let start = std::time::Instant::now();
            let mut child = tokio::process::Command::new(&binary)
                .arg(vibe_platform::CODEX_OBSERVE_ARGUMENT)
                .arg(observer.context_path())
                .arg("UserPromptSubmit")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut input = child.stdin.take().unwrap();
            input.write_all(&bytes).await.unwrap();
            drop(input);
            let output = tokio::time::timeout(Duration::from_secs(1), child.wait_with_output())
                .await
                .unwrap()
                .unwrap();
            durations.push(start.elapsed().as_secs_f64() * 1000.0);
            assert!(
                output.status.success() && output.stdout.is_empty() && output.stderr.is_empty()
            );
            if mode == "healthy" {
                tokio::time::timeout(Duration::from_secs(1), observer.receive_one())
                    .await
                    .unwrap();
                let _ = observer.drain();
            }
        }
        let first = durations.remove(0);
        durations.sort_by(f64::total_cmp);
        eprintln!(
            "sender process total {mode}: first={first:.3}ms n=100 p50={:.3} p95={:.3} p99={:.3} max={:.3}",
            durations[49], durations[94], durations[98], durations[99]
        );
    }
}
