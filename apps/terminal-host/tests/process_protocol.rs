use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest};
use vibe_platform::{
    CredentialStore, LocalConnection, LocalEndpoint, LocalListener, LocalTransport, PlatformError,
    ProcessIdentity, SecretBytes, TerminalHostIdentity,
};
use vibe_protocol::{
    AccessBindScope, AccessConfigureRequest, ComponentKind, ErrorCode, GuardConfigureRequest,
    GuardFailureRequest, GuardManagedTerminalTarget, GuardRuntimeState, HostAttachHandshake,
    HostAttachRequest, HostGeneration, HostInputKind, HostInputRequest, HostResizeRequest,
    OperationId, PROTOCOL_VERSION, RequestId, Response, TerminalCreateRequest, TerminalEndRequest,
    TerminalInputRequest, TerminalOutputRequest, TerminalResizeRequest, TerminalRuntimeState,
    ToolSessionId,
};
use vibe_remote::{OutputFrame, PairDeviceRequest, RemoteInputAcknowledgement, RemoteSocketReady};
use vibe_service::{
    HostLaunchConfig, HostProcessClient, ServiceClient, ServiceClientError, ServiceConfig,
    ServiceServer, TerminalHostClientError, generate_host_authentication, host_authentication_key,
    versioned_terminal_host_filename,
};
use vibe_storage::{Database, NewTerminal, TerminalBackend, TerminalRepository};

struct ReconnectFixtureTransport {
    inner: Arc<dyn LocalTransport>,
    reconnect_faults: AtomicUsize,
    connects: AtomicUsize,
    acknowledgements: Arc<std::sync::Mutex<Vec<u64>>>,
}

impl ReconnectFixtureTransport {
    fn new(inner: Arc<dyn LocalTransport>) -> Self {
        Self {
            inner,
            reconnect_faults: AtomicUsize::new(0),
            connects: AtomicUsize::new(0),
            acknowledgements: Arc::default(),
        }
    }

    fn connects(&self) -> usize {
        self.connects.load(Ordering::Acquire)
    }

    fn fail_next_connect_then_two_outputs(&self) {
        self.reconnect_faults.store(3, Ordering::Release);
    }
}

#[async_trait]
impl LocalTransport for ReconnectFixtureTransport {
    async fn bind(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn LocalListener>, PlatformError> {
        self.inner.bind(endpoint).await
    }

    async fn connect(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn LocalConnection>, PlatformError> {
        self.connects.fetch_add(1, Ordering::AcqRel);
        let connection: Box<dyn LocalConnection> = match self.reconnect_faults.fetch_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |remaining| remaining.checked_sub(1),
        ) {
            Ok(3) => Err(PlatformError::unavailable(
                "injected retryable remote Host connection failure",
            )),
            Ok(2 | 1) => Ok(Box::new(FailFirstOutputConnection {
                inner: self.inner.connect(endpoint).await?,
                receives: AtomicUsize::new(0),
            }) as Box<dyn LocalConnection>),
            Ok(_) | Err(_) => self.inner.connect(endpoint).await,
        }?;
        Ok(Box::new(AuditedConnection {
            inner: connection,
            acknowledgements: Arc::clone(&self.acknowledgements),
        }))
    }
}

struct AuditedConnection {
    inner: Box<dyn LocalConnection>,
    acknowledgements: Arc<std::sync::Mutex<Vec<u64>>>,
}

#[async_trait]
impl LocalConnection for AuditedConnection {
    async fn send(&self, message: &[u8]) -> Result<(), PlatformError> {
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(message)
            && value["method"] == "host.acknowledge"
        {
            self.acknowledgements
                .lock()
                .unwrap()
                .push(value["params"]["sequence"].as_u64().unwrap());
        }
        self.inner.send(message).await
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        self.inner.receive().await
    }
}

struct FailFirstOutputConnection {
    inner: Box<dyn LocalConnection>,
    receives: AtomicUsize,
}

#[async_trait]
impl LocalConnection for FailFirstOutputConnection {
    async fn send(&self, message: &[u8]) -> Result<(), PlatformError> {
        self.inner.send(message).await
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        if self.receives.fetch_add(1, Ordering::AcqRel) == 1 {
            return Err(PlatformError::unavailable(
                "injected retryable remote Host output failure",
            ));
        }
        self.inner.receive().await
    }
}

#[cfg(target_os = "macos")]
fn isolated_transport(
    root: &std::path::Path,
) -> (vibe_platform::macos::MacOsLocalTransport, LocalEndpoint) {
    let ipc_root = root.join("ipc");
    let transport =
        vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).expect("private transport");
    let endpoint =
        LocalEndpoint::parse(ipc_root.join("host.sock").to_string_lossy()).expect("host endpoint");
    (transport, endpoint)
}

#[cfg(target_os = "windows")]
fn isolated_transport(
    _root: &std::path::Path,
) -> (vibe_platform::windows::WindowsLocalTransport, LocalEndpoint) {
    let transport = vibe_platform::windows::WindowsLocalTransport::for_current_user()
        .expect("private transport");
    let endpoint = LocalEndpoint::parse(format!(
        r"\\.\pipe\vibe-keeper-host-test-{}",
        uuid::Uuid::new_v4().simple()
    ))
    .expect("host endpoint");
    (transport, endpoint)
}

fn install_versioned_host(root: &std::path::Path) -> PathBuf {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_vibe-terminal-host"));
    let installed = root.join(versioned_terminal_host_filename());
    fs::copy(source, &installed).expect("copy versioned host");
    installed
}

#[cfg(target_os = "macos")]
fn env_probe_command() -> (PathBuf, Vec<String>) {
    (
        PathBuf::from("/bin/sh"),
        vec![
            "-c".to_owned(),
            "printf 'env:%s\\n' \"$CODEX_INTERNAL_ORIGINATOR_OVERRIDE\"; sleep 30".to_owned(),
        ],
    )
}

#[cfg(target_os = "windows")]
fn env_probe_command() -> (PathBuf, Vec<String>) {
    (
        PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
        vec![
            "-NoLogo".to_owned(),
            "-NoProfile".to_owned(),
            "-Command".to_owned(),
            "Write-Output ('env:' + $env:CODEX_INTERNAL_ORIGINATOR_OVERRIDE); Start-Sleep -Seconds 30"
                .to_owned(),
        ],
    )
}

#[cfg(target_os = "macos")]
fn shell_command() -> (PathBuf, Vec<String>) {
    (
        PathBuf::from("/bin/sh"),
        vec![
            "-c".to_owned(),
            "printf 'before-restart\\n'; IFS= read -r line; printf 'after-restart:%s\\n' \"$line\"; sleep 30"
                .to_owned(),
        ],
    )
}

