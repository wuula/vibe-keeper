use super::*;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};

struct Peer {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
}
impl Peer {
    async fn send(&mut self, value: Value) {
        self.raw(&format!("{value}\n")).await;
    }
    async fn raw(&mut self, text: &str) {
        self.writer.write_all(text.as_bytes()).await.unwrap();
    }
    async fn next(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

async fn setup(gateway: &RunningGateway, capacity: usize) -> (CodexStdioConnection, Peer, String) {
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let token = lease.token().to_owned();
    let (ours, theirs) = tokio::io::duplex(capacity);
    let mut connection = CodexStdioConnection::test_stream(ours, lease);
    let (reader, writer) = tokio::io::split(theirs);
    let mut peer = Peer {
        reader: BufReader::new(reader),
        writer,
    };
    let request = connection.request(
        "initialize",
        json!({"clientInfo":{"name":"synthetic","version":"0"}}),
    );
    let read = peer.next();
    let (id, sent) = tokio::join!(request, read);
    let id = id.unwrap();
    assert_eq!(sent["id"], id);
    peer.send(json!({"id":id,"result":{}})).await;
    connection.next().await.unwrap();
    let (result, sent) = tokio::join!(connection.initialized(), peer.next());
    result.unwrap();
    assert_eq!(sent["method"], "initialized");
    (connection, peer, token)
}

fn http(
    gateway: &RunningGateway,
    token: &str,
    id: CodexRoutingIdentity,
) -> reqwest::RequestBuilder {
    client()
        .post(format!("http://{}/v1/responses", gateway.address()))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .header("x-codex-turn-metadata", metadata(id).to_string())
        .body(r#"{"model":"native-visible-model","input":"synthetic"}"#)
}

async fn start(
    connection: &mut CodexStdioConnection,
    peer: &mut Peer,
    id: CodexRoutingIdentity,
) -> u64 {
    let request = connection
        .start_turn(
            id.thread,
            json!({"threadId":id.thread,"input":[]}),
            &turn(WireApi::Responses),
        )
        .await
        .unwrap();
    let sent = peer.next().await;
    assert_eq!(sent["id"], request);
    assert_eq!(sent["method"], "turn/start");
    request
}

fn started(id: CodexRoutingIdentity) -> Value {
    json!({"method":"turn/started","params":{"threadId":id.thread,"turn":{"id":id.turn,"status":"inProgress"}}})
}
fn returned(id: CodexRoutingIdentity, request: u64) -> Value {
    json!({"id":request,"result":{"turn":{"id":id.turn,"status":"inProgress"}}})
}
fn completed(id: CodexRoutingIdentity, status: &str) -> Value {
    json!({"method":"turn/completed","params":{"threadId":id.thread,"turn":{"id":id.turn,"status":status}}})
}

async fn enroll_managed_thread(
    connection: &mut CodexStdioConnection,
    peer: &mut Peer,
    thread: uuid::Uuid,
) {
    let id = connection.request("thread/start", json!({})).await.unwrap();
    let sent = peer.next().await;
    peer.send(json!({"id":id,"result":{"thread":{"id":thread},"model":sent["params"]["model"],"modelProvider":sent["params"]["modelProvider"],"cwd":sent["params"]["cwd"]}})).await;
    connection.next().await.unwrap();
}

#[tokio::test]
async fn both_native_confirmation_orders_gate_http_and_preserve_tool_continuations() {
    for event_first in [false, true] {
        let upstream = Fake::new(Mode::Json).await;
        let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
        let (mut connection, mut peer, token) = setup(&gateway, 4096).await;
        let id = identity();
        let request = start(&mut connection, &mut peer, id).await;
        let early = http(&gateway, &token, id);
        let waiting = tokio::spawn(async move { early.send().await.unwrap() });
        eventually(|| gateway.stats().requests == 1).await;
        let frames = if event_first {
            [started(id), returned(id, request)]
        } else {
            [returned(id, request), started(id)]
        };
        peer.send(frames[0].clone()).await;
        assert!(matches!(
            connection.next().await.unwrap().progress,
            CodexNativeProgress::Unchanged
        ));
        assert_eq!(upstream.count(), 0);
        assert!(!waiting.is_finished());
        peer.send(frames[1].clone()).await;
        assert!(
            matches!(connection.next().await.unwrap().progress,CodexNativeProgress::TurnStarted(actual) if actual==id)
        );
        let response = waiting.await.unwrap();
        assert_eq!(response.status(), 200);
        drain(response).await;
        peer.send(json!({"id":"tool-1","method":"item/tool/call","params":{"tool":"synthetic"}}))
            .await;
        let event = connection.next().await.unwrap();
        assert!(!format!("{event:?}").contains("synthetic"));
        let CodexNativeProgress::Callback(callback) = event.progress else {
            panic!("callback required")
        };
        connection
            .reply(callback, json!({"synthetic":"result"}))
            .await
            .unwrap();
        assert_eq!(peer.next().await["id"], "tool-1");
        let response = http(&gateway, &token, id).send().await.unwrap();
        assert_eq!(response.status(), 200);
        drain(response).await;
        peer.send(completed(id, "completed")).await;
        let event = connection.next().await.unwrap();
        let CodexNativeProgress::TurnFinished {
            identity: actual,
            receipt,
        } = event.progress
        else {
            panic!("completion required")
        };
        assert_eq!(actual, id);
        assert_eq!(receipt.completed_responses, 2);
        assert_eq!(
            receipt.phase,
            TransportPhase::Finished(TurnOutcome::Completed)
        );
        connection.shutdown().await.unwrap();
        assert_eq!(
            http(&gateway, &token, id).send().await.unwrap().status(),
            401
        );
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[tokio::test]
async fn rejected_native_start_revokes_waiter_and_does_not_replay_or_poison_next_start() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let (mut connection, mut peer, token) = setup(&gateway, 4096).await;
    let id = identity();
    let request = start(&mut connection, &mut peer, id).await;
    let early = http(&gateway, &token, id);
    let waiting = tokio::spawn(async move { early.send().await.unwrap() });
    eventually(|| gateway.stats().requests == 1).await;
    peer.send(json!({"id":request,"error":{"code":-1,"message":"synthetic-private"}}))
        .await;
    assert!(matches!(
        connection.next().await.unwrap().progress,
        CodexNativeProgress::StartRejected
    ));
    assert_eq!(waiting.await.unwrap().status(), 401);
    assert_eq!(upstream.count(), 0);
    let next = identity();
    let request = start(&mut connection, &mut peer, next).await;
    assert!(request > 1);
    peer.send(returned(next, request)).await;
    connection.next().await.unwrap();
    peer.send(started(next)).await;
    connection.next().await.unwrap();
    peer.send(completed(next, "failed")).await;
    assert!(matches!(
        connection.next().await.unwrap().progress,
        CodexNativeProgress::TurnFinished {
            receipt: TurnReceipt {
                phase: TransportPhase::Finished(TurnOutcome::Failed),
                ..
            },
            ..
        }
    ));
    connection.shutdown().await.unwrap();
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn conflicting_duplicate_and_unowned_native_frames_fail_closed() {
    for mode in 0..7 {
        let upstream = Fake::new(Mode::Json).await;
        let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
        let (mut connection, mut peer, token) = setup(&gateway, 4096).await;
        let id = identity();
        let request = start(&mut connection, &mut peer, id).await;
        match mode {
            0=>peer.send(started(identity())).await,
            1=>{peer.send(returned(id,request)).await;connection.next().await.unwrap();peer.send(started(CodexRoutingIdentity{turn:uuid::Uuid::new_v4(),..id})).await;},
            2=>{peer.send(started(id)).await;connection.next().await.unwrap();peer.send(started(id)).await;},
            3=>peer.raw(&format!("{{\"id\":{request},\"id\":{request},\"result\":{{}}}}\n")).await,
            4=>peer.raw(&format!("{{\"method\":\"turn/started\",\"params\":{{\"threadId\":\"{}\",\"threadId\":\"{}\",\"turn\":{{\"id\":\"{}\",\"status\":\"inProgress\"}}}}}}\n",id.thread,id.thread,id.turn)).await,
            5=>peer.send(json!({"id":999,"result":{}})).await,
            _=>peer.send(completed(id,"completed")).await,
        }
        assert!(connection.next().await.is_err());
        assert_eq!(
            http(&gateway, &token, id).send().await.unwrap().status(),
            401
        );
        assert!(connection.request("thread/read", json!({})).await.is_err());
        assert_eq!(upstream.count(), 0);
        connection.shutdown().await.unwrap();
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[tokio::test]
async fn cancelled_frame_read_retains_prefix_and_cancelled_partial_write_revokes_client() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let (mut connection, mut peer, token) = setup(&gateway, 64).await;
    peer.raw("{\"method\":\"syn").await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), connection.next())
            .await
            .is_err()
    );
    peer.raw("thetic\",\"params\":{}}\n").await;
    assert_eq!(
        connection.next().await.unwrap().message["method"],
        "synthetic"
    );
    let writing = connection.request("thread/read", json!({"synthetic":"x".repeat(4096)}));
    assert!(
        tokio::time::timeout(Duration::from_millis(20), writing)
            .await
            .is_err()
    );
    assert!(connection.next().await.is_err());
    assert_eq!(
        http(&gateway, &token, identity())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(upstream.count(), 0);
    connection.shutdown().await.unwrap();
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn frame_limits_and_eof_revoke_pending_authorization() {
    for oversize in [false, true] {
        let upstream = Fake::new(Mode::Json).await;
        let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
        let (mut connection, mut peer, token) = setup(&gateway, 4096).await;
        let id = identity();
        start(&mut connection, &mut peer, id).await;
        if oversize {
            let writing = tokio::spawn(async move {
                peer.raw(&"x".repeat(4 * 1024 * 1024 + 1)).await;
                peer
            });
            assert_eq!(
                connection.next().await.unwrap_err(),
                NativeConnectionError::FrameLimit
            );
            drop(connection);
            let _ = writing.await;
        } else {
            drop(peer);
            assert_eq!(
                connection.next().await.unwrap_err(),
                NativeConnectionError::Closed
            );
            connection.shutdown().await.unwrap();
        }
        assert_eq!(
            http(&gateway, &token, id).send().await.unwrap().status(),
            401
        );
        assert_eq!(upstream.count(), 0);
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[tokio::test]
async fn control_request_capacity_unsupported_inference_and_startup_deadline_are_bounded() {
    let upstream = Fake::new(Mode::Json).await;
    let limits = Limits {
        native_start_timeout: Duration::from_millis(80),
        ..Limits::default()
    };
    let gateway = gateway(&[&upstream], WireApi::Responses, limits, vec![]).await;
    let (mut connection, mut peer, _token) = setup(&gateway, 4096).await;
    for method in [
        "turn/start",
        "turn/steer",
        "review/start",
        "thread/compact/start",
        "config/value/write",
    ] {
        assert_eq!(
            connection.request(method, json!({})).await.unwrap_err(),
            NativeConnectionError::Unsupported
        );
    }
    for _ in 0..16 {
        connection.request("thread/read", json!({})).await.unwrap();
    }
    assert_eq!(
        connection
            .request("thread/read", json!({}))
            .await
            .unwrap_err(),
        NativeConnectionError::Busy
    );
    let request = peer.next().await["id"].as_u64().unwrap();
    peer.send(json!({"id":request,"result":{}})).await;
    connection.next().await.unwrap();
    let id = identity();
    connection
        .start_turn(
            id.thread,
            json!({"threadId":id.thread}),
            &turn(WireApi::Responses),
        )
        .await
        .unwrap();
    assert_eq!(
        connection.next().await.unwrap_err(),
        NativeConnectionError::Timeout
    );
    assert_eq!(upstream.count(), 0);
    connection.shutdown().await.unwrap();
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn interrupted_turn_retires_callbacks_and_late_handle_cannot_answer_reused_id() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let (mut connection, mut peer, _token) = setup(&gateway, 4096).await;
    let first = identity();
    let request = start(&mut connection, &mut peer, first).await;
    peer.send(returned(first, request)).await;
    connection.next().await.unwrap();
    peer.send(started(first)).await;
    connection.next().await.unwrap();
    peer.send(json!({"method":"item/tool/call","id":"reused","params":{}}))
        .await;
    let CodexNativeProgress::Callback(old) = connection.next().await.unwrap().progress else {
        panic!("callback required")
    };
    peer.send(completed(first, "interrupted")).await;
    assert!(matches!(
        connection.next().await.unwrap().progress,
        CodexNativeProgress::TurnFinished {
            receipt: TurnReceipt {
                phase: TransportPhase::Finished(TurnOutcome::Cancelled),
                ..
            },
            ..
        }
    ));
    let next = CodexRoutingIdentity {
        turn: uuid::Uuid::new_v4(),
        ..first
    };
    let request = start(&mut connection, &mut peer, next).await;
    peer.send(returned(next, request)).await;
    connection.next().await.unwrap();
    peer.send(started(next)).await;
    connection.next().await.unwrap();
    peer.send(json!({"method":"item/tool/call","id":"reused","params":{}}))
        .await;
    let CodexNativeProgress::Callback(fresh) = connection.next().await.unwrap().progress else {
        panic!("callback required")
    };
    assert_eq!(
        connection
            .reply(old, json!({"stale":true}))
            .await
            .unwrap_err(),
        NativeConnectionError::Protocol
    );
    connection
        .reply(fresh, json!({"fresh":true}))
        .await
        .unwrap();
    assert_eq!(peer.next().await["result"], json!({"fresh":true}));
    peer.send(completed(next, "failed")).await;
    connection.next().await.unwrap();
    assert_eq!(upstream.count(), 0);
    connection.shutdown().await.unwrap();
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn oversized_outbound_frame_and_callback_capacity_cannot_grow_without_bound() {
    for outbound in [false, true] {
        let upstream = Fake::new(Mode::Json).await;
        let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
        let (mut connection, mut peer, token) = setup(&gateway, 4096).await;
        let id = identity();
        if outbound {
            assert_eq!(
                connection
                    .request("thread/read", json!({"input":"x".repeat(4*1024*1024)}))
                    .await
                    .unwrap_err(),
                NativeConnectionError::FrameLimit
            );
        } else {
            let request = start(&mut connection, &mut peer, id).await;
            peer.send(returned(id, request)).await;
            connection.next().await.unwrap();
            peer.send(started(id)).await;
            connection.next().await.unwrap();
            for callback in 0..16 {
                peer.send(json!({"method":"item/tool/call","id":callback,"params":{}}))
                    .await;
                assert!(matches!(
                    connection.next().await.unwrap().progress,
                    CodexNativeProgress::Callback(_)
                ));
            }
            peer.send(json!({"method":"item/tool/call","id":16,"params":{}}))
                .await;
            assert_eq!(
                connection.next().await.unwrap_err(),
                NativeConnectionError::Protocol
            );
        }
        assert_eq!(
            http(&gateway, &token, id).send().await.unwrap().status(),
            401
        );
        assert_eq!(upstream.count(), 0);
        connection.shutdown().await.unwrap();
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[tokio::test]
async fn managed_parameters_are_rejected_before_pipe_write_or_turn_authorization() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let (connection, mut peer, _) = setup(&gateway, 4096).await;
    let config = vibe_integrations::CodexRoutingConfig::new(
        CODEX_ROUTING_VERSION,
        "synthetic-model",
        gateway.address(),
        uuid::Uuid::new_v4(),
    )
    .unwrap();
    let mut connection = connection.with_routing_guard(config, "/synthetic-project".to_owned());
    let id = identity();
    for method in ["thread/start", "thread/resume", "config/read", "turn/start"] {
        for (key, value) in [
            ("model", json!("other-model")),
            ("modelProvider", json!("other-provider")),
            ("cwd", json!("/other-project")),
            ("config", json!({"model_provider":"other-provider"})),
            ("collaborationMode", json!({"mode":"plan"})),
            ("profile", json!("other-profile")),
            ("model_provider", json!("other-provider")),
            ("model_providers", json!({})),
        ] {
            let params = json!({"threadId":id.thread,key:value});
            let result = if method == "turn/start" {
                connection
                    .start_turn(id.thread, params, &turn(WireApi::Responses))
                    .await
            } else {
                connection.request(method, params).await
            };
            assert_eq!(result.unwrap_err(), NativeConnectionError::Unsupported);
        }
    }
    for (key, value) in [("path", json!("/other-history")), ("history", json!([]))] {
        assert_eq!(
            connection
                .request("thread/resume", json!({"threadId":id.thread,key:value}))
                .await
                .unwrap_err(),
            NativeConnectionError::Unsupported
        );
    }
    // Rejected calls neither allocate native IDs nor leave a pending start lease.
    assert_eq!(start(&mut connection, &mut peer, id).await, 2);
    assert_eq!(upstream.count(), 0);
    connection.shutdown().await.unwrap();
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn managed_capability_overrides_and_undeclared_images_cannot_arm_a_turn() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let (connection, mut peer, _) = setup(&gateway, 4096).await;
    let config = vibe_integrations::CodexRoutingConfig::new(
        CODEX_ROUTING_VERSION,
        SYNTHETIC_NATIVE_MODEL,
        gateway.address(),
        uuid::Uuid::new_v4(),
    )
    .unwrap()
    .with_catalog(
        synthetic_catalog(&gateway),
        std::path::Path::new(if cfg!(windows) {
            "C:/synthetic/model-catalog.json"
        } else {
            "/synthetic/model-catalog.json"
        }),
    )
    .unwrap();
    let mut connection = connection.with_routing_guard(config, "/synthetic".to_owned());
    let id = identity();
    for (key, value) in [
        ("effort", json!("high")),
        ("summary", json!("auto")),
        ("serviceTier", json!("fast")),
        ("serviceTierForTurn", json!("fast")),
        ("outputSchema", json!({"type":"object"})),
    ] {
        assert_eq!(
            connection
                .start_turn(
                    id.thread,
                    json!({"threadId":id.thread,key:value}),
                    &turn(WireApi::Responses)
                )
                .await
                .unwrap_err(),
            NativeConnectionError::Unsupported
        );
    }
    let mut images = turn(WireApi::Responses);
    images.required.images = true;
    assert_eq!(
        connection
            .start_turn(id.thread, json!({"threadId":id.thread,"input":[]}), &images)
            .await
            .unwrap_err(),
        NativeConnectionError::Unsupported
    );
    assert_eq!(
        connection
            .request(
                "thread/start",
                json!({"baseInstructions":"different tool contract"})
            )
            .await
            .unwrap_err(),
        NativeConnectionError::Unsupported
    );
    enroll_managed_thread(&mut connection, &mut peer, id.thread).await;
    assert_eq!(start(&mut connection, &mut peer, id).await, 3);
    assert_eq!(upstream.count(), 0);
    connection.shutdown().await.unwrap();
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    upstream.close().await;
}

mod history;
mod journal;
mod tui;
