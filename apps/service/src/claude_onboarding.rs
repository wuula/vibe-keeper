//! Reuse only observed UI onboarding from this saved profile's registered homes.
use super::ServiceState;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use vibe_protocol::{ConversationLaunchError as LaunchError, OperationId, ToolKind};

impl ServiceState {
    pub(super) async fn materialize_claude_launch_home(
        &self,
        operation: OperationId,
        config_id: uuid::Uuid,
        config: &str,
        directory: &Path,
    ) -> Result<PathBuf, LaunchError> {
        let launches = self
            .model_config_catalog()
            .map_err(|_| LaunchError::ModelConfigUnavailable)?
            .launches
            .into_iter()
            .rev()
            .filter(|launch| {
                launch.summary.tool == ToolKind::Claude && launch.summary.config_id == config_id
            })
            .take(16)
            .map(|launch| launch.home_digest)
            .collect::<Vec<_>>();
        let files = self.model_config_files.clone();
        let config = zeroize::Zeroizing::new(config.to_owned());
        let directory = directory.to_owned();
        tokio::task::spawn_blocking(move || {
            // Optional preference discovery may fail closed to native onboarding.
            // Materialization below independently validates every target directory.
            let homes: HashMap<_, _> = files
                .homes(ToolKind::Claude)
                .unwrap_or_default()
                .into_iter()
                .map(|home| (vibe_integrations::session_home_digest(&home), home))
                .collect();
            let candidates = launches
                .into_iter()
                .filter_map(|digest| homes.get(&digest).cloned())
                .collect::<Vec<_>>();
            files.materialize_claude_with_preferences(
                Some(&directory),
                operation,
                &config,
                &candidates,
            )
        })
        .await
        .map_err(|_| LaunchError::ModelConfigUnavailable)?
        .map_err(|_| LaunchError::ModelConfigUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalEndpoint, ServiceConfig, ServiceServer};
    use std::{io::Write, sync::Arc};
    use vibe_protocol::{ModelConfigMode, ModelConfigSummary, Revision};
    use vibe_storage::{ModelConfigRepository, SavedModelConfigLaunch};

    fn completed(home: &std::path::Path, project: &Path) {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(home.join(".claude.json")).unwrap().write_all(
            serde_json::json!({"hasCompletedOnboarding":true,"lastOnboardingVersion":"2.1.319",
                "projects":{project.to_str().unwrap():{"hasTrustDialogAccepted":true,"allowedTools":["Bash"]}}}).to_string().as_bytes(),
        ).unwrap();
    }

    #[tokio::test]
    async fn reuses_only_this_registered_profile_across_revisions_and_service_restart() {
        let directory = tempfile::tempdir().unwrap();
        let project = directory.path().canonicalize().unwrap();
        let config = ServiceConfig::isolated(
            directory.path().join("state"),
            LocalEndpoint::parse("claude-onboarding-test").unwrap(),
        );
        let transport = Arc::new(vibe_platform::testing::FakePlatform::new());
        let server =
            ServiceServer::bind_with_platforms(transport.clone(), &config, transport.clone())
                .await
                .unwrap();
        let state = &server.state;
        let config_id = uuid::Uuid::new_v4();
        let registered = state
            .model_config_files
            .materialize(ToolKind::Claude, OperationId::new(), r#"{"theme":"light"}"#)
            .unwrap();
        let unregistered = state
            .model_config_files
            .materialize(ToolKind::Claude, OperationId::new(), r#"{"theme":"dark"}"#)
            .unwrap();
        completed(&registered, &project);
        completed(&unregistered, &project);
        let mut catalog = state.model_config_catalog().unwrap();
        catalog.launches.push(SavedModelConfigLaunch {
            home_digest: vibe_integrations::session_home_digest(&registered),
            summary: ModelConfigSummary {
                config_id,
                revision: Revision::new(1),
                name: "same profile".into(),
                tool: ToolKind::Claude,
                model: None,
                mode: ModelConfigMode::Advanced,
            },
            config_fingerprint: None,
        });
        ModelConfigRepository::new(&state.database.lock().unwrap())
            .save(catalog.revision, catalog)
            .unwrap();
        let target = state
            .materialize_claude_launch_home(OperationId::new(), config_id, "{}", &project)
            .await
            .unwrap();
        let prefs: serde_json::Value =
            serde_json::from_slice(&std::fs::read(target.join(".claude.json")).unwrap()).unwrap();
        assert_eq!(
            prefs,
            serde_json::json!({"hasCompletedOnboarding":true,"lastOnboardingVersion":"2.1.319",
                "projects":{project.to_str().unwrap(): {"hasTrustDialogAccepted":true}}})
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(target.join("settings.json")).unwrap()
            )
            .unwrap()["theme"],
            "light"
        );
        let other = state
            .materialize_claude_launch_home(
                OperationId::new(),
                uuid::Uuid::new_v4(),
                "{}",
                &project,
            )
            .await
            .unwrap();
        assert!(!other.join(".claude.json").exists());
        drop(server);
        let transport = Arc::new(vibe_platform::testing::FakePlatform::new());
        let reopened =
            ServiceServer::bind_with_platforms(transport.clone(), &config, transport.clone())
                .await
                .unwrap();
        let target = reopened
            .state
            .materialize_claude_launch_home(OperationId::new(), config_id, "{}", &project)
            .await
            .unwrap();
        assert!(target.join(".claude.json").is_file());
        assert_ne!(target, registered);
    }
}
