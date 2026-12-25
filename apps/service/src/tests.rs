#[cfg(unix)]
mod automation_delivery;
#[cfg(unix)]
mod claude_attention;
#[cfg(unix)]
mod claude_integration;
#[path = "tests/codex_empty.rs"]
mod codex_empty;
mod codex_title;
#[cfg(target_os = "macos")]
mod codex_versions;
mod conversation_close;
mod image_messages;
#[cfg(unix)]
mod interactions;
#[path = "tests/pairing.rs"]
mod pairing;
#[path = "tests/relay.rs"]
mod relay_access;
#[path = "tests/tailscale.rs"]
mod tailscale_https;
#[path = "tests/tailscale_modes.rs"]
mod tailscale_modes;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::json;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
use uuid::Uuid;
use vibe_platform::{
    LocalTransport, PlatformErrorCode,
    testing::{FakePlatform, PlatformCall, PlatformOperation},
};
#[cfg(unix)]
use vibe_protocol::WindowId;
use vibe_protocol::{OperationId, RequestId, Revision, SuccessResponse};

use super::access::{ServiceRemoteConversationSource, remote_conversation_error};
use super::conversations::{conversation_guard_available, terminate_confirmed_process};
use super::*;

#[test]
fn only_explicit_application_selection_waits_for_user_instead_of_rpc_timeout() {
    assert_eq!(client_response_timeout("workspace.open_file_with"), None);
    assert_eq!(
        client_response_timeout("text.translate"),
        Some(Duration::from_secs(100))
    );
    for method in [
        "system.hello",
        "workspace.open_file",
        "workspace.files",
        "workspace.open_file_with.extra",
        "terminal.input",
    ] {
        assert_eq!(
            client_response_timeout(method),
            Some(Duration::from_secs(35))
        );
    }
}

#[test]
fn remote_conversation_errors_map_without_leaking_internals() {
    let map = |code| remote_conversation_error(&ApiError::new(code, "internal detail", false));
    assert_eq!(map(ErrorCode::NotFound), RemoteConversationError::NotFound);
    assert_eq!(
        map(ErrorCode::InvalidRequest),
        RemoteConversationError::InvalidRequest
    );
    assert_eq!(
        map(ErrorCode::OutcomeUnknown),
        RemoteConversationError::OutcomeUnknown
    );
    assert_eq!(
        map(ErrorCode::CapabilityUnavailable),
        RemoteConversationError::Unsupported
    );
    assert_eq!(
        map(ErrorCode::Internal),
        RemoteConversationError::Unavailable
    );
}

#[tokio::test]
async fn remote_conversation_source_fails_closed_without_a_living_service() {
    let source = ServiceRemoteConversationSource {
        state: std::sync::Weak::new(),
    };
    assert_eq!(
        source.list().await,
        Err(RemoteConversationError::Unavailable)
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_tool_resolution_prefers_path_then_current_user_install_locations() {
    use std::{collections::HashMap, ffi::OsString};

    let directory = tempdir().expect("temporary directory");
    let inherited = directory.path().join("inherited");
    let app_data = directory.path().join("roaming");
    let npm_shim_directory = app_data.join("npm");
    let node_version_root = directory.path().join("nvm");
    let old_node = node_version_root.join("v20.19.0");
    let new_node = node_version_root.join("v22.23.2");
    for path in [&inherited, &npm_shim_directory, &old_node, &new_node] {
        std::fs::create_dir_all(path).expect("tool directory");
    }
    std::fs::write(inherited.join("codex.cmd"), b"inherited").expect("inherited shim");
    std::fs::write(npm_shim_directory.join("claude.cmd"), b"npm").expect("npm shim");
    std::fs::write(old_node.join("codex.cmd"), b"old").expect("old nvm shim");
    std::fs::write(new_node.join("codex.cmd"), b"new").expect("new nvm shim");
    let environment = HashMap::from([
        ("APPDATA", app_data.into_os_string()),
        ("NVM_HOME", node_version_root.into_os_string()),
    ]);
    let lookup = |name: &str| environment.get(name).cloned();
    let inherited_path = std::env::join_paths([&inherited]).expect("PATH");
    let empty_path = OsString::new();

    assert_eq!(
        resolve_tool_executable_with("codex", Some(&inherited_path), lookup,),
        Some(inherited.join("codex.cmd"))
    );
    assert_eq!(
        resolve_tool_executable_with("claude", Some(&empty_path), lookup),
        Some(npm_shim_directory.join("claude.cmd"))
    );

    std::fs::remove_file(inherited.join("codex.cmd")).expect("remove inherited shim");
    assert_eq!(
        resolve_tool_executable_with("codex", Some(&empty_path), lookup),
        None
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_tool_resolution_ignores_inactive_nvm_tools_but_accepts_active_paths() {
    use std::{collections::HashMap, ffi::OsString};

    let directory = tempdir().expect("temporary directory");
    let roaming = directory.path().join("roaming");
    let nvm = roaming.join("nvm");
    let inactive = nvm.join("v18.20.8");
    let active = directory.path().join("active-node");
    for path in [&inactive, &active] {
        std::fs::create_dir_all(path).expect("tool directory");
    }
    for tool in ["codex", "claude"] {
        std::fs::write(inactive.join(format!("{tool}.cmd")), b"old shim").expect("inactive tool");
    }
    let mut environment = HashMap::from([
        ("APPDATA", roaming.into_os_string()),
        ("NVM_HOME", nvm.into_os_string()),
        ("NVM_SYMLINK", active.clone().into_os_string()),
    ]);
    let empty = OsString::new();
    for tool in ["codex", "claude"] {
        assert_eq!(
            resolve_tool_executable_with(tool, Some(&empty), |key| environment.get(key).cloned()),
            None,
            "inactive {tool} must not become a source"
        );
        std::fs::write(active.join(format!("{tool}.cmd")), b"active shim").expect("active tool");
        assert_eq!(
            resolve_tool_executable_with(tool, Some(&empty), |key| environment.get(key).cloned()),
            Some(active.join(format!("{tool}.cmd")))
        );
        let explicit = std::env::join_paths([&inactive]).expect("explicit PATH");
        assert_eq!(
            resolve_tool_executable_with(tool, Some(&explicit), |key| environment
                .get(key)
                .cloned()),
            Some(inactive.join(format!("{tool}.cmd"))),
            "explicit PATH retains priority"
        );
    }
    environment.remove("NVM_SYMLINK");
    for tool in ["codex", "claude"] {
        assert_eq!(
            resolve_tool_executable_with(tool, Some(&empty), |key| environment.get(key).cloned()),
            None
        );
    }
}

#[tokio::test]
async fn absent_tools_return_success_without_unavailable_sources() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let config = config.with_tool_programs(None, None);
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("bind service");
    let listed = server.state.list_conversations().await.expect("empty list");
    assert!(listed.conversations.is_empty());
    assert!(listed.sources.is_empty());
}

#[tokio::test]
async fn remote_events_reuse_observations_and_do_not_publish_unchanged_snapshots() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let config = config.with_tool_programs(None, None);
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let initial = server
        .state
        .remote_events
        .snapshot(&vibe_remote::RemoteEventsCursor::default());
    let cursor = vibe_remote::RemoteEventsCursor {
        generation: Some(initial.generation),
        after: Some(initial.to_sequence),
    };
    server.state.list_conversations().await.unwrap();
    let first = server.state.remote_events.snapshot(&cursor);
    assert_eq!(first.events.len(), 1);
    server.state.list_conversations().await.unwrap();
    assert_eq!(server.state.remote_events.snapshot(&cursor), first);
}

#[tokio::test]
async fn termination_requires_confirmed_start_identity_and_does_not_retry() {
    let platform = FakePlatform::new();
    let original = ProcessIdentity {
        process_id: 4242,
        started_at: 101,
    };
    platform.add_process(original);
    let stale = ConversationProcessIdentity {
        process_id: 4242,
        started_at: "100".to_owned(),
    };
    assert_eq!(
        terminate_confirmed_process(&platform, original, &stale)
            .await
            .expect_err("stale confirmation")
            .code,
        ErrorCode::StaleTarget
    );
    assert!(platform.calls().is_empty());

    let expected = ConversationProcessIdentity {
        process_id: 4242,
        started_at: "101".to_owned(),
    };
    terminate_confirmed_process(&platform, original, &expected)
        .await
        .expect("exact process terminated");
    assert_eq!(
        platform.calls(),
        vec![PlatformCall::Operation(PlatformOperation::ProcessTerminate)]
    );
    assert_eq!(
        platform
            .identity(4242)
            .await
            .expect_err("process ended")
            .code,
        PlatformErrorCode::NotFound
    );
}

#[test]
fn termination_session_lookup_ignores_ambiguous_unrelated_history() {
    let directory = tempdir().expect("temporary home");
    let sessions = directory.path().join("sessions/2026/09/27");
    std::fs::create_dir_all(&sessions).expect("sessions directory");
    let target = Uuid::new_v4();
    let unrelated = Uuid::new_v4();
    let write_record = |prefix: &str, native: Uuid| {
        std::fs::write(
            sessions.join(format!("rollout-{prefix}-{native}.jsonl")),
            format!(
                "{}\n",
                json!({
                    "timestamp": "2026-09-27T01:00:00Z",
                    "type": "session_meta",
                    "payload": { "id": native, "cwd": directory.path() }
                })
            ),
        )
        .expect("session record");
    };
    write_record("target", target);
    let adapter = CodexAdapter::new(
        std::env::current_exe().expect("test executable"),
        directory.path(),
    )
    .expect("adapter");
    let target_id = adapter.discover_sessions().expect("target discovered")[0]
        .id
        .clone();
    write_record("other-a", unrelated);
    write_record("other-b", unrelated);
    assert_eq!(
        find_codex_session(&adapter, &target_id)
            .expect("target remains readable")
            .native_id,
        target
    );
}

#[cfg(target_os = "macos")]
fn isolated_transport_and_config() -> (
    tempfile::TempDir,
    vibe_platform::macos::MacOsLocalTransport,
    ServiceConfig,
) {
    let directory = tempdir().expect("temporary directory");
    let state_root = directory.path().join("state");
    let ipc_root = state_root.join("ipc");
    let transport = vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).expect("transport");
    let endpoint = LocalEndpoint::parse(ipc_root.join(SERVICE_ENDPOINT_NAME).to_string_lossy())
        .expect("endpoint");
    let config = ServiceConfig::isolated(state_root, endpoint);
    (directory, transport, config)
}

#[cfg(unix)]
fn enable_enhanced_guard(config: &ServiceConfig) {
    let database = Database::open(config.database_path()).expect("preferences database");
    let repository = vibe_storage::WorkspacePreferencesRepository::new(&database);
    let mut preferences = repository.get().expect("preferences");
    preferences.enhanced_guard_enabled = true;
    repository
        .save(preferences.revision, preferences)
        .expect("enable enhanced guard");
}

#[test]
fn native_guards_are_exposed_without_window_capability() {
    assert!(conversation_guard_available(
        vibe_protocol::ToolKind::Codex,
        true,
    ));
    assert!(conversation_guard_available(
        vibe_protocol::ToolKind::Claude,
        false,
    ));
}

#[cfg(target_os = "windows")]
fn isolated_transport_and_config() -> (
    tempfile::TempDir,
    vibe_platform::windows::WindowsLocalTransport,
    ServiceConfig,
) {
    let directory = tempdir().expect("temporary directory");
    let state_root = directory.path().join("state");
    std::fs::create_dir_all(&state_root).expect("state directory");
    let endpoint = LocalEndpoint::parse(format!(
        r"\\.\pipe\vibe-keeper-service-test-{}",
        Uuid::new_v4().simple()
    ))
    .expect("endpoint");
    let transport =
        vibe_platform::windows::WindowsLocalTransport::for_current_user().expect("transport");
    let config = ServiceConfig::isolated(state_root, endpoint);
    (directory, transport, config)
}

fn client_hello(component: ComponentKind) -> Hello {
    Hello {
        component,
        component_version: "test-client".to_owned(),
        protocols: ProtocolRange::CURRENT,
        capabilities: CapabilitySet::new(Vec::new()).expect("capabilities"),
    }
}

fn request(method: &str, params: Value) -> Request<Value> {
    Request::new(method, params).expect("request")
}

async fn exchange(connection: &dyn LocalConnection, request: &Request<Value>) -> Response<Value> {
    connection
        .send(&serde_json::to_vec(request).expect("serialize request"))
        .await
        .expect("send request");
    let bytes = timeout(Duration::from_secs(5), connection.receive())
        .await
        .expect("response timeout")
        .expect("receive response");
    serde_json::from_slice(&bytes).expect("response")
}

async fn pair_remote(address: &str, code: &str) -> vibe_remote::PairDeviceResponse {
    let body = serde_json::to_vec(&vibe_remote::PairDeviceRequest {
        code: code.to_owned(),
        display_name: "test phone".to_owned(),
    })
    .expect("pair request");
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("remote connection");
    let head = format!(
        "POST /v1/pair HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .await
        .expect("pair headers");
    stream.write_all(&body).await.expect("pair body");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("pair response");
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("HTTP response head");
    let head = std::str::from_utf8(&response[..split]).expect("response head");
    assert!(
        head.starts_with("HTTP/1.1 200"),
        "unexpected response: {head}"
    );
    serde_json::from_slice(&response[split + 4..]).expect("pair response body")
}

#[cfg(unix)]
pub(crate) fn scripted_codex(directory: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = directory.join("codex-test");
    std::fs::write(&path, include_str!("tests/fixtures/codex.py")).expect("scripted codex");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
        .expect("codex script mode");
    path
}

#[cfg(target_os = "windows")]
pub(crate) fn scripted_codex(directory: &Path) -> PathBuf {
    let script = directory.join("codex-test.js");
    std::fs::write(&script, include_str!("tests/fixtures/codex.cjs"))
        .expect("scripted Codex JavaScript");
    let wrapper = directory.join("codex-test.cmd");
    std::fs::write(&wrapper, "@echo off\r\nnode \"%~dp0codex-test.js\" %*\r\n")
        .expect("scripted Codex wrapper");
    wrapper
}

#[cfg(unix)]
pub(crate) fn scripted_claude(directory: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = directory.join("claude-test");
    std::fs::write(
            &path,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.272 (Claude Code)'; exit 0; fi\nif [ \"$1\" = \"agents\" ]; then cat \"$CLAUDE_CONFIG_DIR/active-agents.json\" 2>/dev/null || echo '[]'; exit 0; fi\nexit 1\n",
        )
        .expect("scripted claude");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
        .expect("claude script mode");
    path
}

#[cfg(target_os = "windows")]
pub(crate) fn scripted_claude(directory: &Path) -> PathBuf {
    let path = directory.join("claude-test.cmd");
    std::fs::write(
            &path,
            "@echo off\r\nif \"%1\"==\"--version\" (echo 2.1.272 ^(Claude Code^) & exit /b 0)\r\nif \"%1\"==\"agents\" goto agents\r\nexit /b 1\r\n:agents\r\nif exist \"%CLAUDE_CONFIG_DIR%\\active-agents.json\" type \"%CLAUDE_CONFIG_DIR%\\active-agents.json\"\r\nif not exist \"%CLAUDE_CONFIG_DIR%\\active-agents.json\" echo []\r\nexit /b 0\r\n",
        )
        .expect("scripted Claude wrapper");
    path
}

fn success_result(response: Response<Value>, expected_id: RequestId) -> Value {
    match response {
        Response::Success(SuccessResponse {
            request_id, result, ..
        }) => {
            assert_eq!(request_id, expected_id);
            result
        }
        Response::Failure(failure) => panic!("unexpected failure: {:?}", failure.error),
    }
}

#[tokio::test]
async fn current_user_rpc_requires_hello_reports_live_sqlite_and_shuts_down() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind service");

    let blocked_config = ServiceConfig::isolated(
        config.state_root().join("blocked-second-instance"),
        config.endpoint().clone(),
    );
    let second = ServiceServer::bind(Arc::new(transport.clone()), &blocked_config)
        .await
        .err()
        .expect("second service must lose endpoint race");
    assert!(matches!(second, ServiceError::Platform(_)));
    assert!(!blocked_config.state_root().exists());
    assert!(!blocked_config.database_path().exists());

    let server_task = tokio::spawn(server.run());
    let client = transport
        .connect(config.endpoint())
        .await
        .expect("current-user connection");

    let before_hello = request("system.state", json!({}));
    let response = exchange(client.as_ref(), &before_hello).await;
    match response {
        Response::Failure(failure) => assert_eq!(failure.error.code, ErrorCode::Unauthorized),
        Response::Success(_) => panic!("state must require hello"),
    }

    let hello = request(
        "system.hello",
        serde_json::to_value(client_hello(ComponentKind::Desktop)).expect("hello params"),
    );
    let hello_result = success_result(exchange(client.as_ref(), &hello).await, hello.request_id);
    let hello_result: SystemHelloResult =
        serde_json::from_value(hello_result).expect("hello result");
    assert_eq!(hello_result.service.component, ComponentKind::Service);
    assert_eq!(hello_result.negotiated.version, PROTOCOL_VERSION);

    let state = request("system.state", json!({}));
    let state_result = success_result(exchange(client.as_ref(), &state).await, state.request_id);
    let state_result: SystemStateResult =
        serde_json::from_value(state_result).expect("state result");
    assert_eq!(state_result.status, ServiceRuntimeStatus::Ready);
    assert_eq!(
        state_result.schema_version,
        vibe_storage::CURRENT_SCHEMA_VERSION
    );
    assert!(config.database_path().is_file());

    let shutdown = request("system.shutdown", json!({}));
    let shutdown_result = success_result(
        exchange(client.as_ref(), &shutdown).await,
        shutdown.request_id,
    );
    assert_eq!(shutdown_result, json!({"accepted": true}));

    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("service shutdown timeout")
        .expect("service task")
        .expect("service run");
}

#[tokio::test]
async fn protocol_mismatch_and_host_shutdown_are_rejected_without_side_effects() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind service");
    let server_task = tokio::spawn(server.run());

    let host = transport
        .connect(config.endpoint())
        .await
        .expect("host client");
    let mut incompatible = request("system.hello", json!({}));
    incompatible.protocol = PROTOCOL_VERSION + 1;
    let response = exchange(host.as_ref(), &incompatible).await;
    match response {
        Response::Failure(failure) => {
            assert_eq!(failure.error.code, ErrorCode::ProtocolMismatch);
        }
        Response::Success(_) => panic!("incompatible protocol must fail"),
    }

    let hello = request(
        "system.hello",
        serde_json::to_value(client_hello(ComponentKind::TerminalHost)).expect("hello params"),
    );
    let _ = success_result(exchange(host.as_ref(), &hello).await, hello.request_id);

    let changed_identity = request(
        "system.hello",
        serde_json::to_value(client_hello(ComponentKind::Cli)).expect("changed hello params"),
    );
    let response = exchange(host.as_ref(), &changed_identity).await;
    match response {
        Response::Failure(failure) => assert_eq!(failure.error.code, ErrorCode::Conflict),
        Response::Success(_) => panic!("connection identity change must fail"),
    }

    let invalid_state = request("system.state", json!({"unexpected": true}));
    let response = exchange(host.as_ref(), &invalid_state).await;
    match response {
        Response::Failure(failure) => {
            assert_eq!(failure.error.code, ErrorCode::InvalidRequest);
        }
        Response::Success(_) => panic!("non-empty state params must fail"),
    }

    let terminal_list = request("terminal.list", json!({}));
    let response = exchange(host.as_ref(), &terminal_list).await;
    match response {
        Response::Failure(failure) => assert_eq!(failure.error.code, ErrorCode::Forbidden),
        Response::Success(_) => panic!("Host must not list Desktop terminals"),
    }

    let shutdown = request("system.shutdown", json!({}));
    let response = exchange(host.as_ref(), &shutdown).await;
    match response {
        Response::Failure(failure) => assert_eq!(failure.error.code, ErrorCode::Forbidden),
        Response::Success(_) => panic!("host shutdown must fail"),
    }

    let desktop = transport
        .connect(config.endpoint())
        .await
        .expect("desktop client");
    let hello = request(
        "system.hello",
        serde_json::to_value(client_hello(ComponentKind::Cli)).expect("hello params"),
    );
    let _ = success_result(exchange(desktop.as_ref(), &hello).await, hello.request_id);
    for client in [host.as_ref(), desktop.as_ref()] {
        let stop = request("system.stop_for_update", json!({}));
        match exchange(client, &stop).await {
            Response::Failure(failure) => assert_eq!(failure.error.code, ErrorCode::Forbidden),
            Response::Success(_) => panic!("only the Desktop may stop the Service for an update"),
        }
    }
    let shutdown = request("system.shutdown", json!({}));
    let _ = success_result(
        exchange(desktop.as_ref(), &shutdown).await,
        shutdown.request_id,
    );
    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("service shutdown timeout")
        .expect("service task")
        .expect("service run");
}

