use super::*;
use vibe_protocol::{AccessPairState, OperationId};

#[tokio::test]
async fn pairing_never_writes_claude_receive_policy() {
    let (directory, transport, mut config) = isolated_transport_and_config();
    let home = directory.path().join("claude");
    std::fs::create_dir(&home).unwrap();
    config.claude = Some(ToolRuntimeConfig {
        executable: scripted_claude(directory.path()),
        home: home.clone(),
    });
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let state = &server.state;
    state
        .configure_access(AccessConfigureRequest {
            operation_id: OperationId::new(),
            enabled: true,
            scope: AccessBindScope::Loopback,
            port: 0,
        })
        .await
        .unwrap();
    let path = home.join("settings.json");
    for original in [
        None,
        Some("{\"model\":\"kept\"}"),
        Some("{\"crossSessionInbound\":\"hold\"}"),
        Some("{\"crossSessionInbound\":\"accept\"}"),
        Some("broken"),
    ] {
        if let Some(original) = original {
            std::fs::write(&path, original).unwrap();
        }
        state.issue_access_pairing().await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), original);
    }
    state.stop_remote_listener().await;
}

#[tokio::test]
async fn pairing_status_rejects_unauthenticated_and_terminal_host_clients() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("service");
    let state = Arc::clone(&server.state);
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("client");
    let unknown = uuid::Uuid::new_v4();
    let host = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::TerminalHost)
        .await
        .expect("host client");
    assert!(matches!(
        host.access_pair_status(unknown).await,
        Err(ServiceClientError::Remote(ApiError {
            code: ErrorCode::Forbidden,
            ..
        }))
    ));
    let request =
        Request::new("access.pair.status", json!({"pairing_id": unknown})).expect("request");
    let response = super::super::access::dispatch_access(&request, None, &state).await;
    assert!(matches!(response, Response::Failure(_)));
    client.system_shutdown().await.expect("shutdown");
    timeout(Duration::from_secs(5), task)
        .await
        .expect("shutdown timeout")
        .expect("task")
        .expect("run");
}

#[tokio::test]
async fn pairing_status_uses_the_issued_identity_and_confirmed_device() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("service");
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("client");
    let unknown = uuid::Uuid::new_v4();
    assert_eq!(
        client
            .access_pair_status(unknown)
            .await
            .expect("disabled")
            .state,
        AccessPairState::Unavailable
    );
    let enabled = client
        .access_configure(AccessConfigureRequest {
            operation_id: OperationId::new(),
            enabled: true,
            scope: AccessBindScope::Loopback,
            port: 0,
        })
        .await
        .expect("enable");
    let first = client.access_pair().await.expect("first code");
    let second = client.access_pair().await.expect("replacement code");
    let id = second.pairing_id.expect("pairing identity");
    assert_eq!(second.code.len(), 8);
    assert!(second.code.bytes().all(|byte| byte.is_ascii_digit()));
    assert_eq!(
        client
            .access_pair_status(first.pairing_id.unwrap())
            .await
            .expect("old identity")
            .state,
        AccessPairState::Unavailable
    );
    assert_eq!(
        client.access_pair_status(id).await.expect("waiting").state,
        AccessPairState::Waiting
    );
    assert!(
        client
            .access_devices()
            .await
            .expect("no guessed device")
            .devices
            .is_empty()
    );
    let paired = pair_remote(
        enabled.status.address.as_deref().expect("address"),
        &second.code,
    )
    .await;
    let status = client.access_pair_status(id).await.expect("paired status");
    assert_eq!(status.state, AccessPairState::Paired);
    assert_eq!(status.device_id, Some(paired.device_id));
    assert!(status.device_name.is_some());
    assert_eq!(
        client.access_pair_status(id).await.expect("read again"),
        status
    );
    assert_eq!(
        client
            .access_devices()
            .await
            .expect("one device")
            .devices
            .len(),
        1
    );
    let json = serde_json::to_value(&status).expect("status JSON");
    assert!(json.get("code").is_none() && json.get("digest").is_none());
    client
        .access_configure(AccessConfigureRequest {
            operation_id: OperationId::new(),
            enabled: false,
            scope: AccessBindScope::Loopback,
            port: 0,
        })
        .await
        .expect("disable");
    assert_eq!(
        client.access_pair_status(id).await.expect("disabled").state,
        AccessPairState::Unavailable
    );
    let _: SystemShutdownResult = client
        .call("system.shutdown", json!({}))
        .await
        .expect("shutdown");
    timeout(Duration::from_secs(5), task)
        .await
        .expect("shutdown timeout")
        .expect("task")
        .expect("run");
}

#[tokio::test]
async fn pairing_status_is_not_restored_from_persisted_devices_after_restart() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("service");
    let enabled = server
        .state
        .configure_access(AccessConfigureRequest {
            operation_id: OperationId::new(),
            enabled: true,
            scope: AccessBindScope::Loopback,
            port: 0,
        })
        .await
        .expect("enable");
    let consumed = server.state.issue_access_pairing().await.expect("code");
    let paired = pair_remote(
        enabled.status.address.as_deref().expect("address"),
        &consumed.code,
    )
    .await;
    let pending = server
        .state
        .issue_access_pairing()
        .await
        .expect("next code");
    let pending_id = pending.pairing_id.expect("pending identity");
    assert_eq!(
        server
            .state
            .access_pair_status(pending_id)
            .await
            .expect("waiting")
            .state,
        AccessPairState::Waiting
    );
    server.state.stop_remote_listener().await;
    drop(server);

    let restarted = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("restart");
    assert!(
        restarted
            .state
            .access_status()
            .await
            .expect("restored access")
            .pairing_available
    );
    for id in [consumed.pairing_id.expect("consumed identity"), pending_id] {
        let status = restarted
            .state
            .access_pair_status(id)
            .await
            .expect("old identity");
        assert_eq!(status.state, AccessPairState::Unavailable);
        assert!(status.device_id.is_none() && status.device_name.is_none());
    }
    let devices = restarted
        .state
        .list_access_devices()
        .expect("persisted devices");
    assert_eq!(devices.devices.len(), 1);
    assert_eq!(devices.devices[0].device_id, paired.device_id);
    let next = restarted
        .state
        .issue_access_pairing()
        .await
        .expect("new code");
    assert_ne!(next.pairing_id, Some(pending_id));
    assert_eq!(
        restarted
            .state
            .access_pair_status(next.pairing_id.unwrap())
            .await
            .expect("new identity")
            .state,
        AccessPairState::Waiting
    );
    restarted.state.stop_remote_listener().await;
}
