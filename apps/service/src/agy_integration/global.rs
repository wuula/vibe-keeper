//! ADR0402: the user-chosen global agy plugin and its status. agy's own `plugin install` and
//! `plugin uninstall` change `~/.gemini/config`; this module only generates the source and reads
//! the installed copy back to confirm every change.
use super::ServiceState;
use crate::{decode_params, internal_error, invalid_request, serialize_result};
use serde_json::Value;
use std::{path::PathBuf, process::Stdio, time::Duration};
use vibe_integrations::AgyPluginState;
use vibe_platform::{ProcessIdentity, ProcessPlatform};
use vibe_protocol::{
    AgyIntegrationConfigure, AgyIntegrationError, AgyIntegrationState, AgyIntegrationStatus,
    ApiError, Hello, Request, Response, ToolKind,
};

const PLUGIN_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// An external agy must run this long before it counts as "not integrated".
const UNINTEGRATED_MIN_AGE: Duration = Duration::from_secs(10);

pub(crate) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = crate::require_business_client(peer, "manage agy integration") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "agy.integration.status" => match crate::require_empty_params(request) {
            Ok(()) => state
                .agy_integration_status(None)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "agy.integration.configure" => match decode_params::<AgyIntegrationConfigure>(request) {
            Ok(params) => state
                .configure_agy_integration(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        _ => Err(invalid_request("unknown agy integration method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

/// The generated plugin source and the Hook command its `hooks.json` holds.
struct PluginSource {
    directory: PathBuf,
    command: String,
}

impl ServiceState {
    pub(crate) fn agy_installed_plugin(&self) -> Option<PathBuf> {
        let runtime = self.tool_runtime(ToolKind::Antigravity)?;
        let home = runtime
            .home
            .canonicalize()
            .unwrap_or_else(|_| runtime.home.clone());
        vibe_integrations::agy_installed_plugin_path(&home)
    }

    async fn agy_plugin_source(&self) -> Result<PluginSource, AgyIntegrationError> {
        let helper = self
            .staged_hook_helper()
            .await
            .map_err(|_| AgyIntegrationError::HelperUnavailable)?;
        let endpoint = vibe_integrations::agy_endpoint_hex(&self.claude_hook_endpoint);
        let command = vibe_platform::agy_hook_command(
            &helper,
            &[
                vibe_integrations::AGY_HOOK_COMMAND[0],
                vibe_integrations::AGY_HOOK_COMMAND[1],
                "--role",
                "global",
                "--service-endpoint-hex",
                &endpoint,
            ],
        )
        .ok_or(AgyIntegrationError::Unsupported)?;
        let directory = self
            .state_root
            .join("agy-plugin")
            .join(vibe_integrations::AGY_PLUGIN_NAME);
        let (target, text) = (directory.clone(), command.clone());
        tokio::task::spawn_blocking(move || {
            vibe_integrations::write_agy_plugin_source(&target, &text)
        })
        .await
        .map_err(|_| AgyIntegrationError::CommandFailed)?
        .map_err(|_| AgyIntegrationError::CommandFailed)?;
        Ok(PluginSource { directory, command })
    }

    async fn agy_plugin_state(
        &self,
        installed: PathBuf,
        command: String,
    ) -> Option<AgyPluginState> {
        tokio::task::spawn_blocking(move || {
            vibe_integrations::agy_plugin_state(&installed, &command).ok()
        })
        .await
        .ok()
        .flatten()
    }

    /// Runs `agy plugin <arguments>` without a shell; only its exit status is used.
    async fn run_agy_plugin(
        &self,
        arguments: &[&std::ffi::OsStr],
    ) -> Result<(), AgyIntegrationError> {
        let runtime = self
            .tool_runtime(ToolKind::Antigravity)
            .ok_or(AgyIntegrationError::ToolUnavailable)?;
        let mut command = tokio::process::Command::new(&runtime.executable);
        vibe_platform::configure_background_tokio_command(&mut command);
        command
            .arg("plugin")
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(PLUGIN_COMMAND_TIMEOUT, command.status()).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            _ => Err(AgyIntegrationError::CommandFailed),
        }
    }

    /// Reads the state; Vibe's plugin with older Hooks is reinstalled, because it being
    /// installed is the user's choice to keep external agy integrated.
    pub(crate) async fn agy_integration_status(
        &self,
        error: Option<AgyIntegrationError>,
    ) -> Result<AgyIntegrationStatus, ApiError> {
        let _guard = self.agy_global_integration.lock().await;
        self.agy_integration_status_locked(error).await
    }

    async fn agy_integration_status_locked(
        &self,
        error: Option<AgyIntegrationError>,
    ) -> Result<AgyIntegrationStatus, ApiError> {
        let Some(installed) = self.agy_installed_plugin() else {
            return Ok(AgyIntegrationStatus {
                plugin_path: None,
                manual_source: None,
                state: AgyIntegrationState::Unavailable,
                unintegrated_processes: None,
                error: error.or(Some(AgyIntegrationError::ToolUnavailable)),
            });
        };
        let plugin_path = Some(installed.to_string_lossy().into_owned());
        let source = match self.agy_plugin_source().await {
            Ok(source) => source,
            Err(reason) => {
                return Ok(AgyIntegrationStatus {
                    plugin_path,
                    manual_source: None,
                    state: AgyIntegrationState::Unavailable,
                    unintegrated_processes: self.unintegrated_agy_processes().await,
                    error: error.or(Some(reason)),
                });
            }
        };
        let mut refresh_error = None;
        let state = match self
            .agy_plugin_state(installed.clone(), source.command.clone())
            .await
        {
            Some(AgyPluginState::Missing) => AgyIntegrationState::NotInstalled,
            Some(AgyPluginState::Current) => AgyIntegrationState::Installed,
            Some(AgyPluginState::Foreign) => AgyIntegrationState::Conflict,
            Some(AgyPluginState::Outdated) => {
                let reinstalled = self
                    .run_agy_plugin(&["install".as_ref(), source.directory.as_os_str()])
                    .await;
                if reinstalled.is_ok()
                    && self
                        .agy_plugin_state(installed.clone(), source.command.clone())
                        .await
                        == Some(AgyPluginState::Current)
                {
                    AgyIntegrationState::Installed
                } else {
                    refresh_error = Some(AgyIntegrationError::CommandFailed);
                    AgyIntegrationState::Outdated
                }
            }
            None => {
                refresh_error = Some(AgyIntegrationError::CommandFailed);
                AgyIntegrationState::Unavailable
            }
        };
        Ok(AgyIntegrationStatus {
            plugin_path,
            manual_source: Some(source.directory.to_string_lossy().into_owned()),
            state,
            unintegrated_processes: self.unintegrated_agy_processes().await,
            error: error.or(refresh_error),
        })
    }

    /// ADR0418: refreshes an already-installed Vibe global agy plugin on startup and background
    /// ticks without ever auto-installing when missing or touching foreign plugins.
    pub(crate) async fn reconcile_agy_integration(&self) {
        let _guard = self.agy_global_integration.lock().await;
        let Some(installed) = self.agy_installed_plugin() else {
            return;
        };
        if matches!(
            std::fs::symlink_metadata(&installed),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        ) {
            return;
        }
        let Ok(source) = self.agy_plugin_source().await else {
            return;
        };
        if self.agy_plugin_state(installed, source.command).await == Some(AgyPluginState::Outdated)
        {
            let _ = self
                .run_agy_plugin(&["install".as_ref(), source.directory.as_os_str()])
                .await;
        }
    }

    /// Interactive external agy processes that are neither a verified session nor running inside
    /// a Vibe built-in terminal (ADR0414, macOS only).
    pub(crate) async fn unintegrated_agy_processes(&self) -> Option<u32> {
        let candidates = vibe_platform::interactive_agy_processes(UNINTEGRATED_MIN_AGE)
            .await
            .ok()?;
        let live: Vec<_> = self
            .live_agy_sessions()
            .await
            .into_iter()
            .map(|(_, live)| live.process)
            .collect();
        let builtin_shells: Vec<_> = self
            .database
            .lock()
            .ok()
            .and_then(|db| vibe_storage::WorkspaceRepository::new(&db).list().ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|record| {
                Some(ProcessIdentity {
                    process_id: record.child_process_id?,
                    started_at: record.child_process_started_at?,
                })
            })
            .collect();
        let mut count = 0_u32;
        for candidate in candidates {
            let mut excluded = false;
            for process in &live {
                if *process == candidate
                    || self
                        .hook_processes
                        .is_descendant(*process, candidate)
                        .await
                        .unwrap_or(false)
                {
                    excluded = true;
                    break;
                }
            }
            if !excluded {
                for shell in &builtin_shells {
                    if candidate == *shell
                        || self
                            .hook_processes
                            .is_descendant(candidate, *shell)
                            .await
                            .unwrap_or(false)
                    {
                        excluded = true;
                        break;
                    }
                }
            }
            if !excluded {
                count = count.saturating_add(1);
            }
        }
        Some(count)
    }

    pub(crate) async fn configure_agy_integration(
        &self,
        request: AgyIntegrationConfigure,
    ) -> Result<AgyIntegrationStatus, ApiError> {
        let _guard = self.agy_global_integration.lock().await;
        let Some(installed) = self.agy_installed_plugin() else {
            return self
                .agy_integration_status_locked(Some(AgyIntegrationError::ToolUnavailable))
                .await;
        };
        let source = match self.agy_plugin_source().await {
            Ok(source) => source,
            Err(reason) => return self.agy_integration_status_locked(Some(reason)).await,
        };
        let state = self
            .agy_plugin_state(installed.clone(), source.command.clone())
            .await
            .ok_or_else(internal_error)?;
        let outcome = match (request.enabled, state) {
            (_, AgyPluginState::Foreign) => Err(AgyIntegrationError::ForeignPlugin),
            (true, AgyPluginState::Current) | (false, AgyPluginState::Missing) => Ok(()),
            (true, _) => {
                self.run_agy_plugin(&["install".as_ref(), source.directory.as_os_str()])
                    .await
            }
            (false, _) => {
                self.run_agy_plugin(&[
                    "uninstall".as_ref(),
                    vibe_integrations::AGY_PLUGIN_NAME.as_ref(),
                ])
                .await
            }
        };
        // Confirm by reading the installed copy back, never by the exit status alone.
        let confirmed = self
            .agy_plugin_state(installed, source.command)
            .await
            .is_some_and(|state| {
                if request.enabled {
                    state == AgyPluginState::Current
                } else {
                    state == AgyPluginState::Missing
                }
            });
        let error = match outcome {
            Err(error) => Some(error),
            Ok(()) if !confirmed => Some(AgyIntegrationError::CommandFailed),
            Ok(()) => None,
        };
        self.agy_integration_status_locked(error).await
    }
}
