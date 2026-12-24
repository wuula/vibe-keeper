use super::*;
use vibe_protocol::ToolSessionId;

#[tokio::test]
async fn unstarted_interactions_do_not_hide_missing_corrupt_or_disconnected_sessions() {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("codex-home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    let executable = scripted_codex(directory.path());
    let adapter = CodexAdapter::new(&executable, &home).unwrap();
    let config = config.with_tool_programs(Some((executable, home.clone())), None);
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    for content in [
        None,
        Some("broken\n".to_owned()),
        Some(format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"id":Uuid::nil(),"cwd":directory.path()}})
        )),
    ] {
        let id = if content.as_ref().is_some_and(|text| text.starts_with('{')) {
            Uuid::nil()
        } else {
            Uuid::new_v4()
        };
        if let Some(content) = content {
            std::fs::write(
                home.join("sessions").join(format!("rollout-{id}.jsonl")),
                content,
            )
            .unwrap();
        }
        let session = ToolSessionId::parse(format!(
            "codex:{}:{id}",
            vibe_integrations::session_home_digest(adapter.home())
        ))
        .unwrap();
        let snapshot = server.state.pending_interactions(session).await.unwrap();
        assert!(!snapshot.available);
        assert_eq!(
            snapshot.unavailable_reason,
            Some(vibe_protocol::InteractionUnavailableReason::NativeDisconnected)
        );
        assert!(snapshot.requests.is_empty());
    }
}

#[tokio::test]
async fn unstarted_sessions_never_create_or_execute_default_guards() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    for tool in ["codex", "claude"] {
        let mut summary: ConversationSummary = serde_json::from_value(json!({
            "not_started":true,"session_id":format!("{tool}:012345abcdef:{}",Uuid::new_v4()),
            "tool":tool,"working_directory":config.state_root,"preview":"","status":"idle",
            "actions":{"send":true,"stop":false,"fork":false,"guard":false}
        }))
        .unwrap();
        server
            .state
            .ensure_default_guards(&[summary.clone()])
            .await
            .unwrap();
        assert!(server.state.list_guards().unwrap().guards.is_empty());
        summary.not_started = false;
        summary.actions.guard = true;
        server
            .state
            .ensure_default_guards(&[summary.clone()])
            .await
            .unwrap();
        assert_eq!(server.state.list_guards().unwrap().guards.len(), 1);
        summary.not_started = true;
        summary.actions.guard = false;
        let discovery = ConversationListResult {
            hidden_session_ids: Vec::new(),
            conversations: vec![summary],
            sources: vec![vibe_protocol::ConversationSourceStatus {
                tool: if tool == "codex" {
                    vibe_protocol::ToolKind::Codex
                } else {
                    vibe_protocol::ToolKind::Claude
                },
                source_id: format!("{tool}:012345abcdef"),
                available: true,
                error_code: None,
            }],
        };
        server
            .state
            .reconcile_and_observe_native_guards(&discovery)
            .await;
        assert!(server.state.list_guards().unwrap().guards.is_empty());
        let mut resumed = discovery.conversations;
        resumed[0].not_started = false;
        server.state.ensure_default_guards(&resumed).await.unwrap();
        assert!(server.state.list_guards().unwrap().guards.is_empty());
    }
}

#[test]
fn unstarted_field_is_optional_for_existing_conversation_payloads() {
    let summary: ConversationSummary = serde_json::from_value(json!({
        "session_id":format!("codex:012345abcdef:{}",Uuid::new_v4()),"tool":"codex",
        "working_directory":"/work","preview":"","status":"idle",
        "actions":{"send":true,"stop":true,"fork":true,"guard":true}
    }))
    .unwrap();
    assert!(!summary.not_started);
    assert!(
        serde_json::to_value(summary)
            .unwrap()
            .get("not_started")
            .is_none()
    );
}

#[tokio::test]
async fn verified_empty_codex_arms_without_execution_and_keeps_manual_stop() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let session: ConversationSummary = serde_json::from_value(json!({
        "not_started":true,"session_id":format!("codex:012345abcdef:{}",Uuid::new_v4()),
        "tool":"codex","working_directory":config.state_root,"preview":"","status":"idle",
        "actions":{"send":true,"stop":false,"fork":false,"guard":true}
    }))
    .unwrap();
    let discovery = ConversationListResult {
        hidden_session_ids: Vec::new(),
        conversations: vec![session.clone()],
        sources: vec![vibe_protocol::ConversationSourceStatus {
            tool: vibe_protocol::ToolKind::Codex,
            source_id: "codex:012345abcdef".into(),
            available: true,
            error_code: None,
        }],
    };
    server
        .state
        .ensure_default_guards(&discovery.conversations)
        .await
        .unwrap();
    let armed = server
        .state
        .guard_record(&session.session_id)
        .expect("empty guard intent");
    for _ in 0..3 {
        server
            .state
            .reconcile_and_observe_native_guards(&discovery)
            .await;
        server.state.tick_active_guards(&HashSet::new()).await;
        assert_eq!(
            server.state.guard_record(&session.session_id).unwrap(),
            armed
        );
    }
    let mut recorded = session.clone();
    recorded.not_started = false;
    server
        .state
        .ensure_default_guards(&[recorded.clone()])
        .await
        .unwrap();
    assert_eq!(
        server.state.guard_record(&session.session_id).unwrap(),
        armed
    );
    server
        .state
        .configure_guard(GuardConfigureRequest {
            operation_id: OperationId::new(),
            session_id: session.session_id.clone(),
            enabled: false,
            managed_terminal: None,
            continuation: None,
            retry_delay_ms: 1000,
            max_attempts: 1,
            retry_policy: None,
        })
        .await
        .unwrap();
    server
        .state
        .ensure_default_guards(&[session, recorded])
        .await
        .unwrap();
    assert!(server.state.list_guards().unwrap().guards.is_empty());
}