// Shell-first workspace launches require a supported interactive shell dialect.
// Legacy terminal.create tests still use the explicit `-c` script below.
#[cfg(target_os = "macos")]
fn service_shell_command() -> (PathBuf, Vec<String>) {
    (
        PathBuf::from("/bin/zsh"),
        vec![
            "-c".to_owned(),
            "printf 'service-ready\\n'; while IFS= read -r line; do printf 'service:%s\\n' \"$line\"; done"
                .to_owned(),
        ],
    )
}

#[cfg(target_os = "windows")]
fn service_shell_command() -> (PathBuf, Vec<String>) {
    (
        PathBuf::from(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        ),
        vec![
            "-NoLogo".to_owned(),
            "-NoProfile".to_owned(),
            "-Command".to_owned(),
            "Write-Output 'service-ready'; while ($true) { $line=Read-Host; Write-Output ('service:'+$line) }"
                .to_owned(),
        ],
    )
}

#[cfg(target_os = "macos")]
fn service_transport_and_config(
    root: &std::path::Path,
    installed_host: PathBuf,
) -> (vibe_platform::macos::MacOsLocalTransport, ServiceConfig) {
    let state_root = root.join("service-state");
    let ipc_root = state_root.join("ipc");
    let transport =
        vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).expect("service transport");
    let endpoint = LocalEndpoint::parse(ipc_root.join("service.sock").to_string_lossy())
        .expect("service endpoint");
    let (shell, arguments) = service_shell_command();
    let config = ServiceConfig::isolated(state_root, endpoint).with_terminal_program(
        installed_host,
        shell,
        arguments,
        root.to_path_buf(),
    );
    (transport, config)
}

#[cfg(target_os = "windows")]
fn service_transport_and_config(
    root: &std::path::Path,
    installed_host: PathBuf,
) -> (vibe_platform::windows::WindowsLocalTransport, ServiceConfig) {
    let transport = vibe_platform::windows::WindowsLocalTransport::for_current_user()
        .expect("service transport");
    let endpoint = LocalEndpoint::parse(format!(
        r"\\.\pipe\vibe-keeper-service-test-{}",
        uuid::Uuid::new_v4().simple()
    ))
    .expect("service endpoint");
    let (shell, arguments) = service_shell_command();
    let config = ServiceConfig::isolated(root.join("service-state"), endpoint)
        .with_terminal_program(installed_host, shell, arguments, root.to_path_buf());
    (transport, config)
}

#[cfg(target_os = "windows")]
fn shell_command() -> (PathBuf, Vec<String>) {
    (
        PathBuf::from(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        ),
        vec![
            "-NoLogo".to_owned(),
            "-NoProfile".to_owned(),
            "-Command".to_owned(),
            "$line=Read-Host 'before-restart'; Write-Output ('after-restart:'+$line); Start-Sleep -Seconds 30"
                .to_owned(),
        ],
    )
}

async fn read_until(client: &HostProcessClient, needle: &str, mut sequence: u64) -> (String, u64) {
    let mut text = String::new();
    // A cold PowerShell start on a busy machine takes well over ten seconds.
    let found = timeout(Duration::from_secs(60), async {
        loop {
            let output = client
                .read_output(64 * 1024, 500)
                .await
                .expect("read host output");
            assert!(!output.gap_before, "test output unexpectedly overflowed");
            sequence = output.to_sequence;
            text.push_str(&output.text);
            if text.contains(needle) {
                return;
            }
        }
    })
    .await;
    assert!(found.is_ok(), "no {needle:?} in output {text:?}");
    (text, sequence)
}

