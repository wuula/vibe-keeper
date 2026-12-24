//! Internal launch preflight, intentionally not wired to Service/Host/Web startup.
use super::native::ThreadHistory;
use super::{CodexClientLease, CodexStdioConnection, NativeConnectionError, RunningGateway};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};
use vibe_integrations::{CODEX_ROUTING_VERSION, CodexRoutingCatalog, CodexRoutingConfig};
use vibe_platform::{CodexRoutingExecutable, MaterializedModelHome, ModelConfigFiles};
use vibe_protocol::{OperationId, ToolKind};

const START_BUDGET: Duration = Duration::from_secs(8);
mod checkpoint;
mod journal;
pub use journal::{CodexJournalError, CodexJournaledConnection};

pub struct CodexLaunchSpec {
    pub executable: PathBuf,
    pub working_directory: PathBuf,
    pub user_home: PathBuf,
    pub model: String,
    pub catalog: CodexRoutingCatalog,
    pub operation: OperationId,
}
impl std::fmt::Debug for CodexLaunchSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexLaunchSpec([REDACTED])")
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodexLaunchError {
    #[error("managed native stopped checkpoint is unavailable or already claimed")]
    Checkpoint,
    #[error("managed native launch plan is invalid")]
    InvalidPlan,
    #[error("managed native launch files are unavailable or changed")]
    Filesystem,
    #[error("managed native executable version is unsupported")]
    UnsupportedVersion,
    #[error("managed native launch probe failed")]
    ProbeFailed,
    #[error("managed native effective configuration is incompatible")]
    EffectiveConfiguration,
    #[error("managed native gateway is unavailable")]
    Unavailable,
    #[error("managed native connection failed: {0}")]
    Native(#[from] NativeConnectionError),
}

pub struct PreparedCodexLaunch {
    executable: CodexRoutingExecutable,
    home: MaterializedModelHome,
    cwd: PathBuf,
    user_home: PathBuf,
    config: CodexRoutingConfig,
    client: CodexClientLease,
    history: Option<ThreadHistory>,
    claim: Option<uuid::Uuid>,
    journal_parent: Option<uuid::Uuid>,
    #[cfg(test)]
    trusted_project_test: bool,
}

pub(in crate::model_gateway) struct CodexResumeState {
    executable: CodexRoutingExecutable,
    home: MaterializedModelHome,
    cwd: PathBuf,
    user_home: PathBuf,
    catalog: CodexRoutingCatalog,
    claim: Option<uuid::Uuid>,
    pub(in crate::model_gateway) journal_parent: Option<uuid::Uuid>,
}

/// One-shot in-memory capability issued only after the owned backend was stopped and reaped.
pub struct StoppedCodexSession {
    state: CodexResumeState,
    history: ThreadHistory,
    can_persist: bool,
}
impl std::fmt::Debug for StoppedCodexSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoppedCodexSession([REDACTED])")
    }
}
impl StoppedCodexSession {
    pub(in crate::model_gateway) fn new(state: CodexResumeState, history: ThreadHistory) -> Self {
        Self {
            state,
            history,
            can_persist: true,
        }
    }
}
impl std::fmt::Debug for PreparedCodexLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreparedCodexLaunch([REDACTED])")
    }
}

impl RunningGateway {
    /// Builds a keyless private home and probes the exact native version. Does not start a turn.
    /// The caller supplies an explicit base home; existing real native homes are never enrolled.
    /// # Errors
    /// Fails closed for unsafe paths, changed files, unsupported versions or shared capacity.
    pub async fn prepare_codex_launch(
        &self,
        files: ModelConfigFiles,
        spec: CodexLaunchSpec,
    ) -> Result<PreparedCodexLaunch, CodexLaunchError> {
        self.prepare_codex_launch_with_trust(files, spec, false)
            .await
    }

