//! End-to-end shell-first lifecycle: a real PTY shell, the real bootstrap helper, and a real
//! foreground tool. This exercises the actual Host binary instead of in-process fakes.

#![cfg(target_os = "macos")]

use std::{
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};

use tempfile::tempdir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::{sleep, timeout},
};
use vibe_platform::{LocalEndpoint, LocalTransport, SecretBytes, TerminalHostIdentity};
use vibe_protocol::{
    HostForeground, HostGeneration, HostInputKind, HostInputRequest, HostObserveToolRequest,
    HostReady, HostResizeRequest, HostStartupConfig, HostStatus, OperationId, PROTOCOL_VERSION,
    TerminalId,
};
use vibe_service::HostProcessClient;
use vibe_terminal_host::{BootstrapEvent, BootstrapReply};

struct RuntimeFixture {
    directory: tempfile::TempDir,
    transport: vibe_platform::macos::MacOsLocalTransport,
    bootstrap: LocalEndpoint,
    host: tokio::process::Child,
    client: HostProcessClient,
}

impl RuntimeFixture {
    async fn start(shell: &str, script: &str) -> Self {
        Self::start_with_home(shell, script, false).await
    }

    async fn start_with_home(shell: &str, script: &str, isolated_home: bool) -> Self {
        let directory = tempdir().expect("temporary directory");
        if isolated_home {
            let profile = "export VIBE_TEST_TERMINAL_PROFILE=loaded\nprintf 'loaded\\n' >> \"$HOME/profile-loads\"\n";
            std::fs::write(directory.path().join(".zshrc"), profile).unwrap();
            std::fs::write(directory.path().join(".bash_profile"), profile).unwrap();
        }
        let ipc_root = directory.path().join("ipc");
        let transport = vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).unwrap();
        let host_endpoint = endpoint(&ipc_root, "host.sock");
        let bootstrap = endpoint(&ipc_root, "bootstrap.sock");
        let authentication = SecretBytes::new(vec![0x47; 32]).unwrap();
        let mut config = startup(
            TerminalId::new(),
            HostGeneration::new(),
            &host_endpoint,
            &bootstrap,
            directory.path(),
            authentication.expose_secret(),
        );
        config.shell = Some(PathBuf::from(shell));
        config.arguments = vec!["-c".to_owned(), script.to_owned()];
        let terminal_id = config.terminal_id;
        let host_generation = config.host_generation;
        let environment = if isolated_home {
            vec![("HOME", directory.path()), ("ZDOTDIR", directory.path())]
        } else {
            Vec::new()
        };
        let (host, process_id, _) = spawn_host_with_environment(config, &environment).await;
        let identity = TerminalHostIdentity {
            terminal_id,
            host_generation,
            process: vibe_platform::process_identity(process_id).await.unwrap(),
            endpoint: host_endpoint,
        };
        let client = HostProcessClient::reconnect(&transport, identity, &authentication, 0)
            .await
            .unwrap();
        Self {
            directory,
            transport,
            bootstrap,
            host,
            client,
        }
    }

    async fn input(&self, sequence: u64, text: &str) {
        self.client
            .submit_input(HostInputRequest {
                operation_id: OperationId::new(),
                sequence,
                input: HostInputKind::Text {
                    text: text.to_owned(),
                },
            })
            .await
            .expect("confirmed input");
    }

    async fn end(&mut self) {
        let result = self.client.terminate().await.unwrap();
        assert_eq!(
            result.outcome,
            vibe_protocol::HostTerminateOutcome::Confirmed
        );
        timeout(Duration::from_secs(10), self.host.wait())
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn ctrl_c_preserves_zsh_and_bash_and_counts_the_tool_exit() {
    for shell in ["/bin/zsh", "/bin/bash"] {
        let mut fixture =
            RuntimeFixture::start(shell, "printf 'INTERRUPT-READY\\n'; exec sleep 20").await;
        read_until(
            &fixture.client,
            "INTERRUPT-READY",
            0,
            Duration::from_secs(10),
        )
        .await;
        wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
            status.foreground == HostForeground::Tool
        })
        .await;
        fixture.input(0, "\x03").await;
        let status = wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
            status.foreground == HostForeground::Shell && status.tool_exit_count == 1
        })
        .await;
        assert_eq!(status.tool_exit_count, 1, "{shell}");
        fixture.input(1, "printf 'AFTER-INTERRUPT\\n'\r").await;
        read_until(
            &fixture.client,
            "AFTER-INTERRUPT",
            0,
            Duration::from_secs(5),
        )
        .await;
        fixture.end().await;
    }
}

#[tokio::test]
async fn unauthenticated_exit_event_cannot_change_a_live_tool() {
    let mut fixture =
        RuntimeFixture::start("/bin/zsh", "printf '%s' $$ > tool.pid; exec sleep 20").await;
    let before = wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Tool
    })
    .await;
    let tool_process_id = std::fs::read_to_string(fixture.directory.path().join("tool.pid"))
        .unwrap()
        .parse()
        .unwrap();
    let connection = fixture.transport.connect(&fixture.bootstrap).await.unwrap();
    connection
        .send(&serde_json::to_vec(&BootstrapEvent::ToolExited { tool_process_id }).unwrap())
        .await
        .unwrap();
    let bytes = connection.receive().await.unwrap();
    let reply: BootstrapReply = serde_json::from_slice(&bytes).unwrap();
    let after = fixture.client.status().await.unwrap();
    fixture.end().await;
    assert!(!reply.is_accepted());
    assert_eq!(before, after);
}

#[tokio::test]
async fn title_hint_reports_only_the_thread_prefix_and_clears_when_the_title_resets() {
    let mut fixture = RuntimeFixture::start(
        "/bin/zsh",
        r"printf '\033]0;01a1dab5-a75e-76d3-b833-df6d9... | private thread name\007'; sleep 1; printf '\033]0;\007'; sleep 0.3",
    )
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut seen = None;
    while tokio::time::Instant::now() < deadline {
        let hint = fixture.client.title_hint().await.expect("title hint");
        if hint.prefix.is_some() {
            seen = Some(hint);
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    let seen = seen.expect("title prefix observed");
    assert_eq!(
        seen.prefix.as_deref(),
        Some("01a1dab5-a75e-76d3-b833-df6d9")
    );
    let serialized = serde_json::to_string(&seen).unwrap();
    assert!(!serialized.contains("private"));
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell
    })
    .await;
    let cleared = fixture.client.title_hint().await.expect("title hint");
    assert_eq!(cleared.prefix, None);
    assert!(cleared.sequence > seen.sequence);
    fixture.end().await;
}

