use super::*;

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; verified replay across owned backends, fake models only"]
async fn installed_codex_verified_replay_resume_switches_source_with_complete_tool_history() {
    replay_case(false).await;
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; verified replay quota fallback, fake models only"]
async fn installed_codex_verified_replay_resume_allows_quota_fallback_before_commit() {
    replay_case(true).await;
}

async fn replay_case(quota: bool) {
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
    let (receipt, calls) = native
        .turn(
            thread,
            &first,
            &turn(WireApi::Responses),
            "synthetic-before-verified-replay",
        )
        .await;
    assert_eq!(calls, 1);
    assert_eq!(receipt.writer.unwrap().route, RouteId(1));
    let stopped = native.connection.shutdown_for_resume().await.unwrap();
    first.shutdown().await;
    let next = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        if quota {
            vec![]
        } else {
            vec![FunctionBinding {
                function: Function::Review,
                target: Target::Route(RouteId(2)),
            }]
        },
    )
    .await;
    let prepared = next
        .prepare_codex_replay_resume(stopped, synthetic_catalog(&next))
        .await
        .unwrap();
    assert_eq!(prepared.home(), home);
    let mut native = Rpc {
        connection: prepared.spawn().await.unwrap(),
    };
    native
        .call("thread/resume", json!({"threadId":thread}))
        .await;
    let mut review = turn(WireApi::Responses);
    review.function = Some(Function::Review);
    if quota {
        primary.mode(Mode::Error(429, "insufficient_quota"));
    }
    let before = primary.count();
    let (receipt, calls) = native
        .turn(thread, &next, &review, "synthetic-after-verified-replay")
        .await;
    assert_eq!(receipt.writer.unwrap().route, RouteId(2));
    assert_eq!(calls, 1);
    assert_eq!(primary.count(), before + usize::from(quota));
    assert_eq!(receipt.attempts.len(), if quota { 2 } else { 1 });
    {
        let seen = backup.state.seen.lock().unwrap();
        let history = seen[0].body["input"].to_string();
        assert!(
            history.contains("synthetic-before-verified-replay")
                && history.contains("native-tool-marker")
                && history.contains("synthetic-after-verified-replay")
        );
    }
    assert_eq!(std::fs::read(home.join("config.toml")).unwrap(), original);
    native.close().await;
    next.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[derive(Clone, Copy, Debug)]
enum Drift {
    RemovedMessage,
    ChangedMessage,
    ChangedTool,
}

// Only touches the synthetic rollout belonging to the just-stopped test backend.
fn change_owned_rollout(home: &Path, thread: uuid::Uuid, drift: Drift) {
    fn collect(path: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                collect(&entry.path(), files);
            } else {
                files.push(entry.path());
            }
        }
    }
    let mut files = Vec::new();
    collect(&home.join("sessions"), &mut files);
    let files: Vec<_> = files
        .into_iter()
        .filter(|path| path.to_string_lossy().ends_with(&format!("{thread}.jsonl")))
        .collect();
    assert_eq!(files.len(), 1);
    let path = &files[0];
    let raw = std::fs::read_to_string(path).unwrap();
    let mut changed = 0;
    let mut output = String::new();
    for line in raw.lines() {
        let mut record: Value = serde_json::from_str(line).unwrap();
        let message = record["type"] == "response_item"
            && record["payload"]["role"] == "user"
            && record["payload"]
                .to_string()
                .contains("synthetic-drift-seed");
        match drift {
            Drift::RemovedMessage if message => {
                changed += 1;
                continue;
            }
            Drift::ChangedMessage if message => {
                record["payload"]["content"][0]["text"] = json!("synthetic-modified");
                changed += 1;
            }
            Drift::ChangedTool if record["type"] == "session_meta" => {
                let tools = record["payload"]["dynamic_tools"].as_array_mut().unwrap();
                assert_eq!(tools[0]["name"], "read_probe");
                tools[0]["description"] = json!("Changed synthetic definition");
                changed += 1;
            }
            _ => {}
        }
        writeln!(output, "{record}").unwrap();
    }
    assert_eq!(changed, 1, "{drift:?}");
    std::fs::write(path, output).unwrap();
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; synthetic rollout drift must never reach an upstream"]
async fn installed_codex_verified_replay_blocks_deleted_changed_history_and_tool_drift() {
    for drift in [
        Drift::RemovedMessage,
        Drift::ChangedMessage,
        Drift::ChangedTool,
    ] {
        let primary = Fake::new(Mode::Native { tool_once: true }).await;
        let backup = Fake::new(Mode::Native { tool_once: false }).await;
        let gateway = gateway(
            &[&primary, &backup],
            WireApi::Responses,
            Limits::default(),
            vec![FunctionBinding {
                function: Function::Review,
                target: Target::Route(RouteId(2)),
            }],
        )
        .await;
        let root = tempfile::tempdir().unwrap();
        let work = root.path().canonicalize().unwrap();
        let (mut native, thread, home) = start_owned(&gateway, &work).await;
        native
            .turn(
                thread,
                &gateway,
                &turn(WireApi::Responses),
                "synthetic-drift-seed",
            )
            .await;
        let stopped = native.connection.shutdown_for_resume().await.unwrap();
        change_owned_rollout(&home, thread, drift);
        let prepared = gateway
            .prepare_codex_replay_resume(stopped, synthetic_catalog(&gateway))
            .await
            .unwrap();
        let mut native = Rpc {
            connection: prepared.spawn().await.unwrap(),
        };
        native
            .call("thread/resume", json!({"threadId":thread}))
            .await;
        let before = primary.count();
        let mut review = turn(WireApi::Responses);
        review.function = Some(Function::Review);
        native.connection.start_turn(thread,
            json!({"threadId":thread,"input":[{"type":"text","text":"synthetic-after-drift","text_elements":[]}]}), &review).await.unwrap();
        let receipt = tokio::time::timeout(Duration::from_secs(10), async {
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
        assert_eq!(
            receipt.phase,
            TransportPhase::Finished(TurnOutcome::Failed),
            "{drift:?}"
        );
        assert!(
            receipt.attempts.is_empty() && receipt.writer.is_none(),
            "{drift:?}"
        );
        assert_eq!(primary.count(), before, "{drift:?}");
        assert_eq!(backup.count(), 0, "{drift:?}");
        assert_eq!(
            native.connection.shutdown_for_resume().await.unwrap_err(),
            NativeConnectionError::Authorization
        );
        assert_eq!(gateway.stats().grants, 0);
        gateway.shutdown().await;
        primary.close().await;
        backup.close().await;
    }
}
