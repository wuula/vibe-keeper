//! Reuse only native folder trust from this saved Codex profile's registered homes (ADR0367).
use super::ServiceState;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use vibe_integrations::{CodexProjectTrust, codex_project_trust, with_codex_project_trust};
use vibe_protocol::{ConversationLaunchError as LaunchError, OperationId, ToolKind};

const MAX_CANDIDATES: usize = 16;

impl ServiceState {
    pub(super) async fn materialize_codex_launch_home(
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
                launch.summary.tool == ToolKind::Codex && launch.summary.config_id == config_id
            })
            .take(MAX_CANDIDATES)
            .map(|launch| launch.home_digest)
            .collect::<Vec<_>>();
        let files = self.model_config_files.clone();
        let config = zeroize::Zeroizing::new(config.to_owned());
        let directory = directory.to_owned();
        tokio::task::spawn_blocking(move || {
            let key = directory
                .is_absolute()
                .then(|| directory.canonicalize().ok())
                .flatten()
                .filter(|real| *real == directory && real.is_dir())
                .and_then(|real| real.to_str().map(str::to_owned));
            let trusted = key.as_deref().is_some_and(|key| {
                // Discovery is optional: any failure keeps the native trust prompt.
                let homes: HashMap<_, _> = files
                    .homes(ToolKind::Codex)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|home| (vibe_integrations::session_home_digest(&home), home))
                    .collect();
                launches
                    .iter()
                    .filter_map(|digest| homes.get(digest))
                    .map(|home| {
                        files
                            .read_codex_home_config(home)
                            .map_or(CodexProjectTrust::Denied, |text| {
                                codex_project_trust(&text, key)
                            })
                    })
                    .find(|decision| *decision != CodexProjectTrust::Absent)
                    == Some(CodexProjectTrust::Trusted)
            });
            let edited = key
                .as_deref()
                .filter(|_| trusted)
                .and_then(|key| with_codex_project_trust(&config, key))
                .map(zeroize::Zeroizing::new);
            files.materialize(
                ToolKind::Codex,
                operation,
                edited.as_deref().map_or(config.as_str(), String::as_str),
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
    use std::sync::Arc;
    use vibe_protocol::{ModelConfigMode, ModelConfigSummary, Revision};
    use vibe_storage::{ModelConfigRepository, SavedModelConfigLaunch};

    const SAVED: &str = "model = \"m\"\n";

    fn register(state: &ServiceState, home: &Path, config_id: uuid::Uuid) {
        let mut catalog = state.model_config_catalog().unwrap();
        catalog.launches.push(SavedModelConfigLaunch {
            home_digest: vibe_integrations::session_home_digest(home),
            summary: ModelConfigSummary {
                config_id,
                revision: Revision::new(1),
                name: "same profile".into(),
                tool: ToolKind::Codex,
                model: None,
                mode: ModelConfigMode::Advanced,
            },
            config_fingerprint: None,
        });
        ModelConfigRepository::new(&state.database.lock().unwrap())
            .save(catalog.revision, catalog)
            .unwrap();
    }

    fn native_home(state: &ServiceState, project: &Path, level: Option<&str>) -> PathBuf {
        let mut text = format!("{SAVED}[mcp_servers.x]\ncommand = \"secret-tool\"\n");
        if let Some(level) = level {
            use std::fmt::Write as _;
            write!(
                text,
                "[projects.{:?}]\ntrust_level = {level:?}\n",
                project.to_str().unwrap()
            )
            .unwrap();
        }
        state
            .model_config_files
            .materialize(ToolKind::Codex, OperationId::new(), &text)
            .unwrap()
    }

    async fn launch(state: &ServiceState, config_id: uuid::Uuid, project: &Path) -> String {
        let home = state
            .materialize_codex_launch_home(OperationId::new(), config_id, SAVED, project)
            .await
            .unwrap();
        std::fs::read_to_string(home.join("config.toml")).unwrap()
    }

    async fn bind(config: &ServiceConfig) -> ServiceServer {
        let transport = Arc::new(vibe_platform::testing::FakePlatform::new());
        ServiceServer::bind_with_platforms(transport.clone(), config, transport.clone())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn reuses_only_exact_directory_trust_from_this_registered_profile() {
        let directory = tempfile::tempdir().unwrap();
        let project = directory.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let other_project = directory.path().canonicalize().unwrap();
        let config = ServiceConfig::isolated(
            directory.path().join("state"),
            LocalEndpoint::parse("codex-trust-test").unwrap(),
        );
        let server = bind(&config).await;
        let state = &server.state;
        let config_id = uuid::Uuid::new_v4();

        // Nothing registered yet: the native prompt stays.
        assert_eq!(launch(state, config_id, &project).await, SAVED);

        let trusted = native_home(state, &project, Some("trusted"));
        register(state, &trusted, config_id);
        // An unregistered home with an explicit rejection is never consulted.
        native_home(state, &project, Some("untrusted"));
        let target = launch(state, config_id, &project).await;
        assert_eq!(
            codex_project_trust(&target, project.to_str().unwrap()),
            CodexProjectTrust::Trusted
        );
        assert!(target.starts_with(SAVED));
        assert!(!target.contains("secret-tool"));
        assert_eq!(target.matches("trust_level").count(), 1);
        assert!(!target.contains("mcp_servers"));

        // Other directories (including the parent) and other profiles still ask.
        assert_eq!(launch(state, config_id, &other_project).await, SAVED);
        assert_eq!(launch(state, uuid::Uuid::new_v4(), &project).await, SAVED);
        // A non-canonical spelling of the same directory does not match. Joining onto a canonical
        // Windows path already resolves `..`.
        #[cfg(unix)]
        assert_eq!(
            launch(state, config_id, &project.join("..").join("project")).await,
            SAVED
        );

        // A newer home without this directory does not hide the older confirmation.
        let unrelated = native_home(state, &project, None);
        register(state, &unrelated, config_id);
        assert_ne!(launch(state, config_id, &project).await, SAVED);

        // Survives a Service restart through the persisted launch registry.
        drop(server);
        let reopened = bind(&config).await;
        assert_ne!(launch(&reopened.state, config_id, &project).await, SAVED);

        // The latest explicit non-trusted decision blocks older trust.
        let rejected = native_home(&reopened.state, &project, Some("untrusted"));
        register(&reopened.state, &rejected, config_id);
        assert_eq!(launch(&reopened.state, config_id, &project).await, SAVED);
    }

    #[tokio::test]
    async fn unreadable_latest_home_blocks_older_trust_and_explicit_saved_level_wins() {
        let directory = tempfile::tempdir().unwrap();
        let project = directory.path().canonicalize().unwrap();
        let config = ServiceConfig::isolated(
            directory.path().join("state"),
            LocalEndpoint::parse("codex-trust-invalid").unwrap(),
        );
        let server = bind(&config).await;
        let state = &server.state;
        let config_id = uuid::Uuid::new_v4();
        let trusted = native_home(state, &project, Some("trusted"));
        register(state, &trusted, config_id);
        let broken = native_home(state, &project, None);
        std::fs::write(broken.join("config.toml"), "not = [valid").unwrap();
        register(state, &broken, config_id);
        assert_eq!(launch(state, config_id, &project).await, SAVED);

        let fresh = uuid::Uuid::new_v4();
        let trusted = native_home(state, &project, Some("trusted"));
        register(state, &trusted, fresh);
        let explicit = format!(
            "[projects.{:?}]\ntrust_level = \"untrusted\"\n",
            project.to_str().unwrap()
        );
        let home = state
            .materialize_codex_launch_home(OperationId::new(), fresh, &explicit, &project)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("config.toml")).unwrap(),
            explicit
        );
    }
}
