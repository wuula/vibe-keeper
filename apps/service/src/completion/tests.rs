use super::*;
use std::time::{Duration, Instant};
use vibe_protocol::{ConversationRuntimeStatus, ConversationSummary};

fn batch(status: ConversationRuntimeStatus, turn: &str) -> ConversationListResult {
    let row: ConversationSummary = serde_json::from_value(serde_json::json!({
        "session_id":"codex:012345abcdef:00000000-0000-4000-8000-000000000001",
        "tool":"codex", "working_directory":"/fixture", "preview":"private text must not persist",
        "status":status, "native_turn_id":turn,
        "actions":{"send":false,"stop":false,"fork":false,"guard":false}
    }))
    .unwrap();
    ConversationListResult {
        hidden_session_ids: vec![],
        sources: vec![vibe_protocol::ConversationSourceStatus {
            source_id: "codex:012345abcdef".into(),
            tool: vibe_protocol::ToolKind::Codex,
            available: true,
            error_code: None,
        }],
        conversations: vec![row],
    }
}

fn project(
    runtime: &mut CompletionRuntime,
    database: &Database,
    status: ConversationRuntimeStatus,
    turn: &str,
) -> bool {
    let mut result = batch(status, turn);
    runtime.observe(database, &mut result, Instant::now());
    result.conversations[0].completion_pending
}