#[tokio::test]
async fn unstarted_claude_without_verified_native_identity_cannot_send_or_enable_guard() {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("claude-home");
    std::fs::create_dir_all(&home).unwrap();
    let executable = scripted_claude(directory.path());
    let adapter = ClaudeAdapter::new(&executable, &home).unwrap();
    let config = config.with_tool_programs(None, Some((executable, home)));
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let session_id = ToolSessionId::parse(format!(
        "claude:{}:{}",
        vibe_integrations::session_home_digest(adapter.home()),
        Uuid::new_v4()
    ))
    .unwrap();
    let request = ConversationSendRequest {
        operation_id: vibe_protocol::OperationId::new(),
        session_id: session_id.clone(),
        text: "must never send".into(),
    };
    assert_eq!(
        server
            .state
            .send_conversation(request.clone())
            .await
            .unwrap_err()
            .code,
        vibe_protocol::ErrorCode::NotFound
    );
    assert_eq!(
        server
            .state
            .send_conversation(request)
            .await
            .unwrap_err()
            .code,
        vibe_protocol::ErrorCode::NotFound
    );
    let error = server
        .state
        .configure_guard(vibe_protocol::GuardConfigureRequest {
            operation_id: vibe_protocol::OperationId::new(),
            session_id,
            enabled: true,
            managed_terminal: None,
            continuation: None,
            retry_delay_ms: 1000,
            max_attempts: 1,
            retry_policy: None,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, vibe_protocol::ErrorCode::NotFound);
    assert!(server.state.list_guards().unwrap().guards.is_empty());
}

fn blank_writer_lock(path: &std::path::Path) -> std::fs::File {
    #[cfg(unix)]
    {
        std::fs::File::create(path).unwrap()
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .share_mode(7)
            .open(path)
            .unwrap()
    }
}

/// ADR0354: a system-terminal Codex thread verified only as unstarted stays internal until its
/// first message creates a rollout; then the same ID is listed on every client surface.
#[tokio::test]
async fn client_lists_omit_unstarted_system_codex_until_its_first_message() {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("codex-home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::create_dir(home.join("thread-writer-locks")).unwrap();
    let native = Uuid::new_v4();
    let _writer = blank_writer_lock(
        &home
            .join("thread-writer-locks")
            .join(format!("{native}.lock")),
    );
    std::fs::write(
        home.join("test-cli-metadata.json"),
        json!({"live":true,"empty":true}).to_string(),
    )
    .unwrap();
    let executable = scripted_codex(directory.path());
    let adapter = CodexAdapter::new(&executable, &home).unwrap();
    let session = ToolSessionId::parse(format!(
        "codex:{}:{native}",
        vibe_integrations::session_home_digest(adapter.home())
    ))
    .unwrap();
    let config = config.with_tool_programs(Some((executable, home.clone())), None);
    let server = ServiceServer::bind(Arc::new(transport.clone()), &config)
        .await
        .unwrap();
    let state = Arc::clone(&server.state);
    let source = super::access::ServiceRemoteConversationSource {
        state: Arc::downgrade(&state),
    };
    let task = tokio::spawn(server.run());
    let client = ServiceClient::connect(&transport, config.endpoint(), ComponentKind::Desktop)
        .await
        .unwrap();

    // Internal discovery still verifies the blank thread for guard intent and association.
    let internal = state.list_conversations().await.unwrap();
    assert!(
        internal
            .conversations
            .iter()
            .any(|row| row.session_id == session && row.not_started && !row.embedded_terminal)
    );
    let local = client.conversation_list().await.unwrap();
    assert!(
        local
            .conversations
            .iter()
            .all(|row| row.session_id != session)
    );
    let remote = source.list().await.unwrap();
    assert!(
        remote
            .conversations
            .iter()
            .all(|row| row.session_id != session)
    );

    std::fs::write(
        home.join("sessions")
            .join(format!("rollout-{native}.jsonl")),
        format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path()}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"first"}})
        ),
    )
    .unwrap();
    state.discovery_reads.invalidate();
    for listed in [
        client.conversation_list().await.unwrap(),
        source.list().await.unwrap(),
    ] {
        let row = listed
            .conversations
            .iter()
            .find(|row| row.session_id == session)
            .expect("first message lists the same ID");
        assert!(!row.not_started);
        assert_eq!(row.preview, "first");
    }
    client.system_shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}

#[test]
fn client_list_filter_keeps_embedded_codex_claude_and_recorded_rows() {
    let row = |tool: &str, not_started: bool, embedded: bool| -> ConversationSummary {
        serde_json::from_value(json!({
            "not_started":not_started,"embedded_terminal":embedded,
            "session_id":format!("{tool}:012345abcdef:{}",Uuid::new_v4()),
            "tool":tool,"working_directory":"/tmp","preview":"","status":"idle",
            "actions":{"send":true,"stop":false,"fork":false,"guard":true}
        }))
        .unwrap()
    };
    let hidden = row("codex", true, false);
    let kept = vec![
        row("codex", true, true),
        row("codex", false, false),
        row("claude", true, false),
    ];
    let mut result = ConversationListResult {
        hidden_session_ids: Vec::new(),
        conversations: [vec![hidden], kept.clone()].concat(),
        sources: Vec::new(),
    };
    super::conversations::retain_client_listed_conversations(&mut result);
    assert_eq!(result.conversations, kept);
}
