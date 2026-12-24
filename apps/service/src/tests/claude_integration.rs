use super::*;
use std::os::unix::fs::PermissionsExt;
use vibe_integrations::{ClaudeHookConfiguration, ClaudeHookInstaller};
use vibe_protocol::{ClaudeIntegrationConfigure, ClaudeIntegrationQuery, ReleaseMetadata};

#[tokio::test]
async fn bundled_registration_preserves_settings_and_reconciles_only_authorized_homes() {
    let (directory, transport, mut config) = isolated_transport_and_config();
    let root = directory.path().canonicalize().unwrap();
    let home = root.join("claude");
    std::fs::create_dir(&home).unwrap();
    let settings = home.join("settings.json");
    let existing = json!({"model":"kept","hooks":{"Stop":[{"hooks":[{"type":"command","command":"third-party-hook"}]}]}});
    std::fs::write(&settings, existing.to_string()).unwrap();
    let source = root.join("vibe-keeper");
    let metadata = serde_json::to_string(&ReleaseMetadata::current(
        ComponentKind::Cli,
        env!("CARGO_PKG_VERSION"),
    ))
    .unwrap();
    std::fs::write(&source, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
    config.terminal_host_executable = root.join("vibe-terminal-host");
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let home = home.to_string_lossy().into_owned();
    let state = &server.state;
    state.reconcile_claude_integrations().await;
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&settings).unwrap()).unwrap(),
        existing
    );
    let initial = state
        .claude_integration_status(ClaudeIntegrationQuery {
            home: Some(home.clone()),
        })
        .await
        .unwrap();
    assert!(initial.helper_available);
    assert!(!initial.enabled);
    let enabled = state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home: home.clone(),
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    assert!(enabled.error.is_none());
    assert_eq!(enabled.configuration, "configured");
    let configured = std::fs::read(&settings).unwrap();
    assert!(String::from_utf8_lossy(&configured).contains("claude-hook/"));
    assert!(
        state
            .configure_claude_integration(ClaudeIntegrationConfigure {
                home: home.clone(),
                enabled: false,
                expected_revision: 0
            })
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&settings).unwrap(), configured);
    // Moving/removing the bundle source leaves its verified stable copy available.
    std::fs::remove_file(source).unwrap();
    state.reconcile_claude_integrations().await;
    assert_eq!(std::fs::read(&settings).unwrap(), configured);
    let disabled = state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home,
            enabled: false,
            expected_revision: 1,
        })
        .await
        .unwrap();
    assert!(!disabled.enabled);
    assert!(disabled.error.is_none());
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&settings).unwrap()).unwrap(),
        existing
    );
}

#[tokio::test]
async fn missing_helper_and_invalid_config_are_visible_without_clobbering_user_files() {
    let (directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let home = directory.path().canonicalize().unwrap().join("claude");
    std::fs::create_dir(&home).unwrap();
    let settings = home.join("settings.json");
    std::fs::write(&settings, "invalid").unwrap();
    let status = server
        .state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home: home.to_string_lossy().into_owned(),
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    assert!(status.enabled);
    assert!(!status.helper_available);
    assert!(status.error.is_some());
    assert_eq!(std::fs::read_to_string(settings).unwrap(), "invalid");
    let request = Request::new("claude.integration.status", json!({"home":home})).unwrap();
    let response = super::super::claude_integration::dispatch(&request, None, &server.state).await;
    assert!(
        serde_json::to_value(response)
            .unwrap()
            .to_string()
            .contains("forbidden")
    );
}

#[tokio::test]
async fn default_home_waits_for_explicit_enable_and_preserves_other_hooks() {
    let (directory, transport, mut config) = isolated_transport_and_config();
    let root = directory.path().canonicalize().unwrap();
    let home = root.join("claude");
    std::fs::create_dir(&home).unwrap();
    let settings = home.join("settings.json");
    let original = json!({"model":"kept","hooks":{"PermissionRequest":[{"hooks":[{"type":"command","command":"other-approval"}]}]}});
    std::fs::write(&settings, original.to_string()).unwrap();
    let metadata = serde_json::to_string(&ReleaseMetadata::current(
        ComponentKind::Cli,
        env!("CARGO_PKG_VERSION"),
    ))
    .unwrap();
    let source = root.join("vibe-keeper");
    std::fs::write(&source, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
    config.terminal_host_executable = root.join("vibe-terminal-host");
    config = config.with_tool_programs(None, Some((source, home.clone())));
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let state = &server.state;
    // ADR0381: startup maintenance never registers the user's default Home by itself.
    state.reconcile_claude_integrations().await;
    let initial = state
        .claude_integration_status(ClaudeIntegrationQuery {
            home: Some(home.to_string_lossy().into_owned()),
        })
        .await
        .unwrap();
    assert!(!initial.enabled);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&settings).unwrap()).unwrap(),
        original
    );
    let status = state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home: initial.home.clone(),
            enabled: true,
            expected_revision: initial.revision,
        })
        .await
        .unwrap();
    assert!(status.enabled && status.error.is_none());
    assert_eq!(status.configuration, "configured");
    let installed = std::fs::read(&settings).unwrap();
    assert!(String::from_utf8_lossy(&installed).contains("other-approval"));
    state.reconcile_claude_integrations().await;
    assert_eq!(std::fs::read(&settings).unwrap(), installed);
    let disabled = state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home: status.home.clone(),
            enabled: false,
            expected_revision: status.revision,
        })
        .await
        .unwrap();
    state.reconcile_claude_integrations().await;
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&settings).unwrap()).unwrap(),
        original
    );
    let reopened = Database::open(config.database_path()).unwrap();
    let preferences = vibe_storage::ClaudeIntegrationRepository::new(&reopened)
        .get()
        .unwrap();
    assert_eq!(preferences.homes.get(&status.home), Some(&false));
    assert_eq!(preferences.revision, disabled.revision);
}