    pub(crate) async fn prepare_codex_launch_with_trust(
        &self,
        files: ModelConfigFiles,
        mut spec: CodexLaunchSpec,
        trust_directory: bool,
    ) -> Result<PreparedCodexLaunch, CodexLaunchError> {
        if !spec.working_directory.is_absolute() || !spec.user_home.is_absolute() {
            return Err(CodexLaunchError::InvalidPlan);
        }
        self.validate_codex_catalog(&spec.catalog)?;
        let captured_directory = spec.working_directory.clone();
        spec.working_directory =
            tokio::task::spawn_blocking(move || directory(&captured_directory))
                .await
                .map_err(|_| CodexLaunchError::Filesystem)??;
        let config = CodexRoutingConfig::new(
            CODEX_ROUTING_VERSION,
            &spec.model,
            self.address(),
            spec.operation.as_uuid(),
        )
        .and_then(|config| {
            if trust_directory {
                config.with_trusted_directory(&spec.working_directory)
            } else {
                Ok(config)
            }
        })
        .and_then(|config| {
            config.with_catalog(
                spec.catalog.clone(),
                &files.codex_catalog_path(spec.operation),
            )
        })
        .map_err(|_| CodexLaunchError::InvalidPlan)?;
        let client = self
            .grant_codex_client_with_catalog(CODEX_ROUTING_VERSION, Some(spec.catalog.clone()))
            .map_err(|_| CodexLaunchError::Unavailable)?;
        let captured = config.clone();
        let (executable, home, cwd, user_home) = tokio::task::spawn_blocking(move || {
            let executable = CodexRoutingExecutable::observe(&spec.executable)
                .map_err(|_| CodexLaunchError::Filesystem)?;
            let cwd = directory(&spec.working_directory)?;
            let user_home = directory(&spec.user_home)?;
            let home = files
                .materialize_checked(ToolKind::Codex, spec.operation, &captured.render())
                .and_then(|home| home.with_codex_catalog(spec.catalog.encoded()))
                .map_err(|_| CodexLaunchError::Filesystem)?;
            Ok::<_, CodexLaunchError>((executable, home, cwd, user_home))
        })
        .await
        .map_err(|_| CodexLaunchError::Filesystem)??;
        let result = PreparedCodexLaunch {
            executable,
            home,
            cwd,
            user_home,
            config,
            client,
            history: None,
            claim: None,
            journal_parent: None,
            #[cfg(test)]
            trusted_project_test: false,
        };
        probe_version(result.command()).await?;
        result.verify().await
    }

    fn validate_codex_catalog(
        &self,
        catalog: &CodexRoutingCatalog,
    ) -> Result<(), CodexLaunchError> {
        let routes: Vec<_> = self
            .shared
            .endpoints
            .values()
            .filter(|endpoint| endpoint.route.apis.responses)
            .collect();
        if routes.len() != catalog.sources().len() {
            return Err(CodexLaunchError::InvalidPlan);
        }
        for source in catalog.sources() {
            let route = routes
                .iter()
                .find(|endpoint| endpoint.route.id.0 == source.route)
                .map(|endpoint| &endpoint.route)
                .ok_or(CodexLaunchError::InvalidPlan)?;
            if route.config.id != source.config
                || route.config.revision != source.revision
                || route.model != source.model
                || !route.capabilities.tools
                || (catalog.images() && !route.capabilities.images)
            {
                return Err(CodexLaunchError::InvalidPlan);
            }
        }
        Ok(())
    }

    /// Reuses a stopped owned home without replacing native history or the original attachments.
    /// # Errors
    /// Rejects capability/instruction drift, missing exact writers, unsafe files and native probes.
    pub async fn prepare_codex_resume(
        &self,
        stopped: StoppedCodexSession,
        catalog: CodexRoutingCatalog,
    ) -> Result<PreparedCodexLaunch, CodexLaunchError> {
        self.validate_codex_catalog(&catalog)?;
        if catalog.encoded() != stopped.state.catalog.encoded()
            || catalog.parallel_tools() != stopped.state.catalog.parallel_tools()
        {
            return Err(CodexLaunchError::InvalidPlan);
        }
        for writer in stopped.history.writers() {
            if !self
                .shared
                .endpoints
                .get(&writer.route)
                .is_some_and(|endpoint| {
                    endpoint.route.apis.responses
                        && endpoint
                            .route
                            .affinity(vibe_model_router::WireApi::Responses)
                            == *writer
                })
            {
                return Err(CodexLaunchError::InvalidPlan);
            }
        }
        let state = stopped.state;
        let config = CodexRoutingConfig::new(
            CODEX_ROUTING_VERSION,
            catalog.model(),
            self.address(),
            state.home.operation().as_uuid(),
        )
        .and_then(|config| {
            config.with_catalog(
                catalog.clone(),
                &state.home.path().join("model-catalog.json"),
            )
        })
        .map_err(|_| CodexLaunchError::InvalidPlan)?;
        let client = self
            .grant_codex_client_with_catalog(CODEX_ROUTING_VERSION, Some(catalog))
            .map_err(|_| CodexLaunchError::Unavailable)?;
        let result = PreparedCodexLaunch {
            executable: state.executable,
            home: state.home,
            cwd: state.cwd,
            user_home: state.user_home,
            config,
            client,
            history: Some(stopped.history),
            claim: state.claim,
            journal_parent: state.journal_parent,
            #[cfg(test)]
            trusted_project_test: false,
        }
        .verify()
        .await?;
        probe_version(result.command()).await?;
        Ok(result)
    }

