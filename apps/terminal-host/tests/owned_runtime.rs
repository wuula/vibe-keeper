//! Native Host/PTY/process-boundary tests with a disposable engine; no model/user Home.
#![cfg(target_os = "macos")]
use std::{
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    time::{Duration, Instant},
};
use vibe_platform::{LocalEndpoint, SecretBytes};
use vibe_protocol::{
    HostCodexRuntimeLaunch, HostForeground, HostInputKind, HostInputRequest, HostResizeRequest,
    OperationId,
};
use vibe_service::{HostLaunchConfig, HostProcessClient};

const ENGINE: &str = r"#!/usr/bin/env python3
import os, socket, sys, subprocess
if 'app-server' in sys.argv[1:]:
    endpoint = sys.argv[sys.argv.index('--listen')+1][7:]
    server = socket.socket(socket.AF_UNIX); server.bind(endpoint); server.listen(8)
    child = subprocess.Popen(['/bin/sleep','600'])
    open(os.path.join(os.environ['CODEX_HOME'],'child-pid'),'w').write(str(child.pid))
    while True:
        connection, _ = server.accept()
        if connection.recv(16) == b'CRASH': os._exit(23)
        connection.close()
else:
    assert sys.argv[1] == '--remote'
    open(os.path.join(os.environ['CODEX_HOME'],'tui-pid'),'w').write(str(os.getpid()))
    print('OWNED_TUI_READY', flush=True)
    for line in sys.stdin:
        if line.strip() == '/quit': break
        print('OWNED_TUI_INPUT', flush=True)
";

fn fixture_config(
    script: &str,
) -> (
    tempfile::TempDir,
    vibe_platform::macos::MacOsLocalTransport,
    HostLaunchConfig,
    SecretBytes,
) {
    let root = tempfile::Builder::new()
        .prefix("vk-owned-test-")
        .tempdir_in("/private/tmp")
        .unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let program = root.path().join("fake-codex");
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let transport = vibe_platform::macos::MacOsLocalTransport::new(root.path()).unwrap();
    let installed_host = root
        .path()
        .join(vibe_service::versioned_terminal_host_filename());
    std::fs::copy(env!("CARGO_BIN_EXE_vibe-terminal-host"), &installed_host).unwrap();
    let mut config = HostLaunchConfig::with_default_output_capacity(
        installed_host,
        LocalEndpoint::parse(root.path().join("host.sock").to_string_lossy().into_owned()).unwrap(),
        program,
        root.path().into(),
        HostResizeRequest {
            rows: 30,
            columns: 100,
            pixel_width: 0,
            pixel_height: 0,
        },
    );
    config.shell_first = true;
    config.shell = Some(PathBuf::from("/bin/zsh"));
    config.bootstrap_endpoint = Some(root.path().join("boot.sock").to_string_lossy().into_owned());
    config.environment = vec![
        ("HOME".into(), home.to_string_lossy().into_owned()),
        ("ZDOTDIR".into(), home.to_string_lossy().into_owned()),
    ];
    config.tool_home = Some((vibe_protocol::ToolKind::Codex, home.clone()));
    config.codex_runtime = Some(HostCodexRuntimeLaunch {
        runtime_generation: uuid::Uuid::new_v4(),
        home,
    });
    let authentication = SecretBytes::new(vec![0x63; 32]).unwrap();
    (root, transport, config, authentication)
}

async fn fixture(
    script: &str,
) -> (
    tempfile::TempDir,
    vibe_platform::macos::MacOsLocalTransport,
    HostLaunchConfig,
    SecretBytes,
    HostProcessClient,
) {
    let (root, transport, config, authentication) = fixture_config(script);
    let client = HostProcessClient::launch(&transport, &config, &authentication)
        .await
        .unwrap();
    (root, transport, config, authentication, client)
}