#[tokio::test]
async fn retired_profile_rpc_and_profile_launch_are_rejected_without_new_state() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind");
    let launch = vibe_protocol::TerminalLaunchRequest {
        create: vibe_protocol::TerminalCreateRequest {
            operation_id: vibe_protocol::OperationId::new(),
            display_name: None,
            working_directory: None,
            initial_size: vibe_protocol::HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
        },
        tool: vibe_protocol::ToolKind::Codex,
        profile_id: Some(vibe_protocol::ProfileId::new()),
        expected_revision: Some(vibe_protocol::Revision::INITIAL),
    };
    assert_eq!(
        server
            .state
            .terminal_launch_plan(Some(&launch))
            .expect_err("retired launch")
            .code,
        ErrorCode::CapabilityUnavailable
    );
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect");
    for method in [
        "profile.list",
        "profile.save",
        "profile.import",
        "profile.duplicate",
        "profile.activate",
        "profile.delete",
    ] {
        let result: Result<serde_json::Value, _> = client.call(method, json!({})).await;
        assert!(
            matches!(
                result,
                Err(ServiceClientError::Remote(ApiError {
                    code: ErrorCode::CapabilityUnavailable,
                    ..
                }))
            ),
            "{method}"
        );
    }
    assert!(!config.state_root().join("profiles").exists());
    client.system_shutdown().await.expect("shutdown");
    task.await.expect("task").expect("run");
}

