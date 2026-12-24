use super::*;

async fn call(
    state: &ServiceState,
    component: ComponentKind,
    method: &str,
    params: Value,
) -> Result<Value, ApiError> {
    let request = Request::new(method, params).unwrap();
    match super::super::title_hints::dispatch(&request, Some(&client_hello(component)), state).await
    {
        Response::Success(success) => Ok(success.result),
        Response::Failure(failure) => Err(failure.error),
    }
}

#[tokio::test]
async fn desktop_adds_only_the_thread_id_title_item_with_compare_and_swap() {
    let (directory, transport, mut config) = isolated_transport_and_config();
    let root = directory.path().canonicalize().unwrap();
    let home = root.join("codex-home");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("config.toml"), "# keep\nmodel = \"m\"\n").unwrap();
    config.codex = Some(ToolRuntimeConfig {
        executable: root.join("codex"),
        home: home.clone(),
    });
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let state = &server.state;

    let denied = call(
        state,
        ComponentKind::Cli,
        "codex.title_config.status",
        json!({}),
    )
    .await;
    assert_eq!(denied.unwrap_err().code, ErrorCode::Forbidden);
    let status = call(
        state,
        ComponentKind::Desktop,
        "codex.title_config.status",
        json!({}),
    )
    .await;
    let status = status.unwrap();
    assert_eq!(status["state"], "missing");

    let conflicted = call(
        state,
        ComponentKind::Desktop,
        "codex.title_config.enable",
        json!({"expected_revision":"stale"}),
    )
    .await;
    assert_eq!(conflicted.unwrap_err().code, ErrorCode::Conflict);
    assert_eq!(
        std::fs::read_to_string(home.join("config.toml")).unwrap(),
        "# keep\nmodel = \"m\"\n"
    );

    let enabled = call(
        state,
        ComponentKind::Desktop,
        "codex.title_config.enable",
        json!({"expected_revision":status["revision"]}),
    )
    .await;
    assert_eq!(enabled.unwrap()["state"], "configured");
    let text = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(text.starts_with("# keep\nmodel = \"m\"\n"));
    assert!(text.contains(r#"terminal_title = ["thread-id", "activity", "project-name"]"#));
}

#[tokio::test]
async fn title_hints_project_only_listed_generations_and_never_verify_without_a_live_host() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let state = &server.state;
    let summary = |name: &str| vibe_protocol::TerminalSummary {
        terminal_id: vibe_protocol::TerminalId::new(),
        host_generation: vibe_protocol::HostGeneration::new(),
        state: vibe_protocol::TerminalRuntimeState::Running,
        display_name: name.to_owned(),
        working_directory: std::path::PathBuf::from("/workspace"),
        command: "zsh".to_owned(),
        connected: true,
        process_id: Some(42),
        revision: vibe_protocol::Revision::INITIAL,
    };
    let listed = summary("listed");
    let gone = summary("gone");
    let session = vibe_protocol::ToolSessionId::parse(format!(
        "codex:012345abcdef:{}",
        "01a1dab5-a75e-76d3-b833-df6d9aaaaaaa"
    ))
    .unwrap();
    {
        let mut hints = state.title_hints.lock().unwrap();
        hints.insert(
            (listed.terminal_id, listed.host_generation),
            session.clone(),
        );
        hints.insert((gone.terminal_id, gone.host_generation), session.clone());
    }
    let mut terminals = vec![vibe_protocol::WorkspaceTerminal {
        current_model_config: None,
        integration: vibe_protocol::TerminalIntegration::Legacy,
        terminal: listed.clone(),
        tool: None,
        context_session_id: None,
        linked_session_id: None,
        shell_first: true,
        active_session_id: None,
        associated_session_ids: Vec::new(),
        title_session_id: None,
        foreground_tool: None,
    }];
    state.apply_title_hints(&mut terminals);
    assert_eq!(terminals[0].title_session_id.as_ref(), Some(&session));
    // The title hint never becomes an exact current-session association.
    assert!(terminals[0].active_session_id.is_none());
    assert_eq!(state.title_hints.lock().unwrap().len(), 1);
    // Without a live Host whose title still names the session, the hint is not accepted.
    assert!(
        !state
            .title_source_matches(listed.terminal_id, listed.host_generation, &session)
            .await
    );
}
