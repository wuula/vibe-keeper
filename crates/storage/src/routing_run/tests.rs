use super::*;

fn database() -> (tempfile::TempDir, Database) {
    let root = tempfile::tempdir().unwrap();
    let db = Database::open(root.path().join("state.sqlite")).unwrap();
    (root, db)
}
fn completed(pending: &RoutingRun) -> RoutingRunTurn {
    let mut turn = pending.turn.clone().unwrap();
    turn.native_turn = Some(Uuid::new_v4());
    turn.outcome = Some(RoutingRunOutcome::Completed);
    let writer = RoutingRunWriter {
        route: Uuid::new_v4(),
        config: Uuid::new_v4(),
        revision: 1,
        model: "synthetic".into(),
    };
    turn.writer = Some(writer.clone());
    turn.attempts.push(writer);
    turn.completed_responses = 2;
    turn
}

#[test]
fn exact_runtime_and_intent_cas_prevent_stale_completion_and_relaunch() {
    let (_root, db) = database();
    let repo = RoutingRunRepository::new(&db);
    let home = Uuid::new_v4();
    let launching = repo.launch(home, None).unwrap();
    assert!(repo.launch(home, None).is_err());
    let idle = repo.activate(&launching).unwrap();
    let pending = repo.begin_turn(&idle, Uuid::new_v4()).unwrap();
    assert!(repo.begin_turn(&idle, Uuid::new_v4()).is_err());
    assert!(repo.stop(&pending).is_err());
    let mut wrong = completed(&pending);
    wrong.intent = Uuid::new_v4();
    assert!(repo.finish(&pending, wrong).is_err());
    let terminal = completed(&pending);
    let done = repo.finish(&pending, terminal.clone()).unwrap();
    assert!(repo.finish(&pending, terminal).is_err());
    let stopped = repo.stop(&done).unwrap();
    assert!(repo.launch(home, None).is_err());
    assert!(repo.launch(home, Some(Uuid::new_v4())).is_err());
    let next = repo.launch(home, Some(stopped.generation)).unwrap();
    assert_ne!(next.generation, stopped.generation);
    assert!(repo.launch(home, Some(stopped.generation)).is_err());
    assert!(repo.activate(&launching).is_err());
}

#[test]
fn unknown_survives_process_exit_without_destructors() {
    const CHILD: &str = "VK_ROUTING_RUN_EXIT_CHILD";
    if let Some(path) = std::env::var_os(CHILD) {
        let home: Uuid = std::env::var("VK_ROUTING_RUN_EXIT_HOME")
            .unwrap()
            .parse()
            .unwrap();
        let db = Database::open(std::path::Path::new(&path)).unwrap();
        let repo = RoutingRunRepository::new(&db);
        let idle = repo.get(home).unwrap().unwrap();
        repo.begin_turn(&idle, Uuid::new_v4()).unwrap();
        std::process::exit(94);
    }
    let (root, db) = database();
    let home = Uuid::new_v4();
    let repo = RoutingRunRepository::new(&db);
    repo.activate(&repo.launch(home, None).unwrap()).unwrap();
    drop(db);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "routing_run::tests::unknown_survives_process_exit_without_destructors",
        ])
        .env(CHILD, root.path().join("state.sqlite"))
        .env("VK_ROUTING_RUN_EXIT_HOME", home.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(94));
    let db = Database::open(root.path().join("state.sqlite")).unwrap();
    let repo = RoutingRunRepository::new(&db);
    let saved = repo.get(home).unwrap().unwrap();
    assert_eq!(saved.phase, RoutingRunPhase::Unknown);
    assert!(saved.turn.unwrap().native_turn.is_none());
    assert!(repo.launch(home, None).is_err());
}

#[test]
fn only_one_concurrent_owner_can_reserve_a_stopped_runtime() {
    let (root, db) = database();
    let repo = RoutingRunRepository::new(&db);
    let home = Uuid::new_v4();
    let idle = repo.activate(&repo.launch(home, None).unwrap()).unwrap();
    let stopped = repo.stop(&idle).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let path = root.path().join("state.sqlite");
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let db = Database::open(path).unwrap();
                barrier.wait();
                RoutingRunRepository::new(&db)
                    .launch(home, Some(stopped.generation))
                    .is_ok()
            })
        })
        .collect();
    assert_eq!(
        threads
            .into_iter()
            .map(|t| usize::from(t.join().unwrap()))
            .sum::<usize>(),
        1
    );
}