#[tokio::test]
async fn manual_foreground_job_is_not_reported_as_an_idle_shell() {
    let mut fixture = RuntimeFixture::start("/bin/zsh", "sleep 0.2").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell
    })
    .await;
    fixture.input(0, "sleep 20\r").await;
    sleep(Duration::from_millis(200)).await;
    let running = fixture.client.status().await.unwrap();
    assert!(running.input_ready);
    fixture.input(1, "\x03").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell
    })
    .await;
    fixture.end().await;
    assert_eq!(running.foreground, HostForeground::Unknown);
}

#[tokio::test]
async fn subsequent_tools_are_verified_resumed_and_counted_without_restarting_the_shell() {
    for shell in ["/bin/zsh", "/bin/bash"] {
        let mut fixture = RuntimeFixture::start_with_home(shell, "sleep 0.2", true).await;
        wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
            status.foreground == HostForeground::Shell && status.tool_exit_count == 1
        })
        .await;
        fixture
            .input(0, "/bin/sh -c 'echo $$ > manual.pid; exec sleep 20'\r")
            .await;
        let identity = wait_for_process_file(&fixture, "manual.pid").await;
        let candidate = observation_request(identity);
        let observed = fixture.client.observe_tool(candidate).await;
        if observed.is_err() {
            fixture.end().await;
        }
        let observed = observed.expect("Host verifies subsequent tool");
        assert!(observed.verified);
        assert_eq!(observed.status.foreground, HostForeground::Tool);
        assert_eq!(observed.status.tool_exit_count, 1);
        let forged = fixture
            .client
            .observe_tool(HostObserveToolRequest {
                started_at: identity.started_at + 1,
                ..candidate
            })
            .await
            .unwrap();
        assert!(!forged.verified);
        let unrelated = vibe_platform::process_identity(std::process::id())
            .await
            .unwrap();
        assert!(
            !fixture
                .client
                .observe_tool(observation_request(unrelated))
                .await
                .unwrap()
                .verified
        );
        fixture.input(1, "\x1a").await;
        wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
            status.foreground == HostForeground::Unknown
        })
        .await;
        assert!(
            !fixture
                .client
                .observe_tool(candidate)
                .await
                .unwrap()
                .verified
        );
        fixture.input(2, "fg\r").await;
        wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
            status.foreground == HostForeground::Tool
        })
        .await;
        assert!(
            fixture
                .client
                .observe_tool(candidate)
                .await
                .unwrap()
                .verified
        );
        fixture.input(3, "\x03").await;
        wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
            status.foreground == HostForeground::Shell && status.tool_exit_count == 2
        })
        .await;
        fixture
            .input(4, "/bin/sh -c 'echo $$ > next.pid; exec sleep 2'\r")
            .await;
        let next = wait_for_process_file(&fixture, "next.pid").await;
        assert!(
            fixture
                .client
                .observe_tool(observation_request(next))
                .await
                .unwrap()
                .verified
        );
        wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
            status.foreground == HostForeground::Shell && status.tool_exit_count == 3
        })
        .await;
        assert_eq!(fixture.client.status().await.unwrap().tool_exit_count, 3);
        fixture.end().await;
    }
}

#[tokio::test]
async fn observing_the_bootstrap_tool_preserves_its_authenticated_exit_lifecycle() {
    let mut fixture =
        RuntimeFixture::start_with_home("/bin/zsh", "echo $$ > initial.pid; exec sleep 20", true)
            .await;
    let identity = wait_for_process_file(&fixture, "initial.pid").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Tool
    })
    .await;
    let result = fixture
        .client
        .observe_tool(observation_request(identity))
        .await;
    if result.is_err() {
        fixture.end().await;
    }
    assert!(result.unwrap().verified);
    fixture.input(0, "\x03").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell && status.tool_exit_count == 1
    })
    .await;
    fixture.end().await;
}