#[tokio::test]
async fn missing_lan_interface_degrades_remote_without_blocking_local_service() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport.clone()),
        &config,
        Arc::new(FakePlatform::new()),
    )
    .await
    .expect("bind");
    let ip = "10.255.255.254".parse().expect("ip");
    assert!(
        !vibe_platform::local_network_addresses()
            .expect("addresses")
            .contains(&ip)
    );
    {
        let database = server.state.database.lock().expect("database");
        RemoteAccessRepository::new(&database)
            .update_lan(vibe_protocol::Revision::INITIAL, 4443, ip)
            .expect("persist vanished interface");
    }
    drop(server);
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport.clone()),
        &config,
        Arc::new(FakePlatform::new()),
    )
    .await
    .expect("local Service survives");
    assert_eq!(
        server.state.snapshot().expect("state").status,
        ServiceRuntimeStatus::Ready
    );
    let remote = server.state.access_status().await.expect("remote status");
    assert!(!remote.enabled && remote.error.is_some() && remote.url.is_none());
    assert!(
        server
            .state
            .configure_lan(vibe_protocol::AccessLanConfigureRequest {
                operation_id: vibe_protocol::OperationId::new(),
                address: "0.0.0.0".into(),
                port: 0
            })
            .await
            .is_err()
    );
    assert!(
        server
            .state
            .configure_lan(vibe_protocol::AccessLanConfigureRequest {
                operation_id: vibe_protocol::OperationId::new(),
                address: "8.8.8.8".into(),
                port: 0
            })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn legacy_https_settings_require_explicit_http_selection() {
    let Some(ip) = vibe_platform::local_network_addresses()
        .expect("local addresses")
        .into_iter()
        .next()
    else {
        return;
    };
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind");
    {
        let database = server.state.database.lock().expect("database");
        let repository = RemoteAccessRepository::new(&database);
        let lan = repository
            .update_lan(vibe_protocol::Revision::INITIAL, 0, ip)
            .expect("persist LAN");
        repository
            .update_external_origin(lan.revision, Some("https://vibe.example.com"), false)
            .expect("persist old HTTPS origin");
    }
    drop(server);
    rusqlite::Connection::open(config.database_path())
        .expect("open old database")
        .execute(
            "DELETE FROM settings WHERE key = 'remote.lan.http_confirmed'",
            [],
        )
        .expect("simulate pre-HTTP settings");

    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("restart");
    let state = &server.state;
    let status = state.access_status().await.expect("legacy status");
    assert!(!status.enabled);
    assert!(status.lan_url.is_none());
    assert!(status.external_upstream.is_none());
    assert_eq!(
        status.external_origin.as_deref(),
        Some("https://vibe.example.com")
    );

    let external = state
        .configure_external(vibe_protocol::AccessExternalConfigureRequest {
            operation_id: vibe_protocol::OperationId::new(),
            expected_revision: status.revision,
            origin: Some("http://vibe.example.com".into()),
        })
        .await
        .expect("select HTTP external origin");
    assert!(external.status.external_upstream.is_some());
    assert!(external.status.lan_url.is_none());

    let lan = state
        .configure_lan(vibe_protocol::AccessLanConfigureRequest {
            operation_id: vibe_protocol::OperationId::new(),
            address: ip.to_string(),
            port: 0,
        })
        .await
        .expect("select LAN HTTP explicitly");
    assert!(lan.status.lan_url.is_some());
    assert!(lan.status.external_upstream.is_some());
}

/// ADR0375: keep-awake was removed; a policy row saved by an older Service is ignored and the
/// former RPCs fall through to the unknown-method failure without side effects.
#[tokio::test]
async fn removed_power_rpcs_are_unknown_and_saved_policy_is_ignored() {
    let (_directory, transport, config) = isolated_transport_and_config();
    {
        drop(vibe_storage::Database::open(config.database_path()).expect("create schema"));
        rusqlite::Connection::open(config.database_path())
            .expect("database")
            .execute(
                "INSERT INTO settings (key, value_json, revision, updated_at_ms) VALUES ('power.policy', '{\"revision\":1,\"enabled\":true}', 1, 0)",
                [],
            )
            .expect("legacy power policy");
    }
    let server = ServiceServer::bind_with_platforms(
        Arc::new(transport.clone()),
        &config,
        Arc::new(FakePlatform::new()),
    )
    .await
    .expect("bind with legacy policy row");
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect");
    for (method, params) in [
        ("power.status", json!({})),
        (
            "power.configure",
            json!({ "operation_id": "00000000-0000-4000-8000-000000000001", "expected_revision": 1, "enabled": false }),
        ),
    ] {
        assert!(matches!(
            client.call::<_, Value>(method, params).await,
            Err(ServiceClientError::Remote(ApiError {
                code: ErrorCode::InvalidRequest,
                ..
            }))
        ));
    }
    let _: SystemShutdownResult = client
        .call("system.shutdown", json!({}))
        .await
        .expect("shutdown service");
    timeout(Duration::from_secs(5), task)
        .await
        .expect("service shutdown timeout")
        .expect("service task")
        .expect("service run");
}

#[tokio::test]
async fn workspace_preferences_are_revisioned_and_receipt_replay_safe() {
    use vibe_protocol::{
        OperationId, Revision, WorkspacePreferences, WorkspacePreferencesSaveRequest,
    };
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind");
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect");
    let preferences: WorkspacePreferences = client
        .call("workspace.preferences.get", serde_json::json!({}))
        .await
        .expect("get");
    assert_eq!(preferences, WorkspacePreferences::default());
    let request = WorkspacePreferencesSaveRequest {
        operation_id: OperationId::new(),
        expected_revision: preferences.revision,
        preferences: WorkspacePreferences {
            retry_delay_ms: 7000,
            max_attempts: 5,
            system_notifications_enabled: true,
            error_notifications_enabled: false,
            system_error_notifications_enabled: Some(false),
            notification_channels: vibe_protocol::NotificationChannels {
                dingtalk: vibe_protocol::WebhookChannel {
                    enabled: true,
                    error_notifications_enabled: Some(false),
                    webhook_url: "https://oapi.dingtalk.com/robot/send?access_token=abc".into(),
                    secret: "SECtest".into(),
                    target: String::new(),
                },
                ..Default::default()
            },
            ..preferences
        },
    };
    let saved: WorkspacePreferences = client
        .call("workspace.preferences.save", request.clone())
        .await
        .expect("save");
    let replay: WorkspacePreferences = client
        .call("workspace.preferences.save", request.clone())
        .await
        .expect("replay");
    assert_eq!(saved, replay);
    assert!(saved.system_notifications_enabled);
    assert!(!saved.error_notifications_enabled);
    assert!(!saved.system_error_notifications_enabled());
    assert!(saved.notification_channels.dingtalk.enabled);
    assert_eq!(
        saved.notification_channels.dingtalk.webhook_url,
        "https://oapi.dingtalk.com/robot/send?access_token=abc"
    );
    assert_eq!(saved.revision, Revision::new(1));
    let stale = WorkspacePreferencesSaveRequest {
        operation_id: OperationId::new(),
        ..request
    };
    assert!(
        client
            .call::<_, WorkspacePreferences>("workspace.preferences.save", stale)
            .await
            .is_err()
    );
    let current: WorkspacePreferences = client
        .call("workspace.preferences.get", serde_json::json!({}))
        .await
        .expect("get saved");
    assert_eq!(current, saved);
    client.system_shutdown().await.expect("shutdown");
    task.await.expect("task").expect("run");
}

#[tokio::test]
async fn enhanced_guard_is_off_by_default_and_window_access_is_opt_in() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let platform = FakePlatform::new();
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport.clone()),
        &config,
        Arc::new(platform.clone()),
    )
    .await
    .expect("bind service");
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect client");
    let capability = client
        .hello()
        .service
        .capabilities
        .get(CapabilityId::WindowDiscovery)
        .expect("window capability");
    assert!(!capability.available);
    assert_eq!(capability.reason, Some(CapabilityReason::PolicyDisabled));
    // ADR0378: user-facing window discovery is removed; the method no longer exists.
    assert!(matches!(
        client.call::<_, Value>("window.list", json!({})).await,
        Err(ServiceClientError::Remote(ApiError {
            code: ErrorCode::InvalidRequest,
            ..
        }))
    ));
    assert!(!platform.calls().iter().any(|call| matches!(
        call,
        PlatformCall::Operation(PlatformOperation::ListWindows)
    )));

    let preferences = client
        .call::<_, vibe_protocol::WorkspacePreferences>("workspace.preferences.get", json!({}))
        .await
        .expect("get preferences");
    assert!(!preferences.enhanced_guard_enabled);
    let mut enabled = preferences.clone();
    enabled.enhanced_guard_enabled = true;
    client
        .call::<_, vibe_protocol::WorkspacePreferences>(
            "workspace.preferences.save",
            vibe_protocol::WorkspacePreferencesSaveRequest {
                operation_id: vibe_protocol::OperationId::new(),
                expected_revision: preferences.revision,
                preferences: enabled,
            },
        )
        .await
        .expect("enable enhanced guard");
    assert!(matches!(
        client.call::<_, Value>("window.list", json!({})).await,
        Err(ServiceClientError::Remote(ApiError {
            code: ErrorCode::InvalidRequest,
            ..
        }))
    ));
    assert!(!platform.calls().iter().any(|call| matches!(
        call,
        PlatformCall::Operation(PlatformOperation::ListWindows)
    )));

    client.system_shutdown().await.expect("shutdown");
    task.await.expect("task").expect("run");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn conversation_list_reads_only_sessions_confirmed_as_open() {
    let (directory, transport, config) = isolated_transport_and_config();
    let codex_home = directory.path().join("codex-home");
    let sessions = codex_home.join("sessions/2026/09/19");
    std::fs::create_dir_all(&sessions).expect("codex sessions");
    let active = Uuid::new_v4();
    let subagent = Uuid::new_v4();
    let stale = Uuid::new_v4();
    let unrecorded = Uuid::new_v4();
    let lock_dir = codex_home.join("thread-writer-locks");
    std::fs::create_dir_all(&lock_dir).expect("codex lock directory");
    let open_lock = |id: Uuid| {
        let lock_path = lock_dir.join(format!("{id}.lock"));
        #[cfg(unix)]
        {
            std::fs::File::create(&lock_path).expect("active Codex lock")
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::OpenOptionsExt;

            const FILE_SHARE_READ: u32 = 0x0000_0001;
            const FILE_SHARE_WRITE: u32 = 0x0000_0002;
            const FILE_SHARE_DELETE: u32 = 0x0000_0004;
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(&lock_path)
                .expect("active Codex lock")
        }
    };
    let codex_lock = open_lock(active);
    let _subagent_lock = open_lock(subagent);
    // This fixture has no daemon proxy. Failed empty discovery must preserve the file session.
    let _unrecorded_lock = open_lock(unrecorded);
    let record = |id: Uuid, preview: &str| {
        format!(
            "{}\n{}\n",
            json!({
                "timestamp": "2026-09-19T01:00:00Z",
                "type": "session_meta",
                "payload": {"id": id, "cwd": directory.path()}
            }),
            json!({
                "timestamp": "2026-09-19T01:00:01Z",
                "type": "event_msg",
                "payload": {"type": "user_message", "message": preview}
            })
        )
    };
    std::fs::write(
        sessions.join(format!("rollout-{active}.jsonl")),
        record(active, "hello active"),
    )
    .expect("active session");
    // The same writer owns a main session and an internal child in the same project. The child
    // must stay out of the public list both while the main is open and after only it closes.
    std::fs::write(
        sessions.join(format!("rollout-{subagent}.jsonl")),
        format!(
            "{}\n",
            json!({"type": "session_meta", "payload": {
                "id": subagent, "cwd": directory.path(),
                "source": {"subagent": {"thread_spawn": {"parent_thread_id": active, "depth": 1}}}
            }})
        ),
    )
    .expect("internal subagent");
    // Unrelated history a full scan would reject: one native identity spread over two
    // rollout files plus one unparsable record. None of it may hide the open session.
    std::fs::write(
        sessions.join(format!("rollout-2026-09-18-{stale}.jsonl")),
        record(stale, "stale"),
    )
    .expect("stale session");
    std::fs::write(
        sessions.join(format!("rollout-2026-09-19-{stale}.jsonl")),
        record(stale, "stale"),
    )
    .expect("duplicate stale session");
    std::fs::write(
        sessions.join(format!("rollout-{}.jsonl", Uuid::new_v4())),
        "corrupt\n",
    )
    .expect("corrupt neighbor");

    let config = config.with_tool_programs(
        Some((scripted_codex(directory.path()), codex_home.clone())),
        None,
    );
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport.clone()),
        &config,
        Arc::new(FakePlatform::new()),
    )
    .await
    .expect("bind service");
    let server_task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect client");

    let listed = client
        .conversation_list()
        .await
        .expect("list conversations");
    assert_eq!(listed.conversations.len(), 1);
    assert_eq!(listed.conversations[0].preview, "hello active");
    assert!(!listed.conversations[0].not_started);
    assert_eq!(listed.conversations[0].working_directory, directory.path());

    assert!(listed.sources.iter().all(|source| source.available));
    let ambiguous = sessions.join(format!("ambiguous-{active}.jsonl"));
    std::fs::write(&ambiguous, record(active, "duplicate active")).expect("ambiguous active file");
    tokio::time::sleep(Duration::from_millis(800)).await;
    let failed = client
        .conversation_list()
        .await
        .expect("source failure is explicit");
    assert!(failed.conversations.is_empty());
    assert!(
        failed
            .sources
            .iter()
            .any(|source| !source.available && source.error_code == Some(ErrorCode::StaleTarget))
    );
    std::fs::remove_file(ambiguous).expect("remove isolated ambiguity");
    // ADR0527: a lock released while its holder keeps running (here this test process) is
    // invisible to the reused display scan for at most LOCK_PROBE_REUSE.
    drop(codex_lock);
    tokio::time::sleep(crate::conversations::LOCK_PROBE_REUSE + Duration::from_millis(800)).await;
    assert!(
        client
            .conversation_list()
            .await
            .expect("list after closing the tool")
            .conversations
            .is_empty()
    );

    // A new session's lock file is seen at once; its holder exiting is seen on the next read.
    #[cfg(unix)]
    {
        let resumed = Uuid::new_v4();
        std::fs::write(
            sessions.join(format!("rollout-{resumed}.jsonl")),
            record(resumed, "hello holder"),
        )
        .expect("holder session");
        let lock_path = lock_dir.join(format!("{resumed}.lock"));
        std::fs::write(&lock_path, b"").expect("holder lock");
        let mut holder = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("exec 9<\"$0\"; exec sleep 30")
            .arg(&lock_path)
            .spawn()
            .expect("lock holder");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            tokio::time::sleep(Duration::from_millis(800)).await;
            let listed = client.conversation_list().await.expect("list with holder");
            if listed
                .conversations
                .iter()
                .any(|c| c.preview == "hello holder")
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "held lock never listed"
            );
        }
        holder.kill().expect("stop holder");
        holder.wait().expect("reap holder");
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(
            client
                .conversation_list()
                .await
                .expect("list after holder exit")
                .conversations
                .is_empty(),
            "an exited holder is noticed without waiting for reuse to expire"
        );
    }

    let _: SystemShutdownResult = client
        .call("system.shutdown", json!({}))
        .await
        .expect("shutdown service");
    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("service shutdown timeout")
        .expect("service task")
        .expect("service run");
}

