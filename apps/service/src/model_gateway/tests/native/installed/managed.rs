//! Real Service -> authenticated Host -> official remote TUI -> journal -> shared gateway.
use super::*;
use crate::model_gateway::{GatewaySpec, ManagedCodexRequest, RouteSpec};
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
use futures_util::FutureExt;
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
use vibe_protocol::{
    HostInputKind, HostResizeRequest, ModelConfigMode, ModelConfigPreviewRequest,
    ModelConfigSaveRequest, ModelConfigSelection, OperationId, SimpleModelConfig,
    TerminalCreateRequest, TerminalEndRequest, TerminalInputRequest, TerminalOutputRequest,
};

async fn saved_request(
    server: &crate::ServiceServer,
    work: &Path,
    home: &Path,
    models: &[&Fake],
    native_executable: PathBuf,
) -> ManagedCodexRequest {
    let mut routes = vec![];
    let mut profiles = vec![];
    for (index, fake) in models.iter().enumerate() {
        let saved = server
            .state
            .save_model_config(ModelConfigSaveRequest {
                config_id: uuid::Uuid::new_v4(),
                expected_revision: None,
                name: format!("Synthetic managed {index}"),
                mode: ModelConfigMode::Simple,
                content: ModelConfigPreviewRequest {
                    tool: ToolKind::Codex,
                    config: String::new(),
                    simple: Some(SimpleModelConfig {
                        url: format!("http://{}/v1", fake.address),
                        api_key: format!("fake-upstream-key-{}", index + 1),
                        model: format!("synthetic-host-{index}"),
                    }),
                },
            })
            .await
            .unwrap();
        let id = RouteId((index + 1) as u128);
        profiles.push(vibe_integrations::CodexModelProfile {
            source: vibe_integrations::CodexCatalogSource {
                route: id.0,
                config: saved.summary.config_id.as_u128(),
                revision: saved.summary.revision.get(),
                model: saved.summary.model.clone().unwrap(),
            },
            client_version: CODEX_ROUTING_VERSION.into(),
            instructions: "Synthetic shared agent contract; use only the supplied function tools."
                .into(),
            context_window: 64_000,
            output_truncation_bytes: 10_000,
            images: false,
            parallel_tools: false,
            function_tools: true,
            reasoning_efforts: None,
        });
        routes.push(RouteSpec {
            id,
            config: ModelConfigSelection {
                config_id: saved.summary.config_id,
                revision: saved.summary.revision,
            },
            tool: ToolKind::Codex,
            capabilities: Capabilities {
                tools: true,
                images: false,
            },
        });
    }
    let operation = OperationId::new();
    ManagedCodexRequest {
        create: TerminalCreateRequest {
            operation_id: operation,
            display_name: Some("Synthetic routed Host".into()),
            working_directory: Some(work.to_owned()),
            initial_size: HostResizeRequest {
                rows: 40,
                columns: 140,
                pixel_width: 0,
                pixel_height: 0,
            },
        },
        gateway: GatewaySpec {
            routes,
            groups: vec![Group {
                id: GroupId(1),
                members: (1..=models.len()).map(|id| RouteId(id as u128)).collect(),
                fallback: FallbackPolicy::default(),
            }],
            bindings: vec![],
            max_concurrent_turns: 16,
        },
        limits: Limits::default(),
        native: CodexLaunchSpec {
            executable: native_executable,
            working_directory: work.to_owned(),
            user_home: home.to_owned(),
            model: SYNTHETIC_NATIVE_MODEL.into(),
            catalog: vibe_integrations::CodexRoutingCatalog::compile(
                CODEX_ROUTING_VERSION,
                SYNTHETIC_NATIVE_MODEL,
                profiles,
            )
            .unwrap(),
            operation,
        },
        routing: turn(WireApi::Responses),
        trust_directory: true,
    }
}

