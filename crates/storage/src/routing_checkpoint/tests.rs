use super::*;

#[test]
fn committed_claim_survives_process_exit_without_database_drop() {
    const CHILD: &str = "VK_CHECKPOINT_EXIT_CHILD";
    if let Some(path) = std::env::var_os(CHILD) {
        let operation: Uuid = std::env::var("VK_CHECKPOINT_EXIT_OPERATION")
            .unwrap()
            .parse()
            .unwrap();
        let db = Database::open(std::path::Path::new(&path)).unwrap();
        let repo = RoutingCheckpointRepository::new(&db);
        let saved = repo.get(operation).unwrap().unwrap();
        repo.claim(operation, saved.generation).unwrap();
        // Deliberately skips all Rust/SQLite destructors, after the durable CAS commits.
        std::process::exit(93);
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state.sqlite");
    let original = record();
    RoutingCheckpointRepository::new(&Database::open(&path).unwrap())
        .publish(&original, None)
        .unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "routing_checkpoint::tests::committed_claim_survives_process_exit_without_database_drop"])
        .env(CHILD, &path).env("VK_CHECKPOINT_EXIT_OPERATION", original.home_operation.to_string())
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().unwrap();
    assert_eq!(status.code(), Some(93));
    let db = Database::open(&path).unwrap();
    assert!(
        RoutingCheckpointRepository::new(&db)
            .claim(original.home_operation, original.generation)
            .is_err()
    );
}
fn record() -> RoutingCheckpoint {
    RoutingCheckpoint {
        version: 1,
        home_operation: Uuid::new_v4(),
        generation: Uuid::new_v4(),
        runtime_generation: None,
        phase: RoutingCheckpointPhase::Ready,
        home_digest: [1; 32],
        context_digest: [2; 32],
        catalog_digest: [3; 32],
        threads: vec![RoutingCheckpointThread {
            thread: Uuid::new_v4(),
            route: Uuid::new_v4(),
            config: Uuid::new_v4(),
            revision: 1,
            model: "synthetic".into(),
        }],
    }
}
#[test]
fn claim_survives_database_reopen_and_only_its_owner_can_publish_a_new_stop() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state.sqlite");
    let original = record();
    {
        let db = Database::open(&path).unwrap();
        let repo = RoutingCheckpointRepository::new(&db);
        repo.publish(&original, None).unwrap();
        assert!(repo.publish(&original, None).is_err());
    }
    {
        let db = Database::open(&path).unwrap();
        let repo = RoutingCheckpointRepository::new(&db);
        assert!(repo.claim(original.home_operation, Uuid::new_v4()).is_err());
        repo.claim(original.home_operation, original.generation)
            .unwrap();
    }
    let db = Database::open(&path).unwrap();
    let repo = RoutingCheckpointRepository::new(&db);
    assert!(
        repo.claim(original.home_operation, original.generation)
            .is_err()
    );
    let mut next = original.clone();
    next.generation = Uuid::new_v4();
    assert!(repo.publish(&next, None).is_err());
    assert!(repo.publish(&next, Some(Uuid::new_v4())).is_err());
    repo.publish(&next, Some(original.generation)).unwrap();
    assert!(
        repo.claim(next.home_operation, original.generation)
            .is_err()
    );
    repo.claim(next.home_operation, next.generation).unwrap();
    assert!(!format!("{next:?}").contains("synthetic"));
}
#[test]
fn concurrent_database_owners_cannot_both_claim_the_same_checkpoint() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state.sqlite");
    let original = record();
    RoutingCheckpointRepository::new(&Database::open(&path).unwrap())
        .publish(&original, None)
        .unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let barrier = barrier.clone();
            let path = path.clone();
            let original = original.clone();
            std::thread::spawn(move || {
                let db = Database::open(&path).unwrap();
                barrier.wait();
                RoutingCheckpointRepository::new(&db)
                    .claim(original.home_operation, original.generation)
                    .is_ok()
            })
        })
        .collect();
    assert_eq!(
        threads
            .into_iter()
            .map(|thread| usize::from(thread.join().unwrap()))
            .sum::<usize>(),
        1
    );
}
#[test]
fn malformed_unknown_duplicate_and_oversized_metadata_are_never_recovered() {
    let root = tempfile::tempdir().unwrap();
    let db = Database::open(root.path().join("state.sqlite")).unwrap();
    let repo = RoutingCheckpointRepository::new(&db);
    let original = record();
    repo.publish(&original, None).unwrap();
    for raw in [
        "{".to_owned(),
        "x".repeat(32769),
        serde_json::to_string(&original)
            .unwrap()
            .replacen("\"version\":1", "\"version\":2", 1),
        serde_json::to_string(&original).unwrap().replacen(
            "\"version\":1",
            "\"version\":1,\"unknown\":true",
            1,
        ),
        serde_json::to_string(&original).unwrap().replacen(
            "\"version\":1",
            "\"version\":1,\"version\":1",
            1,
        ),
    ] {
        db.connection()
            .execute(
                "UPDATE settings SET value_json=?1 WHERE key=?2",
                params![raw, key(original.home_operation)],
            )
            .unwrap();
        assert!(repo.get(original.home_operation).is_err());
    }
    let mut invalid = record();
    invalid.threads.push(invalid.threads[0].clone());
    assert!(repo.publish(&invalid, None).is_err());
    invalid = record();
    invalid.threads = vec![invalid.threads[0].clone(); 33];
    assert!(repo.publish(&invalid, None).is_err());
}
#[test]
fn capacity_does_not_evict_consumed_barriers() {
    let root = tempfile::tempdir().unwrap();
    let db = Database::open(root.path().join("state.sqlite")).unwrap();
    let repo = RoutingCheckpointRepository::new(&db);
    let original = record();
    repo.publish(&original, None).unwrap();
    repo.claim(original.home_operation, original.generation)
        .unwrap();
    db.connection().execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<1023) INSERT INTO settings(key,value_json,revision,updated_at_ms) SELECT 'model_routing.stopped_v1.capacity-' || x,'{}',0,0 FROM n",[]).unwrap();
    assert!(repo.publish(&record(), None).is_err());
    assert!(
        repo.get(original.home_operation).unwrap().unwrap().phase
            == RoutingCheckpointPhase::Claimed
    );
}

