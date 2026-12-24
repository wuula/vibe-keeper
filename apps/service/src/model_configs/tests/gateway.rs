use super::*;
use crate::model_gateway::{GatewayError, GatewaySpec, Limits, RouteSpec};
use vibe_model_router::{
    Capabilities, FallbackPolicy, Group, GroupId, History, RouteId, Target, TurnRequest, WireApi,
};

fn spec(summary: &ModelConfigSummary) -> GatewaySpec {
    GatewaySpec {
        routes: vec![RouteSpec {
            id: RouteId(1),
            config: ModelConfigSelection {
                config_id: summary.config_id,
                revision: summary.revision,
            },
            tool: summary.tool,
            capabilities: Capabilities {
                tools: true,
                images: false,
            },
        }],
        groups: vec![Group {
            id: GroupId(1),
            members: vec![RouteId(1)],
            fallback: FallbackPolicy::default(),
        }],
        bindings: vec![],
        max_concurrent_turns: 16,
    }
}

fn request(api: WireApi) -> TurnRequest {
    TurnRequest {
        target: Target::Group(GroupId(1)),
        function: None,
        api,
        required: Capabilities::default(),
        history: History::Portable,
    }
}

#[tokio::test]
async fn gateway_saved_configs_resolve_exact_native_protocol_and_keep_launchers_untouched() {
    let (_dir, _config, server, _owner, _) = fixture().await;
    for (tool, api, other) in [
        (ToolKind::Codex, WireApi::Responses, WireApi::Messages),
        (ToolKind::Claude, WireApi::Messages, WireApi::Responses),
    ] {
        let saved = server.state.save_model_config(draft(tool)).await.unwrap();
        let before = server
            .state
            .read_model_config(saved.summary.config_id)
            .await
            .unwrap();
        let gateway = server
            .prepare_model_gateway(spec(&saved.summary), Limits::default())
            .await
            .unwrap()
            .start()
            .await
            .unwrap();
        let lease = gateway.grant_turn(&request(api)).unwrap();
        assert!(gateway.grant_turn(&request(other)).is_err());
        assert_eq!(
            server
                .state
                .read_model_config(saved.summary.config_id)
                .await
                .unwrap(),
            before
        );
        assert!(server.state.recorded_spawns().is_empty());
        drop(lease);
        gateway.shutdown().await;
    }
}

#[tokio::test]
async fn gateway_rejects_stale_tool_mismatch_deleted_and_missing_private_source() {
    let (_dir, _config, server, _, _) = fixture().await;
    let saved = server
        .state
        .save_model_config(draft(ToolKind::Codex))
        .await
        .unwrap();
    let mut stale = spec(&saved.summary);
    stale.routes[0].config.revision = Revision::new(999);
    assert_eq!(
        server
            .prepare_model_gateway(stale, Limits::default())
            .await
            .err()
            .unwrap(),
        GatewayError::ConfigurationChanged
    );
    let mut wrong = spec(&saved.summary);
    wrong.routes[0].tool = ToolKind::Claude;
    assert_eq!(
        server
            .prepare_model_gateway(wrong, Limits::default())
            .await
            .err()
            .unwrap(),
        GatewayError::ConfigurationChanged
    );
    let record = server
        .state
        .model_config_record(saved.summary.config_id)
        .unwrap();
    server
        .state
        .model_config_files
        .remove(record.content_id)
        .unwrap();
    assert_eq!(
        server
            .prepare_model_gateway(spec(&saved.summary), Limits::default())
            .await
            .err()
            .unwrap(),
        GatewayError::ConfigurationUnavailable
    );
    server
        .state
        .remove_model_config(ModelConfigRemoveRequest {
            config_id: saved.summary.config_id,
            expected_revision: saved.summary.revision,
        })
        .await
        .unwrap();
    assert_eq!(
        server
            .prepare_model_gateway(spec(&saved.summary), Limits::default())
            .await
            .err()
            .unwrap(),
        GatewayError::ConfigurationUnavailable
    );
}