    /// Enables cross-source routing only if actual requests can prove the retained history prefix.
    /// # Errors
    /// Missing completed replay evidence, capability/source drift or unsafe launch state fails closed.
    pub async fn prepare_codex_replay_resume(
        &self,
        mut stopped: StoppedCodexSession,
        catalog: CodexRoutingCatalog,
    ) -> Result<PreparedCodexLaunch, CodexLaunchError> {
        stopped
            .history
            .enable_replay()
            .map_err(|_| CodexLaunchError::InvalidPlan)?;
        self.prepare_codex_resume(stopped, catalog).await
    }
}
fn directory(path: &Path) -> Result<PathBuf, CodexLaunchError> {
    let path = path
        .canonicalize()
        .map_err(|_| CodexLaunchError::InvalidPlan)?;
    if !path.is_dir() || path.to_str().is_none() {
        return Err(CodexLaunchError::InvalidPlan);
    }
    Ok(path)
}

impl PreparedCodexLaunch {
    // Test only: simulate a project the user has already trusted, without changing production trust.
    #[cfg(test)]
    pub(in crate::model_gateway) fn with_trusted_project_for_test(mut self) -> Self {
        self.trusted_project_test = true;
        self
    }
    #[must_use]
    pub fn home(&self) -> &Path {
        self.home.path()
    }