#[cfg(unix)]
fn append_terminal_reply_turns(path: &Path) {
    use std::io::Write;
    let mut transcript = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("append transcript");
    for record in [
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","internal_chat_message_metadata_passthrough":{"turn_id":"request-1"},"content":[{"type":"output_text","text":"final answer"}]}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-2"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","internal_chat_message_metadata_passthrough":{"turn_id":"request-2"},"content":[{"type":"output_text","text":"next turn answer"}]}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-2"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","internal_chat_message_metadata_passthrough":{"turn_id":"turn-1"},"content":[{"type":"output_text","text":"unattributed answer must not replace turn-1"}]}}),
    ] {
        writeln!(transcript, "{record}").expect("flush final transcript");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_reply_read_confirms_only_an_observed_turn() {
    use vibe_protocol::{ConversationTerminalStatus, TerminalReplyReason};

    let (directory, transport, config) = isolated_transport_and_config();
    let codex_home = directory.path().join("codex-home");
    let codex_native = Uuid::new_v4();
    let codex_sessions = codex_home.join("sessions/2026/09/19");
    std::fs::create_dir_all(&codex_sessions).expect("codex sessions");
    let lock_dir = codex_home.join("thread-writer-locks");
    std::fs::create_dir_all(&lock_dir).expect("codex lock directory");
    let _codex_lock =
        std::fs::File::create(lock_dir.join(format!("{codex_native}.lock"))).expect("lock");
    std::fs::write(
        codex_sessions.join(format!("rollout-{codex_native}.jsonl")),
        format!(
            "{}\n{}\n{}\n",
            json!({"timestamp":"2026-09-19T01:00:00Z","type":"session_meta","payload":{"id":codex_native,"cwd":directory.path()}}),
            json!({"timestamp":"2026-09-19T01:00:01Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}),
            json!({"timestamp":"2026-09-19T01:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}),
        ),
    )
    .expect("codex session");
    std::fs::write(
        codex_home.join("test-turn.json"),
        serde_json::to_vec(&json!({
            "id": "turn-1",
            "status": "completed",
            "completedAt": "2026-09-19T01:00:04Z"
        }))
        .expect("turn state"),
    )
    .expect("turn file");
    let config = config.with_tool_programs(
        Some((scripted_codex(directory.path()), codex_home.clone())),
        None,
    );
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("bind service");
    let state = Arc::clone(&server.state);

    let listed = state
        .list_conversations()
        .await
        .expect("list conversations");
    let conversation = listed.conversations.first().expect("conversation");
    assert_eq!(conversation.status, ConversationRuntimeStatus::Completed);

    // The native terminal observation can precede the transcript's final flush.
    let request = ConversationTerminalReplyRequest {
        session_id: conversation.session_id.clone(),
        terminal_turn_id: conversation.native_turn_id.clone().expect("terminal turn"),
        terminal_status: ConversationTerminalStatus::Completed,
    };
    let pending = state
        .read_terminal_reply(request.clone())
        .await
        .expect("late transcript");
    assert_eq!(
        pending,
        ConversationTerminalReplyResult::Rejected {
            reason: TerminalReplyReason::TranscriptPending
        }
    );
    append_terminal_reply_turns(&codex_sessions.join(format!("rollout-{codex_native}.jsonl")));

    let confirmed = state
        .read_terminal_reply(request.clone())
        .await
        .expect("terminal reply");
    match confirmed {
        ConversationTerminalReplyResult::Confirmed { message } => {
            assert_eq!(message.text, "final answer");
            assert_eq!(message.native_turn_id.as_deref(), Some("turn-1"));
        }
        other => panic!("expected confirmed reply, got {other:?}"),
    }

    // A turn this instance never observed has no baseline and must not be guessed.
    let unknown = state
        .read_terminal_reply(ConversationTerminalReplyRequest {
            terminal_turn_id: "turn-unobserved".into(),
            ..request.clone()
        })
        .await
        .expect("unobserved turn");
    assert_eq!(
        unknown,
        ConversationTerminalReplyResult::Rejected {
            reason: TerminalReplyReason::BaselineMissing
        }
    );

    // A status that conflicts with the receipt is rejected instead of re-read.
    let conflict = state
        .read_terminal_reply(ConversationTerminalReplyRequest {
            terminal_status: ConversationTerminalStatus::Failed,
            ..request
        })
        .await
        .expect("conflicting status");
    assert_eq!(
        conflict,
        ConversationTerminalReplyResult::Rejected {
            reason: TerminalReplyReason::IdentityMismatch
        }
    );
}

#[cfg(unix)]
#[tokio::test]
async fn stalled_conversation_source_is_bounded_and_reported_unavailable() {
    use std::os::unix::fs::PermissionsExt;

    let (directory, transport, config) = isolated_transport_and_config();
    let executable = directory.path().join("stalled-claude");
    // Stall the native agents query, rather than relying on a version gate.
    std::fs::write(&executable, "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.272 (Claude Code)'; exit 0; fi\nexec /bin/sleep 30\n").expect("stalled tool");
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))
        .expect("tool mode");
    let home = directory.path().join("stalled-claude-home");
    std::fs::create_dir_all(&home).expect("tool home");
    let config = config.with_tool_programs(None, Some((executable, home)));
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("bind service");

    let started = Instant::now();
    // Desktop, remote and the guard worker must share this slow observation, rather than
    // each waiting five more seconds behind it and eventually exceeding the RPC budget.
    let listed =
        futures_util::future::join_all((0..4).map(|_| server.state.list_conversations())).await;
    assert!(started.elapsed() < Duration::from_secs(6));
    for listed in listed {
        let listed = listed.expect("bounded source failure");
        assert!(listed.conversations.is_empty());
        assert_eq!(listed.sources.len(), 1);
        assert!(!listed.sources[0].available);
        assert_eq!(
            listed.sources[0].error_code,
            Some(ErrorCode::CapabilityUnavailable)
        );
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scripted_native_conversations_confirm_codex_and_reject_unconfirmed_claude_mutations() {
    let (directory, transport, config) = isolated_transport_and_config();
    let codex_home = directory.path().join("codex-home");
    let claude_home = directory.path().join("claude-home");
    let codex_native = Uuid::new_v4();
    let claude_native = Uuid::new_v4();
    let codex_sessions = codex_home.join("sessions/2026/09/19");
    let claude_sessions = claude_home.join("projects/test-project");
    std::fs::create_dir_all(&codex_sessions).expect("codex sessions");
    std::fs::create_dir_all(&claude_sessions).expect("claude sessions");
    let lock_dir = codex_home.join("thread-writer-locks");
    std::fs::create_dir_all(&lock_dir).expect("codex lock directory");
    let lock_path = lock_dir.join(format!("{codex_native}.lock"));
    #[cfg(unix)]
    let codex_lock = std::fs::File::create(&lock_path).expect("active Codex lock");
    #[cfg(target_os = "windows")]
    let codex_lock = {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        const FILE_SHARE_DELETE: u32 = 0x0000_0004;
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&lock_path)
            .expect("active Codex lock")
    };
    std::fs::write(
        codex_sessions.join(format!("rollout-{codex_native}.jsonl")),
        format!(
            "{}\n{}\n",
            json!({
                "timestamp": "2026-09-19T01:00:00Z",
                "type": "session_meta",
                "payload": {"id": codex_native, "cwd": directory.path()}
            }),
            json!({
                "timestamp": "2026-09-19T01:00:01Z",
                "type": "event_msg",
                "payload": {"type": "user_message", "message": "hello Codex"}
            })
        ),
    )
    .expect("codex session");
    let codex_segment = Uuid::new_v4();
    std::fs::write(
        codex_sessions.join(format!(
            "rollout-2026-09-19T01-00-02-{codex_native}_{codex_segment}.jsonl"
        )),
        format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "timestamp": "2026-09-19T01:00:02Z",
                "type": "session_meta",
                "payload": {"id": codex_native, "cwd": directory.path()}
            }),
            json!({
                "timestamp": "2026-09-19T01:00:03Z",
                "type": "event_msg",
                "payload": {"type": "task_started", "turn_id": "turn-1"}
            }),
            json!({
                "timestamp": "2026-09-19T01:00:04Z",
                "type": "response_item",
                "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "latest Codex answer"}]}
            }),
            json!({
                "timestamp": "2026-09-19T01:00:05Z",
                "type": "event_msg",
                "payload": {"type": "task_complete", "turn_id": "turn-1", "error": {"message": "temporary native error"}}
            })
        ),
    )
    .expect("Codex continuation session");
    std::fs::write(
        claude_sessions.join(format!("{claude_native}.jsonl")),
        format!(
            "{}\n",
            json!({
                "sessionId": claude_native,
                "cwd": directory.path(),
                "timestamp": "2026-09-19T01:00:02Z",
                "type": "user",
                "message": {"content": "hello Claude"}
            })
        ),
    )
    .expect("claude session");
    std::fs::write(
        claude_home.join("active-agents.json"),
        serde_json::to_vec(&json!([{
            "sessionId": claude_native,
            "pid": std::process::id(),
            "cwd": directory.path(),
            "kind": "interactive"
        }]))
        .expect("active Claude agent"),
    )
    .expect("active Claude agents");
    let config = config.with_tool_programs(
        Some((scripted_codex(directory.path()), codex_home.clone())),
        Some((scripted_claude(directory.path()), claude_home.clone())),
    );
    let platform = FakePlatform::new();
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport.clone()),
        &config,
        Arc::new(platform),
    )
    .await
    .expect("bind service");
    let state = Arc::clone(&server.state);
    let server_task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect client");

    let listed = client
        .conversation_list()
        .await
        .expect("list conversations");
    assert_eq!(listed.conversations.len(), 2);
    assert_eq!(
        listed.conversations[0].tool,
        vibe_protocol::ToolKind::Claude,
        "newer session is listed first by creation time"
    );
    assert_eq!(
        listed.conversations[1].tool,
        vibe_protocol::ToolKind::Codex,
        "older session remains behind newer session"
    );
    let codex = listed
        .conversations
        .iter()
        .find(|conversation| conversation.tool == vibe_protocol::ToolKind::Codex)
        .expect("Codex conversation")
        .clone();
    let claude = listed
        .conversations
        .iter()
        .find(|conversation| conversation.tool == vibe_protocol::ToolKind::Claude)
        .expect("Claude conversation")
        .clone();
    assert_eq!(codex.preview, "hello Codex");
    assert_eq!(codex.native_turn_id.as_deref(), Some("turn-1"));
    assert!(codex.actions.send && codex.actions.stop && codex.actions.fork);
    assert!(codex.actions.guard);
    assert_eq!(claude.preview, "hello Claude");
    assert!(claude.native_turn_id.is_none());
    assert!(!claude.actions.send && !claude.actions.stop && !claude.actions.fork);
    assert!(claude.actions.guard);
    let read = client
        .conversation_read(ConversationReadRequest {
            session_id: codex.session_id.clone(),
        })
        .await
        .expect("read Codex conversation");
    assert_eq!(read.conversation.status, ConversationRuntimeStatus::Idle);
    assert_eq!(
        read.history.as_ref().expect("history").messages[0].text,
        "hello Codex"
    );
    assert_eq!(
        read.history.as_ref().unwrap().messages[0]
            .recorded_at
            .as_deref(),
        Some("2026-09-19T01:00:01Z")
    );
    let latest_codex = read
        .history
        .as_ref()
        .and_then(|history| history.messages.last())
        .expect("latest Codex continuation message");
    assert_eq!(latest_codex.text, "latest Codex answer");
    assert_eq!(latest_codex.native_turn_id.as_deref(), Some("turn-1"));
    let diagnostic = read
        .history
        .as_ref()
        .and_then(|history| history.diagnostics.first())
        .expect("structured Codex diagnostic");
    assert_eq!(diagnostic.text, "temporary native error");
    assert_eq!(diagnostic.native_turn_id.as_deref(), Some("turn-1"));
    assert_eq!(
        diagnostic.recorded_at.as_deref(),
        Some("2026-09-19T01:00:05Z")
    );
    assert_eq!(
        read.conversation.latest_message_id.as_deref(),
        Some(latest_codex.id.as_str())
    );
    let claude_read = client
        .conversation_read(ConversationReadRequest {
            session_id: claude.session_id.clone(),
        })
        .await
        .expect("Claude history");
    assert_eq!(
        claude_read.history.as_ref().expect("history").messages[0].text,
        "hello Claude"
    );
    assert_eq!(
        claude_read.history.as_ref().unwrap().messages[0]
            .recorded_at
            .as_deref(),
        Some("2026-09-19T01:00:02Z")
    );
    assert!(
        serde_json::to_value(&listed)
            .expect("serialize")
            .get("history")
            .is_none()
    );

    let mut preferences = state.workspace_preferences().expect("preferences");
    preferences
        .session_names
        .insert(codex.session_id.to_string(), "named session".to_owned());
    state
        .save_workspace_preferences(vibe_protocol::WorkspacePreferencesSaveRequest {
            operation_id: vibe_protocol::OperationId::new(),
            expected_revision: preferences.revision,
            preferences,
        })
        .await
        .expect("name");
    let renamed = client
        .conversation_list()
        .await
        .expect("renamed list")
        .conversations
        .into_iter()
        .find(|item| item.session_id == codex.session_id)
        .expect("session");
    assert_eq!(renamed.display_name.as_deref(), Some("named session"));
    let read = client
        .conversation_read(ConversationReadRequest {
            session_id: codex.session_id.clone(),
        })
        .await
        .expect("read named session");
    assert_eq!(read.conversation.display_name, renamed.display_name);
    assert_eq!(
        renamed.latest_message_id.as_deref(),
        read.history
            .as_ref()
            .and_then(|history| history.messages.last())
            .map(|message| message.id.as_str())
    );

    // A profile created by an older release remains a read-only source of session homes.
    let legacy_profile_id = vibe_protocol::ProfileId::new();
    {
        let database = state.database.lock().expect("database");
        ProfileRepository::new(&database)
            .create(&vibe_storage::NewProfile {
                profile_id: legacy_profile_id,
                tool: vibe_protocol::ToolKind::Claude,
                name: "legacy".to_owned(),
                model: "old".to_owned(),
            })
            .expect("seed legacy metadata");
    }
    let profiles_root = config.state_root().join("profiles");
    let legacy_root = profiles_root.join(legacy_profile_id.to_string());
    let legacy_home = legacy_root.join("home-0");
    let legacy_sessions = legacy_home.join("projects/test-project");
    std::fs::create_dir_all(&legacy_sessions).expect("legacy session directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&profiles_root, &legacy_root, &legacy_home] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .expect("private directory");
        }
    }
    let legacy_native = Uuid::new_v4();
    std::fs::write(
        legacy_sessions.join(format!("{legacy_native}.jsonl")),
        format!(
            "{}\n",
            json!({
                "sessionId": legacy_native,
                "cwd": directory.path(),
                "timestamp": "2026-09-19T01:00:03Z",
                "type": "user",
                "message": {"content": "legacy home remains visible"}
            })
        ),
    )
    .expect("legacy session");
    std::fs::write(
        legacy_home.join("active-agents.json"),
        serde_json::to_vec(&json!([{
            "sessionId": legacy_native,
            "pid": std::process::id(),
            "cwd": directory.path(),
            "kind": "interactive"
        }]))
        .expect("legacy active agent"),
    )
    .expect("legacy active agents");
    let legacy_listed = client.conversation_list().await.expect("legacy discovery");
    assert_eq!(legacy_listed.conversations.len(), 3);
    assert!(
        legacy_listed
            .conversations
            .iter()
            .any(|item| item.preview == "legacy home remains visible")
    );

    std::fs::write(
        codex_home.join("test-cli-metadata.json"),
        json!({"live":true}).to_string(),
    )
    .unwrap();
    let send_request = ConversationSendRequest {
        session_id: codex.session_id.clone(),
        operation_id: vibe_protocol::OperationId::new(),
        text: "continue safely".to_owned(),
    };
    let send_result = client
        .conversation_send(send_request.clone())
        .await
        .expect("send Codex message");
    assert_eq!(
        send_result.native_action_id,
        "15a11738-0905-4c9f-8896-9dd9379e744b"
    );
    assert_eq!(
        client
            .conversation_send(send_request)
            .await
            .expect("replay Codex send"),
        send_result
    );
    let source = access::ServiceRemoteConversationSource {
        state: Arc::downgrade(&state),
    };
    let owner = Uuid::new_v4();
    vibe_storage::DeviceRepository::new(&state.database.lock().unwrap())
        .pair(&vibe_storage::NewPairedDevice {
            device_id: owner,
            display_name: "remote send fixture".into(),
            credential_digest: vibe_storage::CredentialDigest::new([42; 32]),
            paired_at_ms: 1,
            expires_at_ms: None,
        })
        .expect("authenticated remote device");
    let remote_request = ConversationSendRequest {
        session_id: codex.session_id.clone(),
        operation_id: vibe_protocol::OperationId::new(),
        text: "remote query test".to_owned(),
    };
    let remote_id = remote_request.operation_id;
    let remote_result = source
        .send(owner, remote_request.clone())
        .await
        .expect("remote send");
    let queried = source
        .send_status(owner, codex.session_id.clone(), remote_id)
        .await
        .expect("query");
    assert_eq!(
        queried.state,
        vibe_protocol::ConversationSendState::Succeeded
    );
    assert_eq!(
        queried.native_action_id.as_deref(),
        Some(remote_result.native_action_id.as_str())
    );
    assert_eq!(
        source
            .send_status(Uuid::new_v4(), codex.session_id.clone(), remote_id)
            .await
            .expect("other device")
            .state,
        vibe_protocol::ConversationSendState::NotFound
    );
    assert_eq!(
        source
            .send(owner, remote_request)
            .await
            .expect("same owner replay"),
        remote_result
    );
    let failed_request = ConversationSendRequest {
        session_id: claude.session_id.clone(),
        operation_id: vibe_protocol::OperationId::new(),
        text: "no hook".to_owned(),
    };
    let failed_id = failed_request.operation_id;
    assert!(source.send(owner, failed_request).await.is_err());
    assert_eq!(
        source
            .send_status(owner, claude.session_id.clone(), failed_id)
            .await
            .expect("failed query")
            .state,
        vibe_protocol::ConversationSendState::Failed
    );

    std::fs::write(
        codex_home.join("test-cli-metadata.json"),
        json!({"live":true}).to_string(),
    )
    .unwrap();
    let stop = ConversationStopRequest {
        session_id: codex.session_id.clone(),
        operation_id: vibe_protocol::OperationId::new(),
        native_turn_id: "turn-1".to_owned(),
    };
    // An old turn cannot stop a later reply or change guard intent.
    let before = state
        .guard_record(&codex.session_id)
        .expect("default guard");
    assert!(
        source
            .stop(
                owner,
                ConversationStopRequest {
                    operation_id: vibe_protocol::OperationId::new(),
                    ..stop.clone()
                }
            )
            .await
            .is_err()
    );
    assert_eq!(state.guard_record(&codex.session_id).unwrap(), before);
    assert!(!codex_home.join("test-interrupts").exists());
    std::fs::write(
        codex_home.join("test-turn.json"),
        json!({"id":"turn-1","status":"inProgress"}).to_string(),
    )
    .unwrap();
    let stopped = source
        .stop(owner, stop.clone())
        .await
        .expect("stop Codex turn");
    assert!(stopped.accepted);
    assert!(state.guard_record(&codex.session_id).is_err());
    client.conversation_list().await.unwrap();
    assert!(state.guard_record(&codex.session_id).is_err());
    assert_eq!(
        source
            .stop(owner, stop.clone())
            .await
            .expect("replay Codex stop"),
        stopped
    );
    assert!(source.stop(Uuid::new_v4(), stop.clone()).await.is_err());
    assert!(client.conversation_stop(stop.clone()).await.is_err());
    assert_eq!(
        std::fs::read_to_string(codex_home.join("test-interrupts")).unwrap(),
        "turn-1\n"
    );
    std::fs::write(
        codex_home.join("test-turn.json"),
        json!({"id":"turn-1","status":"interrupted","completedAt":123}).to_string(),
    )
    .unwrap();
    let continuation = ConversationSendRequest {
        session_id: codex.session_id.clone(),
        operation_id: OperationId::new(),
        text: "继续 exact 中文\n$() `text`".into(),
    };
    let resumed = source
        .send(owner, continuation.clone())
        .await
        .expect("remote continuation starts a turn");
    let sends = std::fs::read_to_string(codex_home.join("test-sends")).unwrap();
    let last: serde_json::Value = serde_json::from_str(sends.lines().last().unwrap()).unwrap();
    assert_eq!(last["input"][0]["text"], continuation.text);
    assert_eq!(source.send(owner, continuation).await.unwrap(), resumed);
    assert_eq!(
        std::fs::read_to_string(codex_home.join("test-sends")).unwrap(),
        sends
    );
    assert!(state.guard_record(&codex.session_id).is_err());
    for mode in ["malformed", "disconnect"] {
        std::fs::write(codex_home.join("test-send-mode"), mode).unwrap();
        let unknown = ConversationSendRequest {
            session_id: codex.session_id.clone(),
            operation_id: OperationId::new(),
            text: "uncertain continuation".into(),
        };
        assert_eq!(
            source.send(owner, unknown.clone()).await,
            Err(RemoteConversationError::OutcomeUnknown)
        );
        let submissions = std::fs::read_to_string(codex_home.join("test-sends")).unwrap();
        assert_eq!(
            source.send(owner, unknown).await,
            Err(RemoteConversationError::OutcomeUnknown)
        );
        assert_eq!(
            std::fs::read_to_string(codex_home.join("test-sends")).unwrap(),
            submissions
        );
    }
    std::fs::remove_file(codex_home.join("test-send-mode")).unwrap();
    std::fs::write(
        codex_home.join("test-turn.json"),
        json!({"id":"turn-1","status":"inProgress"}).to_string(),
    )
    .unwrap();
    let busy_request = ConversationSendRequest {
        session_id: codex.session_id.clone(),
        operation_id: OperationId::new(),
        text: "steer while busy".into(),
    };
    let steered = source.send(owner, busy_request.clone()).await.unwrap();
    assert_eq!(steered.native_action_id, "turn-1");
    let sends = std::fs::read_to_string(codex_home.join("test-sends")).unwrap();
    let appended: Value = serde_json::from_str(sends.lines().last().unwrap()).unwrap();
    assert_eq!(appended["expectedTurnId"], "turn-1");
    assert_eq!(
        appended["clientUserMessageId"],
        busy_request.operation_id.to_string()
    );
    assert_eq!(appended["input"][0]["text"], "steer while busy");
    assert_eq!(
        source.send(owner, busy_request.clone()).await.unwrap(),
        steered
    );
    assert_eq!(
        std::fs::read_to_string(codex_home.join("test-sends")).unwrap(),
        sends
    );
    for mode in ["malformed", "disconnect"] {
        std::fs::write(codex_home.join("test-send-mode"), mode).unwrap();
        let unknown = ConversationSendRequest {
            operation_id: OperationId::new(),
            ..busy_request.clone()
        };
        assert_eq!(
            source.send(owner, unknown.clone()).await,
            Err(RemoteConversationError::OutcomeUnknown)
        );
        let submissions = std::fs::read_to_string(codex_home.join("test-sends")).unwrap();
        assert_eq!(
            source.send(owner, unknown).await,
            Err(RemoteConversationError::OutcomeUnknown)
        );
        assert_eq!(
            std::fs::read_to_string(codex_home.join("test-sends")).unwrap(),
            submissions
        );
    }
    std::fs::remove_file(codex_home.join("test-send-mode")).unwrap();
    for mode in ["malformed", "disconnect"] {
        std::fs::write(codex_home.join("test-interrupt-mode"), mode).unwrap();
        let unknown = ConversationStopRequest {
            operation_id: OperationId::new(),
            ..stop.clone()
        };
        assert_eq!(
            source.stop(owner, unknown.clone()).await,
            Err(RemoteConversationError::OutcomeUnknown)
        );
        let submissions = std::fs::read_to_string(codex_home.join("test-interrupts")).unwrap();
        assert_eq!(
            source.stop(owner, unknown).await,
            Err(RemoteConversationError::OutcomeUnknown)
        );
        assert_eq!(
            std::fs::read_to_string(codex_home.join("test-interrupts")).unwrap(),
            submissions
        );
        assert!(state.guard_record(&codex.session_id).is_err());
    }
    vibe_storage::DeviceRepository::new(&state.database.lock().unwrap())
        .revoke(owner, Revision::INITIAL, 2)
        .unwrap();
    let sends = std::fs::read_to_string(codex_home.join("test-sends")).unwrap();
    assert_eq!(
        source
            .send(
                owner,
                ConversationSendRequest {
                    operation_id: OperationId::new(),
                    ..busy_request
                }
            )
            .await,
        Err(RemoteConversationError::Unauthorized)
    );
    assert_eq!(
        std::fs::read_to_string(codex_home.join("test-sends")).unwrap(),
        sends
    );
    let submissions = std::fs::read_to_string(codex_home.join("test-interrupts")).unwrap();
    assert_eq!(
        source.stop(owner, stop).await,
        Err(RemoteConversationError::Unauthorized)
    );
    assert_eq!(
        std::fs::read_to_string(codex_home.join("test-interrupts")).unwrap(),
        submissions
    );
    let fork = ConversationForkRequest {
        session_id: codex.session_id,
        operation_id: vibe_protocol::OperationId::new(),
        native_turn_id: "turn-1".to_owned(),
        before: true,
    };
    let forked = client
        .conversation_fork(fork.clone())
        .await
        .expect("fork Codex conversation");
    assert_ne!(forked.native_session_id, codex_native);
    assert_eq!(
        client
            .conversation_fork(fork)
            .await
            .expect("replay Codex fork"),
        forked
    );

    let claude_send = ConversationSendRequest {
        session_id: claude.session_id,
        operation_id: vibe_protocol::OperationId::new(),
        text: "must not be delivered".to_owned(),
    };
    let first = client
        .conversation_send(claude_send.clone())
        .await
        .expect_err("unauthenticated Claude send must fail");
    assert!(matches!(
        first,
        ServiceClientError::Remote(ApiError {
            code: ErrorCode::CapabilityUnavailable,
            ..
        })
    ));
    let replay = client
        .conversation_send(claude_send)
        .await
        .expect_err("failed Claude send must not be replayed as success");
    assert!(matches!(
        replay,
        ServiceClientError::Remote(ApiError {
            code: ErrorCode::CapabilityUnavailable | ErrorCode::OutcomeUnknown,
            ..
        })
    ));

    drop(codex_lock);
    std::fs::remove_file(claude_home.join("active-agents.json")).expect("close Claude agent");
    std::fs::remove_file(legacy_home.join("active-agents.json"))
        .expect("close legacy Claude agent");
    state.discovery_reads.invalidate();
    // Invalidation retains a discovery already in flight; wait for fresh lock evidence.
    timeout(Duration::from_secs(5), async {
        loop {
            state.discovery_reads.invalidate();
            let closed = client
                .conversation_list()
                .await
                .expect("list after closing tools");
            if closed.conversations.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("closed writers disappear from fresh discovery");

    let _: SystemShutdownResult = client
        .call("system.shutdown", json!({}))
        .await
        .expect("shutdown service");
    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("service shutdown timeout")
        .expect("service task")
        .expect("service run");
}

#[tokio::test]
async fn access_enable_pair_revoke_disable_is_persisted_and_replay_safe() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind service");
    let server_task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect client");
    assert!(!client.access_status().await.expect("access status").enabled);

    let lan = client
        .access_configure(AccessConfigureRequest {
            operation_id: vibe_protocol::OperationId::new(),
            enabled: true,
            scope: AccessBindScope::LocalNetwork,
            port: 0,
        })
        .await;
    assert!(matches!(
        lan,
        Err(ServiceClientError::Remote(ApiError {
            code: ErrorCode::CapabilityUnavailable,
            ..
        }))
    ));

    let enable = AccessConfigureRequest {
        operation_id: vibe_protocol::OperationId::new(),
        enabled: true,
        scope: AccessBindScope::Loopback,
        port: 0,
    };
    let enabled = client
        .access_configure(enable.clone())
        .await
        .expect("enable access");
    assert_eq!(
        client
            .access_configure(enable)
            .await
            .expect("replay access enable"),
        enabled
    );
    assert!(enabled.status.enabled);
    let address = enabled.status.address.as_deref().expect("listener address");
    let pairing = client.access_pair().await.expect("pairing code");
    let paired = pair_remote(address, &pairing.code).await;
    let devices = client.access_devices().await.expect("list devices");
    assert_eq!(devices.devices.len(), 1);
    assert_eq!(devices.devices[0].device_id, paired.device_id);
    assert_eq!(devices.devices[0].state, AccessDeviceState::Active);

    let revoke = AccessRevokeRequest {
        operation_id: vibe_protocol::OperationId::new(),
        device_id: devices.devices[0].device_id,
        expected_revision: devices.devices[0].revision,
    };
    let revoked = client
        .access_revoke(revoke.clone())
        .await
        .expect("revoke device");
    assert_eq!(revoked.device.state, AccessDeviceState::Revoked);
    assert_eq!(
        client.access_revoke(revoke).await.expect("replay revoke"),
        revoked
    );

    let disabled = client
        .access_configure(AccessConfigureRequest {
            operation_id: vibe_protocol::OperationId::new(),
            enabled: false,
            scope: AccessBindScope::Loopback,
            port: 0,
        })
        .await
        .expect("disable access");
    assert!(!disabled.status.enabled);
    assert!(
        !client
            .access_status()
            .await
            .expect("disabled status")
            .enabled
    );

    let _: SystemShutdownResult = client
        .call("system.shutdown", json!({}))
        .await
        .expect("shutdown service");
    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("service shutdown timeout")
        .expect("service task")
        .expect("service run");
}

#[tokio::test]
async fn external_http_origin_uses_loopback_upstream_and_http_cookie() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use vibe_protocol::OperationId;
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind service");
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect");
    let current = client.access_status().await.expect("status");
    let configured: AccessConfigureResult = client
        .call(
            "access.external.configure",
            vibe_protocol::AccessExternalConfigureRequest {
                operation_id: OperationId::new(),
                expected_revision: current.revision,
                origin: Some("http://vibe.example.com".to_owned()),
            },
        )
        .await
        .expect("configure external origin");
    assert_eq!(
        configured.status.external_origin.as_deref(),
        Some("http://vibe.example.com")
    );
    let enabled = configured;
    let address = enabled
        .status
        .external_upstream
        .as_deref()
        .expect("loopback upstream")
        .trim_start_matches("http://");
    let code = client.access_pair().await.expect("pair code").code;
    let body = serde_json::json!({"code": code, "display_name": "External phone"}).to_string();
    let send = |origin: &'static str| {
        let body = body.clone();
        async move {
            let mut stream = tokio::net::TcpStream::connect(address)
                .await
                .expect("connect upstream");
            let request = format!(
                "POST /v1/pair HTTP/1.1\r\nHost: vibe.example.com\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(request.as_bytes())
                .await
                .expect("send pair");
            let mut response = Vec::new();
            stream.read_to_end(&mut response).await.expect("read pair");
            String::from_utf8(response).expect("utf8 response")
        }
    };
    let rejected = send("https://vibe.example.com").await;
    assert!(rejected.starts_with("HTTP/1.1 403"));
    let paired = send("http://vibe.example.com").await;
    assert!(paired.starts_with("HTTP/1.1 200"), "{paired}");
    assert!(paired.contains("HttpOnly"));
    assert!(!paired.contains("; Secure"));
    // ADR0385: plaintext self-hosted HTTP pairings last 7 days.
    assert!(paired.contains("Max-Age=604800"), "{paired}");
    assert_external_origin_switch(&client, enabled.status.revision, address).await;
    let revision = client.access_status().await.expect("status").revision;
    let _: AccessConfigureResult = client
        .call(
            "access.external.configure",
            vibe_protocol::AccessExternalConfigureRequest {
                operation_id: OperationId::new(),
                expected_revision: revision,
                origin: None,
            },
        )
        .await
        .expect("clear external origin");
    assert!(!client.access_status().await.expect("status").enabled);
    assert!(
        client
            .access_status()
            .await
            .expect("status")
            .external_upstream
            .is_none()
    );
    client.system_shutdown().await.expect("shutdown");
    task.await.expect("task").expect("run");
}