async fn wait_foreground(client: &HostProcessClient, expected: HostForeground) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if client.status().await.unwrap().foreground == expected {
            return;
        }
        assert!(Instant::now() < deadline, "foreground did not settle");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn text(client: &HostProcessClient, sequence: u64, value: &str) {
    client
        .submit_input(HostInputRequest {
            sequence,
            operation_id: OperationId::new(),
            input: HostInputKind::Text {
                text: value.to_owned(),
            },
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn native_owned_engine_survives_client_disconnect_and_quit_then_ends_with_its_tree() {
    let (root, transport, config, auth, client) = fixture(ENGINE).await;
    wait_foreground(&client, HostForeground::Tool).await;
    let runtime = client.codex_runtime().await.unwrap().unwrap();
    assert_eq!(
        runtime.started_at,
        vibe_platform::native_process_snapshot(runtime.process_id)
            .unwrap()
            .identity
            .started_at_us
    );
    let engine_root = PathBuf::from(runtime.endpoint.strip_prefix("unix://").unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    assert_eq!(
        std::fs::metadata(&engine_root)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    for name in ["runtime.json", "launch.json"] {
        assert_eq!(
            std::fs::metadata(engine_root.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let child: u32 = std::fs::read_to_string(root.path().join("home/child-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let child_identity = vibe_platform::process_identity(child).await.unwrap();
    assert_ne!(runtime.process_id, client.identity().child_process_id);
    let host = client.identity().host.clone();
    drop(client);
    let client = HostProcessClient::reconnect(&transport, host, &auth, 0)
        .await
        .unwrap();
    assert_eq!(client.codex_runtime().await.unwrap(), Some(runtime.clone()));
    text(&client, 0, "/quit\r").await;
    wait_foreground(&client, HostForeground::Shell).await;
    assert_eq!(client.codex_runtime().await.unwrap(), Some(runtime.clone()));
    // A later manual command uses the user's shell; no old --remote argument is injected.
    text(&client, 1, "printf MANUAL_SHELL_OK\r").await;
    let ended = client.terminate().await.unwrap();
    assert_eq!(
        ended.outcome,
        vibe_protocol::HostTerminateOutcome::Confirmed
    );
    assert!(
        vibe_platform::process_identity(runtime.process_id)
            .await
            .is_err()
    );
    assert!(
        vibe_platform::process_identity(child_identity.process_id)
            .await
            .is_err()
    );
    let engine_root = PathBuf::from(runtime.endpoint.strip_prefix("unix://").unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    for _ in 0..100 {
        if !engine_root.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!engine_root.exists());
    assert_eq!(
        config.codex_runtime.unwrap().runtime_generation,
        runtime.runtime_generation
    );
}

#[tokio::test]
async fn native_foreground_interrupt_does_not_interrupt_owned_engine() {
    let (_root, _transport, _config, _auth, client) = fixture(ENGINE).await;
    wait_foreground(&client, HostForeground::Tool).await;
    let runtime = client.codex_runtime().await.unwrap().unwrap();
    text(&client, 0, "\u{3}").await;
    wait_foreground(&client, HostForeground::Shell).await;
    assert_eq!(client.codex_runtime().await.unwrap(), Some(runtime));
    assert_eq!(
        client.terminate().await.unwrap().outcome,
        vibe_protocol::HostTerminateOutcome::Confirmed
    );
}

#[tokio::test]
async fn native_suspend_resume_keeps_engine_isolated_and_shell_exit_ends_it() {
    let (root, _transport, _config, _auth, client) = fixture(ENGINE).await;
    wait_foreground(&client, HostForeground::Tool).await;
    let runtime = client.codex_runtime().await.unwrap().unwrap();
    let tui = std::fs::read_to_string(root.path().join("home/tui-pid")).unwrap();
    text(&client, 0, "\u{1a}").await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = tokio::process::Command::new("/bin/ps")
            .args(["-p", &tui, "-o", "stat="])
            .output()
            .await
            .unwrap();
        if String::from_utf8_lossy(&state.stdout).contains('T') {
            break;
        }
        assert!(Instant::now() < deadline, "foreground TUI did not suspend");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // A suspended but still tracked tool is conservatively Unknown; keyboard input stays live.
    assert!(client.status().await.unwrap().input_ready);
    assert_eq!(client.codex_runtime().await.unwrap(), Some(runtime.clone()));
    text(&client, 1, "fg\r").await;
    wait_foreground(&client, HostForeground::Tool).await;
    assert_eq!(client.codex_runtime().await.unwrap(), Some(runtime.clone()));
    text(&client, 2, "/quit\r").await;
    wait_foreground(&client, HostForeground::Shell).await;
    let unsupported = client
        .observe_tool(vibe_protocol::HostObserveToolRequest {
            process_id: runtime.process_id,
            started_at: runtime.started_at,
        })
        .await
        .unwrap();
    assert!(!unsupported.verified);
    text(&client, 3, "exit\r").await;
    let deadline = Instant::now() + Duration::from_secs(8);
    while vibe_platform::native_process_snapshot(runtime.process_id).is_ok() {
        assert!(
            Instant::now() < deadline,
            "shell exit left the owned engine alive"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn unexpected_engine_exit_does_not_restart_and_end_covers_surviving_children() {
    use tokio::io::AsyncWriteExt as _;
    let (root, _transport, _config, _auth, client) = fixture(ENGINE).await;
    wait_foreground(&client, HostForeground::Tool).await;
    let runtime = client.codex_runtime().await.unwrap().unwrap();
    let child: u32 = std::fs::read_to_string(root.path().join("home/child-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let mut socket =
        tokio::net::UnixStream::connect(runtime.endpoint.strip_prefix("unix://").unwrap())
            .await
            .unwrap();
    socket.write_all(b"CRASH").await.unwrap();
    drop(socket);
    let deadline = Instant::now() + Duration::from_secs(5);
    while client.codex_runtime().await.unwrap().is_some() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(vibe_platform::native_process_snapshot(child).is_ok());
    text(&client, 0, "/quit\r").await;
    wait_foreground(&client, HostForeground::Shell).await;
    assert!(client.codex_runtime().await.unwrap().is_none());
    assert_eq!(
        client.terminate().await.unwrap().outcome,
        vibe_protocol::HostTerminateOutcome::Confirmed
    );
    assert!(vibe_platform::native_process_snapshot(child).is_err());
}

#[tokio::test]
async fn endpoint_startup_timeout_cleans_only_the_owned_tree_and_private_root() {
    let script = r"#!/usr/bin/env python3
import os, sys, subprocess, time, json
endpoint = sys.argv[sys.argv.index('--listen')+1][7:]
child = subprocess.Popen(['/bin/sleep','600'])
open(os.path.join(os.environ['CODEX_HOME'],'startup.json'),'w').write(json.dumps({'pid':os.getpid(),'child':child.pid,'endpoint':endpoint}))
time.sleep(600)
";
    let (root, transport, config, authentication) = fixture_config(script);
    assert!(
        HostProcessClient::launch(&transport, &config, &authentication)
            .await
            .is_err()
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.path().join("home/startup.json")).unwrap())
            .unwrap();
    for field in ["pid", "child"] {
        assert!(
            vibe_platform::native_process_snapshot(
                u32::try_from(metadata[field].as_u64().unwrap()).unwrap()
            )
            .is_err()
        );
    }
    assert!(
        !std::path::Path::new(metadata["endpoint"].as_str().unwrap())
            .parent()
            .unwrap()
            .exists()
    );
}

#[tokio::test]
async fn supervisor_crash_keeps_exact_orphan_evidence_and_does_not_restart_engine() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use vibe_platform::{TerminalHostIdentity, TerminalTreeGuard, TerminalTreeTermination};
    let (_root, transport, config, auth) = fixture_config(ENGINE);
    let mut command = tokio::process::Command::new(&config.host_executable);
    for (key, value) in &config.environment {
        command.env(key, value);
    }
    command.env("CODEX_HOME", &config.codex_runtime.as_ref().unwrap().home);
    let mut host = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let startup = serde_json::json!({
        "protocol": 2, "terminal_id": config.terminal_id, "host_generation": config.host_generation,
        "endpoint": config.endpoint.as_str(), "executable": config.executable, "arguments": [],
        "working_directory": config.working_directory, "initial_size": config.initial_size,
        "output_capacity": config.output_capacity, "shell_first": true, "shell": config.shell,
        "shell_only": false, "bootstrap_endpoint": config.bootstrap_endpoint,
        "authentication": auth.expose_secret(), "codex_runtime": config.codex_runtime,
    });
    let mut stdin = host.stdin.take().unwrap();
    stdin
        .write_all(&serde_json::to_vec(&startup).unwrap())
        .await
        .unwrap();
    stdin.shutdown().await.unwrap();
    drop(stdin);
    let ready_line = BufReader::new(host.stdout.take().unwrap())
        .lines()
        .next_line()
        .await
        .unwrap()
        .unwrap();
    let ready: vibe_protocol::HostReady = serde_json::from_str(&ready_line).unwrap();
    let host_identity = vibe_platform::process_identity(host.id().unwrap())
        .await
        .unwrap();
    let client = HostProcessClient::reconnect(
        &transport,
        TerminalHostIdentity {
            terminal_id: config.terminal_id,
            host_generation: config.host_generation,
            process: host_identity,
            endpoint: config.endpoint,
        },
        &auth,
        0,
    )
    .await
    .unwrap();
    let runtime = client.codex_runtime().await.unwrap().unwrap();
    let engine_root = PathBuf::from(runtime.endpoint.strip_prefix("unix://").unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    let engine_identity = vibe_platform::process_identity(runtime.process_id)
        .await
        .unwrap();
    let shell_identity = vibe_platform::process_identity(ready.child_process_id)
        .await
        .unwrap();
    let engine_boundary = TerminalTreeGuard::attach_precise(engine_identity)
        .await
        .unwrap();
    let shell_boundary = TerminalTreeGuard::attach_precise(shell_identity)
        .await
        .unwrap();
    let manifest = std::fs::read(engine_root.join("runtime.json")).unwrap();
    host.kill().await.unwrap();
    host.wait().await.unwrap();
    assert_eq!(
        vibe_platform::native_process_snapshot(runtime.process_id)
            .unwrap()
            .identity
            .started_at_us,
        runtime.started_at
    );
    assert_eq!(
        std::fs::read(engine_root.join("runtime.json")).unwrap(),
        manifest
    );
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(engine_root.join("launch.json")).unwrap()).unwrap();
    assert_eq!(marker["supervisor_process_id"], host_identity.process_id);
    // Test-only cleanup uses the boundaries retained before the crash, never PID/name guesses.
    let (engine, shell) = tokio::join!(
        engine_boundary.terminate(engine_identity),
        shell_boundary.terminate(shell_identity)
    );
    assert_eq!(engine.unwrap(), TerminalTreeTermination::Confirmed);
    assert_eq!(shell.unwrap(), TerminalTreeTermination::Confirmed);
    std::fs::remove_dir_all(engine_root).unwrap();
}

#[tokio::test]
async fn old_startup_version_and_incompatible_arguments_are_rejected_before_spawning() {
    let root = tempfile::tempdir().unwrap();
    let ipc = root.path().join("ipc");
    let transport = vibe_platform::macos::MacOsLocalTransport::new(&ipc).unwrap();
    let base = serde_json::json!({
        "protocol": 1, "terminal_id": vibe_protocol::TerminalId::new(), "host_generation": vibe_protocol::HostGeneration::new(),
        "endpoint": ipc.join("host.sock"), "executable": "/never-executed", "arguments": [], "working_directory": root.path(),
        "initial_size": {"rows": 30, "columns": 100, "pixel_width": 0, "pixel_height": 0}, "output_capacity": 65536,
        "shell_first": true, "shell": "/bin/zsh", "shell_only": false, "bootstrap_endpoint": ipc.join("boot.sock"),
        "authentication": vec![0x63u8;32], "codex_runtime": {"runtime_generation": uuid::Uuid::new_v4(), "home": root.path()}
    });
    let startup = serde_json::from_value(base.clone()).unwrap();
    assert!(matches!(
        vibe_terminal_host::HostProcessServer::bind(&transport, startup).await,
        Err(vibe_terminal_host::HostProcessError::ProtocolMismatch)
    ));
    let mut invalid = base;
    invalid["protocol"] = serde_json::json!(2);
    invalid["arguments"] = serde_json::json!(["--no-daemon"]);
    assert!(matches!(
        vibe_terminal_host::HostProcessServer::bind(
            &transport,
            serde_json::from_value(invalid).unwrap()
        )
        .await,
        Err(vibe_terminal_host::HostProcessError::InvalidStartup)
    ));
    assert!(!ipc.join("host.sock").exists());
}
