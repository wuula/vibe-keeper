use super::*;

async fn managed(gateway: &RunningGateway) -> (CodexStdioConnection, Peer) {
    let (connection, peer, _) = setup(gateway, 4096).await;
    let config = vibe_integrations::CodexRoutingConfig::new(
        CODEX_ROUTING_VERSION,
        SYNTHETIC_NATIVE_MODEL,
        gateway.address(),
        uuid::Uuid::new_v4(),
    )
    .unwrap()
    .with_catalog(
        synthetic_catalog(gateway),
        std::path::Path::new(if cfg!(windows) {
            "C:/synthetic/model-catalog.json"
        } else {
            "/synthetic/model-catalog.json"
        }),
    )
    .unwrap();
    (
        connection.with_routing_guard(config, "/synthetic".into()),
        peer,
    )
}

#[tokio::test]
async fn unknown_threads_and_bare_resume_cannot_authorize_inference() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let (mut connection, mut peer) = managed(&gateway).await;
    let id = identity();
    assert_eq!(
        connection
            .start_turn(
                id.thread,
                json!({"threadId":id.thread,"input":[]}),
                &turn(WireApi::Responses)
            )
            .await
            .unwrap_err(),
        NativeConnectionError::Authorization
    );
    assert_eq!(
        connection
            .request("thread/resume", json!({"threadId":id.thread}))
            .await
            .unwrap_err(),
        NativeConnectionError::Authorization
    );
    assert_eq!(
        connection
            .request("thread/start", json!({"ephemeral":true}))
            .await
            .unwrap_err(),
        NativeConnectionError::Unsupported
    );
    enroll_managed_thread(&mut connection, &mut peer, id.thread).await;
    assert_eq!(start(&mut connection, &mut peer, id).await, 3);
    connection.shutdown().await.unwrap();
    assert_eq!(upstream.count(), 0);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn conflicting_native_thread_configuration_revokes_the_connection() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    for (field, value) in [
        ("model", json!("other")),
        ("modelProvider", json!("other")),
        ("cwd", json!("/other")),
        ("thread", json!({"id":uuid::Uuid::nil()})),
    ] {
        let (mut connection, mut peer) = managed(&gateway).await;
        let request = connection.request("thread/start", json!({})).await.unwrap();
        let sent = peer.next().await;
        assert_eq!(sent["params"]["model"], SYNTHETIC_NATIVE_MODEL);
        assert_eq!(sent["params"]["cwd"], "/synthetic");
        let mut result = json!({"thread":{"id":uuid::Uuid::new_v4()},"model":sent["params"]["model"],"modelProvider":sent["params"]["modelProvider"],"cwd":"/synthetic"});
        result[field] = value;
        peer.send(json!({"id":request,"result":result})).await;
        assert_eq!(
            connection.next().await.unwrap_err(),
            NativeConnectionError::Protocol
        );
        connection.shutdown().await.unwrap();
        assert_eq!(gateway.stats().grants, 0);
    }
    assert_eq!(upstream.count(), 0);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn rejected_checkpoint_still_revokes_and_closes_its_owned_pipe() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    for busy in [false, true] {
        let (mut connection, mut peer) = managed(&gateway).await;
        if busy {
            connection.request("thread/start", json!({})).await.unwrap();
            peer.next().await;
        }
        let expected = if busy {
            NativeConnectionError::Busy
        } else {
            NativeConnectionError::Unsupported
        };
        assert_eq!(
            connection.shutdown_for_resume().await.unwrap_err(),
            expected
        );
        let mut line = String::new();
        assert_eq!(peer.reader.read_line(&mut line).await.unwrap(), 0);
        assert_eq!(gateway.stats().grants, 0);
    }
    assert_eq!(upstream.count(), 0);
    gateway.shutdown().await;
    upstream.close().await;
}
