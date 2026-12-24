use super::*;

async fn start_owned(gateway: &RunningGateway, work: &Path) -> (Rpc, uuid::Uuid, PathBuf) {
    let prepared = gateway
        .prepare_codex_launch(
            vibe_platform::ModelConfigFiles::new(work.join("configs")),
            CodexLaunchSpec {
                executable: executable("VK_ROUTING_CODEX"),
                working_directory: work.to_owned(),
                user_home: work.to_owned(),
                model: SYNTHETIC_NATIVE_MODEL.into(),
                catalog: synthetic_catalog(gateway),
                operation: vibe_protocol::OperationId::new(),
            },
        )
        .await
        .unwrap();
    let home = prepared.home().to_owned();
    let mut native = Rpc {
        connection: prepared.spawn().await.unwrap(),
    };
    let result=native.call("thread/start",json!({"approvalPolicy":"never","sandbox":"read-only","dynamicTools":[{"name":"read_probe","description":"Read a synthetic marker","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}]})).await;
    (
        native,
        result["thread"]["id"].as_str().unwrap().parse().unwrap(),
        home,
    )
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; owned stop/resume and exact writer, fake models only"]
async fn installed_codex_stop_resume_keeps_tool_history_and_pins_actual_fallback_writer() {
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
    let (mut native, thread, home) = start_owned(&first, &work).await;
    let original = std::fs::read(home.join("config.toml")).unwrap();
    native
        .turn(
            thread,
            &first,
            &turn(WireApi::Responses),
            "synthetic-before-stop-first",
        )
        .await;
    primary.mode(Mode::Error(429, "insufficient_quota"));
    let (receipt, calls) = native
        .turn(
            thread,
            &first,
            &turn(WireApi::Responses),
            "synthetic-before-stop-fallback",
        )
        .await;
    assert_eq!(calls, 1);
    assert_eq!(receipt.writer.unwrap().route, RouteId(2));
    let stopped = native.connection.shutdown_for_resume().await.unwrap();
    assert!(!format!("{stopped:?}").contains(home.to_str().unwrap()));
    assert_eq!(first.stats().grants, 0);
    first.shutdown().await;
    primary.mode(Mode::Native { tool_once: false });
    backup.mode(Mode::Native { tool_once: true });
    let next = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![FunctionBinding {
            function: Function::Review,
            target: Target::Route(RouteId(1)),
        }],
    )
    .await;
    let mut native = reopen_owned(&next, stopped, &home, thread).await;
    assert_eq!(std::fs::read(home.join("config.toml")).unwrap(), original);
    let mut review = turn(WireApi::Responses);
    review.function = Some(Function::Review);
    assert_eq!(
        native
            .connection
            .start_turn(thread, json!({"threadId":thread,"input":[]}), &review)
            .await
            .unwrap_err(),
        NativeConnectionError::Authorization
    );
    let primary_before = primary.count();
    let (receipt, calls) = native
        .turn(
            thread,
            &next,
            &turn(WireApi::Responses),
            "synthetic-after-stop",
        )
        .await;
    assert_eq!(calls, 1);
    assert_eq!(receipt.writer.unwrap().route, RouteId(2));
    assert_eq!(primary.count(), primary_before);
    assert_restored_input(&backup);
    let stopped = native.connection.shutdown_for_resume().await.unwrap();
    next.shutdown().await;
    let changed = gateway_with(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
        |routes| {
            routes[1].route.config.revision += 1;
        },
    )
    .await;
    assert_eq!(
        changed
            .prepare_codex_resume(stopped, synthetic_catalog(&changed))
            .await
            .unwrap_err(),
        CodexLaunchError::InvalidPlan
    );
    assert_eq!(changed.stats().grants, 0);
    assert_eq!(std::fs::read(home.join("config.toml")).unwrap(), original);
    changed.shutdown().await;
    primary.close().await;
    backup.close().await;
}

async fn reopen_owned(
    gateway: &RunningGateway,
    stopped: crate::model_gateway::StoppedCodexSession,
    home: &Path,
    thread: uuid::Uuid,
) -> Rpc {
    let prepared = gateway
        .prepare_codex_resume(stopped, synthetic_catalog(gateway))
        .await
        .unwrap();
    assert_eq!(prepared.home(), home);
    let mut native = Rpc {
        connection: prepared.spawn().await.unwrap(),
    };
    let result = native
        .call("thread/resume", json!({"threadId":thread}))
        .await;
    assert_eq!(result["thread"]["id"], thread.to_string());
    assert_eq!(result["model"], SYNTHETIC_NATIVE_MODEL);
    native
}

fn assert_restored_input(backup: &Fake) {
    let seen = backup.state.seen.lock().unwrap();
    let history = seen.last().unwrap().body["input"].to_string();
    for marker in [
        "synthetic-before-stop-first",
        "synthetic-before-stop-fallback",
        "native-tool-marker",
        "synthetic-after-stop",
    ] {
        assert!(history.contains(marker), "{marker}");
    }
    assert_eq!(
        seen.last().unwrap().headers["authorization"],
        "Bearer fake-upstream-key-2"
    );
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; stopped capability/file drift, fake models only"]
async fn installed_codex_stopped_capability_drift_and_attachment_changes_fail_before_resume() {
    for tamper in [false, true] {
        let upstream = Fake::new(Mode::Native { tool_once: false }).await;
        let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
        let root = tempfile::tempdir().unwrap();
        let work = root.path().canonicalize().unwrap();
        let (mut native, thread, home) = start_owned(&gateway, &work).await;
        native
            .turn(
                thread,
                &gateway,
                &turn(WireApi::Responses),
                "synthetic-checkpoint",
            )
            .await;
        let stopped = native.connection.shutdown_for_resume().await.unwrap();
        let mut profiles = synthetic_profiles(&gateway);
        let expected = if tamper {
            std::fs::write(
                home.join("model-catalog.json"),
                "synthetic changed attachment",
            )
            .unwrap();
            CodexLaunchError::Filesystem
        } else {
            profiles[0].parallel_tools = false;
            CodexLaunchError::InvalidPlan
        };
        let catalog = vibe_integrations::CodexRoutingCatalog::compile(
            CODEX_ROUTING_VERSION,
            SYNTHETIC_NATIVE_MODEL,
            profiles,
        )
        .unwrap();
        if !tamper {
            assert_eq!(catalog.encoded(), synthetic_catalog(&gateway).encoded());
        }
        assert_eq!(
            gateway
                .prepare_codex_resume(stopped, catalog)
                .await
                .unwrap_err(),
            expected
        );
        assert_eq!(gateway.stats().grants, 0);
        assert_eq!(upstream.count(), 1);
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; restored quota never replays at another source"]
async fn installed_codex_restored_writer_quota_cannot_fall_back_to_another_source() {
    let primary = Fake::new(Mode::Native { tool_once: false }).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let (mut native, thread, _) = start_owned(&gateway, &work).await;
    native
        .turn(
            thread,
            &gateway,
            &turn(WireApi::Responses),
            "synthetic-before-quota",
        )
        .await;
    let stopped = native.connection.shutdown_for_resume().await.unwrap();
    let prepared = gateway
        .prepare_codex_resume(stopped, synthetic_catalog(&gateway))
        .await
        .unwrap();
    let mut native = Rpc {
        connection: prepared.spawn().await.unwrap(),
    };
    native
        .call("thread/resume", json!({"threadId":thread}))
        .await;
    primary.mode(Mode::Error(429, "insufficient_quota"));
    native.connection.start_turn(thread,json!({"threadId":thread,"input":[{"type":"text","text":"synthetic-restored-quota","text_elements":[]}]}),&turn(WireApi::Responses)).await.unwrap();
    let receipt = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let CodexNativeProgress::TurnFinished { receipt, .. } =
                native.connection.next().await.unwrap().progress
            {
                break receipt;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(receipt.phase, TransportPhase::Finished(TurnOutcome::Failed));
    assert_eq!(primary.count(), 2);
    assert_eq!(backup.count(), 0);
    assert_eq!(
        native.connection.shutdown_for_resume().await.unwrap_err(),
        NativeConnectionError::Authorization
    );
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

mod durable;
mod journal;
mod replay;