#[tokio::test]
async fn interrupt_writes_one_escape_only_to_the_verified_foreground_tool() {
    use vibe_protocol::{HostInterruptToolRequest, HostToolWriteOutcome};
    let mut fixture = RuntimeFixture::start_with_home("/bin/zsh", "sleep 0.2", true).await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell && status.tool_exit_count == 1
    })
    .await;
    // A raw-mode tool records every byte it receives and exits on `q`.
    let tool = "import os,sys,tty\ntty.setraw(0)\nf=open('got.hex','a')\nwhile True:\n b=os.read(0,1)\n f.write(b.hex()+' ');f.flush()\n if b==b'q': break\n";
    std::fs::write(fixture.directory.path().join("tool.py"), tool).unwrap();
    fixture
        .input(0, "/bin/sh -c 'echo $$ > tool.pid; exec python3 tool.py'\r")
        .await;
    let identity = wait_for_process_file(&fixture, "tool.pid").await;
    let got = fixture.directory.path().join("got.hex");
    let request = HostInterruptToolRequest {
        process_id: identity.process_id,
        started_at: identity.started_at,
    };
    let forged = fixture
        .client
        .interrupt_tool(HostInterruptToolRequest {
            started_at: identity.started_at + 1,
            ..request
        })
        .await;
    if forged.is_err() {
        fixture.end().await;
    }
    assert_eq!(forged.unwrap().outcome, HostToolWriteOutcome::NotForeground);
    let unrelated = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    assert_eq!(
        fixture
            .client
            .interrupt_tool(HostInterruptToolRequest {
                process_id: unrelated.process_id,
                started_at: unrelated.started_at,
            })
            .await
            .unwrap()
            .outcome,
        HostToolWriteOutcome::NotForeground
    );
    sleep(Duration::from_millis(300)).await;
    assert_eq!(std::fs::read_to_string(&got).unwrap_or_default(), "");
    assert_eq!(
        fixture
            .client
            .interrupt_tool(request)
            .await
            .unwrap()
            .outcome,
        HostToolWriteOutcome::Written
    );
    // The interrupt is outside the input sequence: the next sequenced input is still 1.
    fixture.input(1, "q").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell && status.tool_exit_count == 2
    })
    .await;
    assert_eq!(std::fs::read_to_string(&got).unwrap(), "1b 71 ");
    assert_eq!(
        fixture
            .client
            .interrupt_tool(request)
            .await
            .unwrap()
            .outcome,
        HostToolWriteOutcome::NotForeground
    );
    fixture.end().await;
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One PTY lifecycle with exact bytes and zero-write refusals.
async fn tool_input_types_validated_text_and_enter_only_into_the_verified_tool() {
    use vibe_protocol::{HostToolInput, HostToolInputRequest, HostToolKey, HostToolWriteOutcome};
    let mut fixture = RuntimeFixture::start_with_home("/bin/zsh", "sleep 0.2", true).await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell && status.tool_exit_count == 1
    })
    .await;
    let tool = "import os,sys,tty\ntty.setraw(0)\nf=open('got.hex','a')\nwhile True:\n b=os.read(0,1)\n f.write(b.hex()+' ');f.flush()\n if b==b'q': break\n";
    std::fs::write(fixture.directory.path().join("tool.py"), tool).unwrap();
    fixture
        .input(0, "/bin/sh -c 'echo $$ > tool.pid; exec python3 tool.py'\r")
        .await;
    let identity = wait_for_process_file(&fixture, "tool.pid").await;
    let got = fixture.directory.path().join("got.hex");
    let request = |input| HostToolInputRequest {
        process_id: identity.process_id,
        started_at: identity.started_at,
        input,
        input_sequence: None,
    };
    let forged = fixture
        .client
        .tool_input(HostToolInputRequest {
            started_at: identity.started_at + 1,
            ..request(HostToolInput::Text { text: "x".into() })
        })
        .await;
    if forged.is_err() {
        fixture.end().await;
    }
    assert_eq!(forged.unwrap().outcome, HostToolWriteOutcome::NotForeground);
    for invalid in ["", "line\nbreak", "esc\u{1b}"] {
        assert!(
            fixture
                .client
                .tool_input(request(HostToolInput::Text {
                    text: invalid.into()
                }))
                .await
                .is_err(),
            "{invalid:?} must be rejected before writing"
        );
    }
    for invalid in ["", "  ", "esc\u{1b}[201~"] {
        assert!(
            fixture
                .client
                .tool_input(request(HostToolInput::Paste {
                    text: invalid.into()
                }))
                .await
                .is_err(),
            "{invalid:?} must be rejected before writing"
        );
    }
    sleep(Duration::from_millis(300)).await;
    assert_eq!(std::fs::read_to_string(&got).unwrap_or_default(), "");
    for input in [
        HostToolInput::Text { text: "hé".into() },
        HostToolInput::Enter,
        // ADR0408: one bracketed paste with line breaks as carriage returns.
        HostToolInput::Paste {
            text: "a\r\nb\nc".into(),
        },
        // ADR0410: fixed navigation keys.
        HostToolInput::Key {
            key: HostToolKey::Down,
        },
        HostToolInput::Key {
            key: HostToolKey::Space,
        },
    ] {
        assert_eq!(
            fixture
                .client
                .tool_input(request(input))
                .await
                .unwrap()
                .outcome,
            HostToolWriteOutcome::Written
        );
    }
    // ADR0410: the verified observation reports the next user-input sequence; a write bound
    // to it succeeds, one bound to an older sequence writes nothing.
    let observed = fixture
        .client
        .observe_tool(observation_request(identity))
        .await
        .unwrap();
    assert!(observed.verified);
    assert_eq!(observed.input_sequence, Some(1));
    let bound = |input_sequence| HostToolInputRequest {
        input_sequence: Some(input_sequence),
        ..request(HostToolInput::Key {
            key: HostToolKey::Up,
        })
    };
    assert_eq!(
        fixture.client.tool_input(bound(1)).await.unwrap().outcome,
        HostToolWriteOutcome::Written
    );
    assert_eq!(
        fixture.client.tool_input(bound(0)).await.unwrap().outcome,
        HostToolWriteOutcome::InputChanged
    );
    fixture.input(1, "x").await;
    assert_eq!(
        fixture.client.tool_input(bound(1)).await.unwrap().outcome,
        HostToolWriteOutcome::InputChanged
    );
    fixture.input(2, "q").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell && status.tool_exit_count == 2
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(&got).unwrap(),
        "68 c3 a9 0d 1b 5b 32 30 30 7e 61 0d 62 0d 63 1b 5b 32 30 31 7e 1b 5b 42 20 1b 5b 41 78 71 "
    );
    assert_eq!(
        fixture
            .client
            .tool_input(request(HostToolInput::Enter))
            .await
            .unwrap()
            .outcome,
        HostToolWriteOutcome::NotForeground
    );
    fixture.end().await;
}

fn observation_request(identity: vibe_platform::ProcessIdentity) -> HostObserveToolRequest {
    HostObserveToolRequest {
        process_id: identity.process_id,
        started_at: identity.started_at,
    }
}

async fn wait_for_process_file(
    fixture: &RuntimeFixture,
    name: &str,
) -> vibe_platform::ProcessIdentity {
    let path = fixture.directory.path().join(name);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(process_id) = text.trim().parse()
        {
            return vibe_platform::process_identity(process_id).await.unwrap();
        }
        assert!(Instant::now() < deadline, "process file missing: {name}");
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn shell_profiles_are_loaded_once_before_the_tool_for_zsh_and_bash() {
    for shell in ["/bin/zsh", "/bin/bash"] {
        let mut fixture = RuntimeFixture::start_with_home(
            shell,
            "printf '%s' \"$VIBE_TEST_TERMINAL_PROFILE\" > seen-profile; sleep 0.2",
            true,
        )
        .await;
        wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
            status.foreground == HostForeground::Shell
        })
        .await;
        assert_eq!(
            std::fs::read_to_string(fixture.directory.path().join("seen-profile")).unwrap(),
            "loaded",
            "{shell}"
        );
        assert_eq!(
            std::fs::read_to_string(fixture.directory.path().join("profile-loads")).unwrap(),
            "loaded\n",
            "{shell}"
        );
        fixture.end().await;
    }
}

#[tokio::test]
async fn suspended_tool_can_be_resumed_and_interrupted_without_losing_the_shell() {
    let mut fixture = RuntimeFixture::start("/bin/zsh", "exec sleep 20").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Tool
    })
    .await;
    fixture.input(0, "\x1a").await;
    let stopped = wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Unknown
    })
    .await;
    assert!(stopped.input_ready);
    fixture.input(1, "fg\r").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Tool
    })
    .await;
    fixture.input(2, "\x03").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell && status.tool_exit_count == 1
    })
    .await;
    fixture.end().await;
}

