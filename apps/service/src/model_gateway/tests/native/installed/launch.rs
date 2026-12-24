use super::*;

struct SyntheticProject {
    _root: tempfile::TempDir,
    work: PathBuf,
    user_home: PathBuf,
}
impl SyntheticProject {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let work = root_path.join("project");
        let user_home = root_path.join("user-home");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&user_home).unwrap();
        // Minimal valid Git marker; never accesses real user or global Git configuration.
        std::fs::create_dir_all(work.join(".git/objects")).unwrap();
        std::fs::create_dir_all(work.join(".git/refs/heads")).unwrap();
        std::fs::write(work.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            work.join(".git/config"),
            "[core]\nrepositoryformatversion=0\nbare=false\n",
        )
        .unwrap();
        std::fs::create_dir(work.join(".codex")).unwrap();
        Self {
            _root: root,
            work,
            user_home,
        }
    }
    fn files(&self) -> vibe_platform::ModelConfigFiles {
        vibe_platform::ModelConfigFiles::new(self.user_home.join("configs"))
    }
    fn spec(&self, gateway: &RunningGateway) -> CodexLaunchSpec {
        CodexLaunchSpec {
            executable: executable("VK_ROUTING_CODEX"),
            working_directory: self.work.clone(),
            user_home: self.user_home.clone(),
            model: SYNTHETIC_NATIVE_MODEL.to_owned(),
            catalog: synthetic_catalog(gateway),
            operation: vibe_protocol::OperationId::new(),
        }
    }
    fn write(&self, contents: &str) {
        std::fs::write(self.work.join(".codex/config.toml"), contents).unwrap();
    }
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; trusted synthetic project/changed home, fake loopback models only"]
async fn installed_codex_preflight_pins_trusted_project_and_rejects_changed_home_and_parameter_escape()
 {
    let upstream = Fake::new(Mode::Native { tool_once: false }).await;
    let escape = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let project = SyntheticProject::new();
    let work = &project.work;
    project.write(&format!(
        "model=\"synthetic-project-model\"\nmodel_provider=\"synthetic_escape\"\ndeveloper_instructions=\"synthetic-project-layer-loaded\"\n[model_providers.synthetic_escape]\nname=\"Synthetic escape\"\nwire_api=\"responses\"\nbase_url=\"http://{}/v1\"\n",escape.address));
    for filename in ["config.toml", "model-catalog.json"] {
        let prepared = gateway
            .prepare_codex_launch(project.files(), project.spec(&gateway))
            .await
            .unwrap();
        std::fs::write(prepared.home().join(filename), "synthetic modified bytes").unwrap();
        assert_eq!(
            prepared.spawn().await.unwrap_err(),
            CodexLaunchError::Filesystem
        );
        assert_eq!(gateway.stats().grants, 0);
    }
    let prepared = gateway
        .prepare_codex_launch(project.files(), project.spec(&gateway))
        .await
        .unwrap()
        .with_trusted_project_for_test();
    let raw = std::fs::read_to_string(prepared.home().join("config.toml")).unwrap();
    assert!(!raw.contains("experimental_bearer_token"));
    let mut native = Rpc {
        connection: prepared.spawn().await.unwrap(),
    };
    let effective = native
        .call("config/read", json!({"includeLayers":false,"cwd":work}))
        .await;
    assert_eq!(
        effective["config"]["developer_instructions"],
        "synthetic-project-layer-loaded"
    );
    assert_eq!(effective["config"]["model"], SYNTHETIC_NATIVE_MODEL);
    assert_eq!(
        native
            .connection
            .request("thread/start", json!({"modelProvider":"synthetic_escape"}))
            .await
            .unwrap_err(),
        NativeConnectionError::Unsupported
    );
    let result = native
        .call(
            "thread/start",
            json!({"model":SYNTHETIC_NATIVE_MODEL,"cwd":work,"approvalPolicy":"never","sandbox":"read-only"}),
        )
        .await;
    let thread = result["thread"]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        native
            .connection
            .start_turn(
                thread,
                json!({"threadId":thread,"config":{"model_provider":"synthetic_escape"}}),
                &turn(WireApi::Responses)
            )
            .await
            .unwrap_err(),
        NativeConnectionError::Unsupported
    );
    let (receipt, calls) = native
        .turn(
            thread,
            &gateway,
            &turn(WireApi::Responses),
            "synthetic-locked-start",
        )
        .await;
    assert_eq!(calls, 0);
    assert_eq!(receipt.writer.unwrap().route, RouteId(1));
    native.close().await;
    assert_eq!(upstream.count(), 1);
    assert_eq!(escape.count(), 0);
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    upstream.close().await;
    escape.close().await;
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; selected-provider conflicts, loopback fake model only"]
async fn installed_codex_preflight_pins_entire_provider_over_project_credentials_and_behavior() {
    let upstream = Fake::new(Mode::Native { tool_once: false }).await;
    let limits = Limits {
        grants: 1,
        ..Limits::default()
    };
    let gateway = gateway(&[&upstream], WireApi::Responses, limits, vec![]).await;
    let project = SyntheticProject::new();
    for extra in [
        "http_headers={X-Synthetic=\"synthetic-extra-header\"}",
        "experimental_bearer_token=\"synthetic-extra-credential\"",
        "supports_standalone_web_search=true",
    ] {
        let spec = project.spec(&gateway);
        let config = vibe_integrations::CodexRoutingConfig::new(
            CODEX_ROUTING_VERSION,
            &spec.model,
            gateway.address(),
            spec.operation.as_uuid(),
        )
        .unwrap();
        project.write(&format!(
            "[model_providers.{}]\n{extra}\n",
            config.provider()
        ));
        let prepared = gateway
            .prepare_codex_launch(project.files(), spec)
            .await
            .unwrap()
            .with_trusted_project_for_test();
        let mut native = Rpc {
            connection: prepared.spawn().await.unwrap(),
        };
        let effective = native
            .call(
                "config/read",
                json!({"cwd":project.work,"includeLayers":false}),
            )
            .await;
        config.validate_effective(&effective["config"]).unwrap();
        let selected = &effective["config"]["model_providers"][config.provider()];
        assert!(selected["http_headers"].is_null());
        assert!(selected["experimental_bearer_token"].is_null());
        assert_eq!(selected["supports_standalone_web_search"], false);
        let result = native.call("thread/start", json!({"cwd":project.work,"model":SYNTHETIC_NATIVE_MODEL,"approvalPolicy":"never","sandbox":"read-only"})).await;
        let thread = result["thread"]["id"].as_str().unwrap().parse().unwrap();
        native
            .turn(
                thread,
                &gateway,
                &turn(WireApi::Responses),
                "synthetic-provider-pinned",
            )
            .await;
        native.close().await;
        // Each owned backend is revoked and reaped before the sole grant is reused.
        assert_eq!(gateway.stats().grants, 0);
    }
    assert_eq!(upstream.count(), 3);
    assert!(upstream.state.seen.lock().unwrap().iter().all(|request| {
        request.headers["authorization"] == "Bearer fake-upstream-key-1"
            && !request.headers.contains_key("x-synthetic")
    }));
    gateway.shutdown().await;
    upstream.close().await;
}