#[cfg(target_os = "macos")]
pub(super) async fn service(root: &Path, valid_host: bool) -> crate::ServiceServer {
    let ipc = root.join("state/ipc");
    let transport = vibe_platform::macos::MacOsLocalTransport::new(&ipc).unwrap();
    let endpoint = crate::LocalEndpoint::parse(ipc.join("service.sock").to_string_lossy()).unwrap();
    let mut config = crate::ServiceConfig::isolated(root.join("state"), endpoint);
    let default_home = root.join("synthetic-native-default");
    std::fs::create_dir_all(&default_home).unwrap();
    config.codex = Some(crate::ToolRuntimeConfig {
        executable: std::env::var_os("VK_ROUTING_CODEX")
            .map_or_else(|| root.join("missing-native"), PathBuf::from),
        home: default_home,
    });
    config.terminal_working_directory = root.to_owned();
    config.terminal_host_executable = root.join(crate::versioned_terminal_host_filename());
    if valid_host {
        std::fs::copy(
            executable("VK_ROUTING_HOST"),
            &config.terminal_host_executable,
        )
        .unwrap();
    }
    let platform = Arc::new(vibe_platform::testing::FakePlatform::new());
    crate::ServiceServer::bind_with_platforms(Arc::new(transport), &config, platform.clone())
        .await
        .unwrap()
}