#[tokio::test]
async fn explicit_enable_never_overrides_disabled_or_broken_settings() {
    for original in ["{\"disableAllHooks\":true}", "invalid JSON"] {
        let (directory, transport, mut config) = isolated_transport_and_config();
        let home = directory.path().canonicalize().unwrap().join("claude");
        std::fs::create_dir(&home).unwrap();
        let settings = home.join("settings.json");
        std::fs::write(&settings, original).unwrap();
        let source = directory.path().canonicalize().unwrap().join("vibe-keeper");
        let metadata = serde_json::to_string(&ReleaseMetadata::current(
            ComponentKind::Cli,
            env!("CARGO_PKG_VERSION"),
        ))
        .unwrap();
        std::fs::write(&source, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
        config.terminal_host_executable = source.parent().unwrap().join("vibe-terminal-host");
        let config = config.with_tool_programs(None, Some((source, home.clone())));
        let server = ServiceServer::bind(Arc::new(transport), &config)
            .await
            .unwrap();
        let status = server
            .state
            .configure_claude_integration(ClaudeIntegrationConfigure {
                home: home.to_string_lossy().into_owned(),
                enabled: true,
                expected_revision: 0,
            })
            .await
            .unwrap();
        server.state.reconcile_claude_integrations().await;
        assert!(status.enabled && status.helper_available && status.error.is_some());
        assert_eq!(std::fs::read_to_string(settings).unwrap(), original);
    }
}

#[tokio::test]
async fn model_config_homes_inherit_disable_and_keep_explicit_overrides() {
    use vibe_integrations::{ClaudeHookConfiguration, ClaudeHookInstaller};
    use vibe_protocol::{OperationId, ToolKind};

    let (directory, transport, mut config) = isolated_transport_and_config();
    let root = directory.path().canonicalize().unwrap();
    let home = root.join("claude");
    std::fs::create_dir(&home).unwrap();
    let source = root.join("vibe-keeper");
    let metadata = serde_json::to_string(&ReleaseMetadata::current(
        ComponentKind::Cli,
        env!("CARGO_PKG_VERSION"),
    ))
    .unwrap();
    std::fs::write(&source, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
    config.terminal_host_executable = root.join("vibe-terminal-host");
    // Persisted preferences use canonical paths even when tool discovery supplied another form.
    config = config.with_tool_programs(None, Some((source, home.join("..").join("claude"))));
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    let state = &server.state;
    let status = state
        .claude_integration_status(ClaudeIntegrationQuery {
            home: Some(home.to_string_lossy().into_owned()),
        })
        .await
        .unwrap();
    assert!(status.helper_available);
    let disabled = state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home: home.to_string_lossy().into_owned(),
            enabled: false,
            expected_revision: 0,
        })
        .await
        .unwrap();
    assert!(disabled.helper_available);
    let selected = state
        .model_config_files
        .materialize(
            ToolKind::Claude,
            OperationId::new(),
            r#"{"model":"selected"}"#,
        )
        .unwrap();
    let installer = ClaudeHookInstaller::new(&selected);
    state.prepare_claude_launch_home(&selected).await;
    assert_eq!(
        installer.configuration().unwrap(),
        ClaudeHookConfiguration::Missing
    );
    state.reconcile_claude_integrations().await;
    assert_eq!(
        installer.configuration().unwrap(),
        ClaudeHookConfiguration::Missing
    );
    let preferences =
        vibe_storage::ClaudeIntegrationRepository::new(&state.database.lock().unwrap())
            .get()
            .unwrap();
    assert_eq!(preferences.homes.len(), 1);
    assert_eq!(preferences.revision, disabled.revision);

    let enabled = state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home: selected.to_string_lossy().into_owned(),
            enabled: true,
            expected_revision: disabled.revision,
        })
        .await
        .unwrap();
    assert!(enabled.error.is_none());
    state.prepare_claude_launch_home(&selected).await;
    state.reconcile_claude_integrations().await;
    assert_eq!(
        installer.configuration().unwrap(),
        ClaudeHookConfiguration::Configured
    );
    let preferences =
        vibe_storage::ClaudeIntegrationRepository::new(&state.database.lock().unwrap())
            .get()
            .unwrap();
    assert_eq!(preferences.homes.len(), 2);
    assert_eq!(preferences.revision, enabled.revision);
}

#[tokio::test]
async fn staged_helpers_are_pruned_only_after_every_known_claude_home_is_inactive() {
    for (agents, expected_versions) in [
        ("[]", 2usize),
        (
            r#"[{"session_id":"00000000-0000-4000-8000-000000000001","pid":42,"cwd":"/tmp","kind":"interactive"}]"#,
            4,
        ),
        ("not-json", 4),
    ] {
        let (directory, transport, mut config) = isolated_transport_and_config();
        let root = directory.path().canonicalize().unwrap();
        let state_root = config.state_root().to_path_buf();
        std::fs::create_dir_all(&state_root).unwrap();
        let home = root.join("claude");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join("active-agents.json"), agents).unwrap();

        let source = root.join(vibe_platform::bundled_hook_name());
        for old in [b"old-one".as_slice(), b"old-two", b"old-three"] {
            std::fs::write(&source, old).unwrap();
            vibe_platform::stage_claude_hook(&source, &state_root).unwrap();
        }
        let metadata = serde_json::to_string(&ReleaseMetadata::current(
            ComponentKind::Cli,
            env!("CARGO_PKG_VERSION"),
        ))
        .unwrap();
        std::fs::write(&source, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
        config.terminal_host_executable = root.join("vibe-terminal-host");
        config = config.with_tool_programs(None, Some((scripted_claude(&root), home.clone())));

        let server = ServiceServer::bind(Arc::new(transport), &config)
            .await
            .unwrap();
        // An existing enabled record (e.g. from before ADR0381) keeps being maintained.
        server
            .state
            .configure_claude_integration(ClaudeIntegrationConfigure {
                home: home.to_string_lossy().into_owned(),
                enabled: true,
                expected_revision: 0,
            })
            .await
            .unwrap();
        server.state.reconcile_claude_integrations().await;

        let versions = std::fs::read_dir(state_root.join("claude-hook"))
            .unwrap()
            .count();
        assert_eq!(versions, expected_versions, "agents payload: {agents}");
        assert_eq!(
            ClaudeHookInstaller::new(&home).configuration().unwrap(),
            ClaudeHookConfiguration::Configured
        );
    }
}