#[tokio::test]
async fn gateway_never_discards_advanced_behavior_when_simple_projection_exists() {
    let (_dir, _config, server, _, _) = fixture().await;
    for tool in [ToolKind::Codex, ToolKind::Claude] {
        let saved = server.state.save_model_config(draft(tool)).await.unwrap();
        let mut raw = saved.content.config;
        if tool == ToolKind::Codex {
            raw.push_str("\n[features]\ncustom_feature = true\n");
        } else {
            let mut value: Value = serde_json::from_str(&raw).unwrap();
            value["permissions"] = serde_json::json!({"deny":["Read(private)"]});
            raw = value.to_string();
        }
        let advanced = server
            .state
            .save_model_config(ModelConfigSaveRequest {
                config_id: saved.summary.config_id,
                expected_revision: Some(saved.summary.revision),
                name: "owned-test".into(),
                mode: ModelConfigMode::Advanced,
                content: ModelConfigPreviewRequest {
                    tool,
                    config: raw,
                    simple: None,
                },
            })
            .await
            .unwrap();
        assert!(advanced.content.simple.is_some());
        assert_eq!(
            server
                .prepare_model_gateway(spec(&advanced.summary), Limits::default())
                .await
                .err()
                .unwrap(),
            GatewayError::UnsupportedConfiguration
        );
    }
}

#[tokio::test]
async fn gateway_prepared_snapshot_survives_source_edit_and_deletion() {
    let (_dir, _config, server, _, _) = fixture().await;
    let saved = server
        .state
        .save_model_config(draft(ToolKind::Codex))
        .await
        .unwrap();
    let prepared = server
        .prepare_model_gateway(spec(&saved.summary), Limits::default())
        .await
        .unwrap();
    let mut update = draft(ToolKind::Codex);
    update.config_id = saved.summary.config_id;
    update.expected_revision = Some(saved.summary.revision);
    update.content.simple.as_mut().unwrap().model = "changed-model".into();
    let updated = server.state.save_model_config(update).await.unwrap();
    assert_eq!(
        server
            .prepare_model_gateway(spec(&saved.summary), Limits::default())
            .await
            .err()
            .unwrap(),
        GatewayError::ConfigurationChanged
    );
    server
        .state
        .remove_model_config(ModelConfigRemoveRequest {
            config_id: updated.summary.config_id,
            expected_revision: updated.summary.revision,
        })
        .await
        .unwrap();
    let gateway = prepared.start().await.unwrap();
    let lease = gateway.grant_turn(&request(WireApi::Responses)).unwrap();
    drop(lease);
    gateway.shutdown().await;
}

#[tokio::test]
async fn gateway_private_source_limit_and_metadata_model_mismatch_fail_closed() {
    let (_dir, config, server, _, _) = fixture().await;
    let saved = server
        .state
        .save_model_config(draft(ToolKind::Codex))
        .await
        .unwrap();
    let record = server
        .state
        .model_config_record(saved.summary.config_id)
        .unwrap();
    let path = config
        .state_root()
        .join("model-configs/files")
        .join(record.content_id.to_string());
    std::fs::write(&path, "x".repeat(vibe_protocol::MAX_MODEL_CONFIG_BYTES + 1)).unwrap();
    assert_eq!(
        server
            .prepare_model_gateway(spec(&saved.summary), Limits::default())
            .await
            .err()
            .unwrap(),
        GatewayError::ConfigurationUnavailable
    );
    std::fs::write(
        &path,
        saved
            .content
            .config
            .replace("test-selected-model", "externally-changed-model"),
    )
    .unwrap();
    assert_eq!(
        server
            .prepare_model_gateway(spec(&saved.summary), Limits::default())
            .await
            .err()
            .unwrap(),
        GatewayError::ConfigurationChanged
    );
}
