use super::*;
use crate::{ServiceConfig, ServiceServer};
use std::{os::unix::fs::PermissionsExt, path::Path};
use vibe_platform::{LocalEndpoint, macos::MacOsLocalTransport};

struct Fixture {
    _directory: tempfile::TempDir,
    listener: tokio::task::JoinHandle<()>,
    server: ServiceServer,
    identity: Identity,
    lease: String,
}
impl Fixture {
    async fn new() -> Self {
        Self::with_runtime_home_alias(false).await
    }
    async fn with_runtime_home_alias(alias: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let home = root.join("claude");
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        let executable = root.join("claude-test");
        std::fs::write(&executable, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.272 (Claude Code)'; else cat \"$CLAUDE_CONFIG_DIR/active-agents.json\"; fi\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let native = Uuid::new_v4();
        let process = vibe_platform::process_identity(std::process::id())
            .await
            .unwrap();
        let endpoint = root.join("native.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let listener = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    let mut buffer = Vec::new();
                    socket.read_to_end(&mut buffer).await.unwrap();
                    assert!(
                        buffer.is_empty(),
                        "Service must never submit native auth or user frames"
                    );
                });
            }
        });
        let start = tokio::process::Command::new("/bin/ps")
            .args(["-p", &process.process_id.to_string(), "-o", "lstart="])
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .output()
            .await
            .unwrap();
        let start = String::from_utf8(start.stdout).unwrap().trim().to_owned();
        write_json(
            &home.join("active-agents.json"),
            &json!([{"sessionId":native,"pid":process.process_id,"cwd":home,"kind":"interactive"}]),
        );
        write_json(
            &home.join(format!("sessions/{}.json", process.process_id)),
            &json!({
                "pid":process.process_id,"sessionId":native,"version":"2.1.272","peerProtocol":1,
                "messagingSocketPath":endpoint,"status":"idle","procStart":start,"cwd":home
            }),
        );
        let hash = format!(
            "{:x}",
            Sha256::digest(endpoint.to_str().unwrap().as_bytes())
        );
        let key = home.join(format!("sessions/{}.{hash}.key", process.process_id));
        write_json(&key, &json!({"peerToken":"a".repeat(32),"procStart":start}));
        std::fs::set_permissions(key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let ipc = root.join("ipc");
        let transport = MacOsLocalTransport::new(&ipc).unwrap();
        let config = ServiceConfig::isolated(
            root.join("state"),
            LocalEndpoint::parse(ipc.join("service.sock").to_string_lossy()).unwrap(),
        )
        .with_tool_programs(
            None,
            Some((
                executable,
                if alias {
                    home.join("sessions/..")
                } else {
                    home.clone()
                },
            )),
        );
        let server = ServiceServer::bind(Arc::new(transport), &config)
            .await
            .unwrap();
        Self {
            _directory: directory,
            listener,
            server,
            identity: Identity {
                home,
                session_id: native,
                claude_process: process,
                hook_process: process,
                bridge_process: process,
            },
            lease: "b".repeat(64),
        }
    }
    fn auth(&self) -> Authentication {
        Authentication {
            identity: self.identity.clone(),
            lease: self.lease.clone(),
        }
    }
    fn session(&self) -> ToolSessionId {
        self.identity.session().unwrap()
    }
    fn persist(&self) {
        let db = self.server.state.database.lock().unwrap();
        ClaudeBridgeRepository::new(&db)
            .save(&ClaudeBridgeRecord {
                session: self.session().as_str().to_owned(),
                identity: serde_json::to_value(&self.identity).unwrap(),
                lease_digest: digest(&self.lease).unwrap(),
            })
            .unwrap();
    }
    async fn pending(&self, owner: Option<Uuid>, expires: Instant) -> oneshot::Receiver<()> {
        let (claimed, receipt) = oneshot::channel();
        let mut runtime = self.server.state.claude_bridges.lock().await;
        let bridge = runtime.bridges.get_mut(self.session().as_str()).unwrap();
        bridge.pending = Some(Pending {
            operation: Uuid::nil(),
            text: "first\n第二行".into(),
            owner,
            expires,
            claimed,
        });
        bridge.notify.notify_one();
        receipt
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.listener.abort();
    }
}
fn write_json(path: &Path, value: &Value) {
    std::fs::write(path, value.to_string()).unwrap();
}

