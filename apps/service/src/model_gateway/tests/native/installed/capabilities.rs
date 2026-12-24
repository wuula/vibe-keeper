use super::*;

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; capability intersection, fake loopback models only"]
async fn installed_codex_uses_common_context_and_effort_through_quota_fallback() {
    let primary = Fake::new(Mode::Native { tool_once: false }).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let mut profiles = synthetic_profiles(&gateway);
    profiles[0].reasoning_efforts = Some(vec!["low".to_owned(), "medium".to_owned()]);
    profiles[1].reasoning_efforts = Some(vec!["medium".to_owned(), "high".to_owned()]);
    let catalog = vibe_integrations::CodexRoutingCatalog::compile(
        CODEX_ROUTING_VERSION,
        SYNTHETIC_NATIVE_MODEL,
        profiles,
    )
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let prepared = gateway
        .prepare_codex_launch(
            vibe_platform::ModelConfigFiles::new(work.join("configs")),
            CodexLaunchSpec {
                executable: executable("VK_ROUTING_CODEX"),
                working_directory: work.clone(),
                user_home: work.clone(),
                model: SYNTHETIC_NATIVE_MODEL.to_owned(),
                catalog,
                operation: vibe_protocol::OperationId::new(),
            },
        )
        .await
        .unwrap();
    let mut native = Rpc {
        connection: prepared.spawn().await.unwrap(),
    };
    assert_effective_capabilities(&mut native, &work).await;
    let result = native
        .call(
            "thread/start",
            json!({"cwd":work,"approvalPolicy":"never","sandbox":"read-only"}),
        )
        .await;
    let thread = result["thread"]["id"].as_str().unwrap().parse().unwrap();
    assert_unsupported_overrides(&mut native, thread).await;
    assert_eq!(primary.count() + backup.count(), 0);
    let (first, _) = native
        .turn(
            thread,
            &gateway,
            &turn(WireApi::Responses),
            "synthetic-capability-first",
        )
        .await;
    assert_eq!(first.writer.unwrap().route, RouteId(1));
    primary.mode(Mode::Error(429, "insufficient_quota"));
    let (second, _) = native
        .turn(
            thread,
            &gateway,
            &turn(WireApi::Responses),
            "synthetic-capability-second",
        )
        .await;
    assert_eq!(second.attempts.len(), 2);
    assert_eq!(second.writer.unwrap().route, RouteId(2));
    for upstream in [&primary, &backup] {
        for request in upstream.state.seen.lock().unwrap().iter() {
            assert_eq!(request.body["reasoning"]["effort"], "medium");
            assert_eq!(request.body["parallel_tool_calls"], false);
        }
    }
    assert!(
        backup.state.seen.lock().unwrap()[0].body["input"]
            .to_string()
            .contains("synthetic-capability-first")
    );
    native.close().await;
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

async fn assert_effective_capabilities(native: &mut Rpc, work: &Path) {
    let effective = native
        .call("config/read", json!({"cwd":work,"includeLayers":false}))
        .await;
    assert_eq!(effective["config"]["model_context_window"], 64_000);
    assert_eq!(
        effective["config"]["model_auto_compact_token_limit"],
        51_200
    );
    assert_eq!(effective["config"]["model_reasoning_effort"], "medium");
}

async fn assert_unsupported_overrides(native: &mut Rpc, thread: uuid::Uuid) {
    for (key, value) in [
        ("effort", json!("high")),
        ("effort", json!("low")),
        ("summary", json!("auto")),
        ("serviceTierForTurn", json!("fast")),
    ] {
        assert_eq!(
            native
                .connection
                .start_turn(
                    thread,
                    json!({"threadId":thread,key:value,"input":[]}),
                    &turn(WireApi::Responses)
                )
                .await
                .unwrap_err(),
            NativeConnectionError::Unsupported
        );
    }
}