async fn assert_incompatible_attach_is_rejected(
    transport: &dyn LocalTransport,
    host: &TerminalHostIdentity,
    authentication: &SecretBytes,
    resume_from: u64,
) {
    let connection = transport
        .connect(&host.endpoint)
        .await
        .expect("connect incompatible client");
    let mut handshake = HostAttachHandshake {
        protocol: PROTOCOL_VERSION + 1,
        request_id: RequestId::new(),
        attach: HostAttachRequest {
            terminal_id: host.terminal_id,
            host_generation: host.host_generation,
            resume_from,
        },
        authentication: authentication.expose_secret().to_vec(),
    };
    let mut bytes = serde_json::to_vec(&handshake).expect("serialize incompatible attach");
    handshake.authentication.fill(0);
    connection
        .send(&bytes)
        .await
        .expect("send incompatible attach");
    bytes.fill(0);
    let response: Response<serde_json::Value> = serde_json::from_slice(
        &connection
            .receive()
            .await
            .expect("receive incompatible response"),
    )
    .expect("decode incompatible response");
    match response {
        Response::Failure(failure) => {
            assert_eq!(failure.error.code, ErrorCode::ProtocolMismatch);
        }
        Response::Success(_) => panic!("incompatible attach must fail"),
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn installed_host_survives_service_disconnect_and_reconnects_by_identity_and_sequence() {
    let directory = tempdir().expect("temporary install layout");
    let installed_host = install_versioned_host(directory.path());
    let (transport, endpoint) = isolated_transport(directory.path());
    let (executable, arguments) = shell_command();
    let mut config = HostLaunchConfig::with_default_output_capacity(
        installed_host,
        endpoint,
        executable.clone(),
        directory.path().to_path_buf(),
        HostResizeRequest {
            rows: 24,
            columns: 80,
            pixel_width: 0,
            pixel_height: 0,
        },
    );
    config.arguments = arguments;
    // The Host must survive and reattach even when its tool environment has another TZ.
    #[cfg(target_os = "macos")]
    config
        .environment
        .push(("TZ".into(), "America/Los_Angeles".into()));
    let database_path = directory.path().join("state.sqlite3");
    let database = Database::open(&database_path).expect("service database");
    let repository = TerminalRepository::new(&database);
    repository
        .create_with_host(&NewTerminal {
            terminal_id: config.terminal_id,
            host_generation: config.host_generation,
            backend: TerminalBackend::ManagedHost,
            endpoint: config.endpoint.as_str().to_owned(),
            process_id: None,
            process_started_at: None,
            display_name: "Process protocol test".to_owned(),
            working_directory: directory.path().to_string_lossy().into_owned(),
            command: executable.to_string_lossy().into_owned(),
        })
        .expect("persist creating terminal");
    let authentication = generate_host_authentication().expect("host authentication");
    #[cfg(target_os = "macos")]
    let credential_store = vibe_platform::macos::MacOsPrivateFileCredentialStore::new(
        directory.path().join("host-credentials"),
    )
    .expect("host credential store");
    #[cfg(target_os = "windows")]
    let credential_store = vibe_platform::windows::WindowsCredentialStore;
    let credential_key = host_authentication_key(config.host_generation).expect("credential key");
    credential_store
        .store(&credential_key, &authentication)
        .await
        .expect("persist host authentication");
    let client = HostProcessClient::launch(&transport, &config, &authentication)
        .await
        .expect("launch installed host");
    let identity = client.identity().clone();
    repository
        .record_host_identity(
            config.terminal_id,
            config.host_generation,
            identity.host.process.process_id,
            identity.host.process.started_at,
        )
        .expect("persist ready host identity");
    let (_, confirmed_sequence) = read_until(&client, "before-restart", 0).await;
    client
        .acknowledge(confirmed_sequence)
        .await
        .expect("acknowledge before restart");
    repository
        .acknowledge_output(
            config.terminal_id,
            config.host_generation,
            confirmed_sequence,
        )
        .expect("persist confirmed output sequence");
    drop(client);
    drop(database);
    drop(authentication);

    let database = Database::open(&database_path).expect("reopen service database");
    let recovered = TerminalRepository::new(&database)
        .get(config.terminal_id)
        .expect("recover host after service restart");
    assert_eq!(recovered.host_generation, config.host_generation);
    assert_eq!(recovered.endpoint, config.endpoint.as_str());
    assert_eq!(recovered.process_id, Some(identity.host.process.process_id));
    assert_eq!(
        recovered.process_started_at,
        Some(identity.host.process.started_at)
    );
    assert_eq!(recovered.output_sequence, confirmed_sequence);
    let recovered_host = TerminalHostIdentity {
        terminal_id: recovered.terminal_id,
        host_generation: recovered.host_generation,
        process: ProcessIdentity {
            process_id: recovered.process_id.expect("persisted Host PID"),
            started_at: recovered
                .process_started_at
                .expect("persisted Host start token"),
        },
        endpoint: LocalEndpoint::parse(recovered.endpoint.clone()).expect("persisted endpoint"),
    };
    let authentication = credential_store
        .load(&credential_key)
        .await
        .expect("reload host authentication after service restart");

    let observed = vibe_platform::process_identity(identity.host.process.process_id)
        .await
        .expect("host survives client drop");
    assert_eq!(observed, identity.host.process);

    let wrong_authentication = SecretBytes::new(vec![0x55; 32]).expect("wrong secret");
    let wrong = HostProcessClient::reconnect(
        &transport,
        recovered_host.clone(),
        &wrong_authentication,
        recovered.output_sequence,
    )
    .await
    .err()
    .expect("wrong authentication must fail");
    assert!(matches!(wrong, TerminalHostClientError::Remote(_)));

    assert_incompatible_attach_is_rejected(
        &transport,
        &recovered_host,
        &authentication,
        recovered.output_sequence,
    )
    .await;

    let mut reused_pid = recovered_host.clone();
    reused_pid.process = ProcessIdentity {
        process_id: identity.host.process.process_id,
        started_at: identity.host.process.started_at.wrapping_add(1),
    };
    assert!(matches!(
        HostProcessClient::reconnect(
            &transport,
            reused_pid,
            &authentication,
            recovered.output_sequence
        )
        .await,
        Err(TerminalHostClientError::IdentityMismatch)
    ));

    let reconnected = HostProcessClient::reconnect(
        &transport,
        recovered_host,
        &authentication,
        recovered.output_sequence,
    )
    .await
    .expect("reconnect surviving host");
    reconnected
        .resize(HostResizeRequest {
            rows: 37,
            columns: 91,
            pixel_width: 0,
            pixel_height: 0,
        })
        .await
        .expect("resize after reconnect");
    reconnected
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 0,
            input: HostInputKind::Text {
                text: "service-restarted".to_owned(),
            },
        })
        .await
        .expect("input text after reconnect");
    reconnected
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 1,
            input: HostInputKind::Enter,
        })
        .await
        .expect("input enter after reconnect");
    let (output, final_sequence) = read_until(
        &reconnected,
        "after-restart:service-restarted",
        confirmed_sequence,
    )
    .await;
    assert!(output.contains("after-restart:service-restarted"));
    reconnected
        .acknowledge(final_sequence)
        .await
        .expect("acknowledge reconnected output");
    reconnected.terminate().await.expect("terminate host child");
    drop(reconnected);

    timeout(Duration::from_secs(10), async {
        loop {
            if vibe_platform::process_identity(identity.host.process.process_id)
                .await
                .is_err()
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("host process exit timeout");
    credential_store
        .delete(&credential_key)
        .await
        .expect("delete ended host authentication");
}

async fn read_service_until(
    client: &ServiceClient,
    terminal_id: vibe_protocol::TerminalId,
    host_generation: HostGeneration,
    mut sequence: u64,
    needle: &str,
) -> (String, u64) {
    let mut text = String::new();
    timeout(Duration::from_secs(10), async {
        loop {
            let result = client
                .terminal_output(TerminalOutputRequest {
                    terminal_id,
                    host_generation,
                    from_sequence: sequence,
                    max_bytes: 64 * 1024,
                    timeout_ms: 500,
                })
                .await
                .expect("Service terminal output");
            assert!(!result.output.gap_before, "unexpected Service output gap");
            sequence = result.output.to_sequence;
            text.push_str(&result.output.text);
            if text.contains(needle) {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|error| {
        panic!(
            "Service output marker timeout: {error}; expected={needle:?}; sequence={sequence}; observed={text:?}"
        )
    });
    (text, sequence)
}

async fn pair_remote_device(address: &str, code: &str) -> String {
    let body = serde_json::to_vec(&PairDeviceRequest {
        code: code.to_owned(),
        display_name: "remote terminal test".to_owned(),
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
    head.lines()
        .find_map(|line| {
            line.strip_prefix("set-cookie: ")
                .or_else(|| line.strip_prefix("Set-Cookie: "))
        })
        .and_then(|cookie| cookie.split(';').next())
        .expect("device cookie")
        .to_owned()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn desktop_service_rpc_drives_real_terminal_without_owning_host_lifetime() {
    let directory = tempdir().expect("temporary product composition");
    let installed_host = install_versioned_host(directory.path());
    let (transport, config) = service_transport_and_config(directory.path(), installed_host);
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind isolated Service");
    let server_task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect Desktop client");
    assert!(
        client
            .hello()
            .service
            .capabilities
            .get(vibe_protocol::CapabilityId::TerminalManaged)
            .is_some_and(|capability| capability.available)
    );

    let create_request = TerminalCreateRequest {
        operation_id: OperationId::new(),
        display_name: Some("Desktop integration".to_owned()),
        working_directory: Some(directory.path().to_path_buf()),
        initial_size: HostResizeRequest {
            rows: 24,
            columns: 80,
            pixel_width: 0,
            pixel_height: 0,
        },
    };
    let created = client
        .terminal_create(create_request.clone())
        .await
        .expect("create terminal through Service");
    assert_eq!(
        client
            .terminal_create(create_request)
            .await
            .expect("replay terminal creation"),
        created
    );
    assert_eq!(created.terminal.state, TerminalRuntimeState::Running);
    let terminal_id = created.terminal.terminal_id;
    let host_generation = created.terminal.host_generation;
    let listed = client.terminal_list().await.expect("list terminals");
    assert_eq!(listed.terminals, vec![created.terminal.clone()]);
    let (_, sequence) =
        read_service_until(&client, terminal_id, host_generation, 0, "service-ready").await;

    let old_history = client
        .terminal_output(TerminalOutputRequest {
            terminal_id,
            host_generation,
            from_sequence: 0,
            max_bytes: 4,
            timeout_ms: 0,
        })
        .await
        .expect("a second reader can read older history without regressing ACK");
    assert!(old_history.output.to_sequence <= sequence);
    assert_eq!(
        old_history.output.text.len() as u64,
        old_history.output.to_sequence - old_history.output.from_sequence
    );

    let text_request = TerminalInputRequest {
        terminal_id,
        host_generation,
        operation_id: OperationId::new(),
        input: HostInputKind::Text {
            text: "desktop-round-trip".to_owned(),
        },
    };
    let text_result = client
        .terminal_input(text_request.clone())
        .await
        .expect("send terminal text");
    assert_eq!(
        client
            .terminal_input(text_request.clone())
            .await
            .expect("replay terminal text"),
        text_result
    );
    let conflict = client
        .terminal_input(TerminalInputRequest {
            terminal_id,
            host_generation,
            operation_id: text_request.operation_id,
            input: HostInputKind::Text {
                text: "different payload".to_owned(),
            },
        })
        .await
        .expect_err("reusing an operation id for different input must conflict");
    match conflict {
        ServiceClientError::Remote(error) => assert_eq!(error.code, ErrorCode::Conflict),
        other => panic!("expected conflict, got {other:?}"),
    }
    client
        .terminal_input(TerminalInputRequest {
            terminal_id,
            host_generation,
            operation_id: OperationId::new(),
            input: HostInputKind::Enter,
        })
        .await
        .expect("send terminal Enter");

    drop(client);
    let reconnected = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("reconnect Desktop after dropping its first client");
    assert_eq!(
        reconnected
            .terminal_list()
            .await
            .expect("list surviving terminal")
            .terminals[0]
            .state,
        TerminalRuntimeState::Running
    );
    let (output, final_sequence) = read_service_until(
        &reconnected,
        terminal_id,
        host_generation,
        sequence,
        "service:desktop-round-trip",
    )
    .await;
    assert!(output.contains("service:desktop-round-trip"));
    assert!(final_sequence >= sequence);

    reconnected
        .terminal_resize(TerminalResizeRequest {
            terminal_id,
            host_generation,
            operation_id: OperationId::new(),
            size: HostResizeRequest {
                rows: 30,
                columns: 100,
                pixel_width: 0,
                pixel_height: 0,
            },
        })
        .await
        .expect("resize terminal through Service");

    let stale = reconnected
        .terminal_end(TerminalEndRequest {
            terminal_id,
            host_generation: HostGeneration::new(),
            operation_id: OperationId::new(),
        })
        .await
        .expect_err("stale Host generation must fail");
    assert!(matches!(
        stale,
        ServiceClientError::Remote(vibe_protocol::ApiError {
            code: ErrorCode::StaleTarget,
            ..
        })
    ));

    reconnected
        .terminal_end(TerminalEndRequest {
            terminal_id,
            host_generation,
            operation_id: OperationId::new(),
        })
        .await
        .expect("end exact terminal generation");
    assert_eq!(
        reconnected
            .terminal_list()
            .await
            .expect("list ended terminal")
            .terminals[0]
            .state,
        TerminalRuntimeState::Ended
    );
    let _: vibe_protocol::SystemShutdownResult = reconnected
        .call("system.shutdown", serde_json::json!({}))
        .await
        .expect("shut down isolated Service");
    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("Service shutdown timeout")
        .expect("Service task")
        .expect("Service run");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn managed_terminal_guard_uses_host_ack_without_window_permission() {
    let directory = tempdir().expect("temporary managed guard composition");
    let installed_host = install_versioned_host(directory.path());
    let (transport, config) = service_transport_and_config(directory.path(), installed_host);
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind isolated Service");
    let server_task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect Desktop client");
    let created = client
        .terminal_create(TerminalCreateRequest {
            operation_id: OperationId::new(),
            display_name: Some("Managed guard".to_owned()),
            working_directory: Some(directory.path().to_path_buf()),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
        })
        .await
        .expect("create managed terminal");
    let terminal_id = created.terminal.terminal_id;
    let host_generation = created.terminal.host_generation;
    let (_, sequence) =
        read_service_until(&client, terminal_id, host_generation, 0, "service-ready").await;
    let session_id = ToolSessionId::parse(format!("codex:012345abcdef:{}", uuid::Uuid::new_v4()))
        .expect("session id");
    let configured = client
        .guard_configure(GuardConfigureRequest {
            operation_id: OperationId::new(),
            session_id: session_id.clone(),
            enabled: true,
            managed_terminal: Some(GuardManagedTerminalTarget {
                terminal_id,
                host_generation,
            }),
            continuation: Some("managed-guard".to_owned()),
            retry_delay_ms: 1,
            max_attempts: 1,
            retry_policy: None,
        })
        .await
        .expect("configure managed terminal guard without window permission");
    assert_eq!(
        configured.guard.as_ref().map(|guard| guard.state),
        Some(GuardRuntimeState::Armed)
    );
    client
        .guard_failure(GuardFailureRequest {
            operation_id: OperationId::new(),
            session_id,
            failure_id: OperationId::new(),
        })
        .await
        .expect("record explicit failure");
    let (output, _) = read_service_until(
        &client,
        terminal_id,
        host_generation,
        sequence,
        "service:managed-guard",
    )
    .await;
    assert!(output.contains("service:managed-guard"));
    assert_eq!(
        client.guard_list().await.expect("guard state").guards[0].state,
        GuardRuntimeState::AwaitingResult
    );
    client
        .terminal_end(TerminalEndRequest {
            terminal_id,
            host_generation,
            operation_id: OperationId::new(),
        })
        .await
        .expect("end managed terminal");
    client
        .system_shutdown()
        .await
        .expect("shutdown managed guard service");
    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("Service shutdown timeout")
        .expect("Service task")
        .expect("Service run");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn consumed_output_acknowledges_only_rendered_progress_and_keeps_control_independent() {
    let directory = tempdir().unwrap();
    let installed_host = install_versioned_host(directory.path());
    let (native, config) = service_transport_and_config(directory.path(), installed_host);
    let transport = Arc::new(ReconnectFixtureTransport::new(Arc::new(native)));
    let server = ServiceServer::bind(transport.clone(), &config)
        .await
        .unwrap();
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(
        transport.as_ref(),
        config.endpoint(),
        ComponentKind::Desktop,
    )
    .await
    .unwrap();
    let created = client
        .terminal_create(TerminalCreateRequest {
            operation_id: OperationId::new(),
            display_name: Some("Consumed output".into()),
            working_directory: Some(directory.path().to_path_buf()),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
        })
        .await
        .unwrap();
    let terminal_id = created.terminal.terminal_id;
    let host_generation = created.terminal.host_generation;
    let request = |from_sequence, timeout_ms| TerminalOutputRequest {
        terminal_id,
        host_generation,
        from_sequence,
        max_bytes: 65536,
        timeout_ms,
    };
    let first = client
        .terminal_output_consumed(request(0, 1000))
        .await
        .unwrap();
    assert!(!first.output.text.is_empty());
    assert_eq!(*transport.acknowledgements.lock().unwrap(), [0]);
    let connects = transport.connects();
    // A lost IPC response has not been consumed: re-read exactly the same bytes.
    let replay = client
        .terminal_output_consumed(request(0, 0))
        .await
        .unwrap();
    assert_eq!(first.output, replay.output);
    assert_eq!(transport.connects(), connects);
    assert_eq!(*transport.acknowledgements.lock().unwrap(), [0, 0]);
    let consumed = replay.output.to_sequence;
    let next = client
        .terminal_output_consumed(request(consumed, 0))
        .await
        .unwrap();
    assert_eq!(transport.connects(), connects);
    assert_eq!(
        transport.acknowledgements.lock().unwrap().last(),
        Some(&consumed)
    );
    let control = ServiceClient::connect(
        transport.as_ref(),
        config.endpoint(),
        ComponentKind::Desktop,
    )
    .await
    .unwrap();
    let read = client.terminal_output_consumed(request(next.output.to_sequence, 1000));
    let send = async {
        sleep(Duration::from_millis(50)).await;
        timeout(
            Duration::from_millis(750),
            control.terminal_input(TerminalInputRequest {
                terminal_id,
                host_generation,
                operation_id: OperationId::new(),
                input: HostInputKind::Text {
                    text: "control-during-read".into(),
                },
            }),
        )
        .await
        .expect("input must not wait behind the one-second output read")
        .unwrap();
    };
    let (output, ()) = tokio::join!(read, send);
    assert!(output.is_ok());
    let error = client
        .terminal_output_consumed(request(u64::MAX, 0))
        .await
        .unwrap_err();
    assert!(matches!(error, ServiceClientError::Remote(_)));
    client
        .terminal_end(TerminalEndRequest {
            terminal_id,
            host_generation,
            operation_id: OperationId::new(),
        })
        .await
        .unwrap();
    client.system_shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn service_reuses_host_session_and_rebuilds_only_on_earlier_sequence() {
    let directory = tempdir().expect("temporary session reuse");
    let installed_host = install_versioned_host(directory.path());
    let (native_transport, config) = service_transport_and_config(directory.path(), installed_host);
    let transport = Arc::new(ReconnectFixtureTransport::new(Arc::new(native_transport)));
    let server = ServiceServer::bind(transport.clone(), &config)
        .await
        .expect("bind isolated Service");
    let server_task = tokio::spawn(server.run());
    let client = ServiceClient::connect(
        transport.as_ref(),
        config.endpoint(),
        ComponentKind::Desktop,
    )
    .await
    .expect("connect Desktop client");
    let created = client
        .terminal_create(TerminalCreateRequest {
            operation_id: OperationId::new(),
            display_name: Some("Session reuse".to_owned()),
            working_directory: Some(directory.path().to_path_buf()),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
        })
        .await
        .expect("create terminal through Service");
    let terminal_id = created.terminal.terminal_id;
    let host_generation = created.terminal.host_generation;
    let (_, sequence) =
        read_service_until(&client, terminal_id, host_generation, 0, "service-ready").await;

    let before_output = transport.connects();
    let next = client
        .terminal_output(TerminalOutputRequest {
            terminal_id,
            host_generation,
            from_sequence: sequence,
            max_bytes: 64 * 1024,
            timeout_ms: 50,
        })
        .await
        .expect("cached output");
    assert_eq!(
        transport.connects(),
        before_output,
        "sequential output must reuse the cached Host session"
    );

    let before_input = transport.connects();
    client
        .terminal_input(TerminalInputRequest {
            terminal_id,
            host_generation,
            operation_id: OperationId::new(),
            input: HostInputKind::Text {
                text: "reuse-input".to_owned(),
            },
        })
        .await
        .expect("input over cached control connection");
    assert_eq!(
        transport.connects(),
        before_input,
        "input must reuse the cached control connection"
    );

    let rebuilt = client
        .terminal_output(TerminalOutputRequest {
            terminal_id,
            host_generation,
            from_sequence: 0,
            max_bytes: 4,
            timeout_ms: 0,
        })
        .await
        .expect("reread older history");
    assert!(rebuilt.output.to_sequence <= next.output.to_sequence);
    assert!(
        transport.connects() > before_input,
        "an earlier start sequence must rebuild the Host session"
    );

    let before_followup = transport.connects();
    client
        .terminal_output(TerminalOutputRequest {
            terminal_id,
            host_generation,
            from_sequence: rebuilt.output.to_sequence,
            max_bytes: 64 * 1024,
            timeout_ms: 50,
        })
        .await
        .expect("follow rebuilt session");
    assert_eq!(
        transport.connects(),
        before_followup,
        "the rebuilt session must be reused"
    );

    client
        .terminal_end(TerminalEndRequest {
            terminal_id,
            host_generation,
            operation_id: OperationId::new(),
        })
        .await
        .expect("end terminal");
    server_task.abort();
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn remote_websocket_drives_real_terminal_through_service_host_bridge() {
    let directory = tempdir().expect("temporary remote composition");
    let installed_host = install_versioned_host(directory.path());
    let (native_transport, config) = service_transport_and_config(directory.path(), installed_host);
    let transport = Arc::new(ReconnectFixtureTransport::new(Arc::new(native_transport)));
    let server = ServiceServer::bind(transport.clone(), &config)
        .await
        .expect("bind isolated Service");
    let mut server_task = tokio::spawn(server.run());
    let mut client = ServiceClient::connect(
        transport.as_ref(),
        config.endpoint(),
        ComponentKind::Desktop,
    )
    .await
    .expect("connect Desktop client");
    let created = client
        .terminal_create(TerminalCreateRequest {
            operation_id: OperationId::new(),
            display_name: Some("Remote integration".to_owned()),
            working_directory: Some(directory.path().to_path_buf()),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
        })
        .await
        .expect("create terminal through Service");
    let terminal_id = created.terminal.terminal_id;
    let generation = created.terminal.host_generation;

    let access = client
        .access_configure(AccessConfigureRequest {
            operation_id: OperationId::new(),
            enabled: true,
            scope: AccessBindScope::Loopback,
            port: 0,
        })
        .await
        .expect("enable isolated remote access");
    let address = access.status.address.expect("remote listener address");
    let pairing = client.access_pair().await.expect("pairing code");
    let cookie = pair_remote_device(&address, &pairing.code).await;
    let mut http = tokio::net::TcpStream::connect(&address)
        .await
        .expect("terminal listing connection");
    http.write_all(format!("GET /v1/terminals HTTP/1.1\r\nHost: {address}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n").as_bytes()).await.expect("list request");
    let mut list = String::new();
    http.read_to_string(&mut list).await.expect("list response");
    assert!(list.starts_with("HTTP/1.1 200"));
    assert!(list.contains(&terminal_id.to_string()) && list.contains(&generation.to_string()));
    assert!(!list.contains("process_id") && !list.contains("endpoint"));

    if std::env::var_os("VIBE_REMOTE_BROWSER_SMOKE").is_some() {
        let pairing = client.access_pair().await.expect("browser pairing");
        let script =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-remote-browser.mjs");
        let mut browser = tokio::process::Command::new("node")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("browser harness");
        let mut stdin = browser.stdin.take().expect("browser input");
        stdin
            .write_all(
                serde_json::json!({"address": address, "code": pairing.code})
                    .to_string()
                    .as_bytes(),
            )
            .await
            .expect("browser config");
        drop(stdin);
        let result = timeout(Duration::from_secs(60), browser.wait_with_output())
            .await
            .expect("browser timeout")
            .expect("browser exit");
        assert!(
            result.status.success(),
            "browser smoke failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let websocket_url = format!("ws://{address}/v1/terminals/{terminal_id}/stream");
    let mut websocket_request = websocket_url
        .into_client_request()
        .expect("WebSocket request");
    websocket_request.headers_mut().insert(
        "origin",
        format!("http://{address}").parse().expect("origin header"),
    );
    websocket_request
        .headers_mut()
        .insert("cookie", cookie.parse().expect("cookie header"));
    transport.fail_next_connect_then_two_outputs();
    let (mut socket, _) = connect_async(websocket_request)
        .await
        .expect("connect remote terminal WebSocket");
    let ready: RemoteSocketReady = serde_json::from_str(
        socket
            .next()
            .await
            .expect("ready message")
            .expect("valid ready message")
            .to_text()
            .expect("ready text"),
    )
    .expect("ready JSON");
    assert_eq!(ready.terminal_id, terminal_id.to_string());
    assert_eq!(ready.generation, Some(generation));

    let mut observed = String::new();
    timeout(Duration::from_secs(10), async {
        while !observed.contains("service-ready") {
            let message = match socket.next().await {
                Some(Ok(message)) => message,
                failure => {
                    let state = client.system_state().await;
                    let access = client.access_status().await;
                    panic!(
                        "initial output failed: {failure:?}; service_finished={}; state={state:?}; access={access:?}",
                        server_task.is_finished()
                    );
                }
            };
            let frame: OutputFrame = serde_json::from_str(
                message.to_text().expect("initial output text"),
            )
            .expect("initial output JSON");
            assert_eq!(frame.generation, generation);
            observed.push_str(&frame.text);
            socket
                .send(tokio_tungstenite::tungstenite::Message::Text(
                    serde_json::json!({
                        "type": "ack",
                        "generation": generation,
                        "sequence": frame.to_sequence,
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .expect("acknowledge remote output");
        }
    })
    .await
    .expect("initial remote output timeout");

    observed.clear();
    for input in [
        HostInputKind::Text {
            text: "remote-round-trip".to_owned(),
        },
        HostInputKind::Enter,
    ] {
        let operation_id = OperationId::new();
        socket
            .send(tokio_tungstenite::tungstenite::Message::Text(
                serde_json::json!({
                    "type": "input",
                    "generation": generation,
                    "operation_id": operation_id,
                    "input": input,
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send remote input");
        let acknowledgement = timeout(Duration::from_secs(10), async {
            loop {
                let message = socket
                    .next()
                    .await
                    .expect("input acknowledgement or output")
                    .expect("valid remote message");
                let value: serde_json::Value =
                    serde_json::from_str(message.to_text().expect("remote text"))
                        .expect("remote JSON");
                if value.get("type").is_some() {
                    return serde_json::from_value::<RemoteInputAcknowledgement>(value)
                        .expect("input acknowledgement JSON");
                }
                // Output and input acknowledgements share the socket. A pending output frame
                // can arrive first, and must still be rendered and acknowledged by the reader.
                let frame: OutputFrame = serde_json::from_value(value).expect("interleaved output");
                assert_eq!(frame.generation, generation);
                observed.push_str(&frame.text);
                socket
                    .send(tokio_tungstenite::tungstenite::Message::Text(
                        serde_json::json!({
                            "type": "ack",
                            "generation": generation,
                            "sequence": frame.to_sequence,
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .expect("acknowledge interleaved output");
            }
        })
        .await
        .expect("input acknowledgement timeout");
        assert_eq!(acknowledgement.operation_id, operation_id);
        assert_eq!(acknowledgement.acknowledgement.operation_id, operation_id);
    }

    timeout(Duration::from_secs(10), async {
        while !observed.contains("service:remote-round-trip") {
            let frame: OutputFrame = serde_json::from_str(
                socket
                    .next()
                    .await
                    .expect("round-trip output")
                    .expect("valid round-trip output")
                    .to_text()
                    .expect("round-trip output text"),
            )
            .expect("round-trip output JSON");
            observed.push_str(&frame.text);
            socket
                .send(tokio_tungstenite::tungstenite::Message::Text(
                    serde_json::json!({
                        "type": "ack",
                        "generation": generation,
                        "sequence": frame.to_sequence,
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .expect("acknowledge round-trip output");
        }
    })
    .await
    .expect("remote round-trip output timeout");

    client
        .access_configure(AccessConfigureRequest {
            operation_id: OperationId::new(),
            enabled: false,
            scope: AccessBindScope::Loopback,
            port: 0,
        })
        .await
        .expect("disable remote");
    let closed = timeout(Duration::from_secs(1), socket.next())
        .await
        .expect("disabled stream closes");
    assert!(
        closed.is_none()
            || matches!(
                closed,
                Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
            )
    );
    if std::env::var_os("VIBE_REMOTE_LAN_SMOKE").is_some() {
        let addresses: vibe_protocol::AccessNetworkResult = client
            .call("access.network", serde_json::json!({}))
            .await
            .expect("LAN addresses");
        let ip = addresses
            .addresses
            .first()
            .expect("real LAN interface is required")
            .clone();
        let request = vibe_protocol::AccessLanConfigureRequest {
            operation_id: OperationId::new(),
            address: ip,
            port: 0,
        };
        let access: vibe_protocol::AccessConfigureResult = client
            .call("access.lan.configure", request.clone())
            .await
            .expect("LAN HTTP enable");
        let replay: vibe_protocol::AccessConfigureResult = client
            .call("access.lan.configure", request)
            .await
            .expect("LAN receipt replay");
        assert_eq!(access, replay);
        let pairing = client.access_pair().await.expect("LAN browser pairing");
        let script =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-remote-browser.mjs");
        let mut browser = tokio::process::Command::new("node")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("LAN browser harness");
        let mut stdin = browser.stdin.take().expect("browser input");
        stdin.write_all(serde_json::json!({"address": access.status.address, "code": pairing.code, "certificate": access.status.certificate}).to_string().as_bytes()).await.expect("LAN browser config");
        drop(stdin);
        let result = timeout(Duration::from_secs(60), browser.wait_with_output())
            .await
            .expect("LAN browser timeout")
            .expect("browser exit");
        assert!(
            result.status.success(),
            "LAN browser smoke failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let before = client.access_status().await.expect("before restart");
        client.system_shutdown().await.expect("restart shutdown");
        server_task.await.expect("task").expect("shutdown");
        drop(client);
        let server = ServiceServer::bind(transport.clone(), &config)
            .await
            .expect("restart HTTP service");
        server_task = tokio::spawn(server.run());
        client = ServiceClient::connect(
            transport.as_ref(),
            config.endpoint(),
            ComponentKind::Desktop,
        )
        .await
        .expect("reconnect after restart");
        let after = client.access_status().await.expect("restored HTTP status");
        assert!(after.enabled && after.error.is_none());
        assert!(before.certificate.is_none() && after.certificate.is_none());
        assert_eq!(before.url, after.url);
    }
    client
        .terminal_end(TerminalEndRequest {
            terminal_id,
            host_generation: generation,
            operation_id: OperationId::new(),
        })
        .await
        .expect("end remote terminal");
    let _: vibe_protocol::SystemShutdownResult = client
        .call("system.shutdown", serde_json::json!({}))
        .await
        .expect("shut down isolated Service");
    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("Service shutdown timeout")
        .expect("Service task")
        .expect("Service run");
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn workspace_ai_receipts_configuration_and_host_survive_service_restart() {
    use std::os::unix::fs::PermissionsExt;
    use vibe_protocol::{
        ConversationLaunchRequest, ConversationLaunchState, ModelConfigDetail, ModelConfigMode,
        ModelConfigPreviewRequest, ModelConfigSaveRequest, ModelConfigSelection, ProjectListResult,
        ToolKind, WorkspaceFileRequest, WorkspaceFiles, WorkspaceList, WorkspaceOperation,
        WorkspaceShellRequest, WorkspaceTarget,
    };
    let directory = tempdir().expect("isolated workspace");
    let host = install_versioned_host(directory.path());
    let tool = directory.path().join("synthetic-workspace-codex");
    fs::write(&tool, "#!/bin/sh\nprintf 'WORKSPACE_HOME:%s\\nWORKSPACE_CWD:%s\\n' \"$CODEX_HOME\" \"$PWD\"\nwhile IFS= read -r line; do printf 'workspace:%s\\n' \"$line\"; done\n").expect("fixture tool");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    let original_home = directory.path().join("codex-home");
    fs::create_dir(&original_home).unwrap();
    fs::set_permissions(&original_home, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        original_home.join("config.toml"),
        "model = \"original-model\"\n",
    )
    .unwrap();
    let project = directory.path().join("project ' ; $ 中文");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("README.md"), "workspace fixture").unwrap();
    let (transport, config) = service_transport_and_config(directory.path(), host);
    let config = config.with_tool_programs(Some((tool, original_home.clone())), None);
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .unwrap();
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .unwrap();
    let saved: ModelConfigDetail = client
        .call(
            "model_config.save",
            ModelConfigSaveRequest {
                config_id: uuid::Uuid::new_v4(),
                expected_revision: None,
                name: "Isolated model".into(),
                mode: ModelConfigMode::Advanced,
                content: ModelConfigPreviewRequest {
                    tool: ToolKind::Codex,
                    config: "model = \"selected-model\"\n".into(),
                    simple: None,
                },
            },
        )
        .await
        .unwrap();
    let mut terminals = Vec::new();
    for selection in [
        None,
        Some(ModelConfigSelection {
            config_id: saved.summary.config_id,
            revision: saved.summary.revision,
        }),
    ] {
        let selected = selection.is_some();
        let request = ConversationLaunchRequest {
            operation_id: OperationId::new(),
            project_id: None,
            workspace_root_id: None,
            directory: Some(project.clone()),
            tool: ToolKind::Codex,
            model_config: selection,
            config_source: None,
        };
        let launched: WorkspaceOperation = client
            .call("workspace.launch", request.clone())
            .await
            .unwrap();
        assert_eq!(launched.state, ConversationLaunchState::Opened);
        let recent: ProjectListResult = client
            .call("project.list", serde_json::json!({}))
            .await
            .unwrap();
        assert!(recent.recent_only);
        assert_eq!(recent.projects.len(), 1);
        assert_eq!(
            recent.projects[0].project.path,
            project.canonicalize().unwrap()
        );
        let replay: WorkspaceOperation = client
            .call("workspace.launch", request.clone())
            .await
            .unwrap();
        assert_eq!(launched.terminal, replay.terminal);
        let queried: WorkspaceOperation = client
            .call(
                "workspace.operation",
                serde_json::json!({"operation_id":request.operation_id}),
            )
            .await
            .unwrap();
        assert_eq!(launched.terminal, queried.terminal);
        let entry = launched.terminal.unwrap();
        assert_eq!(entry.tool, Some(ToolKind::Codex));
        assert!(entry.context_session_id.is_none());
        assert!(
            entry.shell_first,
            "workspace.launch must create a shell-first terminal"
        );
        let (output, _) = read_service_until(
            &client,
            entry.terminal.terminal_id,
            entry.terminal.host_generation,
            0,
            "WORKSPACE_CWD:",
        )
        .await;
        let home = output
            .lines()
            .find_map(|line| line.strip_prefix("WORKSPACE_HOME:"))
            .unwrap()
            .trim();
        assert!(output.contains(&format!(
            "WORKSPACE_CWD:{}",
            project.canonicalize().unwrap().display()
        )));
        let config_text =
            fs::read_to_string(std::path::Path::new(home).join("config.toml")).unwrap();
        assert!(config_text.contains(if selected {
            "selected-model"
        } else {
            "original-model"
        }));
        if selected {
            assert_ne!(PathBuf::from(home), original_home.canonicalize().unwrap());
        }
        terminals.push(entry.terminal);
    }
    assert!(
        fs::read_to_string(original_home.join("config.toml"))
            .unwrap()
            .contains("original-model")
    );
    let target = WorkspaceTarget::Terminal {
        terminal_id: terminals[0].terminal_id,
        host_generation: terminals[0].host_generation,
    };
    let files: WorkspaceFiles = client
        .call(
            "workspace.files",
            WorkspaceFileRequest {
                target: target.clone(),
                relative_path: String::new(),
                offset: None,
                limit: None,
                hide_noise: None,
                refresh: None,
                snapshot_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(files.entries.len(), 1);
    assert_eq!(files.entries[0].name, "README.md");
    let mut stale = terminals[0].clone();
    stale.host_generation = HostGeneration::new();
    assert!(
        client
            .call::<_, WorkspaceFiles>(
                "workspace.files",
                WorkspaceFileRequest {
                    target: WorkspaceTarget::Terminal {
                        terminal_id: stale.terminal_id,
                        host_generation: stale.host_generation
                    },
                    relative_path: String::new(),
                    offset: None,
                    limit: None,
                    hide_noise: None,
                    refresh: None,
                    snapshot_id: None,
                }
            )
            .await
            .is_err()
    );
    let shell: WorkspaceOperation = client
        .call(
            "workspace.shell",
            WorkspaceShellRequest {
                operation_id: OperationId::new(),
                target,
                relative_path: None,
            },
        )
        .await
        .unwrap();
    let shell = shell.terminal.unwrap();
    assert!(shell.tool.is_none());
    assert!(
        shell.shell_first,
        "workspace.shell must create a shell-first terminal"
    );
    assert_eq!(
        shell.terminal.working_directory,
        terminals[0].working_directory
    );
    terminals.push(shell.terminal);
    client.system_shutdown().await.unwrap();
    task.await.unwrap().unwrap();
    drop(client);
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .unwrap();
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .unwrap();
    let listed: WorkspaceList = client
        .call("workspace.list", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(listed.terminals.len(), 3);
    let terminal = &terminals[0];
    client
        .terminal_input(TerminalInputRequest {
            terminal_id: terminal.terminal_id,
            host_generation: terminal.host_generation,
            operation_id: OperationId::new(),
            input: HostInputKind::Text {
                text: "after-service-restart\n".into(),
            },
        })
        .await
        .unwrap();
    read_service_until(
        &client,
        terminal.terminal_id,
        terminal.host_generation,
        0,
        "workspace:after-service-restart",
    )
    .await;
    for terminal in terminals {
        client
            .terminal_end(TerminalEndRequest {
                operation_id: OperationId::new(),
                terminal_id: terminal.terminal_id,
                host_generation: terminal.host_generation,
            })
            .await
            .unwrap();
    }
    let listed: WorkspaceList = client
        .call("workspace.list", serde_json::json!({}))
        .await
        .unwrap();
    assert!(listed.terminals.is_empty());
    client.system_shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn tool_launch_uses_original_home_and_rejects_retired_profile_selection() {
    use std::os::unix::fs::PermissionsExt;
    use vibe_protocol::{Revision, TerminalCreateResult, TerminalLaunchRequest, ToolKind};
    let directory = tempdir().expect("temp directory");
    let installed = install_versioned_host(directory.path());
    let tool = directory.path().join("synthetic-codex");
    fs::write(&tool, "#!/bin/sh\nprintf 'HOME:%s\\nARG1:%s\\nARG2:%s\\n' \"$CODEX_HOME\" \"$1\" \"$2\"\nwhile IFS= read -r line; do :; done\n").expect("fixture tool");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).expect("tool permissions");
    let (transport, config) = service_transport_and_config(directory.path(), installed);
    let original_home = directory.path().join("original-codex");
    fs::create_dir(&original_home).expect("original home");
    fs::set_permissions(&original_home, fs::Permissions::from_mode(0o700))
        .expect("home permissions");
    let config = config.with_tool_programs(Some((tool, original_home.clone())), None);
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .expect("bind");
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .expect("connect");
    let launch = TerminalLaunchRequest {
        create: TerminalCreateRequest {
            operation_id: OperationId::new(),
            display_name: Some("AI terminal".to_owned()),
            working_directory: Some(directory.path().to_path_buf()),
            initial_size: HostResizeRequest {
                rows: 24,
                columns: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
        },
        tool: ToolKind::Codex,
        profile_id: None,
        expected_revision: None,
    };
    let created: TerminalCreateResult = client
        .call("terminal.launch", launch.clone())
        .await
        .expect("launch");
    let replay: TerminalCreateResult = client
        .call("terminal.launch", launch.clone())
        .await
        .expect("replay");
    assert_eq!(created, replay);
    let (output, _) = read_service_until(
        &client,
        created.terminal.terminal_id,
        created.terminal.host_generation,
        0,
        "HOME:",
    )
    .await;
    let expected_home = original_home.canonicalize().expect("original home");
    assert!(output.contains(&format!("HOME:{}", expected_home.display())));
    assert!(!output.contains("ARG1:--model"));
    assert!(!config.state_root().join("profiles").exists());
    let mut stale = launch;
    stale.create.operation_id = OperationId::new();
    stale.profile_id = Some(vibe_protocol::ProfileId::new());
    stale.expected_revision = Some(Revision::new(99));
    assert!(
        client
            .call::<_, TerminalCreateResult>("terminal.launch", stale)
            .await
            .is_err()
    );
    assert_eq!(
        client.terminal_list().await.expect("list").terminals.len(),
        1
    );
    client
        .terminal_end(TerminalEndRequest {
            operation_id: OperationId::new(),
            terminal_id: created.terminal.terminal_id,
            host_generation: created.terminal.host_generation,
        })
        .await
        .expect("end own terminal");
    client.system_shutdown().await.expect("shutdown");
    task.await.expect("task").expect("run");
}

#[tokio::test]
async fn host_launch_environment_reaches_the_pty_child() {
    let directory = tempdir().expect("temporary install layout");
    let installed_host = install_versioned_host(directory.path());
    let (transport, endpoint) = isolated_transport(directory.path());
    let (executable, arguments) = env_probe_command();
    let mut config = HostLaunchConfig::with_default_output_capacity(
        installed_host,
        endpoint,
        executable,
        directory.path().to_path_buf(),
        HostResizeRequest {
            rows: 24,
            columns: 80,
            pixel_width: 0,
            pixel_height: 0,
        },
    );
    config.arguments = arguments;
    config.environment = vec![(
        "CODEX_INTERNAL_ORIGINATOR_OVERRIDE".to_owned(),
        "vibe-keeper-embedded-test-generation".to_owned(),
    )];
    let authentication = generate_host_authentication().expect("host authentication");
    let client = HostProcessClient::launch(&transport, &config, &authentication)
        .await
        .expect("launch installed host");
    let (text, _) = read_until(&client, "env:vibe-keeper-embedded-test-generation", 0).await;
    assert!(text.contains("env:vibe-keeper-embedded-test-generation"));
}