/// ADR0385: an explicitly saved HTTPS origin serves the loopback upstream, accepts only its HTTPS
/// Origin, and issues a Secure device cookie; a legacy unconfirmed HTTPS origin stays inactive.
#[tokio::test]
async fn external_https_origin_uses_loopback_upstream_and_secure_cookie() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use vibe_protocol::OperationId;
    let (_directory, transport, config) = isolated_transport_and_config();
    {
        let database = vibe_storage::Database::open(config.database_path()).expect("database");
        RemoteAccessRepository::new(&database)
            .update_external_origin(
                vibe_protocol::Revision::INITIAL,
                Some("https://vibe.example.com"),
                false,
            )
            .expect("legacy HTTPS origin");
    }
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind service");
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect");
    let legacy = client.access_status().await.expect("legacy status");
    assert_eq!(
        legacy.external_origin.as_deref(),
        Some("https://vibe.example.com")
    );
    assert!(legacy.external_upstream.is_none());
    assert!(!legacy.enabled);
    let configured: AccessConfigureResult = client
        .call(
            "access.external.configure",
            vibe_protocol::AccessExternalConfigureRequest {
                operation_id: OperationId::new(),
                expected_revision: legacy.revision,
                origin: Some("https://vibe.example.com:443/".to_owned()),
            },
        )
        .await
        .expect("save HTTPS origin");
    assert_eq!(
        configured.status.external_origin.as_deref(),
        Some("https://vibe.example.com")
    );
    let address = configured
        .status
        .external_upstream
        .as_deref()
        .expect("loopback upstream")
        .trim_start_matches("http://")
        .to_owned();
    let code = client.access_pair().await.expect("pair code").code;
    let body = serde_json::json!({"code": code, "display_name": "HTTPS phone"}).to_string();
    let send = |origin: &'static str| {
        let (body, address) = (body.clone(), address.clone());
        async move {
            let mut stream = tokio::net::TcpStream::connect(address)
                .await
                .expect("connect upstream");
            let request = format!(
                "POST /v1/pair HTTP/1.1\r\nHost: vibe.example.com\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(request.as_bytes())
                .await
                .expect("send pair");
            let mut response = Vec::new();
            stream.read_to_end(&mut response).await.expect("read pair");
            String::from_utf8(response).expect("utf8 response")
        }
    };
    assert!(
        send("http://vibe.example.com")
            .await
            .starts_with("HTTP/1.1 403")
    );
    let paired = send("https://vibe.example.com").await;
    assert!(paired.starts_with("HTTP/1.1 200"), "{paired}");
    assert!(paired.contains("HttpOnly"));
    assert!(paired.contains("; Secure"));
    assert!(paired.contains("Max-Age=7776000"), "{paired}");
    client.system_shutdown().await.expect("shutdown");
    task.await.expect("task").expect("run");
}

