use super::*;
use vibe_protocol::HostCodexObservation;

fn fixture(home: &std::path::Path) -> WorkspaceTerminalRecord {
    WorkspaceTerminalRecord {
        integration: TerminalIntegration::CodexPostPromptV1 {
            runtime_generation: uuid::Uuid::new_v4(),
            capabilities: PostPromptCapabilities::default(),
            recent: None,
            origins: vec![],
        },
        terminal_id: TerminalId::new(),
        host_generation: HostGeneration::new(),
        tool: Some(ToolKind::Codex),
        tool_home: Some((ToolKind::Codex, home.canonicalize().unwrap())),
        context_session_id: None,
        child_process_id: None,
        child_process_started_at: None,
        linked_session_id: None,
        shell_first: true,
        active_session_id: None,
        associated_session_ids: vec![],
    }
}

fn batch(
    key: Key,
    native: uuid::Uuid,
    event: CodexHookEvent,
    sequence: u64,
) -> HostCodexObservationBatch {
    HostCodexObservationBatch {
        runtime_generation: key.2,
        initial_tool_live: true,
        observations: vec![HostCodexObservation {
            runtime_generation: key.2,
            native_session_id: native,
            native_turn_id: Some("native-turn".into()),
            event,
            sequence,
        }],
    }
}

fn parts(
    record: &WorkspaceTerminalRecord,
) -> (
    &PostPromptCapabilities,
    &Option<RecentSessionObservation>,
    &Vec<SessionOrigin>,
) {
    let TerminalIntegration::CodexPostPromptV1 {
        capabilities,
        recent,
        origins,
        ..
    } = &record.integration
    else {
        panic!("lost route")
    };
    (capabilities, recent, origins)
}

#[tokio::test]
async fn prompt_order_stop_history_and_tool_exit_never_create_current_authority() {
    let root = tempfile::tempdir().unwrap();
    let record = fixture(root.path());
    let key = key(&record).unwrap();
    let runtime = Arc::new(ObservationRuntime::default());
    runtime.snapshots.lock().unwrap().insert(
        key,
        Snapshot {
            record: record.clone(),
            prompt_watermark: 10,
            last_verified: None,
        },
    );
    let first = uuid::Uuid::new_v4();
    let second = uuid::Uuid::new_v4();
    assert!(
        !runtime
            .publish_batch(
                key,
                batch(key, first, CodexHookEvent::UserPromptSubmit, 9),
                1
            )
            .unwrap()
    );
    assert!(
        runtime
            .publish_batch(
                key,
                batch(key, first, CodexHookEvent::UserPromptSubmit, 11),
                2
            )
            .unwrap()
    );
    assert!(
        !runtime
            .publish_batch(key, batch(key, second, CodexHookEvent::Stop, 50), 3)
            .unwrap()
    );
    assert!(
        !runtime
            .publish_batch(key, batch(key, second, CodexHookEvent::SessionStart, 51), 4)
            .unwrap()
    );
    // Loaded origins may arrive independently and never select the new session.
    assert!(runtime.publish_origins(key, &[second]).unwrap());
    let observed = runtime.overlay(record.clone());
    assert_eq!(
        parts(&observed).1.as_ref().unwrap().session_id,
        session(root.path(), first).unwrap()
    );
    assert_eq!(
        parts(&observed).2[0].session_id,
        session(root.path(), second).unwrap()
    );
    assert!(observed.active_session_id.is_none());
    assert!(observed.linked_session_id.is_none());
    assert!(observed.authenticated_session_ids().is_empty());
    // T107 reports native UUID support; owner/context still authorize each individual action.
    assert!(parts(&observed).0.uuid_actions);
    assert!(
        runtime
            .publish_batch(
                key,
                batch(key, second, CodexHookEvent::UserPromptSubmit, 12),
                5
            )
            .unwrap()
    );
    let mut old = batch(key, first, CodexHookEvent::UserPromptSubmit, 100);
    old.runtime_generation = uuid::Uuid::new_v4();
    assert!(runtime.publish_batch(key, old, 6).is_err());
    let mut exited = batch(key, first, CodexHookEvent::UserPromptSubmit, 101);
    exited.initial_tool_live = false;
    runtime.publish_batch(key, exited, 7).unwrap();
    let history = runtime.overlay(record);
    assert!(parts(&history).1.is_none());
    assert!(!parts(&history).0.recent_observation);
    assert_eq!(parts(&history).2.len(), 1);
    runtime.unavailable(key);
    assert!(parts(&runtime.overlay(history)).0.origin_history);
}

