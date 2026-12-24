use super::*;
use vibe_storage::{Database, RoutingCheckpointPhase, RoutingCheckpointRepository};

fn spec(
    gateway: &RunningGateway,
    work: &Path,
    operation: vibe_protocol::OperationId,
) -> CodexLaunchSpec {
    CodexLaunchSpec {
        executable: executable("VK_ROUTING_CODEX"),
        working_directory: work.to_owned(),
        user_home: work.to_owned(),
        model: SYNTHETIC_NATIVE_MODEL.into(),
        catalog: synthetic_catalog(gateway),
        operation,
    }
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; durable stopped-checkpoint recovery, loopback fake models only"]
async fn installed_codex_durable_stop_survives_database_and_gateway_reopen_with_exact_writer() {
    let primary = Fake::new(Mode::Native { tool_once: true }).await;
    let backup = Fake::new(Mode::Native { tool_once: true }).await;
    let first = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let db_path = work.join("state.sqlite");
    let (mut native, thread, home) = start_owned(&first, &work).await;
    native
        .turn(
            thread,
            &first,
            &turn(WireApi::Responses),
            "synthetic-durable-first",
        )
        .await;
    primary.mode(Mode::Error(429, "insufficient_quota"));
    let (receipt, _) = native
        .turn(
            thread,
            &first,
            &turn(WireApi::Responses),
            "synthetic-durable-fallback",
        )
        .await;
    assert_eq!(receipt.writer.unwrap().route, RouteId(2));
    let stopped = native.connection.shutdown_for_resume().await.unwrap();
    let operation = stopped.persist(&Database::open(&db_path).unwrap()).unwrap();
    first.shutdown().await;
    primary.mode(Mode::Native { tool_once: false });
    backup.mode(Mode::Native { tool_once: true });
    let next = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let files = vibe_platform::ModelConfigFiles::new(work.join("configs"));
    let old_generation = {
        let db = Database::open(&db_path).unwrap();
        RoutingCheckpointRepository::new(&db)
            .get(operation.as_uuid())
            .unwrap()
            .unwrap()
            .generation
    };
    let stopped = {
        let db = Database::open(&db_path).unwrap();
        next.claim_codex_checkpoint(&db, &files, spec(&next, &work, operation))
            .unwrap()
    };
    let mut native = reopen_owned(&next, stopped, &home, thread).await;
    let before = primary.count();
    let (receipt, calls) = native
        .turn(
            thread,
            &next,
            &turn(WireApi::Responses),
            "synthetic-after-durable-reopen",
        )
        .await;
    assert_eq!(receipt.writer.unwrap().route, RouteId(2));
    assert_eq!(calls, 1);
    assert_eq!(primary.count(), before);
    assert_durable_history(&backup);
    let stopped = native.connection.shutdown_for_resume().await.unwrap();
    assert_eq!(
        stopped.persist(&Database::open(&db_path).unwrap()).unwrap(),
        operation
    );
    let db = Database::open(&db_path).unwrap();
    let record = RoutingCheckpointRepository::new(&db)
        .get(operation.as_uuid())
        .unwrap()
        .unwrap();
    assert_ne!(record.generation, old_generation);
    assert!(record.phase == RoutingCheckpointPhase::Ready);
    let recovered = next
        .claim_codex_checkpoint(&db, &files, spec(&next, &work, operation))
        .unwrap();
    // Witnesses are intentionally not serialized, even if the previous native turn had one.
    assert_eq!(
        next.prepare_codex_replay_resume(recovered, synthetic_catalog(&next))
            .await
            .unwrap_err(),
        CodexLaunchError::InvalidPlan
    );
    assert_eq!(next.stats().grants, 0);
    next.shutdown().await;
    primary.close().await;
    backup.close().await;
}

fn assert_durable_history(backup: &Fake) {
    let seen = backup.state.seen.lock().unwrap();
    let history = seen.last().unwrap().body["input"].to_string();
    for marker in [
        "synthetic-durable-first",
        "synthetic-durable-fallback",
        "native-tool-marker",
        "synthetic-after-durable-reopen",
    ] {
        assert!(history.contains(marker));
    }
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; checkpoint drift/claim crash barriers, loopback fake model only"]
async fn installed_codex_durable_claim_drift_and_interrupted_recovery_never_start_another_backend()
{
    let upstream = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let path = work.join("state.sqlite");
    let (mut native, thread, home) = start_owned(&gateway, &work).await;
    native
        .turn(
            thread,
            &gateway,
            &turn(WireApi::Responses),
            "synthetic-durable-seed",
        )
        .await;
    let stopped = native.connection.shutdown_for_resume().await.unwrap();
    let operation = stopped.persist(&Database::open(&path).unwrap()).unwrap();
    let files = vibe_platform::ModelConfigFiles::new(work.join("configs"));
    let db = Database::open(&path).unwrap();
    assert_writer_revision_drift(&upstream, &work, &db, &files, operation).await;
    assert_eq!(
        gateway
            .claim_codex_checkpoint(
                &db,
                &files,
                spec(&gateway, &work, vibe_protocol::OperationId::new())
            )
            .unwrap_err(),
        CodexLaunchError::Checkpoint
    );
    let other = work.join("other");
    std::fs::create_dir(&other).unwrap();
    let mut changed = spec(&gateway, &work, operation);
    changed.working_directory = other;
    assert_eq!(
        gateway
            .claim_codex_checkpoint(&db, &files, changed)
            .unwrap_err(),
        CodexLaunchError::InvalidPlan
    );
    let mut profiles = synthetic_profiles(&gateway);
    profiles[0].parallel_tools = false;
    let mut changed = spec(&gateway, &work, operation);
    changed.catalog = vibe_integrations::CodexRoutingCatalog::compile(
        CODEX_ROUTING_VERSION,
        SYNTHETIC_NATIVE_MODEL,
        profiles,
    )
    .unwrap();
    assert_eq!(
        gateway
            .claim_codex_checkpoint(&db, &files, changed)
            .unwrap_err(),
        CodexLaunchError::InvalidPlan
    );
    let config = home.join("config.toml");
    let original = std::fs::read(&config).unwrap();
    std::fs::write(&config, "changed synthetic config").unwrap();
    assert_eq!(
        gateway
            .claim_codex_checkpoint(&db, &files, spec(&gateway, &work, operation))
            .unwrap_err(),
        CodexLaunchError::Filesystem
    );
    std::fs::write(&config, original).unwrap();
    assert!(
        RoutingCheckpointRepository::new(&db)
            .get(operation.as_uuid())
            .unwrap()
            .unwrap()
            .phase
            == RoutingCheckpointPhase::Ready
    );
    let claim = gateway
        .claim_codex_checkpoint(&db, &files, spec(&gateway, &work, operation))
        .unwrap();
    // A reconstructed handle cannot clear the claim by publishing without another awaited stop.
    assert_eq!(
        claim.persist(&db).unwrap_err(),
        CodexLaunchError::Checkpoint
    );
    drop(db);
    let db = Database::open(&path).unwrap();
    assert_eq!(
        gateway
            .claim_codex_checkpoint(&db, &files, spec(&gateway, &work, operation))
            .unwrap_err(),
        CodexLaunchError::Checkpoint
    );
    assert_eq!(upstream.count(), 1);
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    upstream.close().await;
}

async fn assert_writer_revision_drift(
    upstream: &Fake,
    work: &Path,
    db: &Database,
    files: &vibe_platform::ModelConfigFiles,
    operation: vibe_protocol::OperationId,
) {
    let changed = gateway_with(
        &[upstream],
        WireApi::Responses,
        Limits::default(),
        vec![],
        |routes| routes[0].route.config.revision += 1,
    )
    .await;
    assert_eq!(
        changed
            .claim_codex_checkpoint(db, files, spec(&changed, work, operation))
            .unwrap_err(),
        CodexLaunchError::InvalidPlan
    );
    assert_eq!(changed.stats().grants, 0);
    changed.shutdown().await;
}
