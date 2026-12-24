use super::*;
use crate::model_gateway::{CodexJournalError, CodexJournaledConnection};
use vibe_storage::{Database, RoutingRunPhase, RoutingRunRepository};

struct JournalRpc {
    connection: CodexJournaledConnection,
}
impl JournalRpc {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.connection.request(method, params).await.unwrap();
        loop {
            let event = self.connection.next().await.unwrap();
            if event.message.get("id") == Some(&json!(id)) && event.message.get("method").is_none()
            {
                assert!(event.message.get("error").is_none());
                return event.message["result"].clone();
            }
        }
    }
    async fn turn(&mut self, thread: uuid::Uuid, marker: &str) -> TurnReceipt {
        self.connection.start_turn(thread, json!({"threadId":thread,"input":[{"type":"text","text":marker,"text_elements":[]}]}), &turn(WireApi::Responses)).await.unwrap();
        loop {
            let event = self.connection.next().await.unwrap();
            match event.progress {
                CodexNativeProgress::TurnFinished { receipt, .. } => {
                    assert_eq!(
                        receipt.phase,
                        TransportPhase::Finished(TurnOutcome::Completed)
                    );
                    return receipt;
                }
                CodexNativeProgress::StartRejected => panic!("start rejected"),
                CodexNativeProgress::Callback(callback) => {
                    self.connection.reply(callback, json!({"success":true,"contentItems":[{"type":"inputText","text":"journal-tool-marker"}]})).await.unwrap();
                }
                _ => {}
            }
        }
    }
}
async fn prepared(
    gateway: &RunningGateway,
    work: &Path,
    operation: vibe_protocol::OperationId,
) -> PreparedCodexLaunch {
    gateway
        .prepare_codex_launch(
            vibe_platform::ModelConfigFiles::new(work.join("configs")),
            CodexLaunchSpec {
                executable: executable("VK_ROUTING_CODEX"),
                working_directory: work.to_owned(),
                user_home: work.to_owned(),
                model: SYNTHETIC_NATIVE_MODEL.into(),
                catalog: synthetic_catalog(gateway),
                operation,
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; journaled owned lifecycle, fake loopback models only"]
#[allow(
    clippy::too_many_lines,
    reason = "One integration transaction keeps its fault and recovery assertions together"
)]
async fn installed_codex_journaled_tool_turn_stop_checkpoint_reopen_and_resume() {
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
    let path = work.join("state.sqlite");
    let operation = vibe_protocol::OperationId::new();
    let mut native = JournalRpc {
        connection: prepared(&first, &work, operation)
            .await
            .spawn_journaled(Database::open(&path).unwrap())
            .await
            .unwrap(),
    };
    let result = native.call("thread/start",json!({"approvalPolicy":"never","sandbox":"read-only","dynamicTools":[{"name":"read_probe","description":"Read marker","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}]})).await;
    let thread = result["thread"]["id"].as_str().unwrap().parse().unwrap();
    let receipt = native.turn(thread, "journal-first-input").await;
    assert_eq!(receipt.completed_responses, 2);
    primary.mode(Mode::Error(429, "insufficient_quota"));
    assert_eq!(
        native
            .turn(thread, "journal-fallback-input")
            .await
            .writer
            .unwrap()
            .route,
        RouteId(2)
    );
    let stopped = native.connection.shutdown_for_resume().await.unwrap();
    stopped.persist(&Database::open(&path).unwrap()).unwrap();
    first.shutdown().await;
    let next = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let stopped = next
        .claim_codex_checkpoint(
            &Database::open(&path).unwrap(),
            &vibe_platform::ModelConfigFiles::new(work.join("configs")),
            CodexLaunchSpec {
                executable: executable("VK_ROUTING_CODEX"),
                working_directory: work.clone(),
                user_home: work.clone(),
                model: SYNTHETIC_NATIVE_MODEL.into(),
                catalog: synthetic_catalog(&next),
                operation,
            },
        )
        .unwrap();
    let launch = next
        .prepare_codex_resume(stopped, synthetic_catalog(&next))
        .await
        .unwrap();
    let mut native = JournalRpc {
        connection: launch
            .spawn_journaled(Database::open(&path).unwrap())
            .await
            .unwrap(),
    };
    assert_eq!(
        native
            .call("thread/resume", json!({"threadId":thread}))
            .await["thread"]["id"],
        thread.to_string()
    );
    let before = primary.count();
    assert_eq!(
        native
            .turn(thread, "journal-after-reopen")
            .await
            .writer
            .unwrap()
            .route,
        RouteId(2)
    );
    assert_eq!(primary.count(), before);
    {
        let seen = backup.state.seen.lock().unwrap();
        let history = seen.last().unwrap().body["input"].to_string();
        for marker in [
            "journal-first-input",
            "journal-fallback-input",
            "journal-tool-marker",
            "journal-after-reopen",
        ] {
            assert!(history.contains(marker));
        }
    }
    let stopped = native.connection.shutdown_for_resume().await.unwrap();
    let launch = next
        .prepare_codex_resume(stopped, synthetic_catalog(&next))
        .await
        .unwrap();
    // A journaled owned stop cannot escape through the older unjournaled spawn API.
    assert_eq!(
        launch.spawn().await.unwrap_err(),
        CodexLaunchError::Checkpoint
    );
    next.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; journaled unknown/cancel barrier, fake loopback model only"]
async fn installed_codex_cancelled_read_and_failed_terminal_commit_cannot_resume() {
    for fail_storage in [false, true] {
        let upstream = Fake::new(Mode::Native { tool_once: false }).await;
        let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
        let root = tempfile::tempdir().unwrap();
        let work = root.path().canonicalize().unwrap();
        let path = work.join("state.sqlite");
        let operation = vibe_protocol::OperationId::new();
        let mut native = JournalRpc {
            connection: prepared(&gateway, &work, operation)
                .await
                .spawn_journaled(Database::open(&path).unwrap())
                .await
                .unwrap(),
        };
        let thread = native
            .call(
                "thread/start",
                json!({"approvalPolicy":"never","sandbox":"read-only"}),
            )
            .await["thread"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        native.connection.start_turn(thread, json!({"threadId":thread,"input":[{"type":"text","text":"synthetic-unknown","text_elements":[]}]}), &turn(WireApi::Responses)).await.unwrap();
        if fail_storage {
            rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER deny_run_commit BEFORE UPDATE ON settings BEGIN SELECT RAISE(FAIL,'synthetic'); END;").unwrap();
            loop {
                if let Err(error) = native.connection.next().await {
                    assert_eq!(error, CodexJournalError::Storage);
                    break;
                }
            }
        } else {
            // Drain the complete turn first; a cancelled idle read still destroys this owner.
            loop {
                if matches!(
                    native.connection.next().await.unwrap().progress,
                    CodexNativeProgress::TurnFinished { .. }
                ) {
                    break;
                }
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(10), native.connection.next())
                    .await
                    .is_err()
            );
        }
        assert!(native.connection.shutdown_for_resume().await.is_err());
        let db = Database::open(&path).unwrap();
        let saved = RoutingRunRepository::new(&db)
            .get(operation.as_uuid())
            .unwrap()
            .unwrap();
        assert_eq!(
            saved.phase,
            if fail_storage {
                RoutingRunPhase::Unknown
            } else {
                RoutingRunPhase::Idle
            }
        );
        assert!(
            RoutingRunRepository::new(&db)
                .launch(operation.as_uuid(), Some(saved.generation))
                .is_err()
        );
        assert_eq!(gateway.stats().grants, 0);
        gateway.shutdown().await;
        upstream.close().await;
    }
}
