use super::*;
use std::path::PathBuf;

#[tokio::test]
async fn invalid_launch_inputs_and_executable_failures_release_grants_without_creating_homes() {
    let upstream = Fake::new(Mode::Json).await;
    let limits = Limits {
        grants: 1,
        ..Limits::default()
    };
    let gateway = gateway(&[&upstream], WireApi::Responses, limits, vec![]).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let executable = work.join("synthetic-script");
    std::fs::write(&executable, "synthetic script that must not execute").unwrap();
    for mode in 0..4 {
        let spec = CodexLaunchSpec {
            executable: if mode == 0 {
                work.join("missing-native")
            } else {
                executable.clone()
            },
            working_directory: if mode == 1 {
                PathBuf::from("relative")
            } else {
                work.clone()
            },
            user_home: work.clone(),
            model: if mode == 2 {
                String::new()
            } else {
                SYNTHETIC_NATIVE_MODEL.to_owned()
            },
            catalog: synthetic_catalog(&gateway),
            operation: vibe_protocol::OperationId::new(),
        };
        assert!(
            gateway
                .prepare_codex_launch(
                    vibe_platform::ModelConfigFiles::new(work.join("configs")),
                    spec
                )
                .await
                .is_err()
        );
        assert_eq!(gateway.stats().grants, 0);
        assert!(!work.join("configs").exists());
    }
    let grant = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    assert_eq!(gateway.stats().grants, 1);
    drop(grant);
    assert_eq!(upstream.count(), 0);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn failed_effective_configuration_and_probe_revoke_and_close_the_owned_pipe() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let upstream = Fake::new(Mode::Json).await;
    let limits = Limits {
        grants: 1,
        ..Limits::default()
    };
    let gateway = gateway(&[&upstream], WireApi::Responses, limits, vec![]).await;
    for rejected in [false, true] {
        let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
        let (ours, theirs) = tokio::io::duplex(4096);
        let connection = CodexStdioConnection::test_stream(ours, lease);
        let config = vibe_integrations::CodexRoutingConfig::new(
            CODEX_ROUTING_VERSION,
            "synthetic-model",
            gateway.address(),
            uuid::Uuid::new_v4(),
        )
        .unwrap();
        let native = async {
            let (reader, mut writer) = tokio::io::split(theirs);
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let init: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(init["method"], "initialize");
            writer
                .write_all(
                    format!("{}\n", serde_json::json!({"id":init["id"],"result":{}})).as_bytes(),
                )
                .await
                .unwrap();
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&line).unwrap()["method"],
                "initialized"
            );
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let read: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(read["method"], "config/read");
            let response = if rejected {
                serde_json::json!({"id":read["id"],"error":{"code":-32600,"message":"synthetic failure"}})
            } else {
                serde_json::json!({"id":read["id"],"result":{"config":{"model":"unexpected-model"}}})
            };
            writer
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            line.clear();
            assert_eq!(reader.read_line(&mut line).await.unwrap(), 0);
        };
        let (result, ()) = tokio::join!(
            super::super::super::native_launch::initialize(connection, &config, "/synthetic"),
            native
        );
        assert_eq!(
            result.unwrap_err(),
            if rejected {
                CodexLaunchError::ProbeFailed
            } else {
                CodexLaunchError::EffectiveConfiguration
            }
        );
        assert_eq!(gateway.stats().grants, 0);
    }
    assert_eq!(upstream.count(), 0);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn capability_sources_must_match_every_responses_route_before_files_or_grants() {
    let first = Fake::new(Mode::Json).await;
    let second = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&first, &second],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    for mode in 0..6 {
        let mut profiles = synthetic_profiles(&gateway);
        match mode {
            0 => profiles[0].source.revision += 1,
            1 => profiles[0].source.config += 1,
            2 => profiles[0].source.model = "different-upstream".to_owned(),
            3 => profiles[0].source.route = 99,
            4 => {
                profiles.pop();
            }
            _ => {
                for profile in &mut profiles {
                    profile.images = true;
                }
            }
        }
        let catalog = vibe_integrations::CodexRoutingCatalog::compile(
            CODEX_ROUTING_VERSION,
            SYNTHETIC_NATIVE_MODEL,
            profiles,
        )
        .unwrap();
        let result = gateway
            .prepare_codex_launch(
                vibe_platform::ModelConfigFiles::new(work.join("configs")),
                CodexLaunchSpec {
                    executable: work.join("must-not-execute"),
                    working_directory: work.clone(),
                    user_home: work.clone(),
                    model: SYNTHETIC_NATIVE_MODEL.to_owned(),
                    catalog,
                    operation: vibe_protocol::OperationId::new(),
                },
            )
            .await;
        assert_eq!(result.unwrap_err(), CodexLaunchError::InvalidPlan);
        assert!(!work.join("configs").exists());
        assert_eq!(gateway.stats().grants, 0);
    }
    assert_eq!(first.count() + second.count(), 0);
    gateway.shutdown().await;
    first.close().await;
    second.close().await;
}
