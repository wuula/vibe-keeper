use super::*;
use crate::model_gateway::{CodexTuiBridge, CodexTuiControl, CodexTuiError};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::Role},
};

type Socket = WebSocketStream<DuplexStream>;
async fn send(socket: &mut Socket, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}
async fn read(socket: &mut Socket) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}
async fn setup_bridge(
    gateway: &RunningGateway,
    path: &std::path::Path,
) -> (
    Socket,
    Peer,
    String,
    CodexTuiControl,
    tokio::task::JoinHandle<Result<(), CodexTuiError>>,
) {
    let (native, peer, token, _) = journal::journal(gateway, path).await;
    let (bridge, control) = CodexTuiBridge::new(native, turn(WireApi::Responses)).unwrap();
    let (server, client) = tokio::io::duplex(16 * 1024);
    let server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
    let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
    let task = tokio::spawn(bridge.test_relay(server));
    send(&mut client, json!({"id":"initialize-tui","method":"initialize","params":{"clientInfo":{"name":"synthetic-tui","version":"0"}}})).await;
    assert_eq!(
        read(&mut client).await,
        json!({"id":"initialize-tui","result":{}})
    );
    send(&mut client, json!({"method":"initialized","params":{}})).await;
    (client, peer, token, control, task)
}

#[tokio::test]
async fn tui_bridge_maps_ids_retains_partial_reads_and_blocks_unknown_inference() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let root = tempfile::tempdir().unwrap();
    let (mut socket, mut peer, _, _control, task) = setup_bridge(&gateway, root.path()).await;
    // A partial native frame must survive the arrival of independent TUI control traffic.
    peer.raw("{\"method\":\"synthetic/progress\",\"params\":")
        .await;
    send(
        &mut socket,
        json!({"id":"read-1","method":"config/read","params":{}}),
    )
    .await;
    let request = peer.next().await;
    assert_eq!(request["method"], "config/read");
    assert_ne!(request["id"], "read-1");
    peer.raw("{}}\n").await;
    assert_eq!(read(&mut socket).await["method"], "synthetic/progress");
    peer.send(json!({"id":request["id"],"result":{"synthetic":true}}))
        .await;
    assert_eq!(
        read(&mut socket).await,
        json!({"id":"read-1","result":{"synthetic":true}})
    );
    for method in ["turn/steer", "thread/fork", "config/batchWrite"] {
        send(
            &mut socket,
            json!({"id":method,"method":method,"params":{}}),
        )
        .await;
        assert_eq!(read(&mut socket).await["error"]["code"], -32601);
    }
    socket.close(None).await.unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(upstream.count(), 0);
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn tui_switches_only_between_turns_and_callbacks_keep_the_same_native_capability() {
    let primary = Fake::new(Mode::Json).await;
    let backup = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let (mut socket, mut peer, token, control, task) = setup_bridge(&gateway, root.path()).await;
    let mut policy = turn(WireApi::Responses);
    policy.target = Target::Route(RouteId(2));
    control.switch(policy.clone()).await.unwrap();
    assert_eq!(control.status().policy_generation, 1);
    assert_eq!(
        control.status().routing.unwrap().target,
        Target::Route(RouteId(2))
    );
    assert_eq!(
        control
            .switch_generation(turn(WireApi::Responses), Some(0))
            .await
            .unwrap_err(),
        CodexTuiError::Busy
    );
    assert_eq!(control.status().policy_generation, 1);
    let id = identity();
    send(
        &mut socket,
        json!({"id":71,"method":"turn/start","params":{"threadId":id.thread,"input":[]}}),
    )
    .await;
    let native_id = peer.next().await["id"].as_u64().unwrap();
    assert_eq!(
        control.switch(turn(WireApi::Responses)).await.unwrap_err(),
        CodexTuiError::Busy
    );
    peer.send(returned(id, native_id)).await;
    assert_eq!(read(&mut socket).await["id"], 71);
    peer.send(started(id)).await;
    assert_eq!(read(&mut socket).await["method"], "turn/started");
    drain(http(&gateway, &token, id).send().await.unwrap()).await;
    peer.send(json!({"id":"callback-1","method":"item/tool/call","params":{"tool":"synthetic"}}))
        .await;
    assert_eq!(read(&mut socket).await["id"], "callback-1");
    send(
        &mut socket,
        json!({"id":"callback-1","result":{"success":true}}),
    )
    .await;
    assert_eq!(
        peer.next().await,
        json!({"id":"callback-1","result":{"success":true}})
    );
    drain(http(&gateway, &token, id).send().await.unwrap()).await;
    peer.send(completed(id, "completed")).await;
    assert_eq!(read(&mut socket).await["method"], "turn/completed");
    assert_eq!(
        control.status().last_receipt.unwrap().writer.unwrap().route,
        RouteId(2)
    );
    assert!(!control.status().active);
    control.switch(turn(WireApi::Responses)).await.unwrap();
    assert_eq!(primary.count(), 0);
    assert_eq!(backup.count(), 2);
    // Duplicating the callback response cannot reuse a consumed native capability.
    send(
        &mut socket,
        json!({"id":"callback-1","result":{"success":true}}),
    )
    .await;
    assert_eq!(task.await.unwrap().unwrap_err(), CodexTuiError::Protocol);
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
async fn tui_stop_before_attach_awaits_native_and_persists_confirmed_idle_stop() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let root = tempfile::tempdir().unwrap();
    let (native, _peer, _, home) = journal::journal(&gateway, root.path()).await;
    let (bridge, control) = CodexTuiBridge::new(native, turn(WireApi::Responses)).unwrap();
    control.stop();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), bridge.run())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert!(control.status().closed);
    let database = vibe_storage::Database::open(root.path().join("state.sqlite")).unwrap();
    assert_eq!(
        vibe_storage::RoutingRunRepository::new(&database)
            .get(home)
            .unwrap()
            .unwrap()
            .phase,
        vibe_storage::RoutingRunPhase::Stopped
    );
    assert_eq!(gateway.stats().grants, 0);
    assert_eq!(upstream.count(), 0);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn tui_owner_shutdown_is_independent_of_management_lock_and_switch_queue() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let root = tempfile::tempdir().unwrap();
    let (native, _peer, _, _) = journal::journal(&gateway, root.path()).await;
    let (bridge, control) = CodexTuiBridge::new(native, turn(WireApi::Responses)).unwrap();
    let (owner, stop) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(bridge.with_owner_stop(stop).run());
    owner.send_replace(true);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert!(control.status().closed);
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn tui_stop_during_active_turn_preserves_unknown_and_does_not_replay() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let root = tempfile::tempdir().unwrap();
    let (mut socket, mut peer, _token, control, task) = setup_bridge(&gateway, root.path()).await;
    let id = identity();
    send(
        &mut socket,
        json!({"id": 10,"method":"turn/start","params":{"threadId":id.thread,"input":[]}}),
    )
    .await;
    let request = peer.next().await;
    peer.send(returned(id, request["id"].as_u64().unwrap()))
        .await;
    read(&mut socket).await;
    peer.send(started(id)).await;
    read(&mut socket).await;
    control.stop();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let database = vibe_storage::Database::open(root.path().join("state.sqlite")).unwrap();
    let raw: String = rusqlite::Connection::open(database.path().unwrap())
        .unwrap()
        .query_row(
            "SELECT value_json FROM settings WHERE key LIKE 'model_routing.run_v1.%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let record: vibe_storage::RoutingRun = serde_json::from_str(&raw).unwrap();
    assert_eq!(record.phase, vibe_storage::RoutingRunPhase::Unknown);
    assert_eq!(upstream.count(), 0);
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    upstream.close().await;
}