async fn assert_external_origin_switch(
    client: &ServiceClient,
    revision: vibe_protocol::Revision,
    _old_address: &str,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let switched: AccessConfigureResult = client
        .call(
            "access.external.configure",
            vibe_protocol::AccessExternalConfigureRequest {
                operation_id: vibe_protocol::OperationId::new(),
                expected_revision: revision,
                origin: Some("http://other.example.com".to_owned()),
            },
        )
        .await
        .expect("switch external origin");
    assert_eq!(
        switched.status.external_origin.as_deref(),
        Some("http://other.example.com")
    );
    let upstream = switched
        .status
        .external_upstream
        .as_deref()
        .expect("switched upstream")
        .trim_start_matches("http://");
    for (host, expected) in [
        ("vibe.example.com", b"HTTP/1.1 403".as_slice()),
        ("other.example.com", b"HTTP/1.1 200".as_slice()),
    ] {
        let mut stream = tokio::net::TcpStream::connect(upstream)
            .await
            .expect("connect switched upstream");
        stream
            .write_all(
                format!("GET /remote HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .expect("request switched origin");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .await
            .expect("switched response");
        assert!(
            response.starts_with(expected),
            "{host}: {}",
            String::from_utf8_lossy(&response)
        );
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn lan_http_and_external_loopback_proxy_share_access_state() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use vibe_protocol::OperationId;

    let Some(ip) = vibe_platform::local_network_addresses()
        .expect("local addresses")
        .into_iter()
        .next()
    else {
        return;
    };
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind service");
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect");
    let current = client.access_status().await.expect("initial status");
    let _: AccessConfigureResult = client
        .call(
            "access.external.configure",
            vibe_protocol::AccessExternalConfigureRequest {
                operation_id: OperationId::new(),
                expected_revision: current.revision,
                origin: Some("http://vibe.example.com".to_owned()),
            },
        )
        .await
        .expect("configure external origin");
    let configured: AccessConfigureResult = client
        .call(
            "access.lan.configure",
            vibe_protocol::AccessLanConfigureRequest {
                operation_id: OperationId::new(),
                address: ip.to_string(),
                port: 0,
            },
        )
        .await
        .expect("configure LAN HTTP");
    let status = configured.status;
    assert!(status.enabled);
    assert!(
        status
            .url
            .as_deref()
            .is_some_and(|url| url.starts_with("http://"))
    );
    assert!(status.certificate.is_none());
    let upstream = status.external_upstream.expect("external upstream");
    assert!(upstream.starts_with("http://127.0.0.1:"));
    let mut stream = tokio::net::TcpStream::connect(upstream.trim_start_matches("http://"))
        .await
        .expect("connect loopback proxy");
    stream
        .write_all(b"GET /remote HTTP/1.1\r\nHost: vibe.example.com\r\nConnection: close\r\n\r\n")
        .await
        .expect("request proxy page");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("proxy response");
    assert!(
        response.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&response)
    );
    client
        .access_configure(AccessConfigureRequest {
            operation_id: OperationId::new(),
            enabled: false,
            scope: AccessBindScope::Loopback,
            port: 0,
        })
        .await
        .expect("disable LAN listener");
    assert!(
        client
            .access_status()
            .await
            .expect("external status")
            .external_upstream
            .is_some()
    );
    let revision = client.access_status().await.expect("status").revision;
    let _: AccessConfigureResult = client
        .call(
            "access.external.configure",
            vibe_protocol::AccessExternalConfigureRequest {
                operation_id: OperationId::new(),
                expected_revision: revision,
                origin: None,
            },
        )
        .await
        .expect("clear external origin");
    assert!(
        client
            .access_status()
            .await
            .expect("disabled status")
            .external_upstream
            .is_none()
    );
    client.system_shutdown().await.expect("shutdown");
    task.await.expect("task").expect("run");
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn native_guard_observes_failure_once_and_rechecks_before_input() {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("guard-codex");
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).expect("sessions");
    let native = Uuid::new_v4();
    let lock_dir = home.join("thread-writer-locks");
    std::fs::create_dir_all(&lock_dir).expect("lock directory");
    let _active_lock =
        std::fs::File::create(lock_dir.join(format!("{native}.lock"))).expect("active lock");
    std::fs::write(
        sessions.join(format!("rollout-{native}.jsonl")),
        format!(
            "{}\n",
            json!({ "type": "session_meta", "payload": { "id": native, "cwd": directory.path() } })
        ),
    )
    .expect("session");
    let executable = scripted_codex(directory.path());
    let adapter = CodexAdapter::new(&executable, &home).expect("adapter");
    let session_id = adapter.discover_sessions().expect("discover")[0].id.clone();
    let config = config.with_tool_programs(Some((executable, home.clone())), None);
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind");
    let state = Arc::clone(&server.state);
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect");
    let turn = |id: &str, status: &str| {
        std::fs::write(
            home.join("test-turn.json"),
            serde_json::to_vec(
                &json!({ "id": id, "status": status, "completedAt": "2026-09-20T01:00:00Z" }),
            )
            .expect("turn json"),
        )
        .expect("turn");
    };
    client
        .guard_configure(GuardConfigureRequest {
            operation_id: vibe_protocol::OperationId::new(),
            session_id: session_id.clone(),
            enabled: true,
            managed_terminal: None,
            continuation: Some("continue through Codex".to_owned()),
            retry_delay_ms: 1,
            max_attempts: 3,
            retry_policy: None,
        })
        .await
        .expect("configure native guard");
    turn("failed-native", "failed");
    state.observe_native_guards().await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    state.tick_guards().await;
    assert_eq!(
        client.guard_list().await.expect("native guard").guards[0].state,
        GuardRuntimeState::AwaitingResult
    );
    turn("completed-native", "completed");
    state.observe_native_guards().await;
    let completed = &client.guard_list().await.expect("completed guard").guards[0];
    assert_eq!(completed.state, GuardRuntimeState::Armed);
    assert_eq!(completed.attempts, 0);
    let policy = vibe_protocol::GuardRetryPolicy {
        enter: vec![vibe_protocol::GuardEnterRule {
            id: "all".to_owned(),
            pattern: "*".to_owned(),
            schedule: vibe_protocol::GuardRetrySchedule::Interval {
                min_ms: 1000,
                max_ms: 1000,
            },
            max_attempts: None,
        }],
        stop: vec![vibe_protocol::GuardStopRule {
            id: "fatal".to_owned(),
            pattern: "fatal".to_owned(),
        }],
    };
    client
        .guard_configure(GuardConfigureRequest {
            operation_id: vibe_protocol::OperationId::new(),
            session_id: session_id.clone(),
            enabled: true,
            managed_terminal: None,
            continuation: Some("continue through Codex".to_owned()),
            retry_delay_ms: 1000,
            max_attempts: 3,
            retry_policy: Some(policy.clone()),
        })
        .await
        .expect("configure rules");
    std::fs::write(
        home.join("test-turn.json"),
        serde_json::to_vec(&json!({
            "id": "failed-fatal", "status": "failed", "error": { "message": "fatal error" }
        }))
        .expect("fatal turn"),
    )
    .expect("turn file");
    state.observe_native_guards().await;
    let stopped = &client.guard_list().await.expect("stopped guard").guards[0];
    assert_eq!(
        stopped.pause_reason,
        Some(GuardRuntimePauseReason::StopRuleMatched)
    );
    assert_eq!(stopped.retry_policy.as_ref(), Some(&policy));
    assert_eq!(stopped.trigger_log.len(), 1);
    assert_eq!(stopped.trigger_log[0].rule_id.as_deref(), Some("fatal"));
    assert_eq!(
        stopped.trigger_log[0].outcome,
        vibe_protocol::GuardRuleTriggerOutcome::Stopped
    );
    assert!(
        !serde_json::to_string(stopped)
            .unwrap()
            .contains("fatal error")
    );
    // A terminal interrupt also disables paused guards, and the same observation cannot
    // override a later explicit enable. A later interrupt disables a pending retry as well.
    turn("manual-interrupt-1", "interrupted");
    state.observe_native_guards().await;
    assert!(state.guard_record(&session_id).is_err());
    let reenable = GuardConfigureRequest {
        operation_id: vibe_protocol::OperationId::new(),
        session_id: session_id.clone(),
        enabled: true,
        managed_terminal: None,
        continuation: None,
        retry_delay_ms: 10000,
        max_attempts: 3,
        retry_policy: None,
    };
    client.guard_configure(reenable).await.unwrap();
    state.observe_native_guards().await;
    assert!(state.guard_record(&session_id).is_ok());
    turn("new-failure", "failed");
    state.observe_native_guards().await;
    assert_eq!(
        client.guard_list().await.unwrap().guards[0].state,
        GuardRuntimeState::Waiting
    );
    turn("manual-interrupt-2", "interrupted");
    state.observe_native_guards().await;
    state.tick_guards().await;
    assert!(state.guard_record(&session_id).is_err());
    timeout(Duration::from_millis(200), client.system_state())
        .await
        .expect("health remains responsive")
        .expect("state");
    client.system_shutdown().await.expect("shutdown");
    task.await.expect("task").expect("run");
}

#[tokio::test]
#[cfg(unix)]
async fn native_guard_observations_are_bounded_concurrent() {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("guard-concurrency-codex");
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).expect("sessions");
    for _ in 0..4 {
        let native = Uuid::new_v4();
        std::fs::write(
            sessions.join(format!("rollout-{native}.jsonl")),
            format!(
                "{}\n",
                json!({ "type": "session_meta", "payload": {
                    "id": native, "cwd": directory.path()
                } })
            ),
        )
        .expect("session");
    }
    let executable = scripted_codex(directory.path());
    let adapter = CodexAdapter::new(&executable, &home).expect("adapter");
    let sessions = adapter.discover_sessions().expect("discover sessions");
    assert_eq!(sessions.len(), 4);
    let config = config.with_tool_programs(Some((executable, home.clone())), None);
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("bind");
    for session in &sessions {
        server
            .state
            .configure_guard(GuardConfigureRequest {
                operation_id: vibe_protocol::OperationId::new(),
                session_id: session.id.clone(),
                enabled: true,
                managed_terminal: None,
                continuation: Some("continue".to_owned()),
                retry_delay_ms: 1000,
                max_attempts: 3,
                retry_policy: None,
            })
            .await
            .expect("configure guard");
    }
    std::fs::write(
        home.join("test-turn.json"),
        serde_json::to_vec(&json!({
            "id": "failed-concurrently", "status": "failed",
            "completedAt": "2026-10-12T00:00:00Z"
        }))
        .expect("turn json"),
    )
    .expect("turn");
    std::fs::write(home.join("test-turn-delay-ms"), "1000").expect("delay");

    let started = Instant::now();
    server.state.observe_native_guards().await;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "four one-second observations must not run serially: {:?}",
        started.elapsed()
    );
    assert!(
        server
            .state
            .list_guards()
            .unwrap()
            .guards
            .iter()
            .all(|guard| guard.state == GuardRuntimeState::Waiting)
    );
}