#[tokio::test]
async fn empty_discovery_and_bridge_accept_any_version_but_require_protocol_and_identity() {
    let fixture = Fixture::new().await;
    fixture.persist();
    let state = &fixture.server.state;
    let path = fixture.identity.home.join(format!(
        "sessions/{}.json",
        fixture.identity.claude_process.process_id
    ));
    let original: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for version in [Some("9999.0.0-preview"), Some(""), None] {
        let mut registry = original.clone();
        if let Some(version) = version {
            registry["version"] = json!(version);
        } else {
            registry.as_object_mut().unwrap().remove("version");
        }
        write_json(&path, &registry);
        state.discovery_reads.invalidate();
        state.register_claude_bridge(fixture.auth()).await.unwrap();
        let list = state.list_conversations().await.unwrap();
        assert_eq!(list.conversations.len(), 1);
        let summary = &list.conversations[0];
        assert_eq!(summary.session_id, fixture.session());
        assert!(summary.not_started && summary.actions.send);
        assert!(!fixture.identity.home.join("projects").exists());
    }
    for (field, value) in [
        ("peerProtocol", json!(999)),
        ("sessionId", json!(Uuid::new_v4())),
        ("procStart", json!("unverified start")),
    ] {
        let mut registry = original.clone();
        registry["version"] = json!("9999.0.0-preview");
        registry[field] = value;
        write_json(&path, &registry);
        state.discovery_reads.invalidate();
        assert!(state.register_claude_bridge(fixture.auth()).await.is_err());
        assert!(
            state
                .list_conversations()
                .await
                .unwrap()
                .conversations
                .is_empty()
        );
    }
}

#[tokio::test]
async fn recovery_requires_exact_persisted_lease_and_live_generations() {
    let fixture = Fixture::new().await;
    let state = &fixture.server.state;
    // Equal processes cannot satisfy initial descendant authentication.
    assert!(state.register_claude_bridge(fixture.auth()).await.is_err());
    fixture.persist();
    let mut bad = fixture.auth();
    bad.lease = "c".repeat(64);
    assert!(state.register_claude_bridge(bad).await.is_err());
    assert_eq!(
        state.register_claude_bridge(fixture.auth()).await.unwrap(),
        json!({"registered":true})
    );
    let mut bad = fixture.auth();
    bad.identity.bridge_process.started_at += 1;
    assert!(state.poll_claude_bridge(bad).await.is_err());
    let mut bad = fixture.auth();
    bad.identity.session_id = Uuid::new_v4();
    assert!(state.poll_claude_bridge(bad).await.is_err());
    // Restart loses pending bodies and recovers only the exact same binding.
    let pending = fixture
        .pending(None, Instant::now() + Duration::from_secs(4))
        .await;
    state.claude_bridges.lock().await.bridges.clear();
    assert!(pending.await.is_err());
    state.register_claude_bridge(fixture.auth()).await.unwrap();
    assert!(
        state.claude_bridges.lock().await.bridges[fixture.session().as_str()]
            .pending
            .is_none()
    );
    let db = state.database.lock().unwrap();
    let record = ClaudeBridgeRepository::new(&db)
        .get(fixture.session().as_str())
        .unwrap()
        .unwrap();
    let raw = serde_json::to_string(&record).unwrap();
    assert!(!raw.contains(&fixture.lease) && !raw.contains("first") && !raw.contains("peerToken"));
}