#[tokio::test]
#[cfg(target_os = "macos")]
async fn restart_restores_only_history_and_rejects_queued_events_from_before_restart() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("observations.sqlite3");
    let record = fixture(root.path());
    let runtime = Arc::new(ObservationRuntime::default());
    let key = runtime.restore(path.clone(), record.clone()).await.unwrap();
    let sequence = vibe_platform::owned_codex_observation_sequence().unwrap();
    let native = uuid::Uuid::new_v4();
    runtime
        .publish_batch(
            key,
            batch(key, native, CodexHookEvent::UserPromptSubmit, sequence),
            1,
        )
        .unwrap();
    runtime.publish_origins(key, &[native]).unwrap();
    runtime.persist(path.clone(), key).await.unwrap();
    drop(runtime);
    let recovered = Arc::new(ObservationRuntime::default());
    recovered.restore(path, record.clone()).await.unwrap();
    assert!(
        !recovered
            .publish_batch(
                key,
                batch(key, native, CodexHookEvent::UserPromptSubmit, sequence),
                2
            )
            .unwrap()
    );
    let history = recovered.overlay(record.clone());
    assert!(parts(&history).1.is_none());
    assert_eq!(parts(&history).2.len(), 1);
    let fresh = vibe_platform::owned_codex_observation_sequence().unwrap();
    assert!(
        recovered
            .publish_batch(
                key,
                batch(key, native, CodexHookEvent::UserPromptSubmit, fresh),
                3
            )
            .unwrap()
    );
    assert!(parts(&recovered.overlay(record)).1.is_some());
}

#[tokio::test]
#[cfg(target_os = "macos")]
async fn a_stalled_projection_writer_leaves_memory_and_primary_input_metadata_available() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("observations.sqlite3");
    let record = fixture(root.path());
    let runtime = Arc::new(ObservationRuntime::default());
    let key = runtime.restore(path.clone(), record.clone()).await.unwrap();
    let primary = vibe_storage::Database::open(root.path().join("primary.sqlite3")).unwrap();
    let separate_writer = Arc::clone(&runtime.store);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let stalled = tokio::task::spawn_blocking(move || {
        let _disk = separate_writer.lock().unwrap();
        started_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    });
    started_rx.await.unwrap();
    let persist_runtime = Arc::clone(&runtime);
    let pending = tokio::spawn(async move { persist_runtime.persist(path, key).await });
    let native = uuid::Uuid::new_v4();
    let now = vibe_platform::owned_codex_observation_sequence().unwrap();
    runtime
        .publish_batch(
            key,
            batch(key, native, CodexHookEvent::UserPromptSubmit, now),
            1,
        )
        .unwrap();
    // Real primary SQLite writes and synchronous UI reads complete while the separate writer is held.
    WorkspaceRepository::new(&primary).save(&record).unwrap();
    assert_eq!(
        parts(&runtime.overlay(record.clone()))
            .1
            .as_ref()
            .unwrap()
            .session_id,
        session(root.path(), native).unwrap()
    );
    assert!(!pending.is_finished());
    release_tx.send(()).unwrap();
    stalled.await.unwrap();
    pending.await.unwrap().unwrap();
    let stored = PostPromptProjectionStore::open(&root.path().join("observations.sqlite3"))
        .unwrap()
        .load(&record)
        .unwrap()
        .unwrap();
    assert_eq!(stored, runtime.overlay(record).integration);
}

#[tokio::test]
async fn missing_or_stale_runtime_projection_never_reuses_primary_recent_or_capabilities() {
    let root = tempfile::tempdir().unwrap();
    let mut record = fixture(root.path());
    let key = key(&record).unwrap();
    let native = uuid::Uuid::new_v4();
    let TerminalIntegration::CodexPostPromptV1 {
        recent,
        capabilities,
        ..
    } = &mut record.integration
    else {
        unreachable!()
    };
    *recent = Some(RecentSessionObservation {
        session_id: session(root.path(), native).unwrap(),
        runtime_generation: key.2,
        sequence: 1,
        observed_at_ms: 1,
    });
    capabilities.recent_observation = true;
    capabilities.uuid_actions = true;
    let runtime = ObservationRuntime::default();
    let result = runtime.overlay(record.clone());
    assert!(parts(&result).1.is_none());
    assert_eq!(*parts(&result).0, PostPromptCapabilities::default());
    let mut other = record.clone();
    if let TerminalIntegration::CodexPostPromptV1 {
        runtime_generation, ..
    } = &mut other.integration
    {
        *runtime_generation = uuid::Uuid::new_v4();
    }
    runtime.snapshots.lock().unwrap().insert(
        key,
        Snapshot {
            record,
            prompt_watermark: 1,
            last_verified: Some(Instant::now()),
        },
    );
    assert!(parts(&runtime.overlay(other)).1.is_none());
}
