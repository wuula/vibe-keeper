//! Native Hook identities use only this test process and an owned child.
use super::*;
use vibe_protocol::{
    InteractionAnswer, InteractionOutcome, InteractionRespondRequest, OperationId, ToolSessionId,
};
use vibe_storage::{CredentialDigest, DeviceRepository, NewPairedDevice};

struct Fixture {
    _directory: tempfile::TempDir,
    hook: tokio::process::Child,
    server: ServiceServer,
    event: ClaudeHookEvent,
    session: ToolSessionId,
    device: Uuid,
}

async fn fixture() -> Fixture {
    let (directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let hook = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let event = ClaudeHookEvent {
        event: ClaudeHookEventName::PreToolUse,
        event_id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        claude_process: vibe_platform::process_identity(std::process::id())
            .await
            .unwrap(),
        hook_process: vibe_platform::process_identity(hook.id().unwrap())
            .await
            .unwrap(),
        home: directory.path().to_path_buf(),
        working_directory: directory.path().to_path_buf(),
        automatic_message_id: None,
    };
    let session = format!(
        "claude:{}:{}",
        vibe_integrations::session_home_digest(&event.home),
        event.session_id
    )
    .parse()
    .unwrap();
    let device = pair(&server.state);
    server
        .state
        .note_interaction_view(&session, device)
        .await
        .unwrap();
    Fixture {
        _directory: directory,
        hook,
        server,
        event,
        session,
        device,
    }
}

fn pair(state: &ServiceState) -> Uuid {
    let id = Uuid::new_v4();
    let mut digest = [0u8; 32];
    digest[..16].copy_from_slice(id.as_bytes());
    DeviceRepository::new(&state.database.lock().unwrap())
        .pair(&NewPairedDevice {
            device_id: id,
            display_name: "probe".into(),
            credential_digest: CredentialDigest::new(digest),
            paired_at_ms: 1,
            expires_at_ms: None,
        })
        .unwrap();
    id
}

impl Fixture {
    async fn observe(&mut self, name: ClaudeHookEventName, call: &str) {
        self.observe_tool(name, call, "AskUserQuestion").await;
    }
    async fn observe_tool(&mut self, name: ClaudeHookEventName, call: &str, tool: &str) {
        self.event.event = name;
        self.event.event_id = Uuid::new_v4();
        let input = if tool == "AskUserQuestion" {
            json!({"questions":[{"question":"Private question?", "options":[{"label":"Yes"},{"label":"No"}],"multiSelect":false}]})
        } else {
            json!({"command":"printf approval-probe"})
        };
        let payload = serde_json::from_value(json!({"tool_name":tool, "tool_use_id":call,
            "tool_input":input}))
        .unwrap();
        self.server
            .state
            .observe_interaction(&self.event, Some(payload))
            .await
            .unwrap();
    }
    async fn pending(&self) -> vibe_protocol::InteractionSnapshot {
        self.server
            .state
            .pending_interactions(self.session.clone())
            .await
            .unwrap()
    }
    async fn waiting(&mut self) -> InteractionRespondRequest {
        self.server
            .state
            .note_interaction_view(&self.session, self.device)
            .await
            .unwrap();
        self.observe(ClaudeHookEventName::PreToolUse, "call-1")
            .await;
        self.observe(ClaudeHookEventName::PermissionRequest, "call-1")
            .await;
        let request = self.pending().await.requests.remove(0);
        InteractionRespondRequest {
            operation_id: OperationId::new(),
            request_id: request.id,
            expected_revision: request.revision,
            decision_id: None,
            answers: vec![InteractionAnswer {
                question_id: "0".into(),
                option_ids: vec!["0".into()],
                text: None,
            }],
        }
    }
    async fn poll(&self) -> Value {
        let poll = serde_json::from_value(
            json!({"request_id":self.event.event_id,"hook_process":self.event.hook_process}),
        )
        .unwrap();
        self.server.state.poll_interaction(poll).await.unwrap()
    }
}

#[tokio::test]
async fn native_answer_has_one_owner_one_claim_and_exact_completion() {
    let mut f = fixture().await;
    let answer = f.waiting().await;
    let state = &f.server.state;
    let first = state
        .respond_interaction(f.session.clone(), f.device, answer.clone())
        .await
        .unwrap();
    assert_eq!(first.state, InteractionOutcome::Submitted);
    assert_eq!(
        state
            .respond_interaction(f.session.clone(), f.device, answer.clone())
            .await
            .unwrap(),
        first
    );
    assert!(
        state
            .respond_interaction(f.session.clone(), pair(state), answer.clone())
            .await
            .is_err()
    );
    let mut competing = answer.clone();
    competing.operation_id = OperationId::new();
    assert_eq!(
        state
            .respond_interaction(f.session.clone(), f.device, competing)
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    let claimed = f.poll().await;
    assert_eq!(claimed["state"], "answer");
    assert_eq!(
        claimed["response"]["hookSpecificOutput"]["decision"]["updatedInput"]["answers"]["Private question?"],
        "Yes"
    );
    assert_eq!(f.poll().await["state"], "withdrawn");
    let receipt = ReceiptRepository::new(&state.database.lock().unwrap())
        .get(answer.operation_id)
        .unwrap();
    let stored = serde_json::to_string(&receipt.result).unwrap();
    assert!(!stored.contains("Private question") && !stored.contains("Yes"));
    f.observe(ClaudeHookEventName::PostToolUse, "another-call")
        .await;
    assert_eq!(f.pending().await.requests.len(), 1);
    f.observe(ClaudeHookEventName::PostToolUse, "call-1").await;
    assert!(f.pending().await.requests.is_empty());
}

#[tokio::test]
async fn revocation_before_hook_claim_discards_the_queued_answer() {
    let mut f = fixture().await;
    let answer = f.waiting().await;
    f.server
        .state
        .respond_interaction(f.session.clone(), f.device, answer.clone())
        .await
        .unwrap();
    DeviceRepository::new(&f.server.state.database.lock().unwrap())
        .revoke(f.device, vibe_protocol::Revision::INITIAL, 2)
        .unwrap();
    assert_eq!(f.poll().await["state"], "withdrawn");
    assert_eq!(
        f.server
            .state
            .respond_interaction(f.session.clone(), f.device, answer)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthorized
    );
}

#[tokio::test]
async fn dead_hook_wrong_revision_and_desktop_resolution_never_dispatch() {
    let mut f = fixture().await;
    let mut answer = f.waiting().await;
    answer.expected_revision += 1;
    assert_eq!(
        f.server
            .state
            .respond_interaction(f.session.clone(), f.device, answer.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    let forged = serde_json::from_value(
        json!({"request_id":answer.request_id,"hook_process":f.event.claude_process}),
    )
    .unwrap();
    assert_eq!(
        f.server
            .state
            .poll_interaction(forged)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    f.observe(ClaudeHookEventName::PostToolUseFailure, "call-1")
        .await;
    assert!(f.pending().await.requests.is_empty());
    answer = f.waiting().await;
    f.hook.kill().await.unwrap();
    f.hook.wait().await.unwrap();
    assert!(f.pending().await.requests.is_empty());
    assert_eq!(
        f.server
            .state
            .respond_interaction(f.session.clone(), f.device, answer)
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
}

#[tokio::test]
async fn missing_or_ambiguous_native_call_identity_cannot_create_a_prompt() {
    let mut f = fixture().await;
    f.observe(ClaudeHookEventName::PermissionRequest, "call-1")
        .await;
    assert!(f.pending().await.requests.is_empty());
    f.observe(ClaudeHookEventName::PreToolUse, "call-1").await;
    f.observe(ClaudeHookEventName::PreToolUse, "call-2").await;
    f.observe(ClaudeHookEventName::PermissionRequest, "call-1")
        .await;
    assert!(f.pending().await.requests.is_empty());
}

fn recovery_payload() -> super::super::interactions::ClaudeInteractionEvent {
    serde_json::from_value(json!({"tool_name":"AskUserQuestion", "tool_use_id":"call-1",
        "tool_input":{"questions":[{"question":"Private question?", "options":[{"label":"Yes"},{"label":"No"}],"multiSelect":false}]}})).unwrap()
}

#[tokio::test]
async fn unanswered_hook_recovers_with_a_new_mobile_id_and_only_original_payload() {
    let mut f = fixture().await;
    let old_answer = f.waiting().await;
    *f.server.state.interactions.lock().await =
        super::super::interactions::InteractionRuntime::default();
    let mut forged_event = f.event.clone();
    forged_event.hook_process = f.event.claude_process;
    assert!(
        f.server
            .state
            .restore_interaction(&forged_event, Some(recovery_payload()))
            .await
            .is_err()
    );
    f.server
        .state
        .restore_interaction(&f.event, Some(recovery_payload()))
        .await
        .unwrap();
    let fresh = f.pending().await.requests.remove(0);
    assert_ne!(fresh.id, old_answer.request_id);
    assert_eq!(
        f.server
            .state
            .respond_interaction(f.session.clone(), f.device, old_answer.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    let mut answer = old_answer;
    answer.operation_id = OperationId::new();
    answer.request_id = fresh.id;
    f.server
        .state
        .respond_interaction(f.session.clone(), f.device, answer)
        .await
        .unwrap();
    assert_eq!(f.poll().await["state"], "answer");
    assert_eq!(f.poll().await["state"], "withdrawn");
}

#[tokio::test]
async fn submitted_or_withdrawn_hook_never_recovers_after_runtime_loss() {
    let mut f = fixture().await;
    let answer = f.waiting().await;
    let event = f.event.clone();
    f.server
        .state
        .respond_interaction(f.session.clone(), f.device, answer)
        .await
        .unwrap();
    *f.server.state.interactions.lock().await =
        super::super::interactions::InteractionRuntime::default();
    assert!(
        f.server
            .state
            .restore_interaction(&event, Some(recovery_payload()))
            .await
            .is_err()
    );
    let _ = f.waiting().await;
    let event = f.event.clone();
    *f.server.state.interactions.lock().await =
        super::super::interactions::InteractionRuntime::default();
    f.observe(ClaudeHookEventName::PostToolUse, "call-1").await;
    assert!(
        f.server
            .state
            .restore_interaction(&event, Some(recovery_payload()))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn approvals_without_a_live_authorized_viewer_defer_to_native() {
    let mut f = fixture().await;
    f.server.state.interactions.lock().await.viewers.clear();
    for call in ["no-viewer", "expired", "revoked"] {
        if call != "no-viewer" {
            f.server
                .state
                .note_interaction_view(&f.session, f.device)
                .await
                .unwrap();
            if call == "expired" {
                for at in f
                    .server
                    .state
                    .interactions
                    .lock()
                    .await
                    .viewers
                    .values_mut()
                {
                    *at = std::time::Instant::now()
                        .checked_sub(std::time::Duration::from_secs(16))
                        .unwrap();
                }
            } else {
                DeviceRepository::new(&f.server.state.database.lock().unwrap())
                    .revoke(f.device, vibe_protocol::Revision::INITIAL, 2)
                    .unwrap();
            }
        }
        f.observe_tool(ClaudeHookEventName::PreToolUse, call, "Bash")
            .await;
        f.observe_tool(ClaudeHookEventName::PermissionRequest, call, "Bash")
            .await;
        assert_eq!(f.poll().await["state"], "withdrawn");
        assert!(f.pending().await.requests.is_empty());
    }
}

#[tokio::test]
async fn viewer_for_another_session_does_not_wait_and_existing_pending_survives_disconnect() {
    let mut f = fixture().await;
    f.server.state.interactions.lock().await.viewers.clear();
    let other = format!("claude:000000000000:{}", Uuid::new_v4())
        .parse()
        .unwrap();
    f.server
        .state
        .note_interaction_view(&other, f.device)
        .await
        .unwrap();
    f.observe_tool(ClaudeHookEventName::PreToolUse, "other-viewer", "Bash")
        .await;
    f.observe_tool(
        ClaudeHookEventName::PermissionRequest,
        "other-viewer",
        "Bash",
    )
    .await;
    assert_eq!(f.poll().await["state"], "withdrawn");
    f.observe(ClaudeHookEventName::PostToolUse, "other-viewer")
        .await;
    let answer = f.waiting().await;
    f.server.state.interactions.lock().await.viewers.clear();
    assert_eq!(f.poll().await["state"], "waiting");
    f.server
        .state
        .respond_interaction(f.session.clone(), f.device, answer)
        .await
        .unwrap();
    assert_eq!(f.poll().await["state"], "answer");
}

#[tokio::test]
async fn unanswered_question_accepts_a_later_viewer_but_not_a_revoked_device() {
    let mut f = fixture().await;
    f.server.state.interactions.lock().await.viewers.clear();
    f.observe(ClaudeHookEventName::PreToolUse, "late-question")
        .await;
    f.observe(ClaudeHookEventName::PermissionRequest, "late-question")
        .await;
    assert_eq!(f.poll().await["state"], "waiting");
    // A revoked old viewer cannot submit; a separately paired phone may open later.
    DeviceRepository::new(&f.server.state.database.lock().unwrap())
        .revoke(f.device, vibe_protocol::Revision::INITIAL, 2)
        .unwrap();
    let device = pair(&f.server.state);
    f.server
        .state
        .note_interaction_view(&f.session, device)
        .await
        .unwrap();
    let question = f.pending().await.requests.remove(0);
    let answer = InteractionRespondRequest {
        operation_id: OperationId::new(),
        request_id: question.id,
        expected_revision: question.revision,
        decision_id: None,
        answers: vec![InteractionAnswer {
            question_id: "0".into(),
            option_ids: vec!["1".into()],
            text: None,
        }],
    };
    assert_eq!(
        f.server
            .state
            .respond_interaction(f.session.clone(), f.device, answer.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthorized
    );
    f.server
        .state
        .respond_interaction(f.session.clone(), device, answer)
        .await
        .unwrap();
    assert_eq!(
        f.poll().await["response"]["hookSpecificOutput"]["decision"]["updatedInput"]["answers"]["Private question?"],
        "No"
    );
    assert_eq!(f.poll().await["state"], "withdrawn");
}

#[tokio::test]
async fn desktop_resolution_and_dead_hook_prevent_late_question_recovery() {
    let mut f = fixture().await;
    f.server.state.interactions.lock().await.viewers.clear();
    f.observe(ClaudeHookEventName::PreToolUse, "call-1").await;
    f.observe(ClaudeHookEventName::PermissionRequest, "call-1")
        .await;
    let unresolved = f.event.clone();
    f.observe(ClaudeHookEventName::PostToolUse, "call-1").await;
    f.server
        .state
        .note_interaction_view(&f.session, f.device)
        .await
        .unwrap();
    assert!(f.pending().await.requests.is_empty());
    assert!(
        f.server
            .state
            .restore_interaction(&unresolved, Some(recovery_payload()))
            .await
            .is_err()
    );

    f.server.state.interactions.lock().await.viewers.clear();
    f.observe(ClaudeHookEventName::PreToolUse, "call-1").await;
    f.observe(ClaudeHookEventName::PermissionRequest, "call-1")
        .await;
    f.hook.kill().await.unwrap();
    f.hook.wait().await.unwrap();
    assert!(f.pending().await.requests.is_empty());
    assert!(
        f.server
            .state
            .restore_interaction(&f.event, Some(recovery_payload()))
            .await
            .is_err()
    );
}
