use super::*;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use vibe_platform::{
    TailscaleHttps, TailscaleHttpsError, TailscaleHttpsNode, TailscaleServeLease,
    TailscaleServeProgress,
};
use vibe_protocol::{
    AccessTailscaleConfigureRequest, AccessTailscaleHttpsState as Phase, OperationId,
};

#[derive(Default)]
pub(super) struct MockState {
    pub(super) ports: Mutex<Vec<u16>>,
    pub(super) active: AtomicUsize,
    pub(super) phase: AtomicUsize,
    pub(super) fail_probe: AtomicBool,
    pub(super) disconnected: AtomicBool,
    pub(super) http_reads: AtomicUsize,
    pub(super) http_identity: AtomicUsize,
    pub(super) http_ip_changed: AtomicBool,
}
struct MockTailscale(Arc<MockState>);
struct Lease(Arc<MockState>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, SeqCst);
    }
}

#[async_trait::async_trait]
impl TailscaleServeLease for Lease {
    async fn check(&mut self) -> Result<TailscaleServeProgress, TailscaleHttpsError> {
        match self.0.phase.load(SeqCst) {
            0 => Ok(TailscaleServeProgress::Configured),
            1 => Ok(TailscaleServeProgress::AuthorizationRequired(
                "https://login.tailscale.com/f/serve?node=test".into(),
            )),
            2 => Err(TailscaleHttpsError::Unavailable),
            _ => Ok(TailscaleServeProgress::Starting),
        }
    }
}

#[async_trait::async_trait]
impl TailscaleHttps for MockTailscale {
    async fn http_node(&self) -> Result<vibe_platform::TailscaleHttpNode, TailscaleHttpsError> {
        self.0.http_reads.fetch_add(1, SeqCst);
        if self.0.disconnected.load(SeqCst) {
            return Err(TailscaleHttpsError::Disconnected);
        }
        // Only the fake platform uses loopback sockets. Production parsing rejects non-tailnet IPs.
        Ok(vibe_platform::TailscaleHttpNode {
            id: format!("http-node-{}", self.0.http_identity.load(SeqCst)),
            ipv4: if self.0.http_ip_changed.load(SeqCst) {
                "127.0.0.2".parse().unwrap()
            } else {
                std::net::Ipv4Addr::LOCALHOST
            },
        })
    }

    async fn node(&self) -> Result<TailscaleHttpsNode, TailscaleHttpsError> {
        if self.0.disconnected.load(SeqCst) {
            return Err(TailscaleHttpsError::Disconnected);
        }
        Ok(TailscaleHttpsNode {
            id: "node".into(),
            dns_name: "desktop.tail-test.ts.net".into(),
            ipv4: "100.64.1.2".parse().unwrap(),
        })
    }
    async fn start(
        &self,
        _: &TailscaleHttpsNode,
        port: u16,
    ) -> Result<Box<dyn TailscaleServeLease>, TailscaleHttpsError> {
        if self.0.phase.load(SeqCst) == 4 {
            return Err(TailscaleHttpsError::Conflict);
        }
        self.0.ports.lock().unwrap().push(port);
        self.0.active.fetch_add(1, SeqCst);
        Ok(Box::new(Lease(self.0.clone())))
    }
    async fn probe(
        &self,
        node: &TailscaleHttpsNode,
        path: &str,
        expected: &str,
    ) -> Result<(), TailscaleHttpsError> {
        if self.0.fail_probe.load(SeqCst) {
            return Err(TailscaleHttpsError::TlsVerification);
        }
        let port = *self.0.ports.lock().unwrap().last().unwrap();
        let response = request(port, "GET", path, &node.dns_name, None, "", None).await;
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.ends_with(expected));
        Ok(())
    }
}

pub(super) async fn fixture(
    mock: Arc<MockState>,
) -> (
    tempfile::TempDir,
    ServiceConfig,
    Arc<FakePlatform>,
    ServiceServer,
) {
    let directory = tempfile::tempdir().unwrap();
    let config = ServiceConfig::isolated(
        directory.path().join("state"),
        LocalEndpoint::parse("tailscale-https-test").unwrap(),
    );
    let platform = Arc::new(FakePlatform::new());
    let server = bind(&config, platform.clone(), mock).await;
    (directory, config, platform, server)
}
pub(super) async fn bind(
    config: &ServiceConfig,
    platform: Arc<FakePlatform>,
    mock: Arc<MockState>,
) -> ServiceServer {
    ServiceServer::bind_with_remote_platform(
        platform.clone(),
        config,
        platform.clone(),
        Arc::new(MockTailscale(mock)),
    )
    .await
    .unwrap()
}

