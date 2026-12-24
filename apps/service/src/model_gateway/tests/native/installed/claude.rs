use super::*;
use crate::model_gateway::{ClaudeRoutingSession, ClaudeRoutingSpec};
use vibe_integrations::{
    CLAUDE_ROUTING_VERSION, ClaudeCatalogSource, ClaudeModelProfile, ClaudeRoutingCatalog,
};

fn text_turn() -> vibe_model_router::TurnRequest {
    let mut request = turn(WireApi::Messages);
    request.required.tools = false;
    request
}

async fn prepare(
    gateway: &RunningGateway,
    work: &Path,
    tools: bool,
) -> (ClaudeRoutingSession, PathBuf, uuid::Uuid) {
    let catalog = ClaudeRoutingCatalog::compile(
        gateway
            .shared
            .endpoints
            .values()
            .map(|r| ClaudeModelProfile {
                source: ClaudeCatalogSource {
                    route: r.route.id.0,
                    config: r.route.config.id,
                    revision: r.route.config.revision,
                    model: r.route.model.clone(),
                },
                client_version: CLAUDE_ROUTING_VERSION.into(),
                instructions: "Synthetic shared loopback contract.".into(),
                function_tools: tools,
            })
            .collect(),
    )
    .unwrap();
    let database_path = work.join("routing.sqlite");
    let database = vibe_storage::Database::open(&database_path).unwrap();
    let operation = vibe_protocol::OperationId::new();
    let session = gateway
        .prepare_claude_session(
            vibe_platform::ModelConfigFiles::new(work.join("private")),
            ClaudeRoutingSpec {
                executable: executable("VK_ROUTING_CLAUDE"),
                working_directory: work.to_owned(),
                operation,
                catalog,
                trust_directory: true,
            },
            database,
        )
        .await
        .unwrap();
    (session, database_path, operation.as_uuid())
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CLAUDE; owned per-turn CLI, fake loopback models only"]
async fn installed_owned_claude_turns_resume_same_session_with_verified_history_and_quota_fallback()
{
    let primary = Fake::new(Mode::Native { tool_once: false }).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Messages,
        Limits::default(),
        vec![],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let (mut session, path, home) = prepare(&gateway, &work, false).await;
    let id = session.session_id().unwrap();
    let first = session
        .run_turn("synthetic-owned-claude-0", &text_turn())
        .await
        .unwrap();
    assert_eq!(first.session, id);
    assert_eq!(first.receipt.writer.as_ref().unwrap().route, RouteId(1));
    assert!(!format!("{first:?}").contains("native-reply"));
    primary.mode(Mode::Error(429, "insufficient_quota"));
    let second = session
        .run_turn("synthetic-owned-claude-1", &text_turn())
        .await
        .unwrap();
    assert_eq!(second.session, id);
    assert_eq!(second.receipt.writer.unwrap().route, RouteId(2));
    let history = backup.state.seen.lock().unwrap()[0].body["messages"].to_string();
    assert!(
        history.contains("synthetic-owned-claude-0") && history.contains("native-reply-model-1")
    );
    session.shutdown().await.unwrap();
    let db = vibe_storage::Database::open(path).unwrap();
    let record = vibe_storage::RoutingRunRepository::new(&db)
        .get(home)
        .unwrap()
        .unwrap();
    assert_eq!(record.phase, vibe_storage::RoutingRunPhase::Stopped);
    assert_eq!(
        record.turn.unwrap().writer.unwrap().route,
        uuid::Uuid::from_u128(2)
    );
    assert_eq!(gateway.stats().grants, 0);
    assert_eq!(primary.count(), 2);
    assert_eq!(backup.count(), 1);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CLAUDE; owned native tools and read-only fake Glob"]
async fn installed_owned_claude_tool_chain_and_next_turn_keep_full_history_across_sources() {
    let primary = Fake::new(Mode::Native { tool_once: true }).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Messages,
        Limits::default(),
        vec![],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let (mut session, _, _) = prepare(&gateway, &work, true).await;
    let first = session
        .run_turn("Synthetic read-only glob test.", &text_turn())
        .await
        .unwrap();
    assert_eq!(first.receipt.completed_responses, 2);
    primary.mode(Mode::Error(429, "insufficient_quota"));
    let next = session
        .run_turn("Synthetic next turn.", &text_turn())
        .await
        .unwrap();
    assert_eq!(next.receipt.writer.as_ref().unwrap().route, RouteId(2));
    let body = backup.state.seen.lock().unwrap()[0].body["messages"].to_string();
    assert!(body.contains("tool_use") && body.contains("tool_result") && body.contains("Glob"));
    session.shutdown().await.unwrap();
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CLAUDE; cancellation preserves unknown and never replays"]
async fn installed_owned_claude_cancelled_native_turn_stays_unknown_and_releases_lease() {
    let release = Arc::new(Notify::new());
    let primary = Fake::new(Mode::SlowHeaders(release.clone())).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Messages,
        Limits::default(),
        vec![],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let (mut session, path, home) = prepare(&gateway, &work, false).await;
    {
        let routing = text_turn();
        let native = session.run_turn("Synthetic cancellation.", &routing);
        tokio::pin!(native);
        tokio::select! {
            result=&mut native=>panic!("unexpected terminal result: {result:?}"),
            ()=async { tokio::time::timeout(Duration::from_secs(10),async { while primary.count()==0 {tokio::time::sleep(Duration::from_millis(5)).await;} }).await.unwrap(); }=>{}
        }
    }
    assert_eq!(
        session
            .run_turn("Do not replay.", &text_turn())
            .await
            .unwrap_err(),
        crate::model_gateway::ClaudeRoutingError::Closed
    );
    drop(session);
    tokio::time::timeout(Duration::from_secs(5), async {
        while gateway.stats().grants != 0 || gateway.stats().requests != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let db = vibe_storage::Database::open(path).unwrap();
    assert_eq!(
        vibe_storage::RoutingRunRepository::new(&db)
            .get(home)
            .unwrap()
            .unwrap()
            .phase,
        vibe_storage::RoutingRunPhase::Unknown
    );
    assert_eq!(primary.count(), 1);
    assert_eq!(backup.count(), 0);
    release.notify_waiters();
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CLAUDE; authentication errors terminate owned CLI without retry"]
async fn installed_owned_claude_authentication_failure_does_not_loop_or_use_backup() {
    let primary = Fake::new(Mode::Error(401, "invalid_api_key")).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Messages,
        Limits::default(),
        vec![],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let (mut session, path, home) = prepare(&gateway, &work, false).await;
    let started = std::time::Instant::now();
    assert!(
        session
            .run_turn("Synthetic auth failure.", &text_turn())
            .await
            .is_err()
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        session
            .run_turn("Do not replay.", &text_turn())
            .await
            .unwrap_err(),
        crate::model_gateway::ClaudeRoutingError::Closed
    );
    let db = vibe_storage::Database::open(path).unwrap();
    assert_eq!(
        vibe_storage::RoutingRunRepository::new(&db)
            .get(home)
            .unwrap()
            .unwrap()
            .phase,
        vibe_storage::RoutingRunPhase::Unknown
    );
    assert_eq!(gateway.stats().grants, 0);
    assert_eq!(primary.count(), 1);
    assert_eq!(backup.count(), 0);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CLAUDE; terminal durable commit fails after one real native turn"]
async fn installed_owned_claude_failed_terminal_persistence_never_restores_readiness() {
    let release = Arc::new(Notify::new());
    let primary = Fake::new(Mode::NativeBlocked(release.clone())).await;
    let gateway = gateway(&[&primary], WireApi::Messages, Limits::default(), vec![]).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let (mut session, path, home) = prepare(&gateway, &work, false).await;
    let db = vibe_storage::Database::open(&path).unwrap();
    {
        let routing = text_turn();
        let native = session.run_turn("Synthetic storage failure.", &routing);
        tokio::pin!(native);
        tokio::select! {
            result=&mut native=>panic!("unexpected early completion: {result:?}"),
            ()=async { tokio::time::timeout(Duration::from_secs(10),async { while primary.count()==0 {tokio::time::sleep(Duration::from_millis(5)).await;} }).await.unwrap(); }=>{}
        }
        rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER block_terminal BEFORE UPDATE ON settings WHEN new.key LIKE 'model_routing.run_v1.%' BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;").unwrap();
        release.notify_one();
        assert_eq!(
            native.await.unwrap_err(),
            crate::model_gateway::ClaudeRoutingError::Storage
        );
    }
    assert_eq!(
        vibe_storage::RoutingRunRepository::new(&db)
            .get(home)
            .unwrap()
            .unwrap()
            .phase,
        vibe_storage::RoutingRunPhase::Unknown
    );
    assert_eq!(
        session
            .run_turn("Do not replay.", &text_turn())
            .await
            .unwrap_err(),
        crate::model_gateway::ClaudeRoutingError::Closed
    );
    assert_eq!(gateway.stats().grants, 0);
    assert_eq!(primary.count(), 1);
    gateway.shutdown().await;
    primary.close().await;
}

async fn managed_request(
    server: &crate::ServiceServer,
    work: &Path,
    models: &[&Fake],
) -> crate::model_gateway::ManagedClaudeRequest {
    use crate::model_gateway::{GatewaySpec, ManagedClaudeRequest, RouteSpec};
    use vibe_protocol::{
        ModelConfigMode, ModelConfigSaveRequest, ModelConfigSelection, OperationId,
    };
    let mut routes = vec![];
    let mut profiles = vec![];
    for (index, model) in models.iter().enumerate() {
        let saved = server
            .state
            .save_model_config(ModelConfigSaveRequest {
                config_id: uuid::Uuid::new_v4(),
                expected_revision: None,
                name: format!("Synthetic Claude {index}"),
                mode: ModelConfigMode::Simple,
                content: ModelConfigPreviewRequest {
                    tool: ToolKind::Claude,
                    config: String::new(),
                    simple: Some(SimpleModelConfig {
                        url: format!("http://{}", model.address),
                        api_key: format!("fake-upstream-key-{}", index + 1),
                        model: format!("synthetic-claude-{index}"),
                    }),
                },
            })
            .await
            .unwrap();
        let id = RouteId((index + 1) as u128);
        profiles.push(ClaudeModelProfile {
            source: ClaudeCatalogSource {
                route: id.0,
                config: saved.summary.config_id.as_u128(),
                revision: saved.summary.revision.get(),
                model: saved.summary.model.unwrap(),
            },
            client_version: CLAUDE_ROUTING_VERSION.into(),
            instructions: "Synthetic shared SDK instructions.".into(),
            function_tools: false,
        });
        routes.push(RouteSpec {
            id,
            config: ModelConfigSelection {
                config_id: saved.summary.config_id,
                revision: saved.summary.revision,
            },
            tool: ToolKind::Claude,
            capabilities: Capabilities::default(),
        });
    }
    ManagedClaudeRequest {
        gateway: GatewaySpec {
            routes,
            groups: vec![Group {
                id: GroupId(1),
                members: (1..=models.len()).map(|i| RouteId(i as u128)).collect(),
                fallback: FallbackPolicy::default(),
            }],
            bindings: vec![],
            max_concurrent_turns: 16,
        },
        limits: Limits::default(),
        native: ClaudeRoutingSpec {
            executable: executable("VK_ROUTING_CLAUDE"),
            working_directory: work.to_owned(),
            operation: OperationId::new(),
            catalog: ClaudeRoutingCatalog::compile(profiles).unwrap(),
            trust_directory: true,
        },
    }
}
fn another(
    request: &crate::model_gateway::ManagedClaudeRequest,
) -> crate::model_gateway::ManagedClaudeRequest {
    crate::model_gateway::ManagedClaudeRequest {
        gateway: request.gateway.clone(),
        limits: request.limits,
        native: ClaudeRoutingSpec {
            executable: request.native.executable.clone(),
            working_directory: request.native.working_directory.clone(),
            operation: vibe_protocol::OperationId::new(),
            catalog: request.native.catalog.clone(),
            trust_directory: request.native.trust_directory,
        },
    }
}
#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CLAUDE; real Service registry and shared gateway"]
async fn installed_service_claude_sessions_share_snapshot_resume_and_close_exact_owner() {
    let primary = Fake::new(Mode::Native { tool_once: false }).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let server = super::managed::service(&work, false).await;
    let request = managed_request(&server, &work, &[&primary, &backup]).await;
    let mut untrusted = another(&request);
    untrusted.native.trust_directory = false;
    assert_eq!(
        server
            .start_managed_claude(untrusted)
            .await
            .unwrap_err()
            .code,
        vibe_protocol::ErrorCode::InvalidRequest
    );
    assert_eq!(
        server.state.managed_routing.lock().await.gateway_address(),
        None
    );
    let second = another(&request);
    let mut changed = another(&request);
    changed.limits.requests = 1;
    let id = server.start_managed_claude(request).await.unwrap();
    let address = server.state.managed_routing.lock().await.gateway_address();
    let other = server.start_managed_claude(second).await.unwrap();
    assert_eq!(server.state.managed_routing.lock().await.session_count(), 2);
    assert_eq!(
        server.state.managed_routing.lock().await.gateway_address(),
        address
    );
    assert_eq!(
        server.start_managed_claude(changed).await.unwrap_err().code,
        vibe_protocol::ErrorCode::Conflict
    );
    assert!(
        server
            .run_managed_claude(uuid::Uuid::new_v4(), "unknown owner", &text_turn())
            .await
            .is_err()
    );
    let first = server
        .run_managed_claude(id, "Synthetic service first turn.", &text_turn())
        .await
        .unwrap();
    primary.mode(Mode::Error(429, "insufficient_quota"));
    let second = server
        .run_managed_claude(id, "Synthetic service second turn.", &text_turn())
        .await
        .unwrap();
    assert_eq!(second.session, first.session);
    assert_eq!(second.receipt.writer.unwrap().route, RouteId(2));
    server.stop_managed_claude(id).await.unwrap();
    assert_eq!(server.state.managed_routing.lock().await.session_count(), 1);
    assert_eq!(
        server.state.managed_routing.lock().await.gateway_address(),
        address
    );
    assert!(
        server
            .run_managed_claude(id, "closed owner", &text_turn())
            .await
            .is_err()
    );
    server.stop_managed_claude(other).await.unwrap();
    assert_eq!(server.state.managed_routing.lock().await.session_count(), 0);
    assert_eq!(
        server.state.managed_routing.lock().await.gateway_address(),
        None
    );
    server.state.managed_routing.lock().await.shutdown().await;
    primary.close().await;
    backup.close().await;
}
#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CLAUDE; Service owner stop bypasses management lock"]
async fn installed_service_claude_owner_stop_interrupts_native_even_while_management_is_locked() {
    let release = Arc::new(Notify::new());
    let primary = Fake::new(Mode::NativeBlocked(release.clone())).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let server = super::managed::service(&work, false).await;
    let request = managed_request(&server, &work, &[&primary]).await;
    let id = server.start_managed_claude(request).await.unwrap();
    {
        let routing = text_turn();
        let run = server.run_managed_claude(id, "Synthetic owner shutdown.", &routing);
        tokio::pin!(run);
        tokio::select! {result=&mut run=>panic!("unexpected native completion: {result:?}"),()=async {tokio::time::timeout(Duration::from_secs(10),async {while primary.count()==0 {tokio::time::sleep(Duration::from_millis(5)).await;}}).await.unwrap();}=>{}}
        assert_eq!(
            server
                .run_managed_claude(id, "Do not queue this turn.", &text_turn())
                .await
                .unwrap_err()
                .code,
            vibe_protocol::ErrorCode::Conflict
        );
        let _management = server.state.managed_routing.lock().await;
        server.state.managed_routing_stop.send_replace(true);
        let result = tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .unwrap();
        assert_eq!(
            result.unwrap_err().code,
            vibe_protocol::ErrorCode::OutcomeUnknown
        );
    }
    assert_eq!(primary.count(), 1);
    release.notify_one();
    server.state.managed_routing.lock().await.shutdown().await;
    primary.close().await;
}