#[test]
fn write_failure_preserves_unknown_and_never_releases_a_turn() {
    let (_root, db) = database();
    let repo = RoutingRunRepository::new(&db);
    let home = Uuid::new_v4();
    let idle = repo.activate(&repo.launch(home, None).unwrap()).unwrap();
    db.connection()
        .execute_batch("PRAGMA query_only=ON")
        .unwrap();
    assert!(repo.begin_turn(&idle, Uuid::new_v4()).is_err());
    db.connection()
        .execute_batch("PRAGMA query_only=OFF")
        .unwrap();
    let pending = repo.begin_turn(&idle, Uuid::new_v4()).unwrap();
    db.connection()
        .execute_batch("PRAGMA query_only=ON")
        .unwrap();
    assert!(repo.finish(&pending, completed(&pending)).is_err());
    assert_eq!(
        repo.get(home).unwrap().unwrap().phase,
        RoutingRunPhase::Unknown
    );
}

#[test]
fn corrupt_unknown_fields_duplicates_oversize_and_invalid_receipts_fail_closed() {
    let (_root, db) = database();
    let repo = RoutingRunRepository::new(&db);
    let home = Uuid::new_v4();
    let record = repo.launch(home, None).unwrap();
    let raw = serde_json::to_string(&record).unwrap();
    for bad in [
        "{".to_owned(),
        "x".repeat(8193),
        raw.replacen("\"version\":1", "\"version\":2", 1),
        raw.replacen("\"version\":1", "\"version\":1,\"version\":1", 1),
        raw.replacen("\"version\":1", "\"version\":1,\"text\":\"secret\"", 1),
    ] {
        db.connection()
            .execute(
                "UPDATE settings SET value_json=?1 WHERE key=?2",
                params![bad, key(home)],
            )
            .unwrap();
        assert!(repo.get(home).is_err());
        assert!(repo.launch(home, None).is_err());
    }
    let home = Uuid::new_v4();
    let idle = repo.activate(&repo.launch(home, None).unwrap()).unwrap();
    let pending = repo.begin_turn(&idle, Uuid::new_v4()).unwrap();
    let mut bad = completed(&pending);
    bad.writer.as_mut().unwrap().model = "x".repeat(161);
    assert!(repo.finish(&pending, bad).is_err());
    let mut bad = completed(&pending);
    bad.attempts = vec![bad.writer.clone().unwrap(); 9];
    assert!(repo.finish(&pending, bad).is_err());
    assert!(!format!("{pending:?}").contains("synthetic"));
}

#[test]
fn bounded_capacity_never_evicts_unknown_runs() {
    let (_root, db) = database();
    let repo = RoutingRunRepository::new(&db);
    let home = Uuid::new_v4();
    let idle = repo.activate(&repo.launch(home, None).unwrap()).unwrap();
    repo.begin_turn(&idle, Uuid::new_v4()).unwrap();
    db.connection().execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<1023) INSERT INTO settings(key,value_json,revision,updated_at_ms) SELECT 'model_routing.run_v1.capacity-' || x,'{}',0,0 FROM n", []).unwrap();
    assert!(repo.launch(Uuid::new_v4(), None).is_err());
    assert_eq!(
        repo.get(home).unwrap().unwrap().phase,
        RoutingRunPhase::Unknown
    );
}

#[test]
fn saved_configuration_initial_revision_zero_survives_runtime_receipt() {
    let (_root, database) = database();
    let repo = RoutingRunRepository::new(&database);
    let home = Uuid::new_v4();
    let idle = repo.activate(&repo.launch(home, None).unwrap()).unwrap();
    let pending = repo.begin_turn(&idle, Uuid::new_v4()).unwrap();
    let mut turn = completed(&pending);
    turn.writer.as_mut().unwrap().revision = 0;
    turn.attempts[0].revision = 0;
    repo.finish(&pending, turn).unwrap();
    assert_eq!(
        repo.get(home)
            .unwrap()
            .unwrap()
            .turn
            .unwrap()
            .writer
            .unwrap()
            .revision,
        0
    );
}