async fn input(
    server: &crate::ServiceServer,
    terminal: &vibe_protocol::TerminalSummary,
    input: HostInputKind,
) {
    server
        .state
        .terminal_input(TerminalInputRequest {
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
            operation_id: OperationId::new(),
            input,
        })
        .await
        .unwrap();
}
async fn text(
    server: &crate::ServiceServer,
    terminal: &vibe_protocol::TerminalSummary,
    value: &str,
) {
    input(server, terminal, HostInputKind::Text { text: value.into() }).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    input(server, terminal, HostInputKind::Enter).await;
}
async fn pump(
    server: &crate::ServiceServer,
    terminal: &vibe_protocol::TerminalSummary,
    sequence: &mut u64,
    screen: &mut String,
) {
    let read = server
        .state
        .terminal_output(TerminalOutputRequest {
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
            from_sequence: *sequence,
            max_bytes: 64 * 1024,
            timeout_ms: 100,
        })
        .await
        .unwrap_or_else(|error| panic!("synthetic output failed: {error:?}; screen={screen}"));
    *sequence = read.output.to_sequence;
    if read.output.text.contains("\x1b[6n") {
        input(
            server,
            terminal,
            HostInputKind::Text {
                text: "\x1b[1;1R".into(),
            },
        )
        .await;
    }
    screen.push_str(&read.output.text);
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; actual managed backend + missing Host, loopback fake models only"]
async fn installed_managed_host_failure_reaps_backend_without_enrolling_a_terminal() {
    let upstream = Fake::new(Mode::Native { tool_once: false }).await;
    let root = tempfile::Builder::new()
        .prefix("vk-mh-")
        .tempdir_in("/tmp")
        .unwrap();
    let work = root.path().canonicalize().unwrap();
    let server = service(&work, false).await;
    let request = saved_request(
        &server,
        &work,
        &work,
        &[&upstream],
        executable("VK_ROUTING_CODEX"),
    )
    .await;
    let operation = request.create.operation_id;
    assert!(server.start_managed_codex(request).await.is_err());
    let runtime = server.state.managed_routing.lock().await;
    assert!(runtime.session_count() == 0);
    assert!(runtime.gateway_stats().is_none());
    drop(runtime);
    {
        let database = server.state.database.lock().unwrap();
        assert_eq!(
            vibe_storage::RoutingRunRepository::new(&database)
                .get(operation.as_uuid())
                .unwrap()
                .unwrap()
                .phase,
            vibe_storage::RoutingRunPhase::Stopped
        );
        assert_eq!(
            vibe_storage::ReceiptRepository::new(&database)
                .get(operation)
                .unwrap()
                .state,
            vibe_storage::ReceiptState::Failed
        );
    }
    assert_eq!(upstream.count(), 0);
    server.state.managed_routing.lock().await.shutdown().await;
    upstream.close().await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX and VK_ROUTING_HOST; real authenticated Host/official TUI, loopback fake models only"]
#[allow(
    clippy::too_many_lines,
    reason = "One integration transaction keeps its fault and recovery assertions together"
)]
async fn installed_managed_service_host_switches_same_thread_and_ends_exact_runtime() {
    let primary = Fake::new(Mode::Native { tool_once: false }).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let root = tempfile::Builder::new()
        .prefix("vk-mh-")
        .tempdir_in("/tmp")
        .unwrap();
    let work = root.path().canonicalize().unwrap();
    let server = service(&work, true).await;
    let request = saved_request(
        &server,
        &work,
        &work,
        &[&primary, &backup],
        executable("VK_ROUTING_CODEX"),
    )
    .await;
    let operation = request.create.operation_id;
    let mut second = ManagedCodexRequest {
        create: request.create.clone(),
        gateway: request.gateway.clone(),
        limits: request.limits,
        native: CodexLaunchSpec {
            executable: request.native.executable.clone(),
            working_directory: request.native.working_directory.clone(),
            user_home: request.native.user_home.clone(),
            model: request.native.model.clone(),
            catalog: request.native.catalog.clone(),
            operation: OperationId::new(),
        },
        routing: request.routing.clone(),
        trust_directory: true,
    };
    second.create.operation_id = second.native.operation;
    let terminal = server.start_managed_codex(request).await.unwrap().terminal;
    let address = server
        .state
        .managed_routing
        .lock()
        .await
        .gateway_address()
        .unwrap();
    let other = server.start_managed_codex(second).await.unwrap().terminal;
    assert_eq!(
        server
            .state
            .managed_routing
            .lock()
            .await
            .gateway_address()
            .unwrap(),
        address
    );
    assert_eq!(server.state.managed_routing.lock().await.session_count(), 2);
    server
        .state
        .end_terminal(TerminalEndRequest {
            operation_id: OperationId::new(),
            terminal_id: other.terminal_id,
            host_generation: other.host_generation,
        })
        .await
        .unwrap();
    assert_eq!(server.state.managed_routing.lock().await.session_count(), 1);
    assert!(
        server
            .managed_codex_status(terminal.terminal_id, vibe_protocol::HostGeneration::new())
            .await
            .is_none()
    );
    let mut sequence = 0;
    let mut screen = String::new();
    let ready = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            pump(&server, &terminal, &mut sequence, &mut screen).await;
            if server
                .managed_codex_status(terminal.terminal_id, terminal.host_generation)
                .await
                .unwrap()
                .thread
                .is_some()
            {
                break;
            }
        }
    })
    .await;
    if ready.is_ok() {
        text(&server, &terminal, "synthetic-host-first").await;
        let _ = tokio::time::timeout(Duration::from_secs(12), async {
            while server
                .managed_codex_status(terminal.terminal_id, terminal.host_generation)
                .await
                .unwrap()
                .last_receipt
                .is_none()
            {
                pump(&server, &terminal, &mut sequence, &mut screen).await;
            }
        })
        .await;
    }
    let first = server
        .managed_codex_status(terminal.terminal_id, terminal.host_generation)
        .await
        .unwrap();
    if first.last_receipt.is_some() {
        let mut routing = turn(WireApi::Responses);
        routing.target = Target::Route(RouteId(2));
        server
            .switch_managed_codex(terminal.terminal_id, terminal.host_generation, routing)
            .await
            .unwrap();
        text(&server, &terminal, "synthetic-host-second").await;
        let _ = tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                let status = server
                    .managed_codex_status(terminal.terminal_id, terminal.host_generation)
                    .await
                    .unwrap();
                if status
                    .last_receipt
                    .as_ref()
                    .and_then(|r| r.writer.as_ref())
                    .is_some_and(|w| w.route == RouteId(2))
                {
                    break;
                }
                if status.closed {
                    break;
                }
                pump(&server, &terminal, &mut sequence, &mut screen).await;
            }
        })
        .await;
    }
    let status = server
        .managed_codex_status(terminal.terminal_id, terminal.host_generation)
        .await
        .unwrap();
    assert_eq!(first.thread, status.thread);
    let end = server
        .state
        .end_terminal(TerminalEndRequest {
            operation_id: OperationId::new(),
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
        })
        .await;
    server.state.managed_routing.lock().await.shutdown().await;
    assert!(
        first.last_receipt.is_some(),
        "managed first turn failed: {screen}"
    );
    assert_eq!(
        status.last_receipt.unwrap().writer.unwrap().route,
        RouteId(2),
        "managed second turn failed: {screen}"
    );
    assert!(end.is_ok(), "owned terminal end failed: {end:?}");
    assert_eq!(primary.count(), 1);
    assert_eq!(backup.count(), 1);
    assert!(
        backup.state.seen.lock().unwrap()[0].body["input"]
            .to_string()
            .contains("synthetic-host-first")
    );
    {
        let db = server.state.database.lock().unwrap();
        assert_eq!(
            vibe_storage::RoutingRunRepository::new(&db)
                .get(operation.as_uuid())
                .unwrap()
                .unwrap()
                .phase,
            vibe_storage::RoutingRunPhase::Stopped
        );
    }
    primary.close().await;
    backup.close().await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn managed_directory_trust_is_required_before_gateway_or_native_enrollment() {
    let upstream = Fake::new(Mode::Json).await;
    let root = tempfile::Builder::new()
        .prefix("vk-mh-")
        .tempdir_in("/tmp")
        .unwrap();
    let work = root.path().canonicalize().unwrap();
    let server = service(&work, false).await;
    let mut request = saved_request(
        &server,
        &work,
        &work,
        &[&upstream],
        PathBuf::from("/synthetic/no-executable"),
    )
    .await;
    let operation = request.create.operation_id;
    request.trust_directory = false;
    assert_eq!(
        server.start_managed_codex(request).await.unwrap_err().code,
        vibe_protocol::ErrorCode::InvalidRequest
    );
    let runtime = server.state.managed_routing.lock().await;
    assert!(runtime.gateway_stats().is_none());
    assert_eq!(runtime.session_count(), 0);
    drop(runtime);
    assert!(
        server
            .state
            .model_config_files
            .homes(ToolKind::Codex)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        vibe_storage::ReceiptRepository::new(&server.state.database.lock().unwrap()).get(operation),
        Err(vibe_storage::StorageError::NotFound)
    ));
    assert_eq!(upstream.count(), 0);
    upstream.close().await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires VK_ROUTING_CODEX and VK_ROUTING_HOST; public launch/status/switch, real Host and fake loopback models"]