#[tokio::test]
#[cfg(unix)]
async fn discovered_codex_guard_reuses_status_and_only_requeries_failure_detail() {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("guard-discovered-status-codex");
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).expect("sessions");
    let native = Uuid::new_v4();
    let lock_dir = home.join("thread-writer-locks");
    std::fs::create_dir_all(&lock_dir).expect("lock directory");
    let _active_lock =
        std::fs::File::create(lock_dir.join(format!("{native}.lock"))).expect("active lock");
    std::fs::write(
        sessions.join(format!("rollout-{native}.jsonl")),
        format!(
            "{}\n",
            json!({ "type": "session_meta", "payload": {
                "id": native, "cwd": directory.path()
            } })
        ),
    )
    .expect("session");
    let executable = scripted_codex(directory.path());
    let config = config.with_tool_programs(Some((executable, home.clone())), None);
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("bind");
    let mut discovered = server
        .state
        .list_conversations()
        .await
        .expect("discover conversation");
    assert_eq!(discovered.conversations.len(), 1);
    assert!(
        server
            .state
            .guard_record(&discovered.conversations[0].session_id)
            .is_ok()
    );
    std::fs::write(home.join("test-turn-delay-ms"), "1500").expect("delay");

    for status in [
        ConversationRuntimeStatus::Idle,
        ConversationRuntimeStatus::Completed,
        ConversationRuntimeStatus::InProgress,
    ] {
        discovered.conversations[0].status = status;
        timeout(
            Duration::from_millis(300),
            server
                .state
                .reconcile_and_observe_native_guards(&discovered),
        )
        .await
        .unwrap_or_else(|_| panic!("{status:?} must reuse the discovery snapshot"));
    }

    std::fs::write(
        home.join("test-turn.json"),
        serde_json::to_vec(&json!({
            "id": "failed-with-detail", "status": "failed",
            "error": { "message": "retryable fixture" }
        }))
        .expect("turn json"),
    )
    .expect("turn file");
    discovered.conversations[0].status = ConversationRuntimeStatus::Failed;
    let started = Instant::now();
    server
        .state
        .reconcile_and_observe_native_guards(&discovered)
        .await;
    assert!(
        started.elapsed() >= Duration::from_millis(1200),
        "failed status must requery the native error detail"
    );
    assert_eq!(
        server.state.list_guards().unwrap().guards[0].state,
        GuardRuntimeState::Waiting
    );
}

#[tokio::test]
async fn guard_replays_receipts_and_persists_native_waiting_state() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind service");
    let server_task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect client");
    let session_id =
        vibe_protocol::ToolSessionId::parse(format!("codex:012345abcdef:{}", Uuid::new_v4()))
            .expect("session id");
    let configure = GuardConfigureRequest {
        operation_id: vibe_protocol::OperationId::new(),
        session_id: session_id.clone(),
        enabled: true,
        managed_terminal: None,
        continuation: Some("continue after the explicit failure".to_owned()),
        retry_delay_ms: 60_000,
        max_attempts: 2,
        retry_policy: None,
    };
    let configured = client
        .guard_configure(configure.clone())
        .await
        .expect("configure guard");
    let replayed = client
        .guard_configure(configure)
        .await
        .expect("replay configure");
    assert_eq!(configured, replayed);
    assert_eq!(
        configured.guard.as_ref().map(|guard| guard.state),
        Some(GuardRuntimeState::Armed)
    );

    let failure = GuardFailureRequest {
        operation_id: vibe_protocol::OperationId::new(),
        session_id: session_id.clone(),
        failure_id: vibe_protocol::OperationId::new(),
    };
    let waiting = client
        .guard_failure(failure.clone())
        .await
        .expect("record failure");
    let replayed = client.guard_failure(failure).await.expect("replay failure");
    assert_eq!(waiting, replayed);
    assert_eq!(
        waiting.guard.as_ref().map(|guard| guard.state),
        Some(GuardRuntimeState::Waiting)
    );

    let _: SystemShutdownResult = client
        .call("system.shutdown", json!({}))
        .await
        .expect("shutdown service");
    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("service shutdown timeout")
        .expect("service task")
        .expect("service run");
    drop(client);

    let restarted = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("restart service");
    let restarted_task = tokio::spawn(restarted.run());
    let restarted_client =
        ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
            .await
            .expect("connect restarted client");
    let persisted = restarted_client
        .guard_list()
        .await
        .expect("persisted guard");
    assert!(persisted.guards.first().is_some_and(|guard| {
        guard.state == GuardRuntimeState::Waiting && guard.pause_reason.is_none()
    }));

    let _: SystemShutdownResult = restarted_client
        .call("system.shutdown", json!({}))
        .await
        .expect("shutdown restarted service");
    timeout(Duration::from_secs(5), restarted_task)
        .await
        .expect("restarted service shutdown timeout")
        .expect("restarted service task")
        .expect("restarted service run");
}

#[tokio::test]
async fn guard_preview_rpc_is_read_only_and_validates_rust_patterns() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind");
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("client");
    let mut policy = vibe_protocol::GuardRetryPolicy::default();
    policy.enter[0].pattern = "(?i)timeout".into();
    let request = vibe_protocol::GuardPreviewRequest {
        policy,
        error_detail: Some("SECRET-SAMPLE TIMEOUT".into()),
        now_ms: 1000,
        rule_attempts: vec![0],
    };
    assert!(!format!("{request:?}").contains("SECRET-SAMPLE"));
    let before: vibe_protocol::WorkspacePreferences = client
        .call("workspace.preferences.get", json!({}))
        .await
        .expect("preferences");
    let result: vibe_protocol::GuardPreviewResult = client
        .call("guard.preview", &request)
        .await
        .expect("preview");
    assert_eq!(
        result.outcome,
        vibe_protocol::GuardRuleTriggerOutcome::Scheduled
    );
    assert_eq!(result.earliest_at_ms, Some(2000));
    assert!(client.guard_list().await.expect("guards").guards.is_empty());
    let after: vibe_protocol::WorkspacePreferences = client
        .call("workspace.preferences.get", json!({}))
        .await
        .expect("preferences after");
    assert_eq!(before, after);
    let mut invalid = request;
    invalid.policy.enter[0].pattern = "[".into();
    assert!(
        client
            .call::<_, vibe_protocol::GuardPreviewResult>("guard.preview", &invalid)
            .await
            .is_err()
    );
    let _: SystemShutdownResult = client
        .call("system.shutdown", json!({}))
        .await
        .expect("shutdown");
    task.await.expect("join").expect("run");
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One RPC lifecycle, including the ADR0506 heartbeat refusal.
async fn automation_rpc_is_local_revisioned_and_keeps_text_out_of_summaries_and_receipts() {
    use vibe_protocol::{
        AutomationConfig, AutomationControlRequest, AutomationDetail, AutomationListResult,
        AutomationSaveRequest, AutomationSchedule, AutomationSummary, OperationId, Revision,
    };
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport.clone()),
        &config,
        Arc::new(FakePlatform::new()),
    )
    .await
    .unwrap();
    let state = Arc::clone(&server.state);
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .unwrap();
    let request = AutomationSaveRequest {
        operation_id: OperationId::new(),
        expected_revision: None,
        enabled: false,
        config: AutomationConfig {
            id: Uuid::new_v4(),
            session_id: "codex:0123456789ab:11111111-1111-4111-8111-111111111111"
                .parse()
                .unwrap(),
            schedule: AutomationSchedule::Interval {
                start_at_ms: 4_102_444_800_000,
                every_ms: 3_600_000,
            },
            text: "private automated message".into(),
            max_sends: None,
            builtin_target: None,
        },
    };
    // ADR0506: the idle heartbeat schedule no longer exists; an old client's request is refused.
    let mut heartbeat = serde_json::to_value(&request).unwrap();
    heartbeat["operation_id"] = json!(OperationId::new());
    heartbeat["config"]["schedule"] = json!({"kind": "heartbeat", "idle_ms": 180_000});
    assert!(matches!(
        client
            .call::<_, AutomationSummary>("automation.save", heartbeat)
            .await,
        Err(crate::ServiceClientError::Remote(error)) if error.code == vibe_protocol::ErrorCode::InvalidRequest
    ));
    let saved: AutomationSummary = client
        .call("automation.save", request.clone())
        .await
        .unwrap();
    let replay: AutomationSummary = client
        .call("automation.save", request.clone())
        .await
        .unwrap();
    assert_eq!(saved, replay);
    let list: AutomationListResult = client.call("automation.list", json!({})).await.unwrap();
    assert_eq!(list.tasks.len(), 1);
    assert!(
        !serde_json::to_string(&list)
            .unwrap()
            .contains("private automated message")
    );
    let detail: AutomationDetail = client
        .call("automation.get", json!({"id": saved.id}))
        .await
        .unwrap();
    assert_eq!(detail.config.text, "private automated message");
    let receipt = ReceiptRepository::new(&state.database.lock().unwrap())
        .get(request.operation_id)
        .unwrap();
    assert!(
        !serde_json::to_string(&receipt.result)
            .unwrap()
            .contains("private automated message")
    );
    let mut edit = request.clone();
    edit.operation_id = OperationId::new();
    edit.expected_revision = Some(saved.revision);
    edit.config.text = "edited message".into();
    let updated: AutomationSummary = client.call("automation.save", edit.clone()).await.unwrap();
    edit.operation_id = OperationId::new();
    assert!(
        client
            .call::<_, AutomationSummary>("automation.save", edit)
            .await
            .is_err()
    );
    let host = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::TerminalHost)
        .await
        .unwrap();
    assert!(
        host.call::<_, AutomationListResult>("automation.list", json!({}))
            .await
            .is_err()
    );
    let deleted: Value = client
        .call(
            "automation.delete",
            AutomationControlRequest {
                operation_id: OperationId::new(),
                id: saved.id,
                expected_revision: updated.revision,
                enabled: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(deleted["accepted"], true);
    assert_eq!(saved.revision, Revision::new(0));
    client.system_shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn automation_restart_preserves_unknown_and_never_replays_an_expired_occurrence() {
    use vibe_protocol::{AutomationConfig, AutomationSchedule, OperationId, Revision};
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport.clone()),
        &config,
        Arc::new(FakePlatform::new()),
    )
    .await
    .unwrap();
    let now = unix_time_millis().unwrap();
    let automation_config = AutomationConfig {
        id: Uuid::new_v4(),
        session_id: "codex:0123456789ab:11111111-1111-4111-8111-111111111111"
            .parse()
            .unwrap(),
        schedule: AutomationSchedule::Once { at_ms: now - 1000 },
        text: "private".into(),
        max_sends: None,
        builtin_target: None,
    };
    let mut job = vibe_core::automation::AutomationJob::new(automation_config, true, now - 2000);
    job.stage(now - 1000, OperationId::new(), "turn1".into());
    server
        .state
        .persist_automation(
            &automation::Entry {
                revision: Revision::new(0),
                job,
            },
            None,
        )
        .unwrap();
    drop(server);
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport),
        &config,
        Arc::new(FakePlatform::new()),
    )
    .await
    .unwrap();
    server.state.tick_automations().await;
    let runtime = server.state.automations.lock().await;
    let entry = runtime.jobs.values().next().unwrap();
    assert_eq!(entry.job.pause_reason.as_deref(), Some("outcome_unknown"));
    assert_eq!(entry.job.sent_count, 0);
    assert!(entry.job.completed);
}