#[test]
fn reopen_restores_only_verified_same_turn_and_keeps_clearing_durable() {
    use ConversationRuntimeStatus::{Completed, InProgress, Unknown};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite3");
    {
        let database = Database::open(&path).unwrap();
        let mut runtime = CompletionRuntime::load(&database);
        assert!(!project(&mut runtime, &database, Completed, "baseline"));
        assert!(!project(&mut runtime, &database, InProgress, "a"));
        assert!(project(&mut runtime, &database, Completed, "a"));
        let saved = CompletionRepository::new(&database)
            .load()
            .unwrap()
            .unwrap();
        assert!(!saved.contains("private text"));
        assert!(!saved.contains("/fixture"));
    }
    let database = Database::open(&path).unwrap();
    let mut runtime = CompletionRuntime::load(&database);
    assert!(!project(&mut runtime, &database, Unknown, "a"));
    assert!(project(&mut runtime, &database, Completed, "a"));
    let inspection = rusqlite::Connection::open(&path).unwrap();
    let revision = || {
        inspection
            .query_row(
                "SELECT revision FROM settings WHERE key='attention.completion.v1'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let before = revision();
    assert!(project(&mut runtime, &database, Completed, "a"));
    assert_eq!(revision(), before, "unchanged polling must not write");
    assert!(!project(&mut runtime, &database, InProgress, "b"));
    let mut restarted = CompletionRuntime::load(&database);
    assert!(!project(&mut restarted, &database, Completed, "a"));
    assert!(!project(&mut restarted, &database, Completed, "b"));
    assert!(project(&mut restarted, &database, Completed, "c"));
}

#[test]
fn storage_write_failure_hides_dots_without_losing_in_memory_activity_barriers() {
    use ConversationRuntimeStatus::{Completed, InProgress};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite3");
    let database = Database::open(&path).unwrap();
    let inspection = rusqlite::Connection::open(path).unwrap();
    let mut runtime = CompletionRuntime::load(&database);
    project(&mut runtime, &database, InProgress, "a");
    assert!(project(&mut runtime, &database, Completed, "a"));
    inspection.execute_batch("CREATE TRIGGER fail_completion BEFORE UPDATE ON settings
        WHEN NEW.key='attention.completion.v1' BEGIN SELECT RAISE(FAIL,'isolated write failure'); END;").unwrap();
    assert!(!project(&mut runtime, &database, InProgress, "a"));
    assert!(!project(&mut runtime, &database, Completed, "a"));
    inspection
        .execute_batch("DROP TRIGGER fail_completion;")
        .unwrap();
    assert!(!project(&mut runtime, &database, Completed, "a"));
    assert!(!project(
        &mut CompletionRuntime::load(&database),
        &database,
        Completed,
        "a"
    ));
    assert!(project(&mut runtime, &database, Completed, "b"));
}

#[test]
fn source_loss_hides_and_unknown_version_baselines_without_breaking_lists() {
    use ConversationRuntimeStatus::{Completed, InProgress};
    let database = Database::open_in_memory().unwrap();
    let mut runtime = CompletionRuntime::load(&database);
    project(&mut runtime, &database, InProgress, "a");
    assert!(project(&mut runtime, &database, Completed, "a"));
    let mut unavailable = batch(Completed, "a");
    unavailable.sources[0].available = false;
    runtime.observe(&database, &mut unavailable, Instant::now());
    assert!(!unavailable.conversations[0].completion_pending);
    assert!(project(&mut runtime, &database, Completed, "a"));
    CompletionRepository::new(&database)
        .save(r#"{"version":999}"#)
        .unwrap();
    let mut runtime = CompletionRuntime::load(&database);
    assert!(!project(&mut runtime, &database, Completed, "a"));
}

#[test]
fn explicit_clear_is_atomic_durable_and_does_not_revive_old_turn() {
    use ConversationRuntimeStatus::{Completed, InProgress};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite3");
    let database = Database::open(&path).unwrap();
    let inspection = rusqlite::Connection::open(&path).unwrap();
    let mut runtime = CompletionRuntime::load(&database);
    project(&mut runtime, &database, InProgress, "a");
    assert!(project(&mut runtime, &database, Completed, "a"));
    let targets = vec![(
        batch(Completed, "a").conversations[0]
            .session_id
            .to_string(),
        "a".into(),
    )];
    inspection
        .execute_batch(
            "CREATE TRIGGER fail_clear BEFORE UPDATE ON settings
        WHEN NEW.key='attention.completion.v1' BEGIN SELECT RAISE(FAIL,'isolated failure'); END;",
        )
        .unwrap();
    assert!(runtime.clear_observed(&database, &targets).is_err());
    assert!(project(&mut runtime, &database, Completed, "a"));
    inspection
        .execute_batch("DROP TRIGGER fail_clear;")
        .unwrap();
    assert_eq!(runtime.clear_observed(&database, &targets).unwrap(), 1);
    assert!(!project(&mut runtime, &database, Completed, "a"));
    let mut reopened = CompletionRuntime::load(&Database::open(&path).unwrap());
    assert!(!project(&mut reopened, &database, Completed, "a"));
    project(&mut runtime, &database, InProgress, "b");
    assert!(project(&mut runtime, &database, Completed, "b"));
    assert_eq!(runtime.clear_observed(&database, &targets).unwrap(), 0);
    assert!(project(&mut runtime, &database, Completed, "b"));
}

#[test]
fn acknowledged_sessions_missing_from_an_available_source_are_forgotten_after_a_wait() {
    use ConversationRuntimeStatus::{Completed, InProgress};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite3");
    let database = Database::open(&path).unwrap();
    let mut runtime = CompletionRuntime::load(&database);
    let start = Instant::now();
    let poll = |runtime: &mut CompletionRuntime, result: &mut ConversationListResult, at| {
        runtime.observe(&database, result, start + at);
    };
    let session = batch(Completed, "a").conversations[0]
        .session_id
        .to_string();
    let mut listed = batch(InProgress, "a");
    poll(&mut runtime, &mut listed, Duration::ZERO);
    let mut listed = batch(Completed, "a");
    poll(&mut runtime, &mut listed, Duration::ZERO);
    assert!(listed.conversations[0].completion_pending);
    let mut missing = batch(Completed, "a");
    missing.conversations.clear();
    let mut down = missing.clone();
    down.sources[0].available = false;

    // An unread dot survives any absence.
    poll(&mut runtime, &mut missing.clone(), Duration::ZERO);
    poll(&mut runtime, &mut missing.clone(), FORGET_AFTER * 2);
    assert!(runtime.tracker.known_sessions().any(|id| id == session));
    runtime
        .clear_observed(&database, &[(session.clone(), "a".into())])
        .unwrap();

    // Unavailable sources and short gaps never forget; the wait restarts after a gap.
    poll(&mut runtime, &mut down.clone(), FORGET_AFTER * 3);
    poll(&mut runtime, &mut missing.clone(), FORGET_AFTER * 4);
    poll(&mut runtime, &mut down.clone(), FORGET_AFTER * 5);
    poll(&mut runtime, &mut missing.clone(), FORGET_AFTER * 5);
    poll(
        &mut runtime,
        &mut missing.clone(),
        FORGET_AFTER * 6 - Duration::from_secs(1),
    );
    assert!(runtime.tracker.known_sessions().any(|id| id == session));
    let saved = runtime.saved;
    poll(&mut runtime, &mut missing.clone(), FORGET_AFTER * 6);
    assert_eq!(runtime.tracker.known_sessions().count(), 0);
    assert_ne!(runtime.saved, saved, "the smaller checkpoint is persisted");
    let stored = CompletionRepository::new(&database)
        .load()
        .unwrap()
        .unwrap();
    assert!(!stored.contains(&session));

    // Returning completed is a baseline; the next real turn notifies again.
    let mut back = batch(Completed, "a");
    poll(&mut runtime, &mut back, FORGET_AFTER * 7);
    assert!(!back.conversations[0].completion_pending);
    poll(&mut runtime, &mut batch(InProgress, "b"), FORGET_AFTER * 7);
    let mut done = batch(Completed, "b");
    poll(&mut runtime, &mut done, FORGET_AFTER * 7);
    assert!(done.conversations[0].completion_pending);
}

#[test]
fn unchanged_polls_neither_serialize_nor_write() {
    use ConversationRuntimeStatus::Completed;
    let database = Database::open_in_memory().unwrap();
    let mut runtime = CompletionRuntime::load(&database);
    project(&mut runtime, &database, Completed, "a");
    let revision = runtime.tracker.revision();
    assert_eq!(runtime.saved, Some(revision));
    for _ in 0..3 {
        project(&mut runtime, &database, Completed, "a");
    }
    assert_eq!(runtime.tracker.revision(), revision);
}