#[tokio::test]
async fn termination_confirms_all_terminal_process_groups_not_only_the_shell() {
    let mut fixture = RuntimeFixture::start("/bin/zsh", "sleep 0.2").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell
    })
    .await;
    fixture
        .input(
            0,
            "/bin/sh -c 'trap \"\" HUP TERM; echo $$ > survivor.pid; exec sleep 8'\r",
        )
        .await;
    let path = fixture.directory.path().join("survivor.pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() {
        assert!(Instant::now() < deadline);
        sleep(Duration::from_millis(20)).await;
    }
    let process_id = std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let identity = vibe_platform::process_identity(process_id).await.unwrap();
    fixture.end().await;
    let current = vibe_platform::process_identity(process_id).await;
    assert!(
        !matches!(current, Ok(current) if current == identity),
        "a confirmed terminal termination left a job alive"
    );
}

#[tokio::test]
async fn idle_interactive_shell_closes_without_waiting_for_kill_escalation() {
    for shell in ["/bin/zsh", "/bin/bash"] {
        let mut fixture = RuntimeFixture::start_with_home(shell, "sleep 0.1", true).await;
        wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
            status.foreground == HostForeground::Shell
        })
        .await;
        let started = Instant::now();
        fixture.end().await;
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "{shell} idle close waited {:?}",
            started.elapsed()
        );
    }
}

#[tokio::test]
async fn shell_exit_cleans_background_jobs_before_the_host_exits() {
    let mut fixture = RuntimeFixture::start("/bin/zsh", "sleep 0.2").await;
    wait_for_status(&fixture.client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Shell
    })
    .await;
    fixture
        .input(
            0,
            "/bin/sh -c 'trap \"\" HUP TERM; echo $$ > background.pid; exec sleep 8' &\r",
        )
        .await;
    let path = fixture.directory.path().join("background.pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() {
        assert!(Instant::now() < deadline);
        sleep(Duration::from_millis(20)).await;
    }
    let process_id = std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let identity = vibe_platform::process_identity(process_id).await.unwrap();
    fixture.input(1, "unsetopt CHECK_JOBS; exit\r").await;
    timeout(Duration::from_secs(10), fixture.host.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !matches!(vibe_platform::process_identity(process_id).await, Ok(current) if current == identity)
    );
}

fn endpoint(root: &std::path::Path, name: &str) -> LocalEndpoint {
    LocalEndpoint::parse(root.join(name).to_string_lossy()).expect("local endpoint")
}

fn startup(
    terminal_id: TerminalId,
    host_generation: HostGeneration,
    endpoint: &LocalEndpoint,
    bootstrap: &LocalEndpoint,
    working_directory: &std::path::Path,
    authentication: &[u8],
) -> HostStartupConfig {
    HostStartupConfig {
        codex_runtime: None,
        protocol: PROTOCOL_VERSION,
        terminal_id,
        host_generation,
        endpoint: endpoint.as_str().to_owned(),
        executable: PathBuf::from("/bin/sh"),
        arguments: vec![
            "-c".to_owned(),
            "printf 'AI-START\\n'; sleep 2; printf 'AI-DONE\\n'".to_owned(),
        ],
        working_directory: working_directory.to_path_buf(),
        initial_size: HostResizeRequest {
            rows: 24,
            columns: 80,
            pixel_width: 0,
            pixel_height: 0,
        },
        output_capacity: 256 * 1024,
        shell_first: true,
        shell: Some(PathBuf::from("/bin/zsh")),
        shell_only: false,
        defer_shell_profile: false,
        bootstrap_endpoint: Some(bootstrap.as_str().to_owned()),
        authentication: authentication.to_vec(),
    }
}

async fn read_until(
    client: &HostProcessClient,
    needle: &str,
    mut sequence: u64,
    budget: Duration,
) -> (String, u64, bool) {
    let mut text = String::new();
    let mut ended = false;
    let deadline = Instant::now() + budget;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for {needle:?}; output: {text:?}"
        );
        let wait = u32::try_from(remaining.min(Duration::from_millis(250)).as_millis())
            .expect("bounded wait");
        let chunk = client
            .read_output(64 * 1024, wait)
            .await
            .expect("read host output");
        ended |= chunk.ended;
        if chunk.to_sequence > sequence {
            sequence = chunk.to_sequence;
            text.push_str(&chunk.text);
            client
                .acknowledge(sequence)
                .await
                .expect("acknowledge output");
        }
        if text.contains(needle) {
            return (text, sequence, ended);
        }
    }
}

async fn wait_for_status(
    client: &HostProcessClient,
    budget: Duration,
    predicate: impl Fn(HostStatus) -> bool,
) -> HostStatus {
    // Some fixtures load the user's own shell profile, which can take many seconds on a busy machine.
    let deadline = Instant::now() + budget.max(Duration::from_secs(20));
    loop {
        let status = client.status().await.expect("read host status");
        if predicate(status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "status predicate not reached; last status: {status:?}"
        );
        sleep(Duration::from_millis(25)).await;
    }
}

async fn spawn_host(
    terminal_id: TerminalId,
    host_generation: HostGeneration,
    host_endpoint: &LocalEndpoint,
    bootstrap_endpoint: &LocalEndpoint,
    working_directory: &std::path::Path,
    authentication: &[u8],
) -> (tokio::process::Child, u32, HostReady) {
    let startup = startup(
        terminal_id,
        host_generation,
        host_endpoint,
        bootstrap_endpoint,
        working_directory,
        authentication,
    );
    spawn_host_with(startup).await
}

async fn spawn_host_with(startup: HostStartupConfig) -> (tokio::process::Child, u32, HostReady) {
    spawn_host_with_environment(startup, &[]).await
}

