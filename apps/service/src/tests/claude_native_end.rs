//! ADR0426: without Hook evidence, Claude's registry `waitingFor` and transcript end markers.
use super::claude_stop::{finish_native, native_fixture, write_registry};
use super::*;

fn append(f: &Fixture, records: &[Value]) {
    use std::io::Write;
    let path = f
        .event
        .home
        .join("projects/test")
        .join(format!("{}.jsonl", f.event.session_id));
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in records {
        let mut record = record.clone();
        record["sessionId"] = json!(f.event.session_id);
        record["cwd"] = json!(f.event.working_directory);
        record["timestamp"] = json!("2026-11-26T00:00:00Z");
        writeln!(file, "{record}").unwrap();
    }
}

fn prompt(id: &str) -> Value {
    json!({"type":"user","uuid":id,"message":{"content":"probe"}})
}

fn completed(reply: &str, end: &str) -> [Value; 2] {
    [
        json!({"type":"assistant","uuid":reply,"message":{"stop_reason":"end_turn",
            "content":[{"type":"text","text":"done"}]}}),
        json!({"type":"system","subtype":"turn_duration","uuid":end,"durationMs":5,"messageCount":2}),
    ]
}

fn set(path: &Path, registry: &mut Value, status: &str, waiting: Option<&str>, at: u64) {
    registry["status"] = json!(status);
    registry["waitingFor"] = waiting.map_or(Value::Null, |reason| json!(reason));
    registry["statusUpdatedAt"] = json!(at);
    write_registry(path, registry);
}

#[tokio::test]
async fn unintegrated_claude_replies_through_approval_and_completes_from_its_transcript() {
    let (f, _, path, mut registry, _short) = native_fixture().await;
    f.server.state.claude_hooks.lock().await.clear(); // No Hook evidence for this live process.
    let now = || unix_time_millis().unwrap();
    let mut tracker = AttentionTracker::default();

    set(
        &path,
        &mut registry,
        "waiting",
        Some("permission prompt"),
        now(),
    );
    let waiting = f.summary().await;
    assert_eq!(waiting.status, ConversationRuntimeStatus::InProgress);
    assert!(waiting.native_turn_id.is_none());
    assert!(
        !waiting.actions.stop,
        "a stop needs a verified running turn"
    );
    assert!(f.observe(&mut tracker).await.is_empty());

    set(
        &path,
        &mut registry,
        "waiting",
        Some("dialog open"),
        now() - 5_000,
    );
    assert_eq!(f.summary().await.status, ConversationRuntimeStatus::Unknown);
    set(
        &path,
        &mut registry,
        "waiting",
        Some("permission prompt"),
        now(),
    );
    f.observe(&mut tracker).await;

    // The registry turns idle just before Claude writes the end marker: still replying.
    set(&path, &mut registry, "idle", None, now());
    assert_eq!(
        f.summary().await.status,
        ConversationRuntimeStatus::InProgress
    );
    append(&f, &completed("a1", "d1"));
    let done = f.summary().await;
    assert_eq!(done.status, ConversationRuntimeStatus::Completed);
    assert_eq!(done.native_turn_id.as_deref(), Some("claude-transcript:d1"));
    let events = f.observe(&mut tracker).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, AttentionKind::Completed);
    assert!(f.observe(&mut tracker).await.is_empty(), "one completion");
    set(&path, &mut registry, "waiting", Some("dialog open"), now());
    assert_eq!(
        f.summary().await.status,
        ConversationRuntimeStatus::Completed,
        "opening /config after the reply keeps it finished"
    );

    // Escape before any output writes nothing: briefly replying, then unknown (no label).
    append(&f, &[prompt("p2")]);
    set(&path, &mut registry, "idle", None, now() - 5_000);
    let escaped = f.summary().await;
    assert_eq!(escaped.status, ConversationRuntimeStatus::Unknown);
    assert!(escaped.native_turn_id.is_none());

    append(
        &f,
        &[json!({"type":"user","uuid":"i3",
        "message":{"content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}})],
    );
    assert_eq!(f.summary().await.status, ConversationRuntimeStatus::Idle);

    append(
        &f,
        &[
            prompt("p4"),
            json!({"type":"assistant","uuid":"e4","isApiErrorMessage":true,
        "error":"rate_limit","message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error"}]}}),
        ],
    );
    let failed = f.summary().await;
    assert_eq!(failed.status, ConversationRuntimeStatus::Failed);
    assert_eq!(
        failed.native_turn_id.as_deref(),
        Some("claude-transcript:e4")
    );
    assert_eq!(
        tracker.events().len(),
        1,
        "only the observed completion was recorded"
    );

    finish_native(f).await;
}

#[tokio::test]
async fn hook_evidence_wins_and_an_exited_claude_is_never_completed_from_its_transcript() {
    let (mut f, _, path, mut registry, _short) = native_fixture().await;
    append(&f, &completed("a1", "d1"));
    set(
        &path,
        &mut registry,
        "idle",
        None,
        unix_time_millis().unwrap() - 5_000,
    );
    assert_eq!(
        f.summary().await.status,
        ConversationRuntimeStatus::InProgress,
        "the live Hook turn is authoritative"
    );
    f.server.state.claude_hooks.lock().await.clear();
    assert_eq!(
        f.summary().await.status,
        ConversationRuntimeStatus::Completed
    );
    vibe_platform::terminate_process(f.event.hook_process)
        .await
        .ok();
    f.process.kill().await.unwrap();
    f.process.wait().await.unwrap();
    let gone = f.summary().await;
    assert_ne!(gone.status, ConversationRuntimeStatus::Completed);
    assert!(gone.native_turn_id.is_none());
}
