use super::*;
use crate::{LocalEndpoint, ServiceConfig, ServiceServer, ToolRuntimeConfig, json};
use std::{path::Path, sync::Arc};
use vibe_platform::testing::FakePlatform;
use vibe_protocol::ConversationLaunchState as LaunchState;

// There is no Host binary: a launch that reaches the Host is `outcome_unknown`, and
// `recorded_spawns` shows the exact plan it would run.
struct Fixture {
    directory: tempfile::TempDir,
    server: ServiceServer,
    owner: Uuid,
}

async fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let platform = Arc::new(FakePlatform::new());
    let mut config = ServiceConfig::isolated(
        directory.path().join("state"),
        LocalEndpoint::parse("test-branching").unwrap(),
    );
    let executable = directory.path().join("fake-tool.exe");
    // Reading a Claude record asks for its version and its open conversations; there are none.
    std::fs::write(
        &executable,
        "#!/bin/sh\nif [ \"$1\" = agents ]; then echo '[]'; else echo '2.1.354 (Claude Code)'; fi\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let runtime = |name: &str| {
        let home = directory.path().join(name);
        std::fs::create_dir_all(&home).unwrap();
        Some(ToolRuntimeConfig {
            executable: executable.clone(),
            home,
        })
    };
    config.claude = runtime("claude-home");
    config.codex = runtime("codex-home");
    config.pi = runtime("pi-home");
    std::fs::create_dir_all(directory.path().join("work")).unwrap();
    let server = ServiceServer::bind_with_platforms(platform.clone(), &config, platform)
        .await
        .unwrap();
    let owner = Uuid::new_v4();
    {
        let database = server.state.database.lock().unwrap();
        vibe_storage::DeviceRepository::new(&database)
            .pair(&vibe_storage::NewPairedDevice {
                device_id: owner,
                display_name: "test phone".into(),
                credential_digest: vibe_storage::CredentialDigest::new([91; 32]),
                paired_at_ms: 1,
                expires_at_ms: None,
            })
            .unwrap();
    }
    Fixture {
        directory,
        server,
        owner,
    }
}

impl Fixture {
    fn work(&self) -> PathBuf {
        self.directory.path().join("work").canonicalize().unwrap()
    }

    fn write(&self, path: &str, records: &[serde_json::Value]) -> PathBuf {
        let path = self.directory.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lines: Vec<String> = records.iter().map(ToString::to_string).collect();
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        path
    }

    fn session(&self, tool: &str, id: Uuid) -> ToolSessionId {
        let home = self
            .directory
            .path()
            .join(format!("{tool}-home"))
            .canonicalize()
            .unwrap();
        format!(
            "{tool}:{}:{id}",
            vibe_integrations::session_home_digest(&home)
        )
        .parse()
        .unwrap()
    }

    async fn branch(
        &self,
        session: &ToolSessionId,
        message: &str,
        operation: OperationId,
    ) -> Result<ConversationLaunchStatus, ApiError> {
        self.server
            .state
            .branch_conversation(session.clone(), message.into(), operation, self.owner)
            .await
    }

    /// The reply IDs a phone would show, oldest first.
    async fn replies(&self, session: &ToolSessionId) -> Vec<String> {
        self.server
            .state
            .conversation_history_page(session.clone(), None)
            .await
            .unwrap()
            .history
            .messages
            .into_iter()
            .filter(|message| message.role == vibe_protocol::ConversationRole::Assistant)
            .map(|message| message.id)
            .collect()
    }
}

fn copy_of(arguments: &[String], flag: &str) -> PathBuf {
    let index = arguments.iter().position(|value| value == flag).unwrap();
    PathBuf::from(&arguments[index + 1])
}

fn new_id(arguments: &[String]) -> Uuid {
    copy_of(arguments, "--session-id")
        .to_str()
        .unwrap()
        .parse()
        .unwrap()
}