async fn spawn_host_with_environment(
    mut startup: HostStartupConfig,
    environment: &[(&str, &std::path::Path)],
) -> (tokio::process::Child, u32, HostReady) {
    let mut host = Command::new(env!("CARGO_BIN_EXE_vibe-terminal-host"))
        .envs(environment.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn terminal host");
    let host_process_id = host.id().expect("host pid");
    let mut startup_bytes = serde_json::to_vec(&startup).expect("serialize startup");
    startup.authentication.fill(0);
    let mut stdin = host.stdin.take().expect("host stdin");
    stdin
        .write_all(&startup_bytes)
        .await
        .expect("write startup");
    // Dropping the pipe closes the Host's stdin so it can read the startup payload to EOF.
    drop(stdin);
    startup_bytes.fill(0);

    let mut stdout = BufReader::new(host.stdout.take().expect("host stdout"));
    let mut ready_line = String::new();
    timeout(Duration::from_secs(10), stdout.read_line(&mut ready_line))
        .await
        .expect("ready timeout")
        .expect("read ready");
    let ready: HostReady = serde_json::from_str(ready_line.trim_end()).expect("parse ready");
    assert!(ready.shell_first);
    assert_eq!(ready.host_process_id, host_process_id);
    assert_ne!(ready.child_process_id, 0);
    (host, host_process_id, ready)
}

#[tokio::test]
async fn ai_exit_keeps_shell_alive_and_only_shell_exit_ends_terminal() {
    let directory = tempdir().expect("temporary directory");
    let ipc_root = directory.path().join("ipc");
    let transport =
        vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).expect("private transport");
    let host_endpoint = endpoint(&ipc_root, "host.sock");
    let bootstrap_endpoint = endpoint(&ipc_root, "bootstrap.sock");
    let authentication = SecretBytes::new(vec![0x42; 32]).expect("authentication");
    let terminal_id = TerminalId::new();
    let host_generation = HostGeneration::new();

    let (mut host, host_process_id, _ready) = spawn_host(
        terminal_id,
        host_generation,
        &host_endpoint,
        &bootstrap_endpoint,
        directory.path(),
        authentication.expose_secret(),
    )
    .await;

    let process = vibe_platform::process_identity(host_process_id)
        .await
        .expect("host identity");
    let identity = TerminalHostIdentity {
        terminal_id,
        host_generation,
        process,
        endpoint: host_endpoint.clone(),
    };
    let client = HostProcessClient::reconnect(&transport, identity, &authentication, 0)
        .await
        .expect("attach to shell-first host");

    // The tool starts, then exits on its own while the shell stays alive.
    let (_, sequence, ended) = read_until(&client, "AI-START", 0, Duration::from_secs(10)).await;
    assert!(!ended, "tool start must not end the terminal");
    let tool_status = wait_for_status(&client, Duration::from_secs(5), |status| {
        status.foreground == HostForeground::Tool
    })
    .await;
    assert_eq!(tool_status.tool_exit_count, 0);

    let (_, sequence, ended) =
        read_until(&client, "AI-DONE", sequence, Duration::from_secs(10)).await;
    assert!(!ended, "tool exit must not end the terminal");
    let shell_status = wait_for_status(&client, Duration::from_secs(10), |status| {
        status.foreground == HostForeground::Shell && status.tool_exit_count >= 1
    })
    .await;
    assert_eq!(shell_status.tool_exit_count, 1);

    // The same shell accepts ordinary input after the AI tool has exited.
    client
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 0,
            input: HostInputKind::Text {
                text: "echo SHELL-ALIVE".to_owned(),
            },
        })
        .await
        .expect("submit shell text");
    client
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 1,
            input: HostInputKind::Enter,
        })
        .await
        .expect("submit shell enter");
    let (_, _, ended) = read_until(&client, "SHELL-ALIVE", sequence, Duration::from_secs(10)).await;
    assert!(!ended, "interactive shell must not report ended");

    // Only terminating the whole tree ends the terminal, and it must be confirmed.
    let terminated = client.terminate().await.expect("terminate tree");
    assert!(terminated.accepted);
    assert_eq!(
        terminated.outcome,
        vibe_protocol::HostTerminateOutcome::Confirmed
    );
    let exit = timeout(Duration::from_secs(10), host.wait())
        .await
        .expect("host exit timeout")
        .expect("reap host");
    assert!(exit.success());
}

#[tokio::test]
async fn shell_only_host_reaches_shell_without_starting_a_tool() {
    let directory = tempdir().expect("temporary directory");
    let ipc_root = directory.path().join("ipc");
    let transport =
        vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).expect("private transport");
    let host_endpoint = endpoint(&ipc_root, "host.sock");
    let bootstrap_endpoint = endpoint(&ipc_root, "bootstrap.sock");
    let authentication = SecretBytes::new(vec![0x43; 32]).expect("authentication");
    let terminal_id = TerminalId::new();
    let host_generation = HostGeneration::new();
    let startup = HostStartupConfig {
        codex_runtime: None,
        protocol: PROTOCOL_VERSION,
        terminal_id,
        host_generation,
        endpoint: host_endpoint.as_str().to_owned(),
        // A shell-only host must never execute this sentinel tool.
        executable: PathBuf::from("/bin/false"),
        arguments: vec!["--must-not-run".to_owned()],
        working_directory: directory.path().to_path_buf(),
        initial_size: HostResizeRequest {
            rows: 24,
            columns: 80,
            pixel_width: 0,
            pixel_height: 0,
        },
        output_capacity: 256 * 1024,
        shell_first: true,
        shell: Some(PathBuf::from("/bin/zsh")),
        shell_only: true,
        defer_shell_profile: false,
        bootstrap_endpoint: Some(bootstrap_endpoint.as_str().to_owned()),
        authentication: authentication.expose_secret().to_vec(),
    };

    let (mut host, host_process_id, ready) = spawn_host_with(startup).await;
    let process = vibe_platform::process_identity(host_process_id)
        .await
        .expect("host identity");
    let identity = TerminalHostIdentity {
        terminal_id,
        host_generation,
        process,
        endpoint: host_endpoint.clone(),
    };
    let client = HostProcessClient::reconnect(&transport, identity, &authentication, 0)
        .await
        .expect("attach to shell-only host");
    assert_eq!(ready.child_process_id, client.identity().child_process_id);

    let status = wait_for_status(&client, Duration::from_secs(10), |status| {
        status.foreground == HostForeground::Shell
    })
    .await;
    assert_eq!(status.tool_exit_count, 0);

    // `foreground=shell` already proves the shell is interactive; do not depend on prompt text.
    let sequence = 0;
    client
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 0,
            input: HostInputKind::Text {
                text: "echo SHELL-ONLY-ALIVE".to_owned(),
            },
        })
        .await
        .expect("submit text");
    client
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 1,
            input: HostInputKind::Enter,
        })
        .await
        .expect("submit enter");
    let (_, _, ended) = read_until(
        &client,
        "SHELL-ONLY-ALIVE",
        sequence,
        Duration::from_secs(10),
    )
    .await;
    assert!(!ended);

    let terminated = client.terminate().await.expect("terminate tree");
    assert!(terminated.accepted);
    let exit = timeout(Duration::from_secs(10), host.wait())
        .await
        .expect("host exit timeout")
        .expect("reap host");
    assert!(exit.success());
}

