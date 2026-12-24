use super::tailscale_https::{MockState, bind, configure, fixture, request, wait_phase};
use super::*;
use std::{net::SocketAddr, sync::atomic::Ordering::SeqCst};
use vibe_protocol::{
    AccessTailscaleConfigureRequest, AccessTailscaleMode as Mode, AccessTailscaleState as Phase,
    OperationId,
};

async fn select(state: &ServiceState, enabled: bool, mode: Mode) -> AccessConfigureResult {
    state
        .configure_tailscale(AccessTailscaleConfigureRequest {
            operation_id: OperationId::new(),
            expected_revision: state.access_status().await.unwrap().revision,
            enabled,
            mode: Some(mode),
        })
        .await
        .unwrap()
}

fn address(status: &AccessStatusResult) -> SocketAddr {
    status
        .tailscale_url
        .as_ref()
        .unwrap()
        .strip_prefix("http://")
        .unwrap()
        .parse()
        .unwrap()
}

async fn closed(address: SocketAddr) {
    assert!(
        tokio::net::TcpStream::connect(address).await.is_err(),
        "old listener remains open: {address}"
    );
}

async fn pair(state: &ServiceState, address: SocketAddr) -> (String, String) {
    let code = state
        .remote
        .lock()
        .await
        .gateway
        .as_ref()
        .unwrap()
        .issue_pairing_code()
        .unwrap();
    let body = json!({"code":code.expose_secret(),"display_name":"HTTP phone"}).to_string();
    let host = address.to_string();
    assert!(
        request(
            address.port(),
            "POST",
            "/v1/pair",
            &host,
            Some("http://wrong.example"),
            &body,
            None
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    let response = request(
        address.port(),
        "POST",
        "/v1/pair",
        &host,
        Some(&format!("http://{host}")),
        &body,
        None,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(
        state.access_pair_status(code.id()).await.unwrap().state,
        vibe_protocol::AccessPairState::Paired
    );
    let header = response
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("set-cookie:"))
        .unwrap();
    let cookie = header
        .split_once(": ")
        .unwrap()
        .1
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    (cookie, response)
}

#[tokio::test]
async fn http_needs_no_https_authorization_and_shares_pairing_origin_checks_and_revocation() {
    let mock = Arc::new(MockState::default());
    mock.phase.store(1, SeqCst);
    let (_directory, _config, _platform, server) = fixture(mock.clone()).await;
    select(&server.state, true, Mode::Http).await;
    let status = wait_phase(&server.state, Phase::Ready).await;
    assert_eq!(status.tailscale_mode, Some(Mode::Http));
    assert_eq!(
        status.tailscale_https.as_ref().unwrap().state,
        Phase::Disabled
    );
    assert!(
        status
            .tailscale_status
            .as_ref()
            .unwrap()
            .authorization_url
            .is_none()
    );
    assert!(status.enabled && status.pairing_available);
    let address = address(&status);
    let host = address.to_string();
    assert!(
        request(
            address.port(),
            "GET",
            "/remote",
            "wrong.example",
            None,
            "",
            None
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(address.port(), "GET", "/v1/sessions", &host, None, "", None)
            .await
            .starts_with("HTTP/1.1 401")
    );
    let (cookie, response) = pair(&server.state, address).await;
    assert!(response.contains("HttpOnly") && response.contains("SameSite=Strict"));
    assert!(!response.contains("; Secure"));
    assert!(
        request(
            address.port(),
            "GET",
            "/v1/sessions",
            &host,
            None,
            "",
            Some(&cookie)
        )
        .await
        .starts_with("HTTP/1.1 200")
    );
    let device = server
        .state
        .list_access_devices()
        .unwrap()
        .devices
        .remove(0);
    server
        .state
        .revoke_access_device(AccessRevokeRequest {
            operation_id: OperationId::new(),
            device_id: device.device_id,
            expected_revision: device.revision,
        })
        .unwrap();
    assert!(
        request(
            address.port(),
            "GET",
            "/v1/sessions",
            &host,
            None,
            "",
            Some(&cookie)
        )
        .await
        .starts_with("HTTP/1.1 401")
    );
    assert!(mock.ports.lock().unwrap().is_empty());
    assert_eq!(mock.active.load(SeqCst), 0);
    select(&server.state, false, Mode::Http).await;
    closed(address).await;
}

#[tokio::test]
async fn modes_switch_exclusively_cancel_authorization_and_keep_ports_and_disabled_selection() {
    let mock = Arc::new(MockState::default());
    let (_directory, _config, _platform, server) = fixture(mock.clone()).await;
    let selected = select(&server.state, false, Mode::Http).await.status;
    assert_eq!(selected.tailscale_mode, Some(Mode::Http));
    assert!(!selected.tailscale_enabled && selected.tailscale_url.is_none());
    assert_eq!(mock.http_reads.load(SeqCst), 0);
    select(&server.state, true, Mode::Http).await;
    let http = address(&wait_phase(&server.state, Phase::Ready).await);
    mock.phase.store(1, SeqCst);
    select(&server.state, true, Mode::Https).await;
    closed(http).await;
    let pending = wait_phase(&server.state, Phase::AuthorizationRequired).await;
    assert!(pending.tailscale_url.is_none());
    assert_eq!(pending.tailscale_mode, Some(Mode::Https));
    let https_port = mock.ports.lock().unwrap()[0];
    select(&server.state, true, Mode::Http).await;
    assert_eq!(mock.active.load(SeqCst), 0);
    closed((std::net::Ipv4Addr::LOCALHOST, https_port).into()).await;
    assert_eq!(
        address(&wait_phase(&server.state, Phase::Ready).await),
        http
    );
    mock.phase.store(0, SeqCst);
    select(&server.state, true, Mode::Https).await;
    closed(http).await;
    wait_phase(&server.state, Phase::Ready).await;
    assert_eq!(
        mock.ports.lock().unwrap().as_slice(),
        &[https_port, https_port]
    );
    select(&server.state, true, Mode::Http).await;
    assert_eq!(
        address(&wait_phase(&server.state, Phase::Ready).await),
        http
    );
    closed((std::net::Ipv4Addr::LOCALHOST, https_port).into()).await;
    configure(&server.state, false).await;
    assert_eq!(
        server.state.access_status().await.unwrap().tailscale_mode,
        Some(Mode::Http)
    );
    closed(http).await;
    configure(&server.state, true).await;
    assert_eq!(
        wait_phase(&server.state, Phase::Ready).await.tailscale_mode,
        Some(Mode::Https)
    );
    configure(&server.state, false).await;
}

#[tokio::test]
async fn http_restart_preserves_port_devices_and_identity_and_external_changes_are_independent() {
    let mock = Arc::new(MockState::default());
    let (_directory, config, _platform, server) = fixture(mock.clone()).await;
    select(&server.state, true, Mode::Http).await;
    let before = wait_phase(&server.state, Phase::Ready).await;
    let http = address(&before);
    let (cookie, _) = pair(&server.state, http).await;
    server
        .state
        .configure_external(vibe_protocol::AccessExternalConfigureRequest {
            operation_id: OperationId::new(),
            expected_revision: before.revision,
            origin: Some("http://example.test".into()),
        })
        .await
        .unwrap();
    assert_eq!(address(&server.state.access_status().await.unwrap()), http);
    server.state.stop_remote_listener().await;
    drop(server);
    let restarted = bind(&config, Arc::new(FakePlatform::new()), mock.clone()).await;
    assert_eq!(
        address(&wait_phase(&restarted.state, Phase::Ready).await),
        http
    );
    assert!(
        request(
            http.port(),
            "GET",
            "/v1/sessions",
            &http.to_string(),
            None,
            "",
            Some(&cookie)
        )
        .await
        .starts_with("HTTP/1.1 200")
    );
    restarted.state.stop_remote_listener().await;
    drop(restarted);
    mock.http_identity.store(1, SeqCst);
    let changed = bind(&config, Arc::new(FakePlatform::new()), mock.clone()).await;
    let failed = wait_phase(&changed.state, Phase::Unavailable).await;
    assert!(failed.tailscale_url.is_none());
    assert!(
        failed
            .tailscale_status
            .unwrap()
            .message
            .contains("节点或 IP 已变化")
    );
    closed(http).await;
    select(&changed.state, true, Mode::Http).await;
    assert_eq!(
        address(&wait_phase(&changed.state, Phase::Ready).await),
        http
    );
    select(&changed.state, false, Mode::Http).await;
    assert!(
        changed
            .state
            .access_status()
            .await
            .unwrap()
            .external_upstream
            .is_some()
    );
    assert!(mock.ports.lock().unwrap().is_empty());
}

#[tokio::test]
async fn http_disconnect_recovers_but_a_changed_ip_removes_the_old_address() {
    let mock = Arc::new(MockState::default());
    let (_directory, _config, _platform, server) = fixture(mock.clone()).await;
    select(&server.state, true, Mode::Http).await;
    let http = address(&wait_phase(&server.state, Phase::Ready).await);
    mock.disconnected.store(true, SeqCst);
    let disconnected = wait_phase(&server.state, Phase::Unavailable).await;
    assert!(
        disconnected
            .tailscale_status
            .unwrap()
            .message
            .contains("Tailscale 已断开")
    );
    assert!(disconnected.tailscale_url.is_none());
    closed(http).await;
    mock.disconnected.store(false, SeqCst);
    assert_eq!(
        address(&wait_phase(&server.state, Phase::Ready).await),
        http
    );
    mock.http_ip_changed.store(true, SeqCst);
    let changed = wait_phase(&server.state, Phase::Unavailable).await;
    assert!(changed.tailscale_url.is_none());
    assert!(
        changed
            .tailscale_status
            .unwrap()
            .message
            .contains("节点或 IP 已变化")
    );
    closed(http).await;
    assert!(mock.ports.lock().unwrap().is_empty());
    assert_eq!(changed.tailscale_mode, Some(Mode::Http));
    select(&server.state, false, Mode::Http).await;
}

#[tokio::test]
async fn occupied_http_port_conflicts_and_stale_or_reused_requests_cannot_switch_the_mode() {
    let mock = Arc::new(MockState::default());
    let (_directory, config, _platform, server) = fixture(mock.clone()).await;
    select(&server.state, true, Mode::Http).await;
    let before = wait_phase(&server.state, Phase::Ready).await;
    let http = address(&before);
    server.state.stop_remote_listener().await;
    drop(server);
    let occupied = tokio::net::TcpListener::bind(http).await.unwrap();
    let restarted = bind(&config, Arc::new(FakePlatform::new()), mock.clone()).await;
    let conflict = wait_phase(&restarted.state, Phase::Conflict).await;
    assert!(conflict.tailscale_url.is_none() && conflict.tailscale_enabled);
    assert!(mock.ports.lock().unwrap().is_empty());
    drop(occupied);
    let request = AccessTailscaleConfigureRequest {
        operation_id: OperationId::new(),
        expected_revision: conflict.revision,
        enabled: true,
        mode: Some(Mode::Http),
    };
    let saved = restarted
        .state
        .configure_tailscale(request.clone())
        .await
        .unwrap();
    assert_eq!(
        restarted
            .state
            .configure_tailscale(request.clone())
            .await
            .unwrap(),
        saved
    );
    assert_eq!(
        address(&wait_phase(&restarted.state, Phase::Ready).await),
        http
    );
    let mut reused = request.clone();
    reused.mode = Some(Mode::Https);
    assert!(restarted.state.configure_tailscale(reused).await.is_err());
    let stale = AccessTailscaleConfigureRequest {
        operation_id: OperationId::new(),
        mode: Some(Mode::Https),
        ..request
    };
    assert!(restarted.state.configure_tailscale(stale).await.is_err());
    assert_eq!(
        address(&restarted.state.access_status().await.unwrap()),
        http
    );
    assert!(mock.ports.lock().unwrap().is_empty());
    select(&restarted.state, false, Mode::Http).await;
}

#[tokio::test]
async fn https_failures_never_start_http_and_old_configuration_snapshots_hide_the_url() {
    let mock = Arc::new(MockState::default());
    mock.fail_probe.store(true, SeqCst);
    let (_directory, _config, _platform, server) = fixture(mock.clone()).await;
    select(&server.state, true, Mode::Https).await;
    wait_phase(&server.state, Phase::Unavailable).await;
    assert_eq!(mock.http_reads.load(SeqCst), 0);
    assert_eq!(
        server.state.access_status().await.unwrap().tailscale_mode,
        Some(Mode::Https)
    );
    select(&server.state, true, Mode::Http).await;
    wait_phase(&server.state, Phase::Ready).await;
    {
        // Simulate a committed choice before its old worker has been cancelled.
        let database = server.state.database.lock().unwrap();
        let repository = RemoteAccessRepository::new(&database);
        repository
            .update_tailscale(repository.get().unwrap().revision, true, Mode::Http)
            .unwrap();
    }
    let pending = server.state.access_status().await.unwrap();
    assert!(pending.tailscale_url.is_none());
    assert_eq!(pending.tailscale_status.unwrap().state, Phase::Starting);
    select(&server.state, false, Mode::Http).await;
}
