use super::*;
use vibe_protocol::ToolSessionId;

// Do not run the catalog/guard scheduler here: its own sends would consume a shared fault mode.
#[tokio::test]
async fn native_images_bind_target_and_receipt_and_never_replay_unknown_input() {
    let (directory, transport, config) = isolated_transport_and_config();
    let home = directory.path().join("codex-home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::create_dir(home.join("thread-writer-locks")).unwrap();
    let native = Uuid::new_v4();
    let lock_path = home
        .join("thread-writer-locks")
        .join(format!("{native}.lock"));
    let _writer = writer_lock(&lock_path);
    std::fs::write(
        home.join("sessions")
            .join(format!("rollout-{native}.jsonl")),
        format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path()}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"baseline"}})
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("test-cli-metadata.json"),
        json!({"live":true}).to_string(),
    )
    .unwrap();
    let executable = scripted_codex(directory.path());
    let adapter = CodexAdapter::new(&executable, &home).unwrap();
    let session = format!(
        "codex:{}:{native}",
        vibe_integrations::session_home_digest(adapter.home())
    )
    .parse()
    .unwrap();
    let server = ServiceServer::bind(
        Arc::new(transport),
        &config.with_tool_programs(Some((executable, home.clone())), None),
    )
    .await
    .unwrap();
    let source = ServiceRemoteConversationSource {
        state: Arc::downgrade(&server.state),
    };
    let owner = Uuid::new_v4();
    DeviceRepository::new(&server.state.database.lock().unwrap())
        .pair(&vibe_storage::NewPairedDevice {
            device_id: owner,
            display_name: "native images".into(),
            credential_digest: vibe_storage::CredentialDigest::new([44; 32]),
            paired_at_ms: 1,
            expires_at_ms: None,
        })
        .unwrap();
    verify_native_image_messages(&source, &server.state, &session, &home, owner).await;
    verify_empty_image(&source, &adapter, &home, owner).await;
}