#[tokio::test]
async fn shell_first_drops_npm_lifecycle_environment() {
    let directory = tempdir().expect("temporary directory");
    std::fs::write(directory.path().join(".zshrc"), "").expect("isolated zshrc");
    let ipc_root = directory.path().join("ipc");
    let transport =
        vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).expect("private transport");
    let host_endpoint = endpoint(&ipc_root, "host.sock");
    let bootstrap_endpoint = endpoint(&ipc_root, "bootstrap.sock");
    let authentication = SecretBytes::new(vec![0x44; 32]).expect("authentication");
    let terminal_id = TerminalId::new();
    let host_generation = HostGeneration::new();
    let mut startup = startup(
        terminal_id,
        host_generation,
        &host_endpoint,
        &bootstrap_endpoint,
        directory.path(),
        authentication.expose_secret(),
    );
    startup.executable = PathBuf::from("/bin/false");
    startup.arguments = vec!["--must-not-run".to_owned()];
    startup.shell_only = true;

    let environment = [
        ("HOME", directory.path()),
        ("ZDOTDIR", directory.path()),
        (
            "npm_config_prefix",
            std::path::Path::new("/tmp/vibe-npm-prefix"),
        ),
        ("npm_lifecycle_event", std::path::Path::new("dev")),
        ("npm_package_name", std::path::Path::new("vibe-test")),
    ];
    let (mut host, host_process_id, _) = spawn_host_with_environment(startup, &environment).await;
    let process = vibe_platform::process_identity(host_process_id)
        .await
        .expect("host identity");
    let identity = TerminalHostIdentity {
        terminal_id,
        host_generation,
        process,
        endpoint: host_endpoint.clone(),
    };
    let client = HostProcessClient::reconnect(&transport, identity, &authentication, 0)
        .await
        .expect("attach to shell-only host");
    wait_for_status(&client, Duration::from_secs(10), |status| {
        status.foreground == HostForeground::Shell
    })
    .await;

    client
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 0,
            input: HostInputKind::Text {
                text: "printf 'NPM_ENV:%s:%s:%s\\n' \"${npm_config_prefix-unset}\" \"${npm_lifecycle_event-unset}\" \"${npm_package_name-unset}\"".to_owned(),
            },
        })
        .await
        .expect("submit npm environment probe");
    client
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 1,
            input: HostInputKind::Enter,
        })
        .await
        .expect("submit enter");
    let (output, _, _) = read_until(
        &client,
        "NPM_ENV:unset:unset:unset",
        0,
        Duration::from_secs(10),
    )
    .await;
    assert!(!output.contains("/tmp/vibe-npm-prefix"), "{output}");
    assert!(!output.contains("NPM_ENV:dev:"), "{output}");

    let terminated = client.terminate().await.expect("terminate tree");
    assert!(terminated.accepted);
    let exit = timeout(Duration::from_secs(10), host.wait())
        .await
        .expect("host exit timeout")
        .expect("reap host");
    assert!(exit.success());
}

async fn submit(client: &HostProcessClient, sequence: u64, input: HostInputKind) {
    client
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence,
            input,
        })
        .await
        .expect("submit input");
}

#[tokio::test]
async fn backspace_erases_when_the_application_has_no_usable_terminal_type() {
    let directory = tempdir().expect("temporary directory");
    std::fs::write(directory.path().join(".zshrc"), "").expect("isolated zshrc");
    let ipc_root = directory.path().join("ipc");
    let transport =
        vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).expect("private transport");
    let host_endpoint = endpoint(&ipc_root, "host.sock");
    let bootstrap_endpoint = endpoint(&ipc_root, "bootstrap.sock");
    let authentication = SecretBytes::new(vec![0x44; 32]).expect("authentication");
    let terminal_id = TerminalId::new();
    let host_generation = HostGeneration::new();
    let mut startup = startup(
        terminal_id,
        host_generation,
        &host_endpoint,
        &bootstrap_endpoint,
        directory.path(),
        authentication.expose_secret(),
    );
    startup.executable = PathBuf::from("/bin/false");
    startup.arguments = vec!["--must-not-run".to_owned()];
    startup.shell_only = true;

    // Finder starts the application without TERM; zsh treats an empty value the same way.
    let environment = [
        ("HOME", directory.path()),
        ("ZDOTDIR", directory.path()),
        ("TERM", std::path::Path::new("")),
        ("LANG", std::path::Path::new("")),
        ("LC_ALL", std::path::Path::new("")),
        ("LC_CTYPE", std::path::Path::new("")),
    ];
    let (mut host, host_process_id, _) = spawn_host_with_environment(startup, &environment).await;
    let process = vibe_platform::process_identity(host_process_id)
        .await
        .expect("host identity");
    let identity = TerminalHostIdentity {
        terminal_id,
        host_generation,
        process,
        endpoint: host_endpoint.clone(),
    };
    let client = HostProcessClient::reconnect(&transport, identity, &authentication, 0)
        .await
        .expect("attach to shell-only host");
    wait_for_status(&client, Duration::from_secs(10), |status| {
        status.foreground == HostForeground::Shell
    })
    .await;

    for (sequence, input) in [
        HostInputKind::Text {
            text: "printf 'TYPE:%s:%s:%s\\n' \"$TERM\" \"$COLORTERM\" \"$LANG\"".to_owned(),
        },
        HostInputKind::Enter,
    ]
    .into_iter()
    .enumerate()
    {
        submit(&client, sequence as u64, input).await;
    }
    let (_, sequence, _) = read_until(
        &client,
        "TYPE:xterm-256color:truecolor:en_US.UTF-8",
        0,
        Duration::from_secs(10),
    )
    .await;

    submit(
        &client,
        2,
        HostInputKind::Text {
            text: "abcq".to_owned(),
        },
    )
    .await;
    let (_, sequence, _) = read_until(&client, "abcq", sequence, Duration::from_secs(10)).await;
    submit(&client, 3, HostInputKind::Control { byte: 0x7f }).await;
    read_until(&client, "\u{8} \u{8}", sequence, Duration::from_secs(10)).await;

    let terminated = client.terminate().await.expect("terminate tree");
    assert!(terminated.accepted);
    let exit = timeout(Duration::from_secs(10), host.wait())
        .await
        .expect("host exit timeout")
        .expect("reap host");
    assert!(exit.success());
}

