use super::*;
use std::sync::Arc;
use vibe_protocol::{
    ErrorCode, ModelConfigMode, ModelConfigPreviewRequest, ModelConfigSaveRequest,
    ModelConfigSelection, Revision, RoutingRoute, RoutingSourceContract, SimpleModelConfig,
};

async fn fixture() -> (tempfile::TempDir, crate::ServiceServer) {
    let root = tempfile::tempdir().unwrap();
    let config = crate::ServiceConfig::isolated(
        root.path().join("state"),
        crate::LocalEndpoint::parse("routing-catalog-test").unwrap(),
    );
    let platform = Arc::new(vibe_platform::testing::FakePlatform::new());
    let server =
        crate::ServiceServer::bind_with_platforms(platform.clone(), &config, platform.clone())
            .await
            .unwrap();
    (root, server)
}
async fn policy(server: &crate::ServiceServer, tool: ToolKind) -> RoutingCatalog {
    let saved = server
        .state
        .save_model_config(ModelConfigSaveRequest {
            config_id: uuid::Uuid::new_v4(),
            expected_revision: None,
            name: "Synthetic saved source".into(),
            mode: ModelConfigMode::Simple,
            content: ModelConfigPreviewRequest {
                tool,
                config: String::new(),
                simple: Some(SimpleModelConfig {
                    url: "https://synthetic.invalid/v1".into(),
                    api_key: "synthetic-private-key".into(),
                    model: "synthetic-model".into(),
                }),
            },
        })
        .await
        .unwrap();
    RoutingCatalog {
        codex_instructions: "Synthetic common tool contract".into(),
        claude_instructions: "Synthetic common tool contract".into(),
        routes: vec![RoutingRoute {
            id: uuid::Uuid::new_v4(),
            name: "Synthetic route".into(),
            tool,
            config: ModelConfigSelection {
                config_id: saved.summary.config_id,
                revision: saved.summary.revision,
            },
            model: saved.summary.model.unwrap(),
            contract: RoutingSourceContract {
                user_declared: true,
                function_tools: true,
                context_window: 64000,
                output_truncation_bytes: 10000,
            },
        }],
        ..RoutingCatalog::default()
    }
}
#[tokio::test]
async fn save_resolves_exact_sources_without_starting_gateway_and_preserves_active_snapshot() {
    let (_root, server) = fixture().await;
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let mut catalog = policy(&server, tool).await;
        catalog.revision = server.state.routing_catalog().unwrap().revision;
        let saved = server
            .state
            .save_routing_catalog(RoutingCatalogSave {
                expected_revision: catalog.revision,
                catalog: catalog.clone(),
            })
            .await
            .unwrap();
        assert_eq!(saved.routes[0].config.revision, Revision::INITIAL);
        assert_eq!(server.state.routing_catalog().unwrap(), saved);
        assert!(
            !serde_json::to_string(&saved)
                .unwrap()
                .contains("synthetic-private-key")
        );
        assert!(
            server
                .state
                .managed_routing
                .lock()
                .await
                .gateway_stats()
                .is_none()
        );
        assert_eq!(
            server
                .state
                .save_routing_catalog(RoutingCatalogSave {
                    expected_revision: catalog.revision,
                    catalog
                })
                .await
                .unwrap_err()
                .code,
            ErrorCode::StaleTarget
        );
    }
}
#[tokio::test]
async fn changed_revision_or_model_and_missing_source_are_rejected_without_overwriting_policy() {
    let (_root, server) = fixture().await;
    let original = policy(&server, ToolKind::Codex).await;
    let mut drift = original.clone();
    drift.routes[0].config.revision = Revision::new(1);
    for catalog in [
        drift,
        {
            let mut c = original.clone();
            c.routes[0].model = "changed-model".into();
            c
        },
        {
            let mut c = original.clone();
            c.routes[0].config.config_id = uuid::Uuid::new_v4();
            c
        },
    ] {
        assert_eq!(
            server
                .state
                .save_routing_catalog(RoutingCatalogSave {
                    expected_revision: Revision::INITIAL,
                    catalog
                })
                .await
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        assert_eq!(
            server.state.routing_catalog().unwrap(),
            RoutingCatalog::default()
        );
    }
}
#[tokio::test]
async fn configuration_helpers_or_unknown_native_behavior_are_never_silently_discarded() {
    let (_root, server) = fixture().await;
    let mut catalog = policy(&server, ToolKind::Codex).await;
    let source = catalog.routes[0].config.clone();
    let saved = server.state.save_model_config(ModelConfigSaveRequest { config_id: source.config_id, expected_revision: Some(source.revision), name: "Synthetic advanced".into(), mode: ModelConfigMode::Advanced,
        content: ModelConfigPreviewRequest { tool: ToolKind::Codex, config: "model=\"synthetic-model\"\nmodel_provider=\"custom\"\n[model_providers.custom]\nname=\"custom\"\nbase_url=\"https://synthetic.invalid/v1\"\nwire_api=\"responses\"\nexperimental_bearer_token=\"synthetic\"\n[mcp_servers.test]\ncommand=\"synthetic\"\n".into(), simple: None } }).await.unwrap();
    catalog.routes[0].config.revision = saved.summary.revision;
    assert!(
        server
            .state
            .save_routing_catalog(RoutingCatalogSave {
                expected_revision: Revision::INITIAL,
                catalog
            })
            .await
            .is_err()
    );
    assert_eq!(
        server.state.routing_catalog().unwrap().revision,
        Revision::INITIAL
    );
}
#[tokio::test]
async fn unhandshaken_and_host_clients_cannot_read_or_save_routing_policy() {
    let (_root, server) = fixture().await;
    let host = vibe_protocol::Hello {
        component: vibe_protocol::ComponentKind::TerminalHost,
        component_version: "synthetic".into(),
        protocols: vibe_protocol::ProtocolRange::CURRENT,
        capabilities: vibe_protocol::CapabilitySet::new(vec![]).unwrap(),
    };
    for peer in [None, Some(&host)] {
        for method in [
            "model_routing.catalog.read",
            "model_routing.catalog.save",
            "model_routing.terminal.launch",
            "model_routing.terminal.status",
            "model_routing.terminal.switch",
            "model_routing.claude.attach",
            "model_routing.claude.send",
            "model_routing.claude.query",
        ] {
            let request = Request::new(method, serde_json::json!({})).unwrap();
            let Response::Failure(response) = dispatch(&request, peer, &server.state).await else {
                panic!("unauthorized catalog access");
            };
            assert_eq!(response.error.code, ErrorCode::Forbidden);
        }
    }
}

#[tokio::test]
async fn terminal_product_preflight_refuses_missing_trust_stale_catalog_and_unowned_targets() {
    let (root, server) = fixture().await;
    let catalog = policy(&server, ToolKind::Codex).await;
    let saved = server
        .state
        .save_routing_catalog(RoutingCatalogSave {
            expected_revision: Revision::INITIAL,
            catalog,
        })
        .await
        .unwrap();
    let mut request = vibe_protocol::RoutingTerminalLaunch {
        tool: ToolKind::Codex,
        operation_id: vibe_protocol::OperationId::new(),
        directory: root.path().to_owned(),
        catalog_revision: saved.revision,
        choice: vibe_protocol::RoutingChoice {
            target: vibe_protocol::RoutingTarget::Route {
                id: saved.routes[0].id,
            },
            function: None,
        },
        trust_directory: false,
    };
    assert_eq!(
        server
            .state
            .launch_routing_terminal(request.clone())
            .await
            .unwrap()
            .error
            .as_deref(),
        Some("invalid_request")
    );
    request.trust_directory = true;
    request.catalog_revision = Revision::INITIAL;
    request.operation_id = vibe_protocol::OperationId::new();
    assert_eq!(
        server
            .state
            .launch_routing_terminal(request.clone())
            .await
            .unwrap()
            .error
            .as_deref(),
        Some("conflict")
    );
    request.catalog_revision = saved.revision;
    request.choice.target = vibe_protocol::RoutingTarget::Group {
        id: uuid::Uuid::new_v4(),
    };
    request.operation_id = vibe_protocol::OperationId::new();
    assert_eq!(
        server
            .state
            .launch_routing_terminal(request)
            .await
            .unwrap()
            .error
            .as_deref(),
        Some("conflict")
    );
    assert!(
        server
            .state
            .managed_routing
            .lock()
            .await
            .gateway_stats()
            .is_none()
    );
    let target = vibe_protocol::RoutingTerminalQuery {
        terminal_id: vibe_protocol::TerminalId::new(),
        host_generation: vibe_protocol::HostGeneration::new(),
    };
    assert!(
        server
            .state
            .routing_terminal_status(target)
            .await
            .unwrap()
            .is_none()
    );
}