/// A bound Service whose Claude default Home is `root/claude` and whose helper passes the
/// release check, without registering any Home.
async fn claude_launch_server(
    directory: &tempfile::TempDir,
    transport: vibe_platform::macos::MacOsLocalTransport,
    mut config: ServiceConfig,
) -> (ServiceServer, PathBuf) {
    let root = directory.path().canonicalize().unwrap();
    let home = root.join("claude");
    std::fs::create_dir_all(&home).unwrap();
    let metadata = serde_json::to_string(&ReleaseMetadata::current(
        ComponentKind::Cli,
        env!("CARGO_PKG_VERSION"),
    ))
    .unwrap();
    let source = root.join("vibe-keeper");
    std::fs::write(&source, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
    config.terminal_host_executable = root.join("vibe-terminal-host");
    config = config.with_tool_programs(None, Some((source, home.clone())));
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    (server, home)
}

#[tokio::test]
async fn vibe_started_claude_gets_private_launch_hooks_without_touching_default_home() {
    let (directory, transport, config) = isolated_transport_and_config();
    let (server, home) = claude_launch_server(&directory, transport, config).await;
    let state = &server.state;
    state.reconcile_claude_integrations().await;
    let path = state
        .claude_launch_settings()
        .await
        .expect("launch settings");
    assert!(path.starts_with(state.state_root.as_path()));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        document["env"][vibe_integrations::CLAUDE_LAUNCH_HOOK_SCOPE_ENV],
        vibe_integrations::CLAUDE_LAUNCH_HOOK_SCOPE
    );
    let command = document["hooks"]["Stop"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(command.contains("--integration-id vibe-keeper"));
    assert!(command.contains("--service-endpoint-hex"));
    assert!(command.ends_with("--hook-source launch"));
    assert!(
        !home.join("settings.json").exists(),
        "default Home untouched"
    );

    let launch = |tool, arguments: &[&str]| vibe_platform::NativeSessionLaunch {
        arguments: arguments.iter().map(ToString::to_string).collect(),
        tool,
        executable: PathBuf::from("/usr/bin/true"),
        home: home.clone(),
        directory: home.clone(),
    };
    let settings = path.to_string_lossy().into_owned();
    let mut claude = launch(vibe_protocol::ToolKind::Claude, &["--resume", "abc"]);
    state.inject_claude_launch_hooks(&mut claude).await;
    assert_eq!(
        claude.arguments,
        ["--settings", &settings, "--resume", "abc"]
    );
    state.inject_claude_launch_hooks(&mut claude).await;
    assert_eq!(claude.arguments.len(), 4, "idempotent");
    let mut own = launch(vibe_protocol::ToolKind::Claude, &["--settings=mine.json"]);
    state.inject_claude_launch_hooks(&mut own).await;
    assert_eq!(own.arguments, ["--settings=mine.json"]);
    let mut codex = launch(vibe_protocol::ToolKind::Codex, &["resume"]);
    state.inject_claude_launch_hooks(&mut codex).await;
    assert_eq!(codex.arguments, ["resume"]);
}

#[tokio::test]
async fn vibe_started_pi_gets_the_private_extension_with_the_verified_helper() {
    // ADR0389: the same release-checked helper is embedded; nothing in the pi home changes.
    let (directory, transport, config) = isolated_transport_and_config();
    let (server, home) = claude_launch_server(&directory, transport, config).await;
    let state = &server.state;
    let launch = |tool, arguments: &[&str]| vibe_platform::NativeSessionLaunch {
        arguments: arguments.iter().map(ToString::to_string).collect(),
        tool,
        executable: PathBuf::from("/usr/bin/true"),
        home: home.clone(),
        directory: home.clone(),
    };
    let mut pi = launch(vibe_protocol::ToolKind::Pi, &["--session", "abc"]);
    state.inject_pi_launch_extension(&mut pi).await;
    let path = PathBuf::from(&pi.arguments[1]);
    assert_eq!(pi.arguments[0], "-e");
    assert_eq!(&pi.arguments[2..], ["--session", "abc"]);
    assert!(path.starts_with(state.state_root.as_path()));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let source = std::fs::read_to_string(&path).unwrap();
    assert!(source.contains("\"pi-hook\",\"event\",\"--service-endpoint-hex\""));
    assert!(source.contains(&format!(
        "const HELPER: string = {};",
        serde_json::to_string(&state.staged_hook_helper().await.unwrap()).unwrap()
    )));
    state.inject_pi_launch_extension(&mut pi).await;
    assert_eq!(pi.arguments.len(), 4, "idempotent");
    let mut claude = launch(vibe_protocol::ToolKind::Claude, &[]);
    state.inject_pi_launch_extension(&mut claude).await;
    assert!(claude.arguments.is_empty());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn vibe_started_agy_adds_a_private_hook_directory_only_when_it_sorts_after() {
    // ADR0401: `--add-dir` with `.agents/hooks.json`; agy's cwd stays the launch directory.
    let (directory, transport, config) = isolated_transport_and_config();
    let (server, home) = claude_launch_server(&directory, transport, config).await;
    let state = &server.state;
    let launch = |tool, directory: PathBuf| vibe_platform::NativeSessionLaunch {
        arguments: vec!["--model".to_owned(), "m".to_owned()],
        tool,
        executable: PathBuf::from("/usr/bin/true"),
        home: home.clone(),
        directory,
    };
    let mut agy = launch(vibe_protocol::ToolKind::Antigravity, home.clone());
    state.inject_agy_launch_hooks(&mut agy).await;
    assert_eq!(agy.arguments[0], "--add-dir");
    assert_eq!(&agy.arguments[2..], ["--model", "m"]);
    let hooks = PathBuf::from(&agy.arguments[1]);
    assert!(vibe_integrations::agy_hooks_directory_sorts_after(
        &hooks, &home
    ));
    let file = hooks.join(".agents").join("hooks.json");
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let document: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let command = document["vibe-keeper"]["Stop"][0]["command"]
        .as_str()
        .unwrap();
    let helper = state.staged_hook_helper().await.unwrap();
    assert!(command.starts_with(&format!(
        "exec '{}' 'agy-hook' 'event' '--service-endpoint-hex' ",
        helper.display()
    )));
    state.inject_agy_launch_hooks(&mut agy).await;
    assert_eq!(agy.arguments.len(), 4, "idempotent");
    // Every candidate would sort before this directory, so agy starts unchanged.
    let mut late = launch(
        vibe_protocol::ToolKind::Antigravity,
        PathBuf::from("/zzzz-vibe-agy-late"),
    );
    state.inject_agy_launch_hooks(&mut late).await;
    assert_eq!(late.arguments, ["--model", "m"]);
    let mut pi = launch(vibe_protocol::ToolKind::Pi, home.clone());
    state.inject_agy_launch_hooks(&mut pi).await;
    assert_eq!(pi.arguments, ["--model", "m"]);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn agy_starts_through_the_users_shell_except_for_saved_configurations() {
    // ADR0561: until the shell is known to run this very executable, agy starts by name there.
    for follow in [false, true] {
        let (directory, transport, config) = isolated_transport_and_config();
        let agy = PathBuf::from("/usr/bin/true");
        let config = config
            .with_shell_login_env_warmup(follow)
            .with_launch_only_programs(Some((agy.clone(), directory.path().join("agy"))), None);
        let (server, home) = claude_launch_server(&directory, transport, config).await;
        let launch = |executable: PathBuf| vibe_platform::NativeSessionLaunch {
            arguments: vec!["--conversation".to_owned()],
            tool: vibe_protocol::ToolKind::Antigravity,
            executable,
            home: home.clone(),
            directory: home.clone(),
        };
        let mut plain = launch(agy.clone());
        server.state.inject_agy_launch_hooks(&mut plain).await;
        let launcher = server.state.state_root.join("agy-shell-launcher/agy");
        assert_eq!(plain.executable, if follow { launcher } else { agy });
        assert_eq!(plain.arguments[0], "--add-dir");
        // Injecting twice (continuations do) changes nothing.
        let once = plain.clone();
        server.state.inject_agy_launch_hooks(&mut plain).await;
        assert_eq!(plain.executable, once.executable);
        assert_eq!(plain.arguments, once.arguments);

        let saved = PathBuf::from("/private/agy-model-configs/id/agy");
        let mut configured = launch(saved.clone());
        server.state.inject_agy_launch_hooks(&mut configured).await;
        assert_eq!(configured.executable, saved);
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn two_services_never_share_or_overwrite_the_temporary_agy_hook_directory() {
    // ADR0425: another Service of the same user (development build, probe, test) must not
    // rewrite the installed Service's Hook commands in the shared temporary directory.
    let shared = std::env::temp_dir().join(vibe_integrations::AGY_HOOKS_DIRECTORY);
    let mut directories = Vec::new();
    let mut keep = Vec::new();
    for _ in 0..2 {
        let (directory, transport, config) = isolated_transport_and_config();
        let (server, home) = claude_launch_server(&directory, transport, config).await;
        let mut agy = vibe_platform::NativeSessionLaunch {
            arguments: Vec::new(),
            tool: vibe_protocol::ToolKind::Antigravity,
            executable: PathBuf::from("/usr/bin/true"),
            home: home.clone(),
            directory: home,
        };
        server.state.inject_agy_launch_hooks(&mut agy).await;
        assert_eq!(agy.arguments[0], "--add-dir");
        let hooks = PathBuf::from(&agy.arguments[1]);
        assert_eq!(
            hooks.file_name().unwrap(),
            vibe_integrations::AGY_HOOKS_DIRECTORY
        );
        assert!(
            hooks
                .parent()
                .and_then(|parent| parent.file_name())
                .is_some_and(|name| name.to_string_lossy().starts_with("vibe-keeper-"))
        );
        assert_ne!(hooks, shared);
        assert_ne!(
            hooks.canonicalize().unwrap(),
            shared.canonicalize().unwrap_or_default()
        );
        directories.push(hooks);
        keep.push((directory, server));
    }
    assert_ne!(directories[0], directories[1]);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn agy_global_plugin_is_installed_confirmed_refreshed_and_never_replaces_a_foreign_one() {
    // ADR0402: agy's own `plugin install/uninstall` (a stand-in script here) move the source in
    // and out of `~/.gemini/config/plugins`; every change is confirmed by reading it back.
    let (directory, transport, config) = isolated_transport_and_config();
    let root = directory.path().canonicalize().unwrap();
    let agy_home = root.join(".gemini").join("antigravity-cli");
    std::fs::create_dir_all(&agy_home).unwrap();
    let agy = root.join("agy");
    std::fs::write(
        &agy,
        "#!/bin/sh\nset -e\nroot=\"$(dirname \"$0\")/.gemini/config/plugins\"\n[ \"$1\" = plugin ] || exit 2\ncase \"$2\" in\n  install) mkdir -p \"$root\"; rm -rf \"$root/vibe-keeper\"; cp -R \"$3\" \"$root/vibe-keeper\" ;;\n  uninstall) rm -rf \"$root/$3\" ;;\n  *) exit 2 ;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = config.with_launch_only_programs(Some((agy, agy_home.clone())), None);
    let (server, _) = claude_launch_server(&directory, transport, config).await;
    let state = &server.state;
    let installed = root.join(".gemini/config/plugins/vibe-keeper");

    let off = state.agy_integration_status(None).await.unwrap();
    assert_eq!(off.state, vibe_protocol::AgyIntegrationState::NotInstalled);
    assert_eq!(off.error, None);
    assert_eq!(
        off.plugin_path.as_deref(),
        Some(installed.to_str().unwrap())
    );
    let source = PathBuf::from(off.manual_source.unwrap());
    assert!(source.starts_with(state.state_root.as_path()));

    let on = state
        .configure_agy_integration(vibe_protocol::AgyIntegrationConfigure { enabled: true })
        .await
        .unwrap();
    assert_eq!(on.state, vibe_protocol::AgyIntegrationState::Installed);
    assert_eq!(on.error, None);
    let hooks = std::fs::read_to_string(installed.join("hooks.json")).unwrap();
    assert!(hooks.contains("'agy-hook' 'event' '--role' 'global' '--service-endpoint-hex'"));

    // Older Hooks (another helper or endpoint) are reinstalled when the state is read.
    std::fs::write(installed.join("hooks.json"), "{}").unwrap();
    let refreshed = state.agy_integration_status(None).await.unwrap();
    assert_eq!(
        refreshed.state,
        vibe_protocol::AgyIntegrationState::Installed
    );
    assert_eq!(
        std::fs::read_to_string(installed.join("hooks.json")).unwrap(),
        hooks
    );

    let disabled = state
        .configure_agy_integration(vibe_protocol::AgyIntegrationConfigure { enabled: false })
        .await
        .unwrap();
    assert_eq!(
        disabled.state,
        vibe_protocol::AgyIntegrationState::NotInstalled
    );
    assert!(!installed.exists());

    // A plugin someone else wrote under the same name is never replaced or removed.
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(
        installed.join("plugin.json"),
        r#"{"name":"vibe-keeper","description":"mine"}"#,
    )
    .unwrap();
    let conflict = state.agy_integration_status(None).await.unwrap();
    assert_eq!(conflict.state, vibe_protocol::AgyIntegrationState::Conflict);
    for enabled in [true, false] {
        let refused = state
            .configure_agy_integration(vibe_protocol::AgyIntegrationConfigure { enabled })
            .await
            .unwrap();
        assert_eq!(refused.state, vibe_protocol::AgyIntegrationState::Conflict);
        assert_eq!(
            refused.error,
            Some(vibe_protocol::AgyIntegrationError::ForeignPlugin)
        );
    }
    assert!(
        std::fs::read_to_string(installed.join("plugin.json"))
            .unwrap()
            .contains("mine")
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn agy_shell_environment_stages_launch_hooks_and_status_reports_unintegrated_processes() {
    use std::collections::HashMap;
    use vibe_platform::{AGY_EXECUTABLE_ENV, AGY_LAUNCH_HOOKS_DIR_ENV};
    let (directory, transport, config) = isolated_transport_and_config();
    let root = directory.path().canonicalize().unwrap();
    let agy_home = root.join(".gemini").join("antigravity-cli");
    std::fs::create_dir_all(&agy_home).unwrap();
    let agy = root.join("agy");
    std::fs::write(&agy, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = config.with_launch_only_programs(Some((agy.clone(), agy_home)), None);
    let (server, _) = claude_launch_server(&directory, transport, config).await;
    let state = &server.state;

    let env: HashMap<String, String> = state.agy_shell_environment().await.into_iter().collect();
    let hooks_dir = PathBuf::from(env.get(AGY_LAUNCH_HOOKS_DIR_ENV).expect("hooks dir env"));
    let executable = PathBuf::from(env.get(AGY_EXECUTABLE_ENV).expect("executable env"));
    assert!(hooks_dir.is_absolute());
    assert_eq!(executable, agy);
    let hooks_json = std::fs::read_to_string(hooks_dir.join(".agents/hooks.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&hooks_json).unwrap();
    assert!(parsed["vibe-keeper"]["SessionStart"].is_array());
    assert!(parsed["vibe-keeper"]["PreInvocation"].is_array());
    assert!(parsed["vibe-keeper"]["Stop"].is_array());

    let status = state.agy_integration_status(None).await.unwrap();
    assert_eq!(
        status.state,
        vibe_protocol::AgyIntegrationState::NotInstalled
    );
    assert!(status.unintegrated_processes.is_some());
    let round_trip: vibe_protocol::AgyIntegrationStatus =
        serde_json::from_value(serde_json::to_value(&status).unwrap()).unwrap();
    assert_eq!(
        round_trip.unintegrated_processes,
        status.unintegrated_processes
    );
}

#[tokio::test]
async fn external_classification_needs_default_home_disabled_integration_and_no_host() {
    let (directory, transport, config) = isolated_transport_and_config();
    let (server, home) = claude_launch_server(&directory, transport, config).await;
    let state = &server.state;
    let me = vibe_platform::process_identity(std::process::id())
        .await
        .unwrap();
    let digest = vibe_integrations::session_home_digest(&home.canonicalize().unwrap());
    let session: vibe_protocol::ToolSessionId =
        format!("claude:{digest}:00000000-0000-4000-8000-000000000001")
            .parse()
            .unwrap();
    let other_digest = vibe_integrations::session_home_digest(Path::new("/private/other-home"));
    let other: vibe_protocol::ToolSessionId =
        format!("claude:{other_digest}:00000000-0000-4000-8000-000000000001")
            .parse()
            .unwrap();
    assert!(state.claude_external_unintegrated(&session, me).await);
    assert!(
        !state.claude_external_unintegrated(&other, me).await,
        "private Home"
    );

    // A running built-in terminal Host above the process makes it a built-in session.
    let parent_pid = nix::unistd::getppid().as_raw().unsigned_abs();
    let parent = vibe_platform::process_identity(parent_pid).await.unwrap();
    let set_state = |state_value| {
        let database = state.database.lock().unwrap();
        let repository = TerminalRepository::new(&database);
        for terminal in repository.list().unwrap() {
            repository
                .update_state(terminal.terminal_id, terminal.revision, state_value)
                .unwrap();
        }
    };
    {
        let database = state.database.lock().unwrap();
        TerminalRepository::new(&database)
            .create_with_host(&vibe_storage::NewTerminal {
                terminal_id: vibe_protocol::TerminalId::new(),
                host_generation: vibe_protocol::HostGeneration::new(),
                backend: TerminalBackend::ManagedHost,
                endpoint: "test".into(),
                process_id: Some(parent.process_id),
                process_started_at: Some(parent.started_at),
                display_name: "test".into(),
                working_directory: "/tmp".into(),
                command: "zsh".into(),
            })
            .unwrap();
    }
    set_state(TerminalState::Running);
    assert!(
        !state.claude_external_unintegrated(&session, me).await,
        "built-in"
    );
    set_state(TerminalState::Ended);
    assert!(state.claude_external_unintegrated(&session, me).await);

    let status = state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home: home.to_string_lossy().into_owned(),
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    assert!(status.enabled);
    assert!(
        !state.claude_external_unintegrated(&session, me).await,
        "external integration enabled"
    );
}

#[tokio::test]
async fn pi_global_extension_is_written_only_on_request_refreshed_and_never_clobbers_user_files() {
    // ADR0392: nothing is written until the user enables it; only Vibe's own file is managed.
    use vibe_protocol::{PiIntegrationConfigure, PiIntegrationError, PiIntegrationState};
    let (directory, transport, config) = isolated_transport_and_config();
    let pi_home = directory.path().canonicalize().unwrap().join("pi-agent");
    let config = config.with_launch_only_programs(
        None,
        Some((PathBuf::from("/usr/bin/true"), pi_home.clone())),
    );
    let (server, _) = claude_launch_server(&directory, transport, config).await;
    let state = &server.state;
    let extension = pi_home.join("extensions").join("vibe-keeper.ts");

    let initial = state.pi_integration_status(None).await.unwrap();
    assert_eq!(initial.state, PiIntegrationState::NotInstalled);
    assert_eq!(initial.error, None);
    assert!(
        !pi_home.exists(),
        "reading the status never writes into the pi home"
    );
    assert_eq!(
        initial.extension_path.as_deref(),
        Some(extension.to_str().unwrap())
    );
    assert!(
        initial.unintegrated_processes.is_some(),
        "macOS counts interactive pi"
    );
    let manual = PathBuf::from(initial.manual_source.unwrap());
    assert!(manual.starts_with(state.state_root.as_path()));
    let global = std::fs::read_to_string(&manual).unwrap();
    assert!(global.contains(r#"const ROLE: string = "global";"#));

    let enabled = state
        .configure_pi_integration(PiIntegrationConfigure { enabled: true })
        .await
        .unwrap();
    assert_eq!(enabled.state, PiIntegrationState::Installed);
    assert_eq!(std::fs::read_to_string(&extension).unwrap(), global);
    assert_eq!(
        std::fs::metadata(&extension).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // An older Vibe file (e.g. after an app update moved the helper) is refreshed on read.
    std::fs::write(&extension, "// Generated by Vibe Keeper (old)\n").unwrap();
    let refreshed = state.pi_integration_status(None).await.unwrap();
    assert_eq!(refreshed.state, PiIntegrationState::Installed);
    assert_eq!(std::fs::read_to_string(&extension).unwrap(), global);

    let disabled = state
        .configure_pi_integration(PiIntegrationConfigure { enabled: false })
        .await
        .unwrap();
    assert_eq!(disabled.state, PiIntegrationState::NotInstalled);
    assert!(!extension.exists());

    std::fs::write(&extension, "export default function mine() {}\n").unwrap();
    let conflict = state
        .configure_pi_integration(PiIntegrationConfigure { enabled: true })
        .await
        .unwrap();
    assert_eq!(conflict.state, PiIntegrationState::Conflict);
    assert_eq!(conflict.error, Some(PiIntegrationError::ForeignFile));
    let removal = state
        .configure_pi_integration(PiIntegrationConfigure { enabled: false })
        .await
        .unwrap();
    assert_eq!(removal.error, Some(PiIntegrationError::ForeignFile));
    assert_eq!(
        std::fs::read_to_string(&extension).unwrap(),
        "export default function mine() {}\n"
    );
}

#[cfg(target_os = "macos")]
async fn pi_agy_test_server(
    directory: &tempfile::TempDir,
    transport: vibe_platform::macos::MacOsLocalTransport,
    config: ServiceConfig,
) -> (ServiceServer, PathBuf, PathBuf, PathBuf) {
    let root = directory.path().canonicalize().unwrap();
    let agy_home = root.join(".gemini").join("antigravity-cli");
    std::fs::create_dir_all(&agy_home).unwrap();
    let agy = root.join("agy");
    std::fs::write(
        &agy,
        "#!/bin/sh\nset -e\nroot=\"$(dirname \"$0\")/.gemini/config/plugins\"\n[ \"$1\" = plugin ] || exit 2\ncase \"$2\" in\n  install) mkdir -p \"$root\"; rm -rf \"$root/vibe-keeper\"; cp -R \"$3\" \"$root/vibe-keeper\" ;;\n  uninstall) rm -rf \"$root/$3\" ;;\n  *) exit 2 ;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let pi_home = root.join("pi-agent");
    let config = config.with_launch_only_programs(
        Some((agy, agy_home)),
        Some((PathBuf::from("/usr/bin/true"), pi_home.clone())),
    );
    let (server, _) = claude_launch_server(directory, transport, config).await;
    let pi_extension = pi_home.join("extensions").join("vibe-keeper.ts");
    let agy_installed = root.join(".gemini/config/plugins/vibe-keeper");
    (server, pi_home, pi_extension, agy_installed)
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn reconcile_and_concurrent_status_refresh_outdated_pi_and_agy_without_races() {
    let (directory, transport, config) = isolated_transport_and_config();
    let (server, pi_home, pi_extension, agy_installed) =
        pi_agy_test_server(&directory, transport, config).await;
    let state = &server.state;

    // NotInstalled: reconcile never auto-installs or writes user directories.
    state.reconcile_pi_integration().await;
    state.reconcile_agy_integration().await;
    assert!(!pi_home.exists());
    assert!(!agy_installed.exists());

    // Foreign files/plugins: reconcile never overwrites or removes them.
    std::fs::create_dir_all(pi_extension.parent().unwrap()).unwrap();
    std::fs::write(&pi_extension, "export default function custom() {}\n").unwrap();
    std::fs::create_dir_all(&agy_installed).unwrap();
    std::fs::write(
        agy_installed.join("plugin.json"),
        r#"{"name":"vibe-keeper","description":"foreign"}"#,
    )
    .unwrap();
    state.reconcile_pi_integration().await;
    state.reconcile_agy_integration().await;
    assert_eq!(
        std::fs::read_to_string(&pi_extension).unwrap(),
        "export default function custom() {}\n"
    );
    assert!(
        std::fs::read_to_string(agy_installed.join("plugin.json"))
            .unwrap()
            .contains("foreign")
    );
    std::fs::remove_file(&pi_extension).unwrap();
    std::fs::remove_dir_all(&agy_installed).unwrap();

    let pi_on = state
        .configure_pi_integration(vibe_protocol::PiIntegrationConfigure { enabled: true })
        .await
        .unwrap();
    let agy_on = state
        .configure_agy_integration(vibe_protocol::AgyIntegrationConfigure { enabled: true })
        .await
        .unwrap();
    assert_eq!(pi_on.state, vibe_protocol::PiIntegrationState::Installed);
    assert_eq!(agy_on.state, vibe_protocol::AgyIntegrationState::Installed);
    let expected_pi = std::fs::read_to_string(&pi_extension).unwrap();
    let expected_agy = std::fs::read_to_string(agy_installed.join("hooks.json")).unwrap();

    // Outdated: background reconcile updates both immediately.
    std::fs::write(&pi_extension, "// Generated by Vibe Keeper (stale)\n").unwrap();
    std::fs::write(agy_installed.join("hooks.json"), "{}").unwrap();
    state.reconcile_pi_integration().await;
    state.reconcile_agy_integration().await;
    assert_eq!(std::fs::read_to_string(&pi_extension).unwrap(), expected_pi);
    assert_eq!(
        std::fs::read_to_string(agy_installed.join("hooks.json")).unwrap(),
        expected_agy
    );

    // Concurrent status reads against outdated files (and missing source copies) all succeed.
    std::fs::write(&pi_extension, "// Generated by Vibe Keeper (stale-2)\n").unwrap();
    std::fs::write(agy_installed.join("hooks.json"), "{}").unwrap();
    let _ = std::fs::remove_file(
        state
            .state_root
            .join("pi-launch-extension")
            .join("vibe-keeper-global.ts"),
    );
    let _ = std::fs::remove_file(
        state
            .state_root
            .join("agy-plugin")
            .join(vibe_integrations::AGY_PLUGIN_NAME)
            .join("hooks.json"),
    );
    let (p1, p2, p3, p4) = tokio::join!(
        state.pi_integration_status(None),
        state.pi_integration_status(None),
        state.pi_integration_status(None),
        state.pi_integration_status(None),
    );
    for result in [p1, p2, p3, p4] {
        let status = result.unwrap();
        assert_eq!(status.state, vibe_protocol::PiIntegrationState::Installed);
        assert_eq!(status.error, None);
    }
    let (a1, a2, a3, a4) = tokio::join!(
        state.agy_integration_status(None),
        state.agy_integration_status(None),
        state.agy_integration_status(None),
        state.agy_integration_status(None),
    );
    for result in [a1, a2, a3, a4] {
        let status = result.unwrap();
        assert_eq!(status.state, vibe_protocol::AgyIntegrationState::Installed);
        assert_eq!(status.error, None);
    }
    assert_eq!(std::fs::read_to_string(&pi_extension).unwrap(), expected_pi);
    assert_eq!(
        std::fs::read_to_string(agy_installed.join("hooks.json")).unwrap(),
        expected_agy
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn claude_helper_cleanup_keeps_helpers_referenced_by_pi_and_agy_integrations() {
    let (directory, transport, mut config) = isolated_transport_and_config();
    let root = directory.path().canonicalize().unwrap();
    let state_root = config.state_root.clone();
    std::fs::create_dir_all(&state_root).unwrap();
    let home = root.join("claude");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("active-agents.json"), "[]").unwrap();

    let source = root.join(vibe_platform::bundled_hook_name());
    let mut old_helpers = Vec::new();
    for old in [
        b"old-pi".as_slice(),
        b"old-agy",
        b"old-unused",
        b"old-fallback",
    ] {
        std::fs::write(&source, old).unwrap();
        old_helpers.push(vibe_platform::stage_claude_hook(&source, &state_root).unwrap());
    }
    let metadata = serde_json::to_string(&ReleaseMetadata::current(
        ComponentKind::Cli,
        env!("CARGO_PKG_VERSION"),
    ))
    .unwrap();
    std::fs::write(&source, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();

    let pi_home = root.join("pi-agent");
    let pi_extension = pi_home.join("extensions").join("vibe-keeper.ts");
    std::fs::create_dir_all(pi_extension.parent().unwrap()).unwrap();
    std::fs::write(
        &pi_extension,
        format!(
            "// Generated by Vibe Keeper\nconst HELPER = {:?};\n",
            old_helpers[0].to_string_lossy()
        ),
    )
    .unwrap();

    let agy_home = root.join(".gemini").join("antigravity-cli");
    std::fs::create_dir_all(&agy_home).unwrap();
    let agy_plugin = root.join(".gemini/config/plugins/vibe-keeper");
    std::fs::create_dir_all(&agy_plugin).unwrap();
    std::fs::write(
        agy_plugin.join("hooks.json"),
        format!(r#"{{"cmd":"exec '{}'"}}"#, old_helpers[1].to_string_lossy()),
    )
    .unwrap();
    let agy = root.join("agy");
    std::fs::write(&agy, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();

    config.terminal_host_executable = root.join("vibe-terminal-host");
    config = config
        .with_tool_programs(None, Some((scripted_claude(&root), home.clone())))
        .with_launch_only_programs(
            Some((agy, agy_home)),
            Some((PathBuf::from("/usr/bin/true"), pi_home)),
        );

    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    server
        .state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home: home.to_string_lossy().into_owned(),
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    server.state.reconcile_claude_integrations().await;

    assert!(old_helpers[0].exists(), "pi-referenced helper is retained");
    assert!(old_helpers[1].exists(), "agy-referenced helper is retained");
    let remaining = std::fs::read_dir(state_root.join("claude-hook"))
        .unwrap()
        .count();
    // current + pi-referenced + agy-referenced + 1 fallback (one of old-unused/old-fallback pruned)
    assert_eq!(remaining, 4);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn claude_helper_cleanup_defers_while_agy_or_pi_presence_is_active() {
    let (directory, transport, mut config) = isolated_transport_and_config();
    let root = directory.path().canonicalize().unwrap();
    let state_root = config.state_root.clone();
    std::fs::create_dir_all(&state_root).unwrap();
    let home = root.join("claude");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("active-agents.json"), "[]").unwrap();

    let source = root.join(vibe_platform::bundled_hook_name());
    let mut old_helpers = Vec::new();
    for old in [b"old-1".as_slice(), b"old-2", b"old-3"] {
        std::fs::write(&source, old).unwrap();
        old_helpers.push(vibe_platform::stage_claude_hook(&source, &state_root).unwrap());
    }
    let metadata = serde_json::to_string(&ReleaseMetadata::current(
        ComponentKind::Cli,
        env!("CARGO_PKG_VERSION"),
    ))
    .unwrap();
    std::fs::write(&source, format!("#!/bin/sh\nprintf '%s\\n' '{metadata}'\n")).unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();

    let agy_home = root.join("antigravity-cli");
    std::fs::create_dir_all(&agy_home).unwrap();
    let agy = root.join("agy");
    std::fs::write(&agy, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let pi_home = root.join("pi-agent");
    std::fs::create_dir_all(&pi_home).unwrap();

    config.terminal_host_executable = root.join("vibe-terminal-host");
    config = config
        .with_tool_programs(None, Some((scripted_claude(&root), home.clone())))
        .with_launch_only_programs(
            Some((agy, agy_home.clone())),
            Some((PathBuf::from("/usr/bin/true"), pi_home)),
        );
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .unwrap();
    server
        .state
        .configure_claude_integration(ClaudeIntegrationConfigure {
            home: home.to_string_lossy().into_owned(),
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();

    // Active agy presence lock defers helper pruning so running external tools keep their helper.
    let agy_lock = vibe_platform::acquire_presence_lock(
        &agy_home.join("presence"),
        "a0000002-0002-4000-8000-000000000002",
        b"",
    )
    .unwrap();
    server.state.reconcile_claude_integrations().await;
    assert_eq!(
        std::fs::read_dir(state_root.join("claude-hook"))
            .unwrap()
            .count(),
        4
    );
    drop(agy_lock);

    // Active pi presence lock also defers helper pruning.
    let pi_lock = vibe_platform::acquire_presence_lock(
        &state_root.join(vibe_integrations::PI_PRESENCE_DIRECTORY),
        "01a1f6fa-496c-76d9-8478-576bcf870fc7",
        b"",
    )
    .unwrap();
    server.state.reconcile_claude_integrations().await;
    assert_eq!(
        std::fs::read_dir(state_root.join("claude-hook"))
            .unwrap()
            .count(),
        4
    );
    drop(pi_lock);

    // Once all Claude, agy, and pi sessions are idle, obsolete helpers prune down to current + 1 fallback.
    server.state.reconcile_claude_integrations().await;
    assert_eq!(
        std::fs::read_dir(state_root.join("claude-hook"))
            .unwrap()
            .count(),
        2
    );
}