#[tokio::test]
async fn deferred_shell_profile_starts_tool_before_slow_rc_and_loads_rc_once_after_exit() {
    for shell in ["/bin/zsh", "/bin/bash"] {
        let directory = tempdir().expect("temporary directory");
        let slow_rc = "sleep 0.6\nexport VIBE_TEST_DEFERRED_RC=loaded\nprintf 'rc\\n' >> \"$HOME/rc-loads\"\n";
        std::fs::write(directory.path().join(".zshrc"), slow_rc).unwrap();
        std::fs::write(directory.path().join(".bash_profile"), slow_rc).unwrap();
        let ipc_root = directory.path().join("ipc");
        let transport = vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).unwrap();
        let host_endpoint = endpoint(&ipc_root, "host.sock");
        let bootstrap = endpoint(&ipc_root, "bootstrap.sock");
        let authentication = SecretBytes::new(vec![0x49; 32]).unwrap();
        let terminal_id = TerminalId::new();
        let host_generation = HostGeneration::new();
        let mut config = startup(
            terminal_id,
            host_generation,
            &host_endpoint,
            &bootstrap,
            directory.path(),
            authentication.expose_secret(),
        );
        config.shell = Some(PathBuf::from(shell));
        config.defer_shell_profile = true;
        config.arguments = vec![
            "-c".to_owned(),
            "printf 'SNAP=%s|ZDOT=%s|NONCE=%s|RC=%s\\n' \"$VIBE_TEST_SNAPSHOT\" \"${ZDOTDIR-unset}\" \"${VIBE_BOOTSTRAP_NONCE-unset}\" \"${VIBE_TEST_DEFERRED_RC-unset}\" > tool-seen; printf 'FAST-TOOL-READY\\n'; sleep 0.2".to_owned(),
        ];
        let env = [
            ("HOME", directory.path()),
            ("ZDOTDIR", directory.path()),
            ("VIBE_TEST_SNAPSHOT", std::path::Path::new("from-cache")),
        ];
        let started = Instant::now();
        let (mut host, host_process_id, _) = spawn_host_with_environment(config, &env).await;
        let identity = TerminalHostIdentity {
            terminal_id,
            host_generation,
            process: vibe_platform::process_identity(host_process_id)
                .await
                .unwrap(),
            endpoint: host_endpoint,
        };
        let client = HostProcessClient::reconnect(&transport, identity, &authentication, 0)
            .await
            .unwrap();
        read_until(&client, "FAST-TOOL-READY", 0, Duration::from_secs(5)).await;
        let tool_elapsed = started.elapsed();
        assert!(
            !directory.path().join("rc-loads").exists(),
            "{shell}: rc must not have finished before fast-start tool (elapsed {tool_elapsed:?})"
        );
        let seen = std::fs::read_to_string(directory.path().join("tool-seen")).unwrap();
        let expected_zdot = directory.path().to_string_lossy();
        assert_eq!(
            seen.trim(),
            format!("SNAP=from-cache|ZDOT={expected_zdot}|NONCE=unset|RC=unset"),
            "{shell}"
        );
        let status = wait_for_status(&client, Duration::from_secs(5), |s| {
            s.foreground == HostForeground::Shell && s.tool_exit_count == 1
        })
        .await;
        assert_eq!(status.tool_exit_count, 1, "{shell}");
        client
            .submit_input(HostInputRequest {
                operation_id: OperationId::new(),
                sequence: 0,
                input: HostInputKind::Text {
                    text: "printf 'POST=%s|NONCE=%s|FN=%s\\n' \"$VIBE_TEST_DEFERRED_RC\" \"${VIBE_BOOTSTRAP_NONCE-unset}\" \"$(type claude 2>/dev/null | head -n1)\"\r".to_owned(),
                },
            })
            .await
            .unwrap();
        let (post, _, _) = read_until(
            &client,
            "POST=loaded|NONCE=unset|",
            0,
            Duration::from_secs(5),
        )
        .await;
        assert!(
            post.contains("function"),
            "{shell}: claude wrapper function missing in {post:?}"
        );
        assert_eq!(
            std::fs::read_to_string(directory.path().join("rc-loads")).unwrap(),
            "rc\n",
            "{shell}: rc must load once after tool exits"
        );
        let terminated = client.terminate().await.unwrap();
        assert_eq!(
            terminated.outcome,
            vibe_protocol::HostTerminateOutcome::Confirmed
        );
        let exit = timeout(Duration::from_secs(10), host.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(exit.success());
    }
}