    // Remote TUI must not forward backend CLI overrides as per-thread configuration.
    // The backend has already verified those overrides; the frontend reads the private home.
    pub(super) fn frontend_command(&self) -> Command {
        let mut command = Command::new(self.executable.path());
        command.env_clear();
        for key in [
            "PATH",
            "SystemRoot",
            "WINDIR",
            "COMSPEC",
            "PATHEXT",
            "TMPDIR",
            "TEMP",
            "TMP",
            "LANG",
            "LC_ALL",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        for key in ["NO_PROXY", "no_proxy"] {
            let mut exceptions = std::env::var_os(key).unwrap_or_default();
            if !exceptions.is_empty() {
                exceptions.push(",");
            }
            exceptions.push("127.0.0.1,localhost");
            command.env(key, exceptions);
        }
        command
            .env("HOME", &self.user_home)
            .env("USERPROFILE", &self.user_home)
            .env("CODEX_HOME", self.home.path())
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        vibe_platform::configure_background_tokio_command(&mut command);
        command
    }

    fn command(&self) -> Command {
        let mut command = self.frontend_command();
        for item in self.config.cli_overrides() {
            command.args(["-c", &item]);
        }
        #[cfg(test)]
        if self.trusted_project_test {
            let cwd = serde_json::to_string(&self.cwd).expect("validated UTF-8 working directory");
            // Codex 0.165 splits CLI key paths on dots before TOML parsing. Pass the
            // complete table so a dotted temp-directory name remains a literal key.
            command.args([
                "-c",
                &format!("projects={{{cwd}={{trust_level=\"trusted\"}}}}"),
            ]);
        }
        vibe_platform::configure_background_tokio_command(&mut command);
        command
    }

    async fn verify(self) -> Result<Self, CodexLaunchError> {
        tokio::task::spawn_blocking(move || {
            self.executable
                .verify()
                .map_err(|_| CodexLaunchError::Filesystem)?;
            self.home
                .verify()
                .map_err(|_| CodexLaunchError::Filesystem)?;
            directory(&self.cwd)?;
            directory(&self.user_home)?;
            Ok(self)
        })
        .await
        .map_err(|_| CodexLaunchError::Filesystem)?
    }

    /// Starts only the verified owned backend and returns an initialized, transport-locked connection.
    /// # Errors
    /// Effective configuration mismatches/timeouts revoke and reap this backend without fallback.
    pub async fn spawn(self) -> Result<CodexStdioConnection, CodexLaunchError> {
        if self.journal_parent.is_some() {
            return Err(CodexLaunchError::Checkpoint);
        }
        self.spawn_owned().await
    }

    async fn spawn_owned(self) -> Result<CodexStdioConnection, CodexLaunchError> {
        let prepared = self.verify().await?;
        let cwd = prepared
            .cwd
            .to_str()
            .ok_or(CodexLaunchError::InvalidPlan)?
            .to_owned();
        let command = prepared.command();
        let connection = CodexStdioConnection::spawn(command, prepared.client)?
            .with_routing_guard(prepared.config.clone(), cwd.clone());
        let connection = initialize(connection, &prepared.config, &cwd).await?;
        let state = CodexResumeState {
            executable: prepared.executable,
            home: prepared.home,
            cwd: prepared.cwd,
            user_home: prepared.user_home,
            catalog: prepared
                .config
                .catalog()
                .cloned()
                .ok_or(CodexLaunchError::InvalidPlan)?,
            claim: prepared.claim,
            journal_parent: prepared.journal_parent,
        };
        Ok(connection.with_resume_owner(state, prepared.history))
    }
}

// Kept separate from spawning so owned-pipe failures exercise the same revoke/shutdown path.
pub(super) async fn initialize(
    mut connection: CodexStdioConnection,
    config: &CodexRoutingConfig,
    cwd: &str,
) -> Result<CodexStdioConnection, CodexLaunchError> {
    let result = tokio::time::timeout(START_BUDGET, async {
        control(
            &mut connection,
            "initialize",
            json!({"clientInfo":{"name":"vibe_keeper_routing","version":env!("CARGO_PKG_VERSION")},
                "capabilities":{"experimentalApi":true}}),
        )
        .await?;
        connection.initialized().await?;
        let effective = control(
            &mut connection,
            "config/read",
            json!({"includeLayers":false,"cwd":cwd}),
        )
        .await?;
        config
            .validate_effective(&effective["config"])
            .map_err(|_| CodexLaunchError::EffectiveConfiguration)?;
        if let Some(catalog) = config.catalog() {
            let models = control(
                &mut connection,
                "model/list",
                json!({"includeHidden":true,"limit":128}),
            )
            .await?;
            catalog
                .validate_model_list(&models)
                .map_err(|_| CodexLaunchError::EffectiveConfiguration)?;
        }
        Ok(())
    })
    .await
    .unwrap_or(Err(CodexLaunchError::ProbeFailed));
    if let Err(error) = result {
        let _ = connection.shutdown().await;
        return Err(error);
    }
    Ok(connection)
}

async fn control(
    connection: &mut CodexStdioConnection,
    method: &str,
    params: Value,
) -> Result<Value, CodexLaunchError> {
    let id = connection.request(method, params).await?;
    loop {
        let event = connection.next().await?;
        if event.message.get("id") == Some(&json!(id)) && event.message.get("method").is_none() {
            if event.message.get("error").is_some() {
                return Err(CodexLaunchError::ProbeFailed);
            }
            return event
                .message
                .get("result")
                .cloned()
                .ok_or(CodexLaunchError::ProbeFailed);
        }
    }
}

async fn probe_version(mut command: Command) -> Result<(), CodexLaunchError> {
    let mut child = command
        .arg("--version")
        .spawn()
        .map_err(|_| CodexLaunchError::ProbeFailed)?;
    let mut stdout = child.stdout.take().ok_or(CodexLaunchError::ProbeFailed)?;
    let result = tokio::time::timeout(START_BUDGET, async {
        let mut bytes = Vec::new();
        (&mut stdout)
            .take(4097)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| CodexLaunchError::ProbeFailed)?;
        if bytes.len() > 4096 {
            return Err(CodexLaunchError::UnsupportedVersion);
        }
        let status = child
            .wait()
            .await
            .map_err(|_| CodexLaunchError::ProbeFailed)?;
        if !status.success() || !version_matches(&bytes) {
            return Err(CodexLaunchError::UnsupportedVersion);
        }
        Ok(())
    })
    .await
    .unwrap_or(Err(CodexLaunchError::ProbeFailed));
    if result.is_err() {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(START_BUDGET, child.wait()).await;
    }
    result
}

fn version_matches(bytes: &[u8]) -> bool {
    bytes.len() <= 4096
        && std::str::from_utf8(bytes).ok().map(str::trim)
            == Some(format!("codex-cli {CODEX_ROUTING_VERSION}").as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_requires_exact_measured_release_and_bounded_utf8_output() {
        assert!(version_matches(b"codex-cli 0.166.0\n"));
        for bytes in [
            b"codex-cli 0.166.1".as_slice(),
            b"codex-cli 0.166.0 extra",
            b"0.165.0",
            &[255],
        ] {
            assert!(!version_matches(bytes));
        }
        assert!(!version_matches(&vec![b' '; 4097]));
    }
}