#[allow(
    clippy::too_many_lines,
    reason = "One integration transaction keeps its fault and recovery assertions together"
)]
async fn installed_product_terminal_uses_saved_snapshot_and_idempotent_generation_switches() {
    use vibe_protocol::{
        Revision, RoutingCatalog, RoutingCatalogSave, RoutingChoice, RoutingRoute,
        RoutingSourceContract, RoutingTarget, RoutingTerminalLaunch, RoutingTerminalQuery,
        RoutingTerminalSwitch,
    };
    let primary = Fake::new(Mode::Native { tool_once: false }).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let root = tempfile::Builder::new()
        .prefix("vk-pr-")
        .tempdir_in("/tmp")
        .unwrap();
    let work = root.path().canonicalize().unwrap();
    let server = service(&work, true).await;
    let prepared = saved_request(
        &server,
        &work,
        &work,
        &[&primary, &backup],
        executable("VK_ROUTING_CODEX"),
    )
    .await;
    let sources = server.state.model_config_catalog().unwrap();
    let catalog = RoutingCatalog {
        codex_instructions:
            "Synthetic shared agent contract; use only the supplied function tools.".into(),
        routes: prepared
            .gateway
            .routes
            .iter()
            .map(|r| RoutingRoute {
                id: uuid::Uuid::from_u128(r.id.0),
                name: format!("Synthetic route {}", r.id.0),
                tool: r.tool,
                config: r.config.clone(),
                model: sources
                    .records
                    .iter()
                    .find(|s| s.summary.config_id == r.config.config_id)
                    .unwrap()
                    .summary
                    .model
                    .clone()
                    .unwrap(),
                contract: RoutingSourceContract {
                    user_declared: true,
                    function_tools: true,
                    context_window: 64000,
                    output_truncation_bytes: 10000,
                },
            })
            .collect(),
        ..RoutingCatalog::default()
    };
    let saved = server
        .state
        .save_routing_catalog(RoutingCatalogSave {
            expected_revision: Revision::INITIAL,
            catalog,
        })
        .await
        .unwrap();
    let launch = RoutingTerminalLaunch {
        tool: ToolKind::Codex,
        operation_id: OperationId::new(),
        directory: work.clone(),
        catalog_revision: saved.revision,
        choice: RoutingChoice {
            target: RoutingTarget::Route {
                id: saved.routes[0].id,
            },
            function: None,
        },
        trust_directory: true,
    };
    let result = server
        .state
        .launch_routing_terminal(launch.clone())
        .await
        .unwrap();
    let terminal = result.terminal.unwrap().terminal;
    let replay = server.state.launch_routing_terminal(launch).await.unwrap();
    assert_eq!(
        replay.terminal.unwrap().terminal.terminal_id,
        terminal.terminal_id
    );
    assert_eq!(server.state.managed_routing.lock().await.session_count(), 1);
    let query = RoutingTerminalQuery {
        terminal_id: terminal.terminal_id,
        host_generation: terminal.host_generation,
    };
    assert!(
        server
            .state
            .routing_terminal_status(RoutingTerminalQuery {
                terminal_id: terminal.terminal_id,
                host_generation: vibe_protocol::HostGeneration::new()
            })
            .await
            .unwrap()
            .is_none()
    );
    let mut sequence = 0;
    let mut screen = String::new();
    let experiment = async {
        tokio::time::timeout(Duration::from_secs(15), async {
            while server
                .state
                .routing_terminal_status(query.clone())
                .await
                .unwrap()
                .unwrap()
                .thread_id
                .is_none()
            {
                pump(&server, &terminal, &mut sequence, &mut screen).await;
            }
        })
        .await
        .unwrap();
        text(&server, &terminal, "synthetic-product-first").await;
        tokio::time::timeout(Duration::from_secs(12), async {
            while server
                .state
                .routing_terminal_status(query.clone())
                .await
                .unwrap()
                .unwrap()
                .last_writer
                .is_none()
            {
                pump(&server, &terminal, &mut sequence, &mut screen).await;
            }
        })
        .await
        .unwrap();
        let first = server
            .state
            .routing_terminal_status(query.clone())
            .await
            .unwrap()
            .unwrap();
        // Saving future policy must not replace the active terminal's exact launch snapshot.
        let mut changed = saved.clone();
        changed.routes[0].name = "Changed future source name".into();
        server
            .state
            .save_routing_catalog(RoutingCatalogSave {
                expected_revision: saved.revision,
                catalog: changed,
            })
            .await
            .unwrap();
        let change = RoutingTerminalSwitch {
            operation_id: OperationId::new(),
            terminal: query.clone(),
            expected_policy_generation: 0,
            choice: RoutingChoice {
                target: RoutingTarget::Route {
                    id: saved.routes[1].id,
                },
                function: None,
            },
        };
        let switched = server
            .state
            .switch_routing_terminal(change.clone())
            .await
            .unwrap();
        assert_eq!(switched.catalog, saved);
        assert_eq!(switched.policy_generation, 1);
        assert_eq!(switched.last_writer.unwrap().route_id, saved.routes[0].id);
        assert_eq!(
            server
                .state
                .switch_routing_terminal(change.clone())
                .await
                .unwrap()
                .policy_generation,
            1
        );
        let mut stale = change;
        stale.operation_id = OperationId::new();
        assert_eq!(
            server
                .state
                .switch_routing_terminal(stale)
                .await
                .unwrap_err()
                .code,
            vibe_protocol::ErrorCode::Conflict
        );
        text(&server, &terminal, "synthetic-product-second").await;
        tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                let status = server
                    .state
                    .routing_terminal_status(query.clone())
                    .await
                    .unwrap()
                    .unwrap();
                if status
                    .last_writer
                    .as_ref()
                    .is_some_and(|w| w.route_id == saved.routes[1].id)
                {
                    assert_eq!(status.thread_id, first.thread_id);
                    break;
                }
                pump(&server, &terminal, &mut sequence, &mut screen).await;
            }
        })
        .await
        .unwrap();
    };
    // Preserve cleanup on assertion failures/timeouts as well as successful native runs.
    let outcome = std::panic::AssertUnwindSafe(experiment)
        .catch_unwind()
        .await;
    let end = server
        .state
        .end_terminal(TerminalEndRequest {
            operation_id: OperationId::new(),
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
        })
        .await;
    server.state.managed_routing.lock().await.shutdown().await;
    if let Err(error) = outcome {
        std::panic::resume_unwind(error);
    }
    assert!(end.is_ok());
    assert_eq!(primary.count(), 1);
    assert_eq!(backup.count(), 1);
    assert!(
        backup.state.seen.lock().unwrap()[0].body["input"]
            .to_string()
            .contains("synthetic-product-first")
    );
    primary.close().await;
    backup.close().await;
}