fn writer_lock(path: &Path) -> std::fs::File {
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

async fn verify_empty_image(
    source: &ServiceRemoteConversationSource,
    adapter: &CodexAdapter,
    home: &Path,
    owner: Uuid,
) {
    let native = Uuid::new_v4();
    let _writer = writer_lock(
        &home
            .join("thread-writer-locks")
            .join(format!("{native}.lock")),
    );
    std::fs::write(
        home.join("test-cli-metadata.json"),
        json!({"live":true,"empty":true}).to_string(),
    )
    .unwrap();
    let session: ToolSessionId = format!(
        "codex:{}:{native}",
        vibe_integrations::session_home_digest(adapter.home())
    )
    .parse()
    .unwrap();
    let image = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYGAAAAAEAAH2FzhVAAAAAElFTkSuQmCC";
    let request = vibe_remote::RemoteImageMessageRequest {
        operation_id: OperationId::new(),
        text: String::new(),
        images: vec![image.into()],
    };
    assert!(
        source
            .send_images(owner, session.clone(), request.clone())
            .await
            .unwrap()
            .accepted
    );
    let sends = std::fs::read_to_string(home.join("test-sends")).unwrap();
    let last: Value = serde_json::from_str(sends.lines().last().unwrap()).unwrap();
    assert_eq!(last["threadId"], native.to_string());
    assert_eq!(
        last["clientUserMessageId"],
        request.operation_id.to_string()
    );
    assert_eq!(last["input"], json!([{"type":"image","url":image}]));
    assert!(!last.as_object().unwrap().contains_key("expectedTurnId"));
    assert!(
        source
            .send_images(owner, session, request)
            .await
            .unwrap()
            .accepted
    );
    assert_eq!(
        std::fs::read_to_string(home.join("test-sends")).unwrap(),
        sends
    );
}

async fn verify_native_image_messages(
    source: &ServiceRemoteConversationSource,
    state: &ServiceState,
    session: &ToolSessionId,
    home: &Path,
    owner: Uuid,
) {
    const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYGAAAAAEAAH2FzhVAAAAAElFTkSuQmCC";
    for busy in [false, true] {
        std::fs::write(
            home.join("test-turn.json"),
            json!({"id":"image-turn","status":if busy {"inProgress"} else {"completed"}})
                .to_string(),
        )
        .unwrap();
        let request = vibe_remote::RemoteImageMessageRequest {
            operation_id: OperationId::new(),
            text: String::new(),
            images: vec![PNG.into()],
        };
        let result = source
            .send_images(owner, session.clone(), request.clone())
            .await
            .unwrap();
        let sends = std::fs::read_to_string(home.join("test-sends")).unwrap();
        let last: Value = serde_json::from_str(sends.lines().last().unwrap()).unwrap();
        assert_eq!(
            last["threadId"],
            session.as_str().rsplit(':').next().unwrap()
        );
        assert_eq!(
            last["clientUserMessageId"],
            request.operation_id.to_string()
        );
        assert_eq!(last["input"], json!([{"type":"image","url":PNG}]));
        if busy {
            assert_eq!(last["expectedTurnId"], "image-turn");
        }
        assert_eq!(
            source
                .send_images(owner, session.clone(), request.clone())
                .await
                .unwrap(),
            result
        );
        assert_eq!(
            std::fs::read_to_string(home.join("test-sends")).unwrap(),
            sends
        );
        let mut changed = request.clone();
        changed.images.push(PNG.into());
        assert!(
            source
                .send_images(owner, session.clone(), changed)
                .await
                .is_err()
        );
        assert!(
            source
                .send_images(Uuid::new_v4(), session.clone(), request.clone())
                .await
                .is_err()
        );
        let receipt = ReceiptRepository::new(&state.database.lock().unwrap())
            .get(request.operation_id)
            .unwrap();
        let saved = serde_json::to_string(&receipt.result).unwrap();
        assert!(!saved.contains("data:image"));
        assert_eq!(
            source
                .send_status(owner, session.clone(), request.operation_id)
                .await
                .unwrap()
                .state,
            vibe_protocol::ConversationSendState::Succeeded
        );
        verify_unknown_images(source, session, home, owner, &request).await;
        std::fs::remove_file(home.join("test-send-mode")).unwrap();
    }
    std::fs::write(
        home.join("test-turn.json"),
        json!({"id":"image-turn","status":"completed"}).to_string(),
    )
    .unwrap();
}

async fn verify_unknown_images(
    source: &ServiceRemoteConversationSource,
    session: &ToolSessionId,
    home: &Path,
    owner: Uuid,
    request: &vibe_remote::RemoteImageMessageRequest,
) {
    for mode in ["malformed", "disconnect"] {
        std::fs::write(home.join("test-send-mode"), mode).unwrap();
        let unknown = vibe_remote::RemoteImageMessageRequest {
            operation_id: OperationId::new(),
            ..request.clone()
        };
        assert_eq!(
            source
                .send_images(owner, session.clone(), unknown.clone())
                .await,
            Err(RemoteConversationError::OutcomeUnknown),
            "injected image fault: {mode}"
        );
        let submits = std::fs::read_to_string(home.join("test-sends")).unwrap();
        assert_eq!(
            source
                .send_images(owner, session.clone(), unknown.clone())
                .await,
            Err(RemoteConversationError::OutcomeUnknown)
        );
        assert_eq!(
            std::fs::read_to_string(home.join("test-sends")).unwrap(),
            submits
        );
        assert_eq!(
            source
                .send_status(owner, session.clone(), unknown.operation_id)
                .await
                .unwrap()
                .state,
            vibe_protocol::ConversationSendState::OutcomeUnknown
        );
    }
}

#[tokio::test]
async fn invalid_images_never_create_receipts_or_touch_native_processes() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let request = vibe_remote::RemoteImageMessageRequest {
        operation_id: OperationId::new(),
        text: String::new(),
        images: vec!["/private/file.png".into()],
    };
    assert_eq!(
        server
            .state
            .send_image_message(
                "codex:012345abcdef:00000000-0000-4000-8000-000000000001"
                    .parse()
                    .unwrap(),
                request.clone(),
                Uuid::new_v4()
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert!(!server.state.receipt_exists(request.operation_id).unwrap());
}

#[tokio::test]
async fn claude_images_and_revoked_devices_fail_closed_without_native_input() {
    let (_directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let device = Uuid::new_v4();
    DeviceRepository::new(&server.state.database.lock().unwrap())
        .pair(&vibe_storage::NewPairedDevice {
            device_id: device,
            display_name: "image phone".into(),
            credential_digest: vibe_storage::CredentialDigest::new([43; 32]),
            paired_at_ms: 1,
            expires_at_ms: None,
        })
        .unwrap();
    let request=vibe_remote::RemoteImageMessageRequest{operation_id:OperationId::new(),text:String::new(),images:vec!["data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYGAAAAAEAAH2FzhVAAAAAElFTkSuQmCC".into()]};
    assert_eq!(
        server
            .state
            .send_image_message(
                "claude:012345abcdef:00000000-0000-4000-8000-000000000001"
                    .parse()
                    .unwrap(),
                request.clone(),
                device
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::CapabilityUnavailable
    );
    DeviceRepository::new(&server.state.database.lock().unwrap())
        .revoke(device, Revision::INITIAL, 2)
        .unwrap();
    assert_eq!(
        server
            .state
            .send_image_message(
                "codex:012345abcdef:00000000-0000-4000-8000-000000000001"
                    .parse()
                    .unwrap(),
                vibe_remote::RemoteImageMessageRequest {
                    operation_id: OperationId::new(),
                    ..request
                },
                device
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthorized
    );
}