// The fake tool is a shell script.
#[cfg(unix)]
#[tokio::test]
async fn a_claude_reply_opens_a_private_copy_once_and_the_phone_can_read_it() {
    let fixture = fixture().await;
    let state = &fixture.server.state;
    let id = Uuid::new_v4();
    let work = fixture.work();
    let record = |role: &str, text: &str| {
        json!({"type":role,"uuid":Uuid::new_v4(),"sessionId":id,"cwd":work,"timestamp":"2026-12-24T00:00:00Z",
            "message":{"role":role,"content":[{"type":"text","text":text}],"stop_reason":"end_turn"}})
    };
    let path = fixture.write(
        &format!("claude-home/projects/work/{id}.jsonl"),
        &[
            record("user", "question one"),
            record("assistant", "answer one"),
            record("user", "question two"),
            record("assistant", "answer two"),
        ],
    );
    let original = std::fs::read(&path).unwrap();
    let session = fixture.session("claude", id);
    let replies = fixture.replies(&session).await;
    assert_eq!(replies.len(), 2);

    let missing = fixture
        .branch(&session, "message-other", OperationId::new())
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::StaleTarget);
    assert!(state.recorded_spawns().is_empty());
    assert!(!state.branch_copies().exists());

    let operation = OperationId::new();
    let result = fixture
        .branch(&session, &replies[0], operation)
        .await
        .unwrap();
    assert_eq!(result.state, LaunchState::OutcomeUnknown);
    let spawns = state.recorded_spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].working_directory, work);
    let arguments = &spawns[0].arguments;
    assert!(arguments.contains(&"--fork-session".to_owned()));
    let copy = copy_of(arguments, "--resume");
    let text = std::fs::read_to_string(&copy).unwrap();
    assert!(text.contains("answer one") && !text.contains("question two"));
    assert!(!text.contains(&id.to_string()));
    assert_eq!(std::fs::read(&path).unwrap(), original);

    // Until Claude writes its own record, the phone reads the copy.
    let branched = fixture.session("claude", new_id(arguments));
    let read = state
        .read_conversation(ConversationReadRequest {
            session_id: branched.clone(),
        })
        .await
        .unwrap();
    assert_eq!(read.conversation.session_id, branched);
    assert_eq!(read.conversation.working_directory, work);
    assert_eq!(read.history.unwrap().messages.len(), 2);
    assert_eq!(fixture.replies(&branched).await.len(), 1);

    // The same request never opens a second conversation; another reply needs a new request.
    assert_eq!(
        fixture
            .branch(&session, &replies[0], operation)
            .await
            .unwrap(),
        result
    );
    assert!(
        fixture
            .branch(&session, &replies[1], operation)
            .await
            .is_err()
    );
    assert_eq!(
        state.launch_status(operation, fixture.owner).unwrap(),
        result
    );
    assert_eq!(state.recorded_spawns().len(), 1);
}

#[tokio::test]
async fn a_pi_reply_opens_a_fork_with_a_known_identity() {
    let fixture = fixture().await;
    let id = Uuid::new_v4();
    let entry = |id: &str, parent: serde_json::Value, role: &str, text: &str| {
        json!({"type":"message","id":id,"parentId":parent,"timestamp":"2026-12-24T00:00:00.000Z",
            "message":{"role":role,"content":[{"type":"text","text":text}],"stopReason":"stop"}})
    };
    fixture.write(
        &format!("pi-home/sessions/--work--/2026-12-24T00-00-00-000Z_{id}.jsonl"),
        &[
            json!({"type":"session","version":3,"id":id,"timestamp":"2026-12-24T00:00:00.000Z","cwd":fixture.work()}),
            entry("a1", serde_json::Value::Null, "user", "one"),
            entry("a2", json!("a1"), "assistant", "answer one"),
            entry("a3", json!("a2"), "user", "two"),
            entry("a4", json!("a3"), "assistant", "answer two"),
        ],
    );
    let session = fixture.session("pi", id);
    let refused = fixture
        .branch(&session, "pi-a3", OperationId::new())
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::StaleTarget);
    fixture
        .branch(&session, "pi-a2", OperationId::new())
        .await
        .unwrap();
    let spawns = fixture.server.state.recorded_spawns();
    let arguments = &spawns[0].arguments;
    let copy = std::fs::read_to_string(copy_of(arguments, "--fork")).unwrap();
    assert_eq!(copy.lines().count(), 3);
    let branched = fixture.session("pi", new_id(arguments));
    assert_eq!(fixture.replies(&branched).await, ["pi-a2"]);
}

#[tokio::test]
async fn a_tool_that_cannot_branch_refuses_without_any_side_effect() {
    let fixture = fixture().await;
    let id = Uuid::new_v4();
    let time = "2026-12-24T00:00:00.000Z";
    let event =
        |payload: serde_json::Value| json!({"timestamp":time,"type":"event_msg","payload":payload});
    fixture.write(
        &format!("codex-home/sessions/2026/12/24/rollout-2026-12-24T00-00-00-{id}.jsonl"),
        &[
            json!({"timestamp":time,"type":"session_meta","payload":{"id":id,"timestamp":time,"cwd":fixture.work(),"source":"cli"}}),
            event(json!({"type":"task_started","turn_id":"turn-1"})),
            event(json!({"type":"user_message","message":"one"})),
            event(json!({"type":"agent_message","message":"answer one"})),
            event(json!({"type":"task_complete","turn_id":"turn-1"})),
        ],
    );
    let session = fixture.session("codex", id);
    let replies = fixture.replies(&session).await;
    let operation = OperationId::new();
    let refused = fixture
        .branch(&session, &replies[0], operation)
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::CapabilityUnavailable);
    let state = &fixture.server.state;
    assert!(state.recorded_spawns().is_empty());
    assert_eq!(
        state.launch_status(operation, fixture.owner).unwrap().state,
        LaunchState::NotFound
    );
    let unknown = fixture.session("codex", Uuid::new_v4());
    let missing = fixture
        .branch(&unknown, &replies[0], OperationId::new())
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
}

#[test]
fn copies_are_kept_for_a_bounded_time_and_number() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap().join("copies");
    let count = |root: &Path| vibe_platform::continuation_snapshots(root).unwrap().len();
    for _ in 0..8 {
        vibe_platform::stage_continuation_snapshot(&root, Uuid::new_v4(), b"{}\n").unwrap();
    }
    reclaim_copies(&root, KEPT_COPIES);
    assert_eq!(count(&root), KEPT_COPIES);
}