#[tokio::test]
async fn claim_is_once_and_rechecks_auth_expiry_cancellation_and_device() {
    let fixture = Fixture::new().await;
    fixture.persist();
    let state = &fixture.server.state;
    state.register_claude_bridge(fixture.auth()).await.unwrap();
    let mut receipt = fixture
        .pending(None, Instant::now() + Duration::from_secs(4))
        .await;
    let mut bad = fixture.auth();
    bad.lease = "c".repeat(64);
    assert!(state.poll_claude_bridge(bad).await.is_err());
    assert!(matches!(
        receipt.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert_eq!(
        state.poll_claude_bridge(fixture.auth()).await.unwrap(),
        json!({"operation":Uuid::nil(),"text":"first\n第二行"})
    );
    receipt.await.unwrap();
    {
        state.claude_bridges.lock().await.bridges[fixture.session().as_str()]
            .notify
            .notify_one();
    }
    assert!(
        state
            .poll_claude_bridge(fixture.auth())
            .await
            .unwrap()
            .is_null()
    );
    let receipt = fixture
        .pending(None, Instant::now() - Duration::from_secs(1))
        .await;
    assert!(
        state
            .poll_claude_bridge(fixture.auth())
            .await
            .unwrap()
            .is_null()
    );
    assert!(receipt.await.is_err());
    drop(
        fixture
            .pending(None, Instant::now() + Duration::from_secs(4))
            .await,
    );
    assert!(
        state
            .poll_claude_bridge(fixture.auth())
            .await
            .unwrap()
            .is_null()
    );
    let receipt = fixture
        .pending(
            Some(Uuid::new_v4()),
            Instant::now() + Duration::from_secs(4),
        )
        .await;
    assert!(state.poll_claude_bridge(fixture.auth()).await.is_err());
    assert!(receipt.await.is_err());
}

#[tokio::test]
async fn bridge_rpc_is_never_available_to_unauthenticated_or_terminal_host_clients() {
    let fixture = Fixture::new().await;
    let params = json!({"identity":fixture.identity,"lease":fixture.lease});
    for method in [
        "claude.hook.bridge.register",
        "claude.hook.bridge.poll",
        "claude.hook.bridge.bootstrap",
    ] {
        let request = vibe_protocol::Request::new(method, params.clone()).unwrap();
        let response =
            crate::conversations::dispatch_claude_hook(&request, None, &fixture.server.state).await;
        assert!(matches!(response, vibe_protocol::Response::Failure(_)));
        let host = vibe_protocol::Hello {
            component: vibe_protocol::ComponentKind::TerminalHost,
            component_version: "synthetic".into(),
            protocols: vibe_protocol::ProtocolRange::CURRENT,
            capabilities: vibe_protocol::CapabilitySet::new(Vec::new()).unwrap(),
        };
        let response = crate::conversations::dispatch_claude_hook(
            &request,
            Some(&host),
            &fixture.server.state,
        )
        .await;
        assert!(matches!(response, vibe_protocol::Response::Failure(_)));
    }
}

#[tokio::test]
async fn claim_and_other_peer_records_cannot_replace_exact_native_receipt() {
    let fixture = Fixture::new().await;
    fixture.persist();
    let state = Arc::clone(&fixture.server.state);
    state.register_claude_bridge(fixture.auth()).await.unwrap();
    let session = fixture.session();
    let request = vibe_protocol::ConversationSendRequest {
        session_id: session.clone(),
        operation_id: vibe_protocol::OperationId::new(),
        text: "first\n第二行".into(),
    };
    let operation = request.operation_id.to_string();
    let runtime = state
        .session_runtime(ToolKind::Claude, &session)
        .unwrap()
        .unwrap();
    let sender = Arc::clone(&state);
    let send = tokio::spawn(async move {
        sender
            .send_via_claude_bridge(&runtime, &request, None)
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while state.claude_bridges.lock().await.bridges[session.as_str()]
        .pending
        .is_none()
    {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let claimed = state.poll_claude_bridge(fixture.auth()).await.unwrap();
    assert_eq!(claimed["operation"], operation);
    assert!(!send.is_finished());
    let projects = fixture.identity.home.join("projects/test");
    std::fs::create_dir_all(&projects).unwrap();
    let path = projects.join(format!("{}.jsonl", fixture.identity.session_id));
    let mut receipt = json!({"type":"user","uuid":operation,"sessionId":fixture.identity.session_id,
        "cwd":fixture.identity.home,"origin":{"kind":"peer","from":"other-peer","msg_id":operation},
        "message":{"role":"user","content":"Another Claude session sent a message:\nfirst\n第二行\n\nThis came from another Claude session — not typed by your user, synthetic envelope"}});
    std::fs::write(&path, format!("{receipt}\n")).unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !send.is_finished(),
        "another peer cannot confirm this operation"
    );
    receipt["origin"]["from"] = json!("vibe-keeper");
    std::fs::write(&path, format!("{receipt}\n")).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), send)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(result.accepted);
    assert_eq!(result.native_action_id, operation);
}

#[tokio::test]
async fn bridge_matches_canonical_home_but_refuses_a_different_home() {
    let fixture = Fixture::with_runtime_home_alias(true).await;
    fixture.persist();
    let state = &fixture.server.state;
    state.register_claude_bridge(fixture.auth()).await.unwrap();
    let other = fixture.identity.home.with_file_name("other-home");
    std::fs::create_dir(&other).unwrap();
    let mut wrong = fixture.auth();
    wrong.identity.home = other.canonicalize().unwrap();
    assert!(state.register_claude_bridge(wrong).await.is_err());
}
