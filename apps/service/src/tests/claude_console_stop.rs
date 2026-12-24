//! Direct terminal stopping is independent of desktop permissions and Hook delivery.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use vibe_platform::{PlatformError, WindowCapabilities, WindowPlatform};

#[derive(Default)]
struct DirectState {
    registry: std::sync::Mutex<Option<(PathBuf, Value)>>,
    writes: AtomicUsize,
    unknown: AtomicBool,
}
struct DirectWindow {
    platform: FakePlatform,
    state: Arc<DirectState>,
}
#[async_trait::async_trait]
impl WindowPlatform for DirectWindow {
    async fn terminal_interrupt_target(
        &self,
        process: ProcessIdentity,
    ) -> Result<Option<String>, PlatformError> {
        Ok(Some(format!(
            "direct:{}:{}",
            process.process_id, process.started_at
        )))
    }
    async fn send_terminal_interrupt(
        &self,
        process: ProcessIdentity,
        binding: &str,
    ) -> Result<(), PlatformError> {
        assert_eq!(
            binding,
            format!("direct:{}:{}", process.process_id, process.started_at)
        );
        self.state.writes.fetch_add(1, Ordering::SeqCst);
        if self.state.unknown.load(Ordering::SeqCst) {
            return Err(PlatformError::unavailable("lost interrupt receipt"));
        }
        let mut slot = self.state.registry.lock().unwrap();
        let (path, registry) = slot.as_mut().unwrap();
        registry["status"] = json!("idle");
        registry["statusUpdatedAt"] = json!(unix_time_millis().unwrap());
        write_registry(path, registry);
        Ok(())
    }
    async fn capabilities(&self) -> WindowCapabilities {
        self.platform.capabilities().await
    }
    async fn windows(&self) -> Result<Vec<WindowDescriptor>, PlatformError> {
        self.platform.windows().await
    }
    async fn focus(&self, window: &WindowDescriptor) -> Result<(), PlatformError> {
        self.platform.focus(window).await
    }
    async fn send_text(&self, window: &WindowDescriptor, text: &str) -> Result<(), PlatformError> {
        self.platform.send_text(window, text).await
    }
    async fn send_key(
        &self,
        window: &WindowDescriptor,
        key: &vibe_platform::KeyInput,
    ) -> Result<(), PlatformError> {
        self.platform.send_key(window, key).await
    }
}

async fn direct_fixture() -> (Fixture, Arc<DirectState>, tempfile::TempDir) {
    let direct = Arc::new(DirectState::default());
    let (mut f, _, path, mut registry, short) = native_fixture_with_window(|platform| {
        Arc::new(DirectWindow {
            platform,
            state: Arc::clone(&direct),
        })
    })
    .await;
    f.summary().await; // Persist the default guard before simulating the peer's next turn.
    let mut preferences = f.server.state.workspace_preferences().unwrap();
    preferences.enhanced_guard_enabled = false;
    f.server
        .state
        .save_workspace_preferences(vibe_protocol::WorkspacePreferencesSaveRequest {
            operation_id: OperationId::new(),
            expected_revision: preferences.revision,
            preferences,
        })
        .await
        .unwrap();
    f.event(ClaudeHookEventName::StopFailure).await;
    assert_eq!(f.summary().await.status, ConversationRuntimeStatus::Failed);
    tokio::time::sleep(Duration::from_millis(2)).await;
    registry["statusUpdatedAt"] = json!(unix_time_millis().unwrap());
    write_registry(&path, &registry);
    *direct.registry.lock().unwrap() = Some((path, registry));
    (f, direct, short)
}

#[tokio::test]
async fn peer_retry_can_stop_without_window_permission_and_replay_never_inputs_twice() {
    let (f, direct, _short) = direct_fixture().await;
    let summary = f.summary().await;
    assert_eq!(summary.status, ConversationRuntimeStatus::InProgress);
    assert!(summary.actions.stop);
    let turn = summary.native_turn_id.unwrap();
    assert!(turn.starts_with("claude-native:"));
    let request = ConversationStopRequest {
        session_id: summary.session_id.clone(),
        operation_id: OperationId::new(),
        native_turn_id: turn,
    };
    let stale = ConversationStopRequest {
        operation_id: OperationId::new(),
        native_turn_id: "claude-native:old".into(),
        ..request.clone()
    };
    assert_eq!(
        f.server
            .state
            .stop_conversation(stale)
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    assert_eq!(direct.writes.load(Ordering::SeqCst), 0);
    assert!(f.server.state.guard_record(&summary.session_id).is_ok());
    assert!(
        f.server
            .state
            .stop_conversation(request.clone())
            .await
            .unwrap()
            .accepted
    );
    assert!(
        f.server
            .state
            .stop_conversation(request)
            .await
            .unwrap()
            .accepted
    );
    assert_eq!(direct.writes.load(Ordering::SeqCst), 1);
    assert!(f.server.state.guard_record(&summary.session_id).is_err());
    assert!(
        vibe_platform::process_identity(f.event.claude_process.process_id)
            .await
            .is_ok()
    );
    assert!(!f.summary().await.actions.stop);
    finish_native(f).await;
}

#[tokio::test]
async fn direct_interrupt_unknown_stays_disabled_and_is_not_replayed() {
    let (f, direct, _short) = direct_fixture().await;
    direct.unknown.store(true, Ordering::SeqCst);
    let summary = f.summary().await;
    let request = ConversationStopRequest {
        session_id: summary.session_id.clone(),
        operation_id: OperationId::new(),
        native_turn_id: summary.native_turn_id.unwrap(),
    };
    for _ in 0..2 {
        let error = f
            .server
            .state
            .stop_conversation(request.clone())
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    }
    assert_eq!(direct.writes.load(Ordering::SeqCst), 1);
    assert!(f.server.state.guard_record(&summary.session_id).is_err());
    finish_native(f).await;
}

#[tokio::test]
async fn unknown_native_state_cannot_open_direct_stop() {
    let (f, direct, _short) = direct_fixture().await;
    {
        let mut slot = direct.registry.lock().unwrap();
        let (path, registry) = slot.as_mut().unwrap();
        registry["status"] = json!("future_busy_state");
        write_registry(path, registry);
    }
    let summary = f.summary().await;
    assert_eq!(summary.status, ConversationRuntimeStatus::Failed);
    assert!(!summary.actions.stop);
    assert_eq!(direct.writes.load(Ordering::SeqCst), 0);
    finish_native(f).await;
}

#[tokio::test]
async fn new_native_busy_transition_invalidates_a_still_in_progress_hook_turn() {
    let (mut f, direct, _short) = direct_fixture().await;
    f.event(ClaudeHookEventName::UserPromptSubmit).await;
    let before = f.summary().await;
    assert!(before.actions.stop);
    let old = before.native_turn_id.unwrap();
    assert!(old.starts_with("claude-hook:"));
    {
        let mut slot = direct.registry.lock().unwrap();
        let (path, registry) = slot.as_mut().unwrap();
        registry["statusUpdatedAt"] = json!(unix_time_millis().unwrap() + 1);
        write_registry(path, registry);
    }
    let after = f.summary().await;
    assert!(after.actions.stop);
    assert_ne!(after.native_turn_id.as_deref(), Some(old.as_str()));
    let error = f
        .server
        .state
        .stop_conversation(ConversationStopRequest {
            session_id: after.session_id.clone(),
            operation_id: OperationId::new(),
            native_turn_id: old,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::StaleTarget);
    assert_eq!(direct.writes.load(Ordering::SeqCst), 0);
    assert!(f.server.state.guard_record(&after.session_id).is_ok());
    finish_native(f).await;
}