pub(super) async fn configure(state: &ServiceState, enabled: bool) -> AccessConfigureResult {
    state
        .configure_tailscale(AccessTailscaleConfigureRequest {
            operation_id: OperationId::new(),
            expected_revision: state.access_status().await.unwrap().revision,
            enabled,
            mode: None,
        })
        .await
        .unwrap()
}

pub(super) async fn wait_phase(state: &ServiceState, phase: Phase) -> AccessStatusResult {
    timeout(Duration::from_secs(15), async {
        loop {
            let status = state.access_status().await.unwrap();
            if status.tailscale_status.as_ref().unwrap().state == phase {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("route phase")
}

pub(super) async fn request(
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    origin: Option<&str>,
    body: &str,
    cookie: Option<&str>,
) -> String {
    let mut stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    let mut headers = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(origin) = origin {
        write!(headers, "Origin: {origin}\r\n").unwrap();
    }
    if let Some(cookie) = cookie {
        write!(headers, "Cookie: {cookie}\r\n").unwrap();
    }
    stream
        .write_all(format!("{headers}\r\n{body}").as_bytes())
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn https_route_shares_pairing_secure_cookie_and_revocation_and_stops_independently() {
    let mock = Arc::new(MockState::default());
    let (_dir, _config, _platform, server) = fixture(mock.clone()).await;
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
    configure(state, true).await;
    let ready = wait_phase(state, Phase::Ready).await;
    assert_eq!(
        ready.tailscale_url.as_deref(),
        Some("https://desktop.tail-test.ts.net")
    );
    let port = mock.ports.lock().unwrap()[0];
    let host = "desktop.tail-test.ts.net";
    let code = state
        .remote
        .lock()
        .await
        .gateway
        .as_ref()
        .unwrap()
        .issue_pairing_code()
        .unwrap();
    assert_eq!(
        state.access_pair_status(code.id()).await.unwrap().state,
        vibe_protocol::AccessPairState::Waiting
    );
    let body = json!({"code":code.expose_secret(),"display_name":"phone"}).to_string();
    assert!(
        request(
            port,
            "POST",
            "/v1/pair",
            host,
            Some("http://desktop.tail-test.ts.net"),
            &body,
            None
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(port, "GET", "/remote", "wrong.example", None, "", None)
            .await
            .starts_with("HTTP/1.1 403")
    );
    let response = request(
        port,
        "POST",
        "/v1/pair",
        host,
        Some("https://desktop.tail-test.ts.net"),
        &body,
        None,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let paired_status = state.access_pair_status(code.id()).await.unwrap();
    assert_eq!(paired_status.state, vibe_protocol::AccessPairState::Paired);
    assert_eq!(paired_status.device_name.as_deref(), Some("phone"));
    let cookie = response
        .lines()
        .find(|v| v.to_ascii_lowercase().starts_with("set-cookie:"))
        .unwrap();
    assert!(
        cookie.contains("; Secure")
            && cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
    );
    let cookie = cookie
        .split_once(": ")
        .unwrap()
        .1
        .split(';')
        .next()
        .unwrap();
    assert!(
        request(port, "GET", "/v1/sessions", host, None, "", Some(cookie))
            .await
            .starts_with("HTTP/1.1 200")
    );
    let device = state.list_access_devices().unwrap().devices.remove(0);
    state
        .revoke_access_device(AccessRevokeRequest {
            operation_id: OperationId::new(),
            device_id: device.device_id,
            expected_revision: device.revision,
        })
        .unwrap();
    assert!(
        request(port, "GET", "/v1/sessions", host, None, "", Some(cookie))
            .await
            .starts_with("HTTP/1.1 401")
    );
    configure(state, false).await;
    assert_eq!(mock.active.load(SeqCst), 0);
    assert!(state.access_status().await.unwrap().tailscale_url.is_none());
    assert!(
        state.access_status().await.unwrap().enabled,
        "primary loopback remains available"
    );
    assert!(
        tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn disconnected_route_recovers_to_authorization_and_ready_without_reconfigure() {
    let mock = Arc::new(MockState::default());
    mock.disconnected.store(true, SeqCst);
    mock.phase.store(1, SeqCst);
    let (_dir, _config, _platform, server) = fixture(mock.clone()).await;
    let saved = configure(&server.state, true).await;
    let failed = wait_phase(&server.state, Phase::Unavailable).await;
    assert!(
        failed
            .tailscale_https
            .unwrap()
            .message
            .contains("Tailscale 已断开")
    );
    assert!(failed.tailscale_enabled && failed.tailscale_url.is_none());
    assert!(mock.ports.lock().unwrap().is_empty());
    assert_eq!(mock.active.load(SeqCst), 0);

    mock.disconnected.store(false, SeqCst);
    let pending = wait_phase(&server.state, Phase::AuthorizationRequired).await;
    assert!(pending.tailscale_url.is_none());
    assert!(pending.tailscale_https.unwrap().authorization_url.is_some());
    assert_eq!(pending.revision, saved.status.revision);
    mock.phase.store(0, SeqCst);
    let ready = wait_phase(&server.state, Phase::Ready).await;
    assert!(ready.tailscale_url.is_some());
    assert_eq!(ready.revision, saved.status.revision);
    assert_eq!(mock.ports.lock().unwrap().len(), 1);
    configure(&server.state, false).await;
}

#[tokio::test]
async fn authorization_has_no_url_then_becomes_ready_without_resubmitting() {
    let mock = Arc::new(MockState::default());
    mock.phase.store(1, SeqCst);
    let (_dir, _config, _platform, server) = fixture(mock.clone()).await;
    let saved = configure(&server.state, true).await;
    assert!(saved.status.tailscale_enabled && saved.status.tailscale_url.is_none());
    let pending = wait_phase(&server.state, Phase::AuthorizationRequired).await;
    assert!(!pending.enabled && !pending.pairing_available);
    assert!(pending.tailscale_https.unwrap().authorization_url.is_some());
    mock.phase.store(0, SeqCst);
    let ready = wait_phase(&server.state, Phase::Ready).await;
    assert!(ready.pairing_available);
    assert_eq!(mock.ports.lock().unwrap().len(), 1);
    configure(&server.state, false).await;
}

#[tokio::test]
async fn bad_tls_and_conflicts_never_publish_urls_and_disabling_cancels_pending_setup() {
    for conflict in [false, true] {
        let mock = Arc::new(MockState::default());
        mock.fail_probe.store(!conflict, SeqCst);
        if conflict {
            mock.phase.store(4, SeqCst);
        }
        let (_dir, _config, _platform, server) = fixture(mock.clone()).await;
        configure(&server.state, true).await;
        let status = wait_phase(
            &server.state,
            if conflict {
                Phase::Conflict
            } else {
                Phase::Unavailable
            },
        )
        .await;
        assert!(status.tailscale_enabled && status.tailscale_url.is_none() && !status.enabled);
        assert_eq!(mock.active.load(SeqCst), 0);
        configure(&server.state, false).await;
        assert_eq!(
            server
                .state
                .access_status()
                .await
                .unwrap()
                .tailscale_https
                .unwrap()
                .state,
            Phase::Disabled
        );
    }
    let mock = Arc::new(MockState::default());
    mock.phase.store(1, SeqCst);
    let (_dir, _config, _platform, server) = fixture(mock.clone()).await;
    configure(&server.state, true).await;
    wait_phase(&server.state, Phase::AuthorizationRequired).await;
    configure(&server.state, false).await;
    mock.phase.store(0, SeqCst);
    assert_eq!(mock.active.load(SeqCst), 0);
    assert!(
        server
            .state
            .access_status()
            .await
            .unwrap()
            .tailscale_url
            .is_none()
    );
}

#[tokio::test]
async fn primary_route_changes_preserve_https_and_restart_reuses_saved_upstream() {
    let mock = Arc::new(MockState::default());
    let (_dir, config, _platform, server) = fixture(mock.clone()).await;
    configure(&server.state, true).await;
    wait_phase(&server.state, Phase::Ready).await;
    let port = mock.ports.lock().unwrap()[0];
    server
        .state
        .configure_external(vibe_protocol::AccessExternalConfigureRequest {
            operation_id: OperationId::new(),
            expected_revision: server.state.access_status().await.unwrap().revision,
            origin: Some("http://example.test".into()),
        })
        .await
        .unwrap();
    assert_eq!(mock.ports.lock().unwrap().as_slice(), &[port]);
    assert_eq!(mock.active.load(SeqCst), 1);
    assert!(
        server
            .state
            .access_status()
            .await
            .unwrap()
            .tailscale_url
            .is_some()
    );
    server.state.stop_remote_listener().await;
    drop(server);
    assert_eq!(mock.active.load(SeqCst), 0);
    let restarted = bind(&config, Arc::new(FakePlatform::new()), mock.clone()).await;
    wait_phase(&restarted.state, Phase::Ready).await;
    assert_eq!(mock.ports.lock().unwrap().as_slice(), &[port, port]);
    configure(&restarted.state, false).await;
}

#[tokio::test]
async fn legacy_intent_requires_explicit_https_and_stale_requests_cannot_spawn_leases() {
    let mock = Arc::new(MockState::default());
    let (_dir, config, _platform, server) = fixture(mock.clone()).await;
    {
        let database = rusqlite::Connection::open(config.database_path()).unwrap();
        database.execute("INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES ('remote.tailscale.enabled','true',0,0)",[]).unwrap();
    }
    drop(server);
    let server = bind(&config, Arc::new(FakePlatform::new()), mock.clone()).await;
    let before = wait_phase(&server.state, Phase::MigrationRequired).await;
    assert!(before.tailscale_enabled && before.tailscale_url.is_none());
    assert!(mock.ports.lock().unwrap().is_empty());
    let request = AccessTailscaleConfigureRequest {
        operation_id: OperationId::new(),
        expected_revision: before.revision,
        enabled: true,
        mode: None,
    };
    let result = server
        .state
        .configure_tailscale(request.clone())
        .await
        .unwrap();
    assert_eq!(
        server.state.configure_tailscale(request).await.unwrap(),
        result
    );
    wait_phase(&server.state, Phase::Ready).await;
    let stale = server
        .state
        .configure_tailscale(AccessTailscaleConfigureRequest {
            operation_id: OperationId::new(),
            expected_revision: before.revision,
            enabled: false,
            mode: None,
        })
        .await;
    assert!(stale.is_err());
    assert_eq!(mock.ports.lock().unwrap().len(), 1);
    configure(&server.state, false).await;
}

#[tokio::test]
async fn lost_serve_identity_closes_gateway_and_clears_url() {
    let mock = Arc::new(MockState::default());
    let (_dir, _config, _platform, server) = fixture(mock.clone()).await;
    configure(&server.state, true).await;
    wait_phase(&server.state, Phase::Ready).await;
    let port = mock.ports.lock().unwrap()[0];
    mock.phase.store(2, SeqCst);
    let failed = wait_phase(&server.state, Phase::Unavailable).await;
    assert!(failed.tailscale_url.is_none());
    assert_eq!(mock.active.load(SeqCst), 0);
    assert!(
        tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .is_err()
    );
    configure(&server.state, false).await;
}

#[tokio::test]
async fn failed_primary_bind_preserves_the_https_pairing_authority() {
    let mock = Arc::new(MockState::default());
    let (_dir, _config, _platform, server) = fixture(mock.clone()).await;
    configure(&server.state, true).await;
    wait_phase(&server.state, Phase::Ready).await;
    let port = mock.ports.lock().unwrap()[0];
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    assert!(
        server
            .state
            .configure_access(AccessConfigureRequest {
                operation_id: OperationId::new(),
                enabled: true,
                scope: AccessBindScope::Loopback,
                port: occupied.local_addr().unwrap().port(),
            })
            .await
            .is_err()
    );
    let code = server
        .state
        .remote
        .lock()
        .await
        .gateway
        .as_ref()
        .unwrap()
        .issue_pairing_code()
        .unwrap();
    let body = json!({"code":code.expose_secret(),"display_name":"phone"}).to_string();
    assert!(
        request(
            port,
            "POST",
            "/v1/pair",
            "desktop.tail-test.ts.net",
            Some("https://desktop.tail-test.ts.net"),
            &body,
            None
        )
        .await
        .starts_with("HTTP/1.1 200")
    );
    assert_eq!(mock.active.load(SeqCst), 1);
    configure(&server.state, false).await;
}

#[tokio::test]
async fn occupied_saved_upstream_is_not_replaced_with_an_unrelated_service() {
    let mock = Arc::new(MockState::default());
    let (_dir, config, _platform, server) = fixture(mock.clone()).await;
    configure(&server.state, true).await;
    wait_phase(&server.state, Phase::Ready).await;
    let port = mock.ports.lock().unwrap()[0];
    server.state.stop_remote_listener().await;
    drop(server);
    let _occupied = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    let restarted = bind(&config, Arc::new(FakePlatform::new()), mock.clone()).await;
    let unavailable = wait_phase(&restarted.state, Phase::Unavailable).await;
    assert!(unavailable.tailscale_url.is_none());
    assert_eq!(mock.ports.lock().unwrap().len(), 1);
    assert_eq!(mock.active.load(SeqCst), 0);
    configure(&restarted.state, false).await;
}
