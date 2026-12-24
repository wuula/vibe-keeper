//! Full product Claude console with a real authenticated Host, packaged CLI and native CLI.
use super::*;
use futures_util::FutureExt;
use vibe_integrations::CLAUDE_ROUTING_VERSION;
use vibe_protocol::{
    HostInputKind, ModelConfigMode, ModelConfigSaveRequest, ModelConfigSelection, OperationId,
    Revision, RoutingCatalog, RoutingCatalogSave, RoutingChoice, RoutingClaudeQuery,
    RoutingClaudeSend, RoutingClaudeTurnState, RoutingRoute, RoutingSourceContract, RoutingTarget,
    RoutingTerminalLaunch, RoutingTerminalQuery, RoutingTerminalSwitch, TerminalEndRequest,
    TerminalInputRequest, TerminalOutputRequest,
};

fn temporary(prefix: &str) -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(target_os = "macos")]
    {
        builder.tempdir_in("/tmp").unwrap()
    }
    #[cfg(target_os = "windows")]
    {
        builder.tempdir().unwrap()
    }
}

async fn service(work: &Path) -> crate::ServiceServer {
    #[cfg(target_os = "macos")]
    let (transport, endpoint) = {
        let ipc = work.join("state/ipc");
        (
            vibe_platform::macos::MacOsLocalTransport::new(&ipc).unwrap(),
            crate::LocalEndpoint::parse(ipc.join("service.sock").to_string_lossy()).unwrap(),
        )
    };
    #[cfg(target_os = "windows")]
    let (transport, endpoint) = (
        vibe_platform::windows::WindowsLocalTransport::for_current_user().unwrap(),
        crate::LocalEndpoint::parse(format!(r"\\.\pipe\vk-console-{}", uuid::Uuid::new_v4()))
            .unwrap(),
    );
    let mut config = crate::ServiceConfig::isolated(work.join("state"), endpoint);
    let home = work.join("unused-default");
    std::fs::create_dir(&home).unwrap();
    config.claude = Some(crate::ToolRuntimeConfig {
        executable: executable("VK_ROUTING_CLAUDE"),
        home,
    });
    config.terminal_working_directory = work.to_owned();
    config.terminal_host_executable = work.join(crate::versioned_terminal_host_filename());
    std::fs::copy(
        executable("VK_ROUTING_HOST"),
        &config.terminal_host_executable,
    )
    .unwrap();
    std::fs::copy(
        executable("VK_ROUTING_CLI"),
        work.join(vibe_platform::bundled_hook_name()),
    )
    .unwrap();
    let platform = Arc::new(vibe_platform::testing::FakePlatform::new());
    crate::ServiceServer::bind_with_platforms(Arc::new(transport), &config, platform.clone())
        .await
        .unwrap()
}
async fn policy(state: &crate::ServiceState, models: &[&Fake]) -> RoutingCatalog {
    let mut routes = vec![];
    for (index, model) in models.iter().enumerate() {
        let saved = state
            .save_model_config(ModelConfigSaveRequest {
                config_id: uuid::Uuid::new_v4(),
                expected_revision: None,
                name: format!("Synthetic console {index}"),
                mode: ModelConfigMode::Simple,
                content: ModelConfigPreviewRequest {
                    tool: ToolKind::Claude,
                    config: String::new(),
                    simple: Some(SimpleModelConfig {
                        url: format!("http://{}", model.address),
                        api_key: format!("fake-upstream-key-{}", index + 1),
                        model: format!("synthetic-console-{index}"),
                    }),
                },
            })
            .await
            .unwrap();
        routes.push(RoutingRoute {
            id: uuid::Uuid::from_u128((index + 1) as u128),
            name: format!("Synthetic {index}"),
            tool: ToolKind::Claude,
            config: ModelConfigSelection {
                config_id: saved.summary.config_id,
                revision: saved.summary.revision,
            },
            model: saved.summary.model.unwrap(),
            contract: RoutingSourceContract {
                user_declared: true,
                function_tools: true,
                context_window: 64000,
                output_truncation_bytes: 10000,
            },
        });
    }
    state
        .save_routing_catalog(RoutingCatalogSave {
            expected_revision: Revision::INITIAL,
            catalog: RoutingCatalog {
                routes,
                claude_instructions: "Synthetic shared console instructions.".into(),
                ..RoutingCatalog::default()
            },
        })
        .await
        .unwrap()
}
fn launch(work: &Path, policy: &RoutingCatalog) -> RoutingTerminalLaunch {
    RoutingTerminalLaunch {
        tool: ToolKind::Claude,
        operation_id: OperationId::new(),
        directory: work.to_owned(),
        catalog_revision: policy.revision,
        trust_directory: true,
        choice: RoutingChoice {
            target: RoutingTarget::Route {
                id: policy.routes[0].id,
            },
            function: None,
        },
    }
}
async fn input(state: &crate::ServiceState, query: &RoutingTerminalQuery, text: &str) {
    for input in [
        HostInputKind::Text { text: text.into() },
        HostInputKind::Enter,
    ] {
        state
            .terminal_input(TerminalInputRequest {
                terminal_id: query.terminal_id,
                host_generation: query.host_generation,
                operation_id: OperationId::new(),
                input,
            })
            .await
            .unwrap();
    }
}
async fn output(
    state: &crate::ServiceState,
    query: &RoutingTerminalQuery,
    sequence: &mut u64,
    screen: &mut String,
) {
    let result = state
        .terminal_output(TerminalOutputRequest {
            terminal_id: query.terminal_id,
            host_generation: query.host_generation,
            from_sequence: *sequence,
            max_bytes: 64 * 1024,
            timeout_ms: 100,
        })
        .await
        .unwrap();
    *sequence = result.output.to_sequence;
    screen.push_str(&result.output.text);
}
async fn wait_result(
    state: &crate::ServiceState,
    query: &RoutingClaudeQuery,
) -> vibe_protocol::RoutingClaudeTurn {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let result = state.query_routing_claude(query.clone()).await.unwrap();
            if result.state != RoutingClaudeTurnState::Pending {
                return result;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
async fn close(state: &crate::ServiceState, query: &RoutingTerminalQuery) {
    let _ = state
        .end_terminal(TerminalEndRequest {
            operation_id: OperationId::new(),
            terminal_id: query.terminal_id,
            host_generation: query.host_generation,
        })
        .await;
    state.managed_routing.lock().await.shutdown().await;
}

async fn resource_sample(
    state: &crate::ServiceState,
    query: &RoutingTerminalQuery,
) -> serde_json::Value {
    let (host, child) = {
        let database = state.database.lock().unwrap();
        let host = vibe_storage::TerminalRepository::new(&database)
            .get(query.terminal_id)
            .unwrap();
        let workspace = vibe_storage::WorkspaceRepository::new(&database)
            .get(query.terminal_id)
            .unwrap()
            .unwrap();
        (
            host.process_id.unwrap(),
            workspace.child_process_id.unwrap(),
        )
    };
    // These PIDs came from this test's authenticated Host startup, never from a title or process-name guess.
    let host_identity = vibe_platform::process_identity(host).await.unwrap();
    let child_identity = vibe_platform::process_identity(child).await.unwrap();
    let result = tokio::process::Command::new("/bin/ps")
        .args([
            "-o",
            "pid=,rss=,time=",
            "-p",
            &format!("{host},{child},{}", std::process::id()),
        ])
        .output()
        .await
        .unwrap();
    assert!(result.status.success());
    let samples: Vec<_> = String::from_utf8(result.stdout).unwrap().lines().map(|line| {
        let cells: Vec<_> = line.split_whitespace().collect();
        let pid: u32 = cells[0].parse().unwrap();
        json!({"role":if pid == host {"host"} else if pid == child {"console"} else {"service_test_process"},"rss_kib":cells[1].parse::<u64>().unwrap(),"cpu_time":cells[2]})
    }).collect();
    assert_eq!(
        vibe_platform::process_identity(host).await.unwrap(),
        host_identity
    );
    assert_eq!(
        vibe_platform::process_identity(child).await.unwrap(),
        child_identity
    );
    json!(samples)
}

#[tokio::test]
#[ignore = "requires VK_ROUTING_CLAUDE, VK_ROUTING_HOST and VK_ROUTING_CLI; native terminal console, fake models only"]
#[allow(clippy::too_many_lines)]
async fn installed_claude_product_console_retains_session_and_history_across_source_switch() {
    let primary = Fake::new(Mode::Native { tool_once: false }).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let root = temporary("vk-cc-");
    let work = root.path().canonicalize().unwrap();
    let server = service(&work).await;
    let state = server.state.clone();
    let policy = policy(&state, &[&primary, &backup]).await;
    let stop = server.shutdown_tx.clone();
    let serve = tokio::spawn(server.run());
    let request = launch(&work, &policy);
    let replay = request.clone();
    let started = std::time::Instant::now();
    let result = state.launch_routing_terminal(request).await.unwrap();
    let launch_ms = started.elapsed().as_secs_f64() * 1000.0;
    let terminal = result.terminal.unwrap().terminal;
    let query = RoutingTerminalQuery {
        terminal_id: terminal.terminal_id,
        host_generation: terminal.host_generation,
    };
    let experiment = async {
        assert_eq!(
            state
                .launch_routing_terminal(replay)
                .await
                .unwrap()
                .terminal
                .unwrap()
                .terminal
                .terminal_id,
            query.terminal_id
        );
        let mut sequence = 0;
        let mut screen = String::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !screen.contains("You >") {
                output(&state, &query, &mut sequence, &mut screen).await;
            }
        })
        .await
        .unwrap();
        assert!(screen.contains("interactive permission prompts are unavailable"));
        let ready_ms = started.elapsed().as_secs_f64() * 1000.0;
        let first_started = std::time::Instant::now();
        input(&state, &query, "synthetic-console-first").await;
        tokio::time::timeout(Duration::from_secs(15), async {
            while screen.matches("Claude >").count() < 1 {
                output(&state, &query, &mut sequence, &mut screen).await;
            }
        })
        .await
        .unwrap();
        let first_ms = first_started.elapsed().as_secs_f64() * 1000.0;
        let first = state
            .routing_terminal_status(query.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.last_writer.unwrap().route_id, policy.routes[0].id);
        let measuring =
            cfg!(target_os = "macos") && std::env::var_os("VK_ROUTING_MEASURE_CONSOLE").is_some();
        let mut switch_timings = vec![];
        let count = if measuring { 31 } else { 1 };
        for index in 0..count {
            let switch_started = std::time::Instant::now();
            let switched = state
                .switch_routing_terminal(RoutingTerminalSwitch {
                    operation_id: OperationId::new(),
                    terminal: query.clone(),
                    expected_policy_generation: index,
                    choice: RoutingChoice {
                        target: RoutingTarget::Route {
                            id: policy.routes[((index + 1) % 2) as usize].id,
                        },
                        function: None,
                    },
                })
                .await
                .unwrap();
            switch_timings.push(switch_started.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(switched.policy_generation, index + 1);
            assert_eq!(switched.tool, ToolKind::Claude);
        }
        let sample = if measuring {
            resource_sample(&state, &query).await
        } else {
            json!(null)
        };
        let second_started = std::time::Instant::now();
        input(&state, &query, "synthetic-console-second").await;
        tokio::time::timeout(Duration::from_secs(15), async {
            while screen.matches("Claude >").count() < 2 {
                output(&state, &query, &mut sequence, &mut screen).await;
            }
        })
        .await
        .unwrap();
        let second_ms = second_started.elapsed().as_secs_f64() * 1000.0;
        let second = state
            .routing_terminal_status(query.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.thread_id, first.thread_id);
        assert_eq!(second.last_writer.unwrap().route_id, policy.routes[1].id);
        assert!(
            backup.state.seen.lock().unwrap()[0].body["messages"]
                .to_string()
                .contains("synthetic-console-first")
        );
        assert_eq!(primary.count(), 1);
        assert_eq!(backup.count(), 1);
        if measuring {
            switch_timings.sort_by(f64::total_cmp);
            let idle_before = resource_sample(&state, &query).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let idle_after = resource_sample(&state, &query).await;
            println!(
                "CONSOLE_METRICS {}",
                json!({"build":"debug", "native_version":CLAUDE_ROUTING_VERSION, "launch_ms":launch_ms, "console_ready_ms":ready_ms, "first_display_ms":first_ms, "resume_display_ms":second_ms,
                "switch_timings":switch_timings.len(), "switch_p50_ms":switch_timings[switch_timings.len()/2], "switch_p95_ms":switch_timings[(switch_timings.len()*95/100).min(switch_timings.len()-1)], "switch_max_ms":switch_timings.last(), "after_first_turn":sample,"idle_before":idle_before,"idle_after":idle_after})
            );
        }
    };
    let result = std::panic::AssertUnwindSafe(experiment)
        .catch_unwind()
        .await;
    close(&state, &query).await;
    stop.send_replace(true);
    serve.await.unwrap().unwrap();
    primary.close().await;
    backup.close().await;
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[tokio::test]
#[ignore = "requires VK_ROUTING_CLAUDE, VK_ROUTING_HOST and VK_ROUTING_CLI; operation and cancellation barriers, fake models only"]
#[allow(clippy::too_many_lines)]
async fn installed_claude_product_turn_operations_never_replay_input_or_persist_result_text() {
    let release = Arc::new(Notify::new());
    let primary = Fake::new(Mode::NativeBlocked(release.clone())).await;
    let root = temporary("vk-co-");
    let work = root.path().canonicalize().unwrap();
    let server = service(&work).await;
    let state = &server.state;
    let policy = policy(state, &[&primary]).await;
    let result = state
        .launch_routing_terminal(launch(&work, &policy))
        .await
        .unwrap();
    let terminal = result.terminal.unwrap().terminal;
    let query = RoutingTerminalQuery {
        terminal_id: terminal.terminal_id,
        host_generation: terminal.host_generation,
    };
    let experiment = async {
        let send = RoutingClaudeSend {
            operation_id: OperationId::new(),
            terminal: query.clone(),
            expected_policy_generation: 0,
            prompt: "synthetic-sensitive-input".into(),
        };
        assert_eq!(
            state.send_routing_claude(send.clone()).await.unwrap().state,
            RoutingClaudeTurnState::Pending
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while primary.count() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            state.send_routing_claude(send.clone()).await.unwrap().state,
            RoutingClaudeTurnState::Pending
        );
        assert_eq!(primary.count(), 1);
        let mut busy = send.clone();
        busy.operation_id = OperationId::new();
        assert_eq!(
            state.send_routing_claude(busy).await.unwrap_err().code,
            vibe_protocol::ErrorCode::Conflict
        );
        let change = RoutingTerminalSwitch {
            operation_id: OperationId::new(),
            terminal: query.clone(),
            expected_policy_generation: 0,
            choice: launch(&work, &policy).choice,
        };
        assert_eq!(
            state
                .switch_routing_terminal(change)
                .await
                .unwrap_err()
                .code,
            vibe_protocol::ErrorCode::Conflict
        );
        let mut mismatch = send.clone();
        mismatch.prompt = "changed input".into();
        assert!(state.send_routing_claude(mismatch).await.is_err());
        let poll = RoutingClaudeQuery {
            wait_ms: 0,
            operation_id: send.operation_id,
            terminal: query.clone(),
        };
        let mut wrong = poll.clone();
        wrong.terminal.host_generation = vibe_protocol::HostGeneration::new();
        assert!(state.query_routing_claude(wrong).await.is_err());
        let mut long_poll = poll.clone();
        long_poll.wait_ms = 25_000;
        let waiting = state.query_routing_claude(long_poll.clone());
        tokio::pin!(waiting);
        tokio::select! { result = &mut waiting => panic!("unreleased result: {result:?}"), () = tokio::time::sleep(Duration::from_millis(10)) => {} }
        assert_eq!(
            state
                .query_routing_claude(long_poll)
                .await
                .unwrap_err()
                .code,
            vibe_protocol::ErrorCode::Conflict
        );
        release.notify_one();
        let done = tokio::time::timeout(Duration::from_secs(15), waiting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.state, RoutingClaudeTurnState::Completed);
        assert!(done.text.is_some());
        assert_eq!(
            state.send_routing_claude(send.clone()).await.unwrap().state,
            RoutingClaudeTurnState::Completed
        );
        assert_eq!(primary.count(), 1);
        {
            let database = state.database.lock().unwrap();
            let receipt = vibe_storage::ReceiptRepository::new(&database)
                .get(send.operation_id)
                .unwrap();
            let encoded = serde_json::to_string(&receipt.result).unwrap();
            assert!(
                !encoded.contains("native-reply") && !encoded.contains("synthetic-sensitive-input")
            );
            assert_eq!(receipt.result, Some(json!("completed")));
        }
        let next = RoutingClaudeSend {
            operation_id: OperationId::new(),
            prompt: "synthetic-cancelled-input".into(),
            ..send
        };
        state.send_routing_claude(next.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while primary.count() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let expired = state.query_routing_claude(poll).await.unwrap();
        assert_eq!(expired.state, RoutingClaudeTurnState::ResultExpired);
        assert!(expired.text.is_none());
        // Stop under the management lock must not deadlock with result publication.
        state.managed_routing_stop.send_replace(true);
        let unknown = wait_result(
            state,
            &RoutingClaudeQuery {
                wait_ms: 0,
                operation_id: next.operation_id,
                terminal: query.clone(),
            },
        )
        .await;
        assert_eq!(unknown.state, RoutingClaudeTurnState::OutcomeUnknown);
        assert_eq!(
            state.send_routing_claude(next).await.unwrap().state,
            RoutingClaudeTurnState::OutcomeUnknown
        );
        assert_eq!(primary.count(), 2);
    };
    let result = std::panic::AssertUnwindSafe(experiment)
        .catch_unwind()
        .await;
    close(state, &query).await;
    release.notify_one();
    primary.close().await;
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[tokio::test]
#[ignore = "requires VK_ROUTING_CLAUDE, VK_ROUTING_HOST and VK_ROUTING_CLI; precise Host close during a native turn"]
async fn installed_claude_console_close_during_active_turn_reaps_owner_without_deadlock_or_replay()
{
    let release = Arc::new(Notify::new());
    let primary = Fake::new(Mode::NativeBlocked(release.clone())).await;
    let root = temporary("vk-cx-");
    let work = root.path().canonicalize().unwrap();
    let server = service(&work).await;
    let state = &server.state;
    let policy = policy(state, &[&primary]).await;
    let result = state
        .launch_routing_terminal(launch(&work, &policy))
        .await
        .unwrap();
    let terminal = result.terminal.unwrap().terminal;
    let query = RoutingTerminalQuery {
        terminal_id: terminal.terminal_id,
        host_generation: terminal.host_generation,
    };
    let operation = OperationId::new();
    let experiment = async {
        let request = RoutingClaudeSend {
            operation_id: operation,
            terminal: query.clone(),
            expected_policy_generation: 0,
            prompt: "synthetic-close-while-running".into(),
        };
        state.send_routing_claude(request.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while primary.count() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::timeout(
            Duration::from_secs(6),
            state.end_terminal(TerminalEndRequest {
                operation_id: OperationId::new(),
                terminal_id: query.terminal_id,
                host_generation: query.host_generation,
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(state.send_routing_claude(request).await.is_err());
        assert_eq!(state.managed_routing.lock().await.session_count(), 0);
        assert_eq!(primary.count(), 1);
        let database = state.database.lock().unwrap();
        assert_eq!(
            vibe_storage::ReceiptRepository::new(&database)
                .get(operation)
                .unwrap()
                .state,
            vibe_storage::ReceiptState::OutcomeUnknown
        );
    };
    let result = std::panic::AssertUnwindSafe(experiment)
        .catch_unwind()
        .await;
    close(state, &query).await;
    release.notify_one();
    primary.close().await;
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}