#[test]
fn storage_write_failure_never_grants_a_claim_or_resets_a_consumed_barrier() {
    let root = tempfile::tempdir().unwrap();
    let db = Database::open(root.path().join("state.sqlite")).unwrap();
    let repo = RoutingCheckpointRepository::new(&db);
    let original = record();
    repo.publish(&original, None).unwrap();
    db.connection()
        .execute_batch("PRAGMA query_only=ON")
        .unwrap();
    assert!(
        repo.claim(original.home_operation, original.generation)
            .is_err()
    );
    assert!(
        repo.get(original.home_operation).unwrap().unwrap().phase == RoutingCheckpointPhase::Ready
    );
    db.connection()
        .execute_batch("PRAGMA query_only=OFF")
        .unwrap();
    repo.claim(original.home_operation, original.generation)
        .unwrap();
    let mut next = original.clone();
    next.generation = Uuid::new_v4();
    db.connection()
        .execute_batch("PRAGMA query_only=ON")
        .unwrap();
    assert!(repo.publish(&next, Some(original.generation)).is_err());
    let saved = repo.get(original.home_operation).unwrap().unwrap();
    assert!(saved.phase == RoutingCheckpointPhase::Claimed);
    assert_eq!(saved.generation, original.generation);
}

#[test]
fn saved_configuration_initial_revision_zero_survives_checkpoint_claim() {
    let database = Database::open_in_memory().unwrap();
    let repo = RoutingCheckpointRepository::new(&database);
    let mut value = record();
    value.threads[0].revision = 0;
    repo.publish(&value, None).unwrap();
    let claimed = repo.claim(value.home_operation, value.generation).unwrap();
    assert_eq!(claimed.threads[0].revision, 0);
}
