use super::*;
use crate::{LocalEndpoint, ServiceConfig, ServiceServer, ToolRuntimeConfig, json};
use vibe_platform::testing::FakePlatform;
use vibe_protocol::ConversationLaunchState as LaunchState;

// As in `projects::tests`, there is no Host binary: a launch that reaches the Host is
// `outcome_unknown`, and `recorded_spawns` shows the exact plan it would run.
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
        LocalEndpoint::parse("test-past-sessions").unwrap(),
    );
    let executable = directory.path().join("fake-tool.exe");
    std::fs::write(&executable, "fake tool never executed").unwrap();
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
    config.codex = runtime("codex-home");
    config.antigravity = runtime("agy-home");
    std::fs::create_dir_all(directory.path().join("work")).unwrap();
    let server = ServiceServer::bind_with_platforms(platform.clone(), &config, platform)
        .await
        .unwrap();
    let owner = pair(&server.state, 71);
    Fixture {
        directory,
        server,
        owner,
    }
}

fn pair(state: &ServiceState, salt: u8) -> Uuid {
    let id = Uuid::new_v4();
    let database = state.database.lock().unwrap();
    vibe_storage::DeviceRepository::new(&database)
        .pair(&vibe_storage::NewPairedDevice {
            device_id: id,
            display_name: "test phone".into(),
            credential_digest: vibe_storage::CredentialDigest::new([salt; 32]),
            paired_at_ms: 1,
            expires_at_ms: None,
        })
        .unwrap();
    id
}

impl Fixture {
    fn work(&self) -> PathBuf {
        self.directory.path().join("work").canonicalize().unwrap()
    }

    fn codex(&self, id: Uuid, directory: &Path, text: &str) {
        let path = self.directory.path().join(format!(
            "codex-home/sessions/2026/12/24/rollout-2026-12-24T00-00-00-{id}.jsonl"
        ));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let time = "2026-12-24T00:00:00.000Z";
        let lines = [
            json!({"timestamp":time,"type":"session_meta","payload":{"id":id,"timestamp":time,"cwd":directory,"source":"cli"}}),
            json!({"timestamp":time,"type":"event_msg","payload":{"type":"user_message","message":text}}),
        ];
        std::fs::write(path, lines.map(|line| line.to_string() + "\n").concat()).unwrap();
    }

    async fn list(&self) -> Vec<RemotePastSession> {
        self.server
            .state
            .past_sessions(RemotePastSessionQuery::default())
            .await
            .unwrap()
            .sessions
    }
}

#[tokio::test]
async fn a_past_conversation_is_listed_read_and_reopened_once() {
    let fixture = fixture().await;
    let state = &fixture.server.state;
    let id = Uuid::new_v4();
    fixture.codex(id, &fixture.work(), "fix the login page");
    let listed = fixture.list().await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].title, "fix the login page");
    assert_eq!(listed[0].working_directory, fixture.work());
    assert_eq!(
        listed[0].launch_config,
        Some(vibe_protocol::ConversationLaunchConfig::LocalDefault)
    );
    let session = listed[0].session_id.clone();
    let read = state.read_past_session(session.clone()).await.unwrap();
    assert_eq!(read.resume_unavailable_reason, None);
    assert_eq!(read.page.history.messages.len(), 1);
    assert!(state.recorded_spawns().is_empty());

    let operation = OperationId::new();
    let result = state
        .resume_past_session(session.clone(), operation, fixture.owner)
        .await
        .unwrap();
    assert_eq!(result.state, LaunchState::OutcomeUnknown);
    let spawns = state.recorded_spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].working_directory, fixture.work());
    assert_eq!(spawns[0].arguments, ["resume".to_owned(), id.to_string()]);

    // The same request is answered from its receipt, only for the device that sent it.
    let replayed = state
        .resume_past_session(session.clone(), operation, fixture.owner)
        .await
        .unwrap();
    assert_eq!(replayed, result);
    assert_eq!(
        state.launch_status(operation, fixture.owner).unwrap(),
        result
    );
    let other = pair(state, 72);
    assert_eq!(
        state.launch_status(operation, other).unwrap().state,
        LaunchState::NotFound
    );
    // Another request must not open it twice while the first may still be starting.
    let error = state
        .resume_past_session(session.clone(), OperationId::new(), other)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::StaleTarget);
    let read = state.read_past_session(session).await.unwrap();
    assert_eq!(read.resume_unavailable_reason, Some(Reason::AlreadyOpen));
    assert_eq!(state.recorded_spawns().len(), 1);
}

#[tokio::test]
async fn refusals_explain_themselves_and_leave_no_receipt() {
    let fixture = fixture().await;
    let state = &fixture.server.state;
    let gone = fixture.directory.path().join("gone");
    fixture.codex(Uuid::new_v4(), &gone, "moved project");
    let session = fixture.list().await[0].session_id.clone();
    let read = state.read_past_session(session.clone()).await.unwrap();
    assert_eq!(
        read.resume_unavailable_reason,
        Some(Reason::DirectoryMissing)
    );
    assert_eq!(read.page.history.messages.len(), 1);
    let operation = OperationId::new();
    assert_eq!(
        state
            .resume_past_session(session.clone(), operation, fixture.owner)
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    assert!(!state.receipt_exists(operation).unwrap());
    // Unknown conversations and homes are never resumed by ID alone.
    let foreign = format!(
        "codex:{}:{}",
        vibe_integrations::session_home_digest(Path::new("/other")),
        Uuid::new_v4()
    );
    let missing = session
        .as_str()
        .rsplit_once(':')
        .map(|(source, _)| format!("{source}:{}", Uuid::new_v4()))
        .unwrap();
    for id in [foreign, missing] {
        assert_eq!(
            state
                .resume_past_session(id.parse().unwrap(), OperationId::new(), fixture.owner)
                .await
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
    }
    assert!(state.recorded_spawns().is_empty());
}

#[tokio::test]
async fn an_agy_conversation_needs_a_trusted_directory() {
    let fixture = fixture().await;
    let state = &fixture.server.state;
    let home = state.agy_home().unwrap();
    let session = PastSession {
        tool: ToolKind::Antigravity,
        home: home.clone(),
        native_id: Uuid::new_v4(),
        working_directory: fixture.work(),
        title: "asked".into(),
        updated_at_ms: 1,
    };
    let id = session_id(&session).unwrap();
    assert_eq!(
        state.past_session_launch(&id, &session).await.unwrap_err(),
        Reason::WorkspaceUntrusted
    );
    std::fs::write(
        home.join("settings.json"),
        json!({"trustedWorkspaces":[fixture.work()]}).to_string(),
    )
    .unwrap();
    let launch = state.past_session_launch(&id, &session).await.unwrap();
    assert_eq!(
        launch.arguments,
        ["--conversation".to_owned(), session.native_id.to_string()]
    );
    assert_eq!(launch.home, home);
}

#[test]
fn every_tool_continues_the_exact_conversation() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    let id = Uuid::new_v4();
    assert_eq!(
        resume_arguments(ToolKind::Claude, &home, id).unwrap(),
        ["--resume".to_owned(), id.to_string()]
    );
    assert!(resume_arguments(ToolKind::Pi, &home, id).is_none());
    let file = home.join(format!(
        "sessions/--work--/2026-12-24T00-00-00-000Z_{id}.jsonl"
    ));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{}\n").unwrap();
    assert_eq!(
        resume_arguments(ToolKind::Pi, &home, id).unwrap(),
        ["--session", file.to_str().unwrap()]
    );
}