#[tokio::test]
async fn deferred_shell_profile_ctrl_c_still_loads_rc_and_keeps_interactive_shell() {
    let directory = tempdir().expect("temporary directory");
    std::fs::write(
        directory.path().join(".zshrc"),
        "export VIBE_TEST_INT_RC=loaded\nprintf 'rc\\n' >> \"$HOME/rc-loads\"\n",
    )
    .unwrap();
    let ipc_root = directory.path().join("ipc");
    let transport = vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).unwrap();
    let host_endpoint = endpoint(&ipc_root, "host.sock");
    let bootstrap = endpoint(&ipc_root, "bootstrap.sock");
    let authentication = SecretBytes::new(vec![0x51; 32]).unwrap();
    let terminal_id = TerminalId::new();
    let host_generation = HostGeneration::new();
    let mut config = startup(
        terminal_id,
        host_generation,
        &host_endpoint,
        &bootstrap,
        directory.path(),
        authentication.expose_secret(),
    );
    config.shell = Some(PathBuf::from("/bin/zsh"));
    config.defer_shell_profile = true;
    config.arguments = vec![
        "-c".to_owned(),
        "printf 'DEFERRED-INT-READY\\n'; exec sleep 20".to_owned(),
    ];
    let env = [("HOME", directory.path()), ("ZDOTDIR", directory.path())];
    let (mut host, host_process_id, _) = spawn_host_with_environment(config, &env).await;
    let identity = TerminalHostIdentity {
        terminal_id,
        host_generation,
        process: vibe_platform::process_identity(host_process_id)
            .await
            .unwrap(),
        endpoint: host_endpoint,
    };
    let client = HostProcessClient::reconnect(&transport, identity, &authentication, 0)
        .await
        .unwrap();
    read_until(&client, "DEFERRED-INT-READY", 0, Duration::from_secs(5)).await;
    wait_for_status(&client, Duration::from_secs(5), |s| {
        s.foreground == HostForeground::Tool
    })
    .await;
    client
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 0,
            input: HostInputKind::Text {
                text: "\x03".to_owned(),
            },
        })
        .await
        .unwrap();
    wait_for_status(&client, Duration::from_secs(5), |s| {
        s.foreground == HostForeground::Shell && s.tool_exit_count == 1
    })
    .await;
    client
        .submit_input(HostInputRequest {
            operation_id: OperationId::new(),
            sequence: 1,
            input: HostInputKind::Text {
                text: "printf 'AFTER_INT=%s\\n' \"$VIBE_TEST_INT_RC\"\r".to_owned(),
            },
        })
        .await
        .unwrap();
    read_until(&client, "AFTER_INT=loaded", 0, Duration::from_secs(5)).await;
    assert_eq!(
        std::fs::read_to_string(directory.path().join("rc-loads")).unwrap(),
        "rc\n"
    );
    let terminated = client.terminate().await.unwrap();
    assert_eq!(
        terminated.outcome,
        vibe_protocol::HostTerminateOutcome::Confirmed
    );
    let exit = timeout(Duration::from_secs(10), host.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(exit.success());
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One real PTY lifecycle verifying deferred rc Ctrl+C and restored Ctrl+C.
async fn deferred_shell_profile_ctrl_c_during_slow_rc_still_loads_rc_and_wrappers() {
    for shell in ["/bin/zsh", "/bin/bash"] {
        let directory = tempdir().expect("temporary directory");
        if shell == "/bin/zsh" {
            std::fs::write(
                directory.path().join(".zprofile"),
                "printf 'DEFERRED-RC-STAGE\\n'\nsleep 0.5\nexport VIBE_DEFERRED_PROFILE=done\n",
            )
            .unwrap();
            std::fs::write(
                directory.path().join(".zshrc"),
                "export VIBE_DEFERRED_ZSHRC=done\nprintf 'rc\\n' >> \"$HOME/rc-loads\"\n",
            )
            .unwrap();
        } else {
            std::fs::write(
                directory.path().join(".bash_profile"),
                "printf 'DEFERRED-RC-STAGE\\n'\nsleep 0.5\nexport VIBE_DEFERRED_PROFILE=done\nexport VIBE_DEFERRED_ZSHRC=done\nprintf 'rc\\n' >> \"$HOME/rc-loads\"\n",
            )
            .unwrap();
        }
        let ipc_root = directory.path().join("ipc");
        let transport = vibe_platform::macos::MacOsLocalTransport::new(&ipc_root).unwrap();
        let host_endpoint = endpoint(&ipc_root, "host.sock");
        let bootstrap = endpoint(&ipc_root, "bootstrap.sock");
        let authentication = SecretBytes::new(vec![0x53; 32]).unwrap();
        let terminal_id = TerminalId::new();
        let host_generation = HostGeneration::new();
        let mut config = startup(
            terminal_id,
            host_generation,
            &host_endpoint,
            &bootstrap,
            directory.path(),
            authentication.expose_secret(),
        );
        config.shell = Some(PathBuf::from(shell));
        config.defer_shell_profile = true;
        config.arguments = vec!["-c".to_owned(), "printf 'FAST-TOOL-DONE\\n'".to_owned()];
        let env = [("HOME", directory.path()), ("ZDOTDIR", directory.path())];
        let (mut host, host_process_id, _) = spawn_host_with_environment(config, &env).await;
        let identity = TerminalHostIdentity {
            terminal_id,
            host_generation,
            process: vibe_platform::process_identity(host_process_id)
                .await
                .unwrap(),
            endpoint: host_endpoint,
        };
        let client = HostProcessClient::reconnect(&transport, identity, &authentication, 0)
            .await
            .unwrap();
        let (_, seq, _) = read_until(&client, "DEFERRED-RC-STAGE", 0, Duration::from_secs(5)).await;
        // Inject a stray Ctrl+C right in the middle of deferred .zprofile / .bash_profile loading.
        sleep(Duration::from_millis(120)).await;
        client
            .submit_input(HostInputRequest {
                operation_id: OperationId::new(),
                sequence: 0,
                input: HostInputKind::Text {
                    text: "\x03".to_owned(),
                },
            })
            .await
            .unwrap();
        wait_for_status(&client, Duration::from_secs(5), |s| {
            s.foreground == HostForeground::Shell && s.tool_exit_count == 1
        })
        .await;
        client
            .submit_input(HostInputRequest {
                operation_id: OperationId::new(),
                sequence: 1,
                input: HostInputKind::Text {
                    text: "printf 'POST=%s|%s|%s\\n' \"${VIBE_DEFERRED_PROFILE-missing}\" \"${VIBE_DEFERRED_ZSHRC-missing}\" \"$(type claude 2>/dev/null | head -n1)\"\r".to_owned(),
                },
            })
            .await
            .unwrap();
        let (post, seq, _) =
            read_until(&client, "POST=done|done|", seq, Duration::from_secs(5)).await;
        assert!(
            post.contains("function"),
            "{shell}: claude wrapper missing after deferred Ctrl+C: {post:?}"
        );
        assert_eq!(
            std::fs::read_to_string(directory.path().join("rc-loads")).unwrap(),
            "rc\n",
            "{shell}: rc must finish loading once"
        );
        // Interactive Ctrl+C must be restored once startup finishes.
        client
            .submit_input(HostInputRequest {
                operation_id: OperationId::new(),
                sequence: 2,
                input: HostInputKind::Text {
                    text: "printf 'SLEEP-NOW\\n'; /bin/sleep 20\r".to_owned(),
                },
            })
            .await
            .unwrap();
        let (_, seq, _) = read_until(&client, "SLEEP-NOW", seq, Duration::from_secs(5)).await;
        sleep(Duration::from_millis(100)).await;
        client
            .submit_input(HostInputRequest {
                operation_id: OperationId::new(),
                sequence: 3,
                input: HostInputKind::Text {
                    text: "\x03".to_owned(),
                },
            })
            .await
            .unwrap();
        wait_for_status(&client, Duration::from_secs(5), |s| {
            s.foreground == HostForeground::Shell
        })
        .await;
        client
            .submit_input(HostInputRequest {
                operation_id: OperationId::new(),
                sequence: 4,
                input: HostInputKind::Text {
                    text: "printf 'INTERACTIVE-INT-OK\\n'\r".to_owned(),
                },
            })
            .await
            .unwrap();
        read_until(&client, "INTERACTIVE-INT-OK", seq, Duration::from_secs(5)).await;
        let terminated = client.terminate().await.unwrap();
        assert_eq!(
            terminated.outcome,
            vibe_protocol::HostTerminateOutcome::Confirmed
        );
        let exit = timeout(Duration::from_secs(10), host.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(exit.success());
    }
}