/// An isolated scripted Codex whose latest turn is completed, with a Service around it.
#[cfg(unix)]
async fn scripted_codex_automation() -> (
    (tempfile::TempDir, std::fs::File),
    ServiceServer,
    FakePlatform,
    vibe_protocol::ToolSessionId,
) {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("automation-codex");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::create_dir_all(home.join("thread-writer-locks")).unwrap();
    let native = Uuid::new_v4();
    // Held open for the test: the scripted Codex reports this handle as the session writer.
    let lock = std::fs::File::create(
        home.join("thread-writer-locks")
            .join(format!("{native}.lock")),
    )
    .unwrap();
    std::fs::write(
        home.join("sessions")
            .join(format!("rollout-{native}.jsonl")),
        format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path()}})
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("test-turn.json"),
        json!({"id":"completed-1","status":"completed"}).to_string(),
    )
    .unwrap();
    std::fs::write(
        home.join("test-cli-metadata.json"),
        json!({"live":true}).to_string(),
    )
    .unwrap();
    let executable = scripted_codex(directory.path());
    let session = CodexAdapter::new(&executable, &home)
        .unwrap()
        .discover_sessions()
        .unwrap()[0]
        .id
        .clone();
    let config = config.with_tool_programs(Some((executable, home)), None);
    let platform = FakePlatform::new();
    let server = ServiceServer::bind_with_window_platform(
        Arc::new(transport),
        &config,
        Arc::new(platform.clone()),
    )
    .await
    .unwrap();
    ((directory, lock), server, platform, session)
}

/// ADR0538: a Codex session outside a built-in terminal is never a scheduled-message target; a
/// due task pauses without sending or recording, and resumes once the session is built-in.
#[cfg(unix)]
#[tokio::test]
async fn scheduled_codex_outside_a_built_in_terminal_pauses_without_sending() {
    use vibe_protocol::{
        AutomationConfig, AutomationControlRequest, AutomationSchedule, OperationId, Revision,
    };
    let ((directory, _lock), server, _platform, session) = scripted_codex_automation().await;
    let targets = server.state.automation_targets(&session).await.unwrap();
    assert_eq!(
        targets.unavailable_reason.as_deref(),
        Some("built_in_terminal_required")
    );
    assert_eq!(targets.builtin, None);
    let now = unix_time_millis().unwrap();
    let config = AutomationConfig {
        id: Uuid::new_v4(),
        session_id: session.clone(),
        schedule: AutomationSchedule::Interval {
            start_at_ms: now - 1,
            every_ms: 60_000,
        },
        text: "private scheduled input".into(),
        max_sends: None,
        builtin_target: None,
    };
    assert_eq!(
        server
            .state
            .validate_automation_target(&config)
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    assert_eq!(
        server
            .state
            .send_automation(&config, OperationId::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    let id = config.id;
    let entry = automation::Entry {
        revision: Revision::new(0),
        job: vibe_core::automation::AutomationJob::new(config, true, now - 2),
    };
    server.state.persist_automation(&entry, None).unwrap();
    server.state.automations.lock().await.jobs.insert(id, entry);
    server.state.tick_automations().await;
    let revision = {
        let runtime = server.state.automations.lock().await;
        let entry = &runtime.jobs[&id];
        assert_eq!(
            entry.job.pause_reason.as_deref(),
            Some("built_in_terminal_required")
        );
        assert_eq!(entry.job.sent_count, 0);
        assert!(entry.job.history.is_empty() && entry.job.pending.is_none());
        entry.revision
    };
    claude_attention::claude_stop::associate_unreachable_host_in(
        &server,
        directory.path(),
        &session,
    );
    let targets = server.state.automation_targets(&session).await.unwrap();
    assert_eq!(targets.unavailable_reason, None);
    server
        .state
        .automation_control(
            "automation.review",
            AutomationControlRequest {
                operation_id: OperationId::new(),
                id,
                expected_revision: revision,
                enabled: true,
            },
        )
        .await
        .unwrap();
    let runtime = server.state.automations.lock().await;
    assert_eq!(runtime.jobs[&id].job.pause_reason, None);
    assert!(runtime.jobs[&id].job.enabled);
}

#[cfg(unix)]
#[tokio::test]
async fn scheduled_codex_uses_native_ack_and_blocks_same_turn_repetition() {
    use vibe_protocol::{AutomationConfig, AutomationOutcome, AutomationSchedule, Revision};
    let ((directory, _lock), server, platform, session) = scripted_codex_automation().await;
    // ADR0538: Codex scheduled messages require the session to be in a built-in terminal.
    claude_attention::claude_stop::associate_unreachable_host_in(
        &server,
        directory.path(),
        &session,
    );
    let now = unix_time_millis().unwrap();
    let config = AutomationConfig {
        id: Uuid::new_v4(),
        session_id: session,
        schedule: AutomationSchedule::Interval {
            start_at_ms: now - 1,
            every_ms: 60_000,
        },
        text: "private scheduled input".into(),
        max_sends: None,
        builtin_target: None,
    };
    let id = config.id;
    let job = vibe_core::automation::AutomationJob::new(config, true, now - 2);
    let entry = automation::Entry {
        revision: Revision::new(0),
        job,
    };
    server.state.persist_automation(&entry, None).unwrap();
    server.state.automations.lock().await.jobs.insert(id, entry);
    server.state.tick_automations().await;
    {
        let mut runtime = server.state.automations.lock().await;
        let entry = runtime.jobs.get_mut(&id).unwrap();
        assert_eq!(entry.job.sent_count, 1);
        assert_eq!(
            entry.job.history.last().unwrap().outcome,
            AutomationOutcome::Sent
        );
        entry.job.next_due_at_ms = Some(unix_time_millis().unwrap());
    }
    server.state.tick_automations().await;
    let runtime = server.state.automations.lock().await;
    let job = &runtime.jobs[&id].job;
    assert_eq!(job.sent_count, 1);
    assert_eq!(
        job.history.last().unwrap().outcome,
        AutomationOutcome::SkippedBusy
    );
    assert!(
        !platform
            .calls()
            .iter()
            .any(|call| matches!(call, vibe_platform::testing::PlatformCall::Window(_, _)))
    );
}

#[test]
fn terminal_end_requires_a_confirmed_tree_termination() {
    assert!(
        ServiceState::require_confirmed_tree_termination(
            vibe_protocol::HostTerminateOutcome::Confirmed
        )
        .is_ok()
    );
    let error = ServiceState::require_confirmed_tree_termination(
        vibe_protocol::HostTerminateOutcome::OutcomeUnknown,
    )
    .expect_err("an unconfirmed tree termination must stay retryable");
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
}

#[test]
fn launch_only_homes_follow_each_tool_override_variable() {
    let user = std::path::Path::new("/Users/u");
    let none = |_: &str| None;
    assert_eq!(
        launch_only_home(vibe_protocol::ToolKind::Antigravity, user, none),
        Some(PathBuf::from("/Users/u/.gemini/antigravity-cli"))
    );
    assert_eq!(
        launch_only_home(vibe_protocol::ToolKind::Pi, user, none),
        Some(PathBuf::from("/Users/u/.pi/agent"))
    );
    let set = |key: &str| match key {
        "GEMINI_CLI_HOME" => Some("/ignored".into()),
        "PI_CODING_AGENT_DIR" => Some("/p".into()),
        _ => None,
    };
    assert_eq!(
        launch_only_home(vibe_protocol::ToolKind::Antigravity, user, set),
        Some(PathBuf::from("/Users/u/.gemini/antigravity-cli"))
    );
    assert_eq!(
        launch_only_home(vibe_protocol::ToolKind::Pi, user, set),
        Some(PathBuf::from("/p"))
    );
    assert_eq!(
        launch_only_home(vibe_protocol::ToolKind::Pi, user, |_| Some("".into())),
        Some(PathBuf::from("/Users/u/.pi/agent"))
    );
    assert_eq!(
        launch_only_home(vibe_protocol::ToolKind::Codex, user, none),
        None
    );
}

#[cfg(unix)]
#[tokio::test]
async fn idle_claude_home_skips_repeated_agent_probes_until_invalidated_or_session_created() {
    use std::os::unix::fs::PermissionsExt;

    let (directory, transport, config) = isolated_transport_and_config();
    let claude_home = directory.path().join("claude-home");
    std::fs::create_dir_all(claude_home.join("sessions")).expect("claude sessions");
    let count_file = directory.path().join("agent-probes.log");
    let executable = directory.path().join("counting-claude");
    std::fs::write(
        &executable,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '2.1.321 (Claude Code)'; exit 0; fi\n\
             if [ \"$1\" = \"agents\" ]; then echo x >> '{}'; echo '[]'; exit 0; fi\n\
             exit 1\n",
            count_file.display()
        ),
    )
    .expect("counting claude");
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))
        .expect("executable");
    let probe_count = || {
        std::fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count()
    };

    let config = config.with_tool_programs(None, Some((executable, claude_home.clone())));
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("bind service");

    let first = server.state.list_conversations().await.expect("first list");
    assert!(first.conversations.is_empty());
    assert!(first.sources.iter().all(|source| source.available));
    assert_eq!(probe_count(), 1);

    // Wait past the 750ms ReadPool TTL so the next list actually invokes discovery again.
    tokio::time::sleep(Duration::from_millis(820)).await;
    let second = server
        .state
        .list_conversations()
        .await
        .expect("second list");
    assert!(second.conversations.is_empty());
    assert!(second.sources.iter().all(|source| source.available));
    assert_eq!(
        probe_count(),
        1,
        "steady-state idle Claude home must skip repeated `claude agents --json` spawns"
    );

    // Explicit discovery invalidation bumps the ReadPool epoch and forces a real probe.
    server.state.discovery_reads.invalidate();
    let _ = server
        .state
        .list_conversations()
        .await
        .expect("after invalidate");
    assert_eq!(probe_count(), 2);

    // Creating a native session registry file immediately invalidates the empty cache.
    tokio::time::sleep(Duration::from_millis(820)).await;
    std::fs::write(claude_home.join("sessions/999.json"), "{}").expect("session file");
    let _ = server
        .state
        .list_conversations()
        .await
        .expect("after session file created");
    assert_eq!(probe_count(), 3);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn shell_fast_start_only_applies_to_fresh_inheriting_ai_launches() {
    let (directory, transport, base_config) = isolated_transport_and_config();
    let home = directory.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::write(
        home.join(".zshrc"),
        "export VIBE_SERVICE_FAST_START_PROBE=ready\n",
    )
    .expect("zshrc");
    let config = base_config.with_shell_login_env_warmup(true);
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("bind service");
    let shell = Path::new("/bin/zsh");

    // Cold cache degrades safely without blocking.
    assert!(
        server
            .state
            .resolve_shell_fast_start(true, false, true, Some(shell))
            .is_none()
    );

    // Populate the cache against the real current HOME/ZDOTDIR, then verify gating boundaries.
    assert!(server.state.shell_login_env.refresh_blocking(shell));
    let env = server
        .state
        .resolve_shell_fast_start(true, false, true, Some(shell))
        .expect("fresh deferred login env");
    assert!(!env.is_empty());

    // Pure shell, non-shell-first, and private routed (inherit_environment=false) never enable it.
    assert!(
        server
            .state
            .resolve_shell_fast_start(true, true, true, Some(shell))
            .is_none()
    );
    assert!(
        server
            .state
            .resolve_shell_fast_start(false, false, true, Some(shell))
            .is_none()
    );
    assert!(
        server
            .state
            .resolve_shell_fast_start(true, false, false, Some(shell))
            .is_none()
    );
}
