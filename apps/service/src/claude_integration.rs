//! Desktop-managed registration; native event authentication remains in conversations.
use super::{ServiceState, decode_params, internal_error, invalid_request, serialize_result};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};
use vibe_integrations::{ClaudeAdapter, ClaudeHookConfiguration, ClaudeHookInstaller};
use vibe_protocol::{
    ApiError, ClaudeIntegrationConfigure, ClaudeIntegrationQuery, ClaudeIntegrationStatus,
    ComponentKind, ErrorCode, Hello, ReleaseMetadata, Request, Response,
};
use vibe_storage::{ClaudeIntegrationPreferences, ClaudeIntegrationRepository};

#[derive(Default)]
pub(super) struct IntegrationRuntime {
    helper: Option<PathBuf>,
    errors: HashMap<String, String>,
    cleanup_complete: bool,
}

pub(super) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = super::require_business_client(peer, "manage Claude integration") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "claude.integration.status" => match decode_params::<ClaudeIntegrationQuery>(request) {
            Ok(query) => state
                .claude_integration_status(query)
                .await
                .and_then(serialize_result),
            Err(e) => Err(e),
        },
        "claude.integration.configure" => {
            match decode_params::<ClaudeIntegrationConfigure>(request) {
                Ok(params) => state
                    .configure_claude_integration(params)
                    .await
                    .and_then(serialize_result),
                Err(e) => Err(e),
            }
        }
        _ => Err(invalid_request("unknown Claude integration method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(e) => Response::failure(request.request_id, e),
    }
}
impl ServiceState {
    pub(super) fn integration_preferences(&self) -> Result<ClaudeIntegrationPreferences, ApiError> {
        ClaudeIntegrationRepository::new(&*self.database.lock().map_err(|_| internal_error())?)
            .get()
            .map_err(super::storage_api_error)
    }
    fn integration_home(&self, home: Option<String>) -> Result<PathBuf, ApiError> {
        let home = home
            .filter(|h| !h.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
            .or_else(|| self.claude.as_ref().map(|c| c.home.clone()))
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|p| PathBuf::from(p).join(".claude"))
            })
            .ok_or_else(|| invalid_request("Claude configuration directory unavailable"))?;
        vibe_platform::resolve_claude_config_home(&home)
            .map_err(|_| invalid_request("invalid Claude configuration directory"))
    }
    /// The verified bundled helper, shared by Claude Hooks and the pi extension (ADR0389).
    pub(super) async fn staged_hook_helper(&self) -> Result<PathBuf, ApiError> {
        let mut runtime = self.claude_integration.lock().await;
        self.integration_helper(&mut runtime).await
    }

    async fn integration_helper(
        &self,
        runtime: &mut IntegrationRuntime,
    ) -> Result<PathBuf, ApiError> {
        if let Some(path) = &runtime.helper {
            return Ok(path.clone());
        }
        let executable = self.claude_hook_executable.clone();
        let root = self.state_root.clone();
        let staged = tokio::task::spawn_blocking(move || {
            vibe_platform::stage_claude_hook(&executable, &root)
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(|_| helper_error())?;
        let mut command = tokio::process::Command::new(&staged);
        vibe_platform::configure_background_tokio_command(&mut command);
        command
            .arg("--release-metadata")
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null());
        let output = tokio::time::timeout(Duration::from_secs(5), command.output())
            .await
            .map_err(|_| helper_error())?
            .map_err(|_| helper_error())?;
        if !output.status.success() || output.stdout.len() > 16384 {
            return Err(helper_error());
        }
        let metadata: ReleaseMetadata =
            serde_json::from_slice(&output.stdout).map_err(|_| helper_error())?;
        if metadata != ReleaseMetadata::current(ComponentKind::Cli, env!("CARGO_PKG_VERSION")) {
            return Err(helper_error());
        }
        runtime.helper = Some(staged.clone());
        Ok(staged)
    }
    pub(super) async fn claude_integration_status(
        &self,
        query: ClaudeIntegrationQuery,
    ) -> Result<ClaudeIntegrationStatus, ApiError> {
        let home = self.integration_home(query.home)?;
        let mut runtime = self.claude_integration.lock().await;
        let preferences = self.integration_preferences()?;
        let available = self.integration_helper(&mut runtime).await.is_ok();
        integration_status(&home, &preferences, &runtime, available).await
    }
    pub(super) async fn configure_claude_integration(
        &self,
        params: ClaudeIntegrationConfigure,
    ) -> Result<ClaudeIntegrationStatus, ApiError> {
        let home = self.integration_home(Some(params.home))?;
        let mut runtime = self.claude_integration.lock().await;
        let preferences =
            ClaudeIntegrationRepository::new(&*self.database.lock().map_err(|_| internal_error())?)
                .set(
                    params.expected_revision,
                    home.to_string_lossy().into_owned(),
                    params.enabled,
                )
                .map_err(super::storage_api_error)?;
        self.apply_integration(&home, params.enabled, &mut runtime)
            .await;
        integration_status(&home, &preferences, &runtime, runtime.helper.is_some()).await
    }
    async fn apply_integration(
        &self,
        home: &Path,
        enabled: bool,
        runtime: &mut IntegrationRuntime,
    ) -> bool {
        let helper = if enabled {
            self.integration_helper(runtime).await.map(Some)
        } else {
            Ok(None)
        };
        let home = home.to_path_buf();
        let key = home.to_string_lossy().into_owned();
        let endpoint = self.claude_hook_endpoint.clone();
        let result = match helper {
            Ok(helper) => tokio::task::spawn_blocking(move || {
                if vibe_platform::resolve_claude_config_home(&home)
                    .map_err(|_| configuration_error())?
                    != home
                {
                    return Err(configuration_error());
                }
                let installer = ClaudeHookInstaller::new(&home);
                if enabled
                    && installer
                        .configuration()
                        .map_err(|_| configuration_error())?
                        == ClaudeHookConfiguration::Disabled
                {
                    return Err(configuration_error());
                }
                let command = helper
                    .as_ref()
                    .map(|p| ClaudeHookInstaller::command_with_endpoint(p, &endpoint))
                    .transpose()
                    .map_err(|_| configuration_error())?
                    .unwrap_or_default();
                installer
                    .configure(enabled, &command)
                    .map_err(|_| configuration_error())
            })
            .await
            .unwrap_or_else(|_| Err(internal_error())),
            Err(e) => Err(e),
        };
        match result {
            Ok(()) => {
                runtime.errors.remove(&key);
                true
            }
            Err(error) => {
                runtime.errors.insert(key, error.message);
                false
            }
        }
    }
    /// Writes (once per helper) the private `--settings` file injected into Vibe-started Claude.
    ///
    /// Any failure returns `None`; callers then start Claude unchanged instead of failing.
    pub(super) async fn claude_launch_settings(&self) -> Option<PathBuf> {
        // Helper and endpoint are fixed for this Service process, so one success is final and
        // later launches never wait behind Home maintenance holding the runtime lock.
        if let Some(path) = self.claude_launch_settings.get() {
            return Some(path.clone());
        }
        let mut runtime = self.claude_integration.lock().await;
        if let Some(path) = self.claude_launch_settings.get() {
            return Some(path.clone());
        }
        let helper = self.integration_helper(&mut runtime).await.ok()?;
        let command =
            ClaudeHookInstaller::command_with_endpoint(&helper, &self.claude_hook_endpoint).ok()?;
        let path = self
            .state_root
            .join("claude-launch-hooks")
            .join("settings.json");
        let target = path.clone();
        tokio::task::spawn_blocking(move || {
            vibe_integrations::write_claude_launch_settings(&target, &command)
        })
        .await
        .ok()?
        .ok()?;
        drop(runtime);
        Some(self.claude_launch_settings.get_or_init(|| path).clone())
    }

    /// Prepends the launch settings to a Vibe-started Claude unless it already names settings.
    pub(super) async fn inject_claude_launch_hooks(
        &self,
        launch: &mut vibe_platform::NativeSessionLaunch,
    ) {
        if launch.tool != vibe_protocol::ToolKind::Claude {
            return;
        }
        if let Some(path) = self.claude_launch_settings().await {
            prepend_launch_settings(&mut launch.arguments, &path);
        }
    }

    /// ADR0381 display classification of a live Claude without a bridge: default Home, external
    /// terminal integration not enabled, and outside every running built-in terminal Host.
    /// Unreadable state answers false so the generic reason stays in place.
    pub(super) async fn claude_external_unintegrated(
        &self,
        session: &vibe_protocol::ToolSessionId,
        process: vibe_platform::ProcessIdentity,
    ) -> bool {
        let Some(home) = self
            .claude
            .as_ref()
            .and_then(|tool| vibe_platform::resolve_claude_config_home(&tool.home).ok())
        else {
            return false;
        };
        let digest_home = home.canonicalize().unwrap_or_else(|_| home.clone());
        let prefix = format!(
            "claude:{}:",
            vibe_integrations::session_home_digest(&digest_home)
        );
        if !session.as_str().starts_with(&prefix) {
            return false;
        }
        let key = home.to_string_lossy().into_owned();
        if !matches!(
            self.integration_preferences()
                .map(|preferences| preferences.homes.get(&key).copied()),
            Ok(None | Some(false))
        ) {
            return false;
        }
        self.process_outside_built_in_terminals(process).await
    }

    /// ADR0381/ADR0488: the process is proven to run outside every running built-in terminal
    /// Host. Unreadable terminal state or an unprovable ancestry answers false.
    pub(super) async fn process_outside_built_in_terminals(
        &self,
        process: vibe_platform::ProcessIdentity,
    ) -> bool {
        let hosts = {
            let Ok(database) = self.database.lock() else {
                return false;
            };
            let Ok(terminals) = vibe_storage::TerminalRepository::new(&database).list() else {
                return false;
            };
            terminals
                .into_iter()
                .filter(|terminal| terminal.state == vibe_storage::TerminalState::Running)
                .filter_map(|terminal| {
                    Some(vibe_platform::ProcessIdentity {
                        process_id: terminal.process_id?,
                        started_at: terminal.process_started_at?,
                    })
                })
                .collect::<Vec<_>>()
        };
        matches!(
            vibe_platform::process_descends_from_any(process, &hosts).await,
            Ok(None)
        )
    }

    pub(super) async fn prepare_claude_launch_home(&self, home: &Path) {
        let mut runtime = self.claude_integration.lock().await;
        let Ok(preferences) = self.integration_preferences() else {
            return;
        };
        let enabled = preferences
            .homes
            .get(&home.to_string_lossy().into_owned())
            .copied()
            .unwrap_or_else(|| self.model_config_hook_enabled(&preferences));
        self.apply_integration(home, enabled, &mut runtime).await;
    }

    fn model_config_hook_enabled(&self, preferences: &ClaudeIntegrationPreferences) -> bool {
        self.claude
            .as_ref()
            .and_then(|tool| tool.home.canonicalize().ok())
            .and_then(|home| {
                preferences
                    .homes
                    .get(&home.to_string_lossy().into_owned())
                    .copied()
            })
            .unwrap_or(true)
    }

    pub(super) async fn reconcile_claude_integrations(&self) {
        let mut runtime = self.claude_integration.lock().await;
        let Ok(preferences) = self.integration_preferences() else {
            return;
        };
        let mut safe_to_cleanup = true;
        // ADR0381: the user's default Home is no longer registered automatically; Vibe-started
        // Claude receives per-launch Hooks instead. Existing per-Home records stay as they are.
        let mut known_homes = HashSet::new();
        for (home, enabled) in &preferences.homes {
            let home = Path::new(home);
            known_homes.insert(home.to_path_buf());
            safe_to_cleanup &= self.apply_integration(home, *enabled, &mut runtime).await;
        }
        match self
            .model_config_files
            .homes(vibe_protocol::ToolKind::Claude)
        {
            Ok(homes) => {
                let enabled = self.model_config_hook_enabled(&preferences);
                for home in homes {
                    known_homes.insert(home.clone());
                    if !preferences
                        .homes
                        .contains_key(&home.to_string_lossy().into_owned())
                    {
                        safe_to_cleanup &=
                            self.apply_integration(&home, enabled, &mut runtime).await;
                    }
                }
            }
            Err(_) => safe_to_cleanup = false,
        }
        if let Ok(runtimes) = self.tool_runtimes(vibe_protocol::ToolKind::Claude) {
            known_homes.extend(runtimes.into_iter().map(|tool| tool.home));
        } else {
            safe_to_cleanup = false;
        }
        if safe_to_cleanup {
            self.cleanup_staged_helpers(&known_homes, &mut runtime)
                .await;
        }
    }

    async fn cleanup_staged_helpers(
        &self,
        known_homes: &HashSet<PathBuf>,
        runtime: &mut IntegrationRuntime,
    ) {
        if runtime.cleanup_complete || known_homes.is_empty() {
            return;
        }
        let (Some(current), Some(claude)) = (runtime.helper.clone(), self.claude.as_ref().cloned())
        else {
            return;
        };
        let mut homes = Vec::with_capacity(known_homes.len());
        for home in known_homes {
            let Ok(home) = vibe_platform::resolve_claude_config_home(home) else {
                return;
            };
            homes.push(home);
        }
        homes.sort();
        homes.dedup();

        let probe_homes = homes.clone();
        let executable = claude.executable;
        let all_inactive = tokio::task::spawn_blocking(move || {
            probe_homes.into_iter().all(|home| {
                ClaudeAdapter::new(&executable, &home)
                    .and_then(|adapter| adapter.active_session_ids())
                    .is_ok_and(|active| active.is_empty())
            })
        })
        .await
        .unwrap_or(false);
        if !all_inactive
            || self.agy_has_active_sessions().await
            || self.pi_has_active_sessions().await
        {
            return;
        }

        let root = self.state_root.clone();
        let external_files: Vec<PathBuf> = self
            .pi_global_extension_file()
            .into_iter()
            .chain(
                self.agy_installed_plugin()
                    .map(|directory| directory.join("hooks.json")),
            )
            .collect();
        let result = tokio::task::spawn_blocking(move || {
            let mut external_contents = Vec::new();
            for path in external_files {
                match std::fs::symlink_metadata(&path) {
                    Ok(metadata) if metadata.is_file() && metadata.len() <= 1024 * 1024 => {
                        let content = std::fs::read_to_string(&path).map_err(|_| {
                            vibe_platform::PlatformError::unavailable(
                                "external integration reference check failed",
                            )
                        })?;
                        external_contents.push(content);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Ok(_) | Err(_) => {
                        return Err(vibe_platform::PlatformError::unavailable(
                            "external integration reference check failed",
                        ));
                    }
                }
            }
            let installers = homes
                .iter()
                .map(|home| ClaudeHookInstaller::new(home))
                .collect::<Vec<_>>();
            vibe_platform::prune_staged_claude_hooks(&root, &current, |candidate| {
                if external_references_helper(&external_contents, candidate) {
                    return Ok(true);
                }
                for installer in &installers {
                    match installer.references_executable(candidate) {
                        Ok(true) => return Ok(true),
                        Ok(false) => {}
                        Err(_) => {
                            return Err(vibe_platform::PlatformError::unavailable(
                                "Claude hook reference check failed",
                            ));
                        }
                    }
                }
                Ok(false)
            })
        })
        .await;
        if let Ok(Ok(_cleanup)) = result {
            runtime.cleanup_complete = true;
        }
    }
}

fn external_references_helper(contents: &[String], candidate: &Path) -> bool {
    if contents.is_empty() {
        return false;
    }
    let mut needles = vec![candidate.to_string_lossy().into_owned()];
    if let Ok(canonical) = candidate.canonicalize() {
        let canonical = canonical.to_string_lossy().into_owned();
        if !needles.contains(&canonical) {
            needles.push(canonical);
        }
    }
    let mut all_needles = Vec::with_capacity(needles.len() * 2);
    for needle in needles {
        if let Ok(json_escaped) = serde_json::to_string(&needle) {
            all_needles.push(json_escaped);
        }
        all_needles.push(needle);
    }
    contents
        .iter()
        .any(|content| all_needles.iter().any(|needle| content.contains(needle)))
}
async fn integration_status(
    home: &Path,
    preferences: &ClaudeIntegrationPreferences,
    runtime: &IntegrationRuntime,
    available: bool,
) -> Result<ClaudeIntegrationStatus, ApiError> {
    let key = home.to_string_lossy().into_owned();
    let home = home.to_path_buf();
    let configuration =
        tokio::task::spawn_blocking(move || ClaudeHookInstaller::new(&home).configuration())
            .await
            .map_err(|_| internal_error())?;
    let (configuration, read_error) = match configuration {
        Ok(v) => (
            serde_json::to_value(v)
                .map_err(|_| internal_error())?
                .as_str()
                .unwrap_or("unavailable")
                .to_owned(),
            None,
        ),
        Err(_) => (
            "unavailable".into(),
            Some("configuration_unavailable".into()),
        ),
    };
    Ok(ClaudeIntegrationStatus {
        home: key.clone(),
        revision: preferences.revision,
        enabled: preferences.homes.get(&key).copied().unwrap_or(false),
        configuration,
        helper_available: available,
        error: runtime
            .errors
            .get(&key)
            .cloned()
            .or(read_error)
            .or_else(|| (!available).then(|| "helper_unavailable".into())),
        managed_homes: preferences.homes.keys().cloned().collect(),
    })
}
fn prepend_launch_settings(arguments: &mut Vec<String>, path: &Path) {
    if arguments
        .iter()
        .any(|argument| argument == "--settings" || argument.starts_with("--settings="))
    {
        return;
    }
    arguments.splice(
        0..0,
        ["--settings".to_owned(), path.to_string_lossy().into_owned()],
    );
}
fn helper_error() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "helper_unavailable",
        false,
    )
}
fn configuration_error() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "configuration_unavailable",
        false,
    )
}
