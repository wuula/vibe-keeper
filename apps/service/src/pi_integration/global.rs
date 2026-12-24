//! ADR0392: the user-chosen global pi extension, its status, and the "not integrated" count.
use super::ServiceState;
use crate::{decode_params, internal_error, invalid_request, serialize_result};
use serde_json::Value;
use std::{path::PathBuf, time::Duration};
use vibe_integrations::{PiGlobalError, PiGlobalExtensionState};
use vibe_platform::ProcessPlatform;
use vibe_protocol::{
    ApiError, Hello, PiIntegrationConfigure, PiIntegrationError, PiIntegrationState,
    PiIntegrationStatus, Request, Response, ToolKind,
};

/// A pi must run this long before it counts as "not integrated", so a Vibe-started pi whose
/// first event is still in flight is never reported.
const UNINTEGRATED_MIN_AGE: Duration = Duration::from_secs(10);

pub(crate) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = crate::require_business_client(peer, "manage pi integration") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "pi.integration.status" => match crate::require_empty_params(request) {
            Ok(()) => state
                .pi_integration_status(None)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "pi.integration.configure" => match decode_params::<PiIntegrationConfigure>(request) {
            Ok(params) => state
                .configure_pi_integration(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        _ => Err(invalid_request("unknown pi integration method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

const fn integration_error(error: PiGlobalError) -> PiIntegrationError {
    match error {
        PiGlobalError::PermissionDenied => PiIntegrationError::PermissionDenied,
        PiGlobalError::ForeignFile => PiIntegrationError::ForeignFile,
        PiGlobalError::DirectoryUnavailable => PiIntegrationError::DirectoryUnavailable,
        PiGlobalError::WriteFailed => PiIntegrationError::WriteFailed,
    }
}

/// What a status read needs: the managed home and, when the helper works, the global source.
struct GlobalSource {
    home: PathBuf,
    source: Result<(String, PathBuf), PiIntegrationError>,
}

impl ServiceState {
    pub(crate) fn pi_global_extension_file(&self) -> Option<PathBuf> {
        let runtime = self.tool_runtime(ToolKind::Pi)?;
        let home = runtime
            .home
            .canonicalize()
            .unwrap_or_else(|_| runtime.home.clone());
        Some(vibe_integrations::pi_global_extension_path(&home))
    }

    async fn pi_global_source(&self) -> Option<GlobalSource> {
        let runtime = self.tool_runtime(ToolKind::Pi)?;
        let home = runtime
            .home
            .canonicalize()
            .unwrap_or_else(|_| runtime.home.clone());
        let source = async {
            let launch = self
                .pi_launch_extension()
                .await
                .ok_or(PiIntegrationError::HelperUnavailable)?;
            let helper = self
                .staged_hook_helper()
                .await
                .map_err(|_| PiIntegrationError::HelperUnavailable)?;
            let presence_dir = self.pi_presence_dir();
            let source = vibe_integrations::pi_global_extension_with_presence(
                &helper,
                &self.claude_hook_endpoint,
                &launch,
                &presence_dir,
            )
            .map_err(|_| PiIntegrationError::HelperUnavailable)?;
            // The manual-install copy is written next to the launch extension (0600).
            let manual = self
                .state_root
                .join("pi-launch-extension")
                .join("vibe-keeper-global.ts");
            let (target, text) = (manual.clone(), source.clone());
            tokio::task::spawn_blocking(move || {
                vibe_integrations::write_pi_launch_extension(&target, &text)
            })
            .await
            .map_err(|_| PiIntegrationError::WriteFailed)?
            .map_err(|_| PiIntegrationError::WriteFailed)?;
            Ok((source, manual))
        }
        .await;
        Some(GlobalSource { home, source })
    }

    /// Reads the state; a Vibe file with older content is refreshed, because the file existing
    /// is the user's choice to keep external pi integrated.
    pub(crate) async fn pi_integration_status(
        &self,
        error: Option<PiIntegrationError>,
    ) -> Result<PiIntegrationStatus, ApiError> {
        let _guard = self.pi_global_integration.lock().await;
        self.pi_integration_status_locked(error).await
    }

    async fn pi_integration_status_locked(
        &self,
        error: Option<PiIntegrationError>,
    ) -> Result<PiIntegrationStatus, ApiError> {
        let Some(GlobalSource { home, source }) = self.pi_global_source().await else {
            return Ok(PiIntegrationStatus {
                home: None,
                extension_path: None,
                manual_source: None,
                state: PiIntegrationState::Unavailable,
                unintegrated_processes: None,
                error: error.or(Some(PiIntegrationError::ToolUnavailable)),
            });
        };
        let extension_path = vibe_integrations::pi_global_extension_path(&home);
        let (state, manual, error) = match source {
            Err(reason) => (
                PiIntegrationState::Unavailable,
                None,
                error.or(Some(reason)),
            ),
            Ok((source, manual)) => {
                let target = home.clone();
                let (state, refresh_error) = tokio::task::spawn_blocking(move || {
                    match vibe_integrations::pi_global_extension_state(&target, &source) {
                        Ok(PiGlobalExtensionState::Outdated) => {
                            match vibe_integrations::install_pi_global_extension(&target, &source) {
                                Ok(()) => (PiIntegrationState::Installed, None),
                                Err(error) => {
                                    (PiIntegrationState::Outdated, Some(integration_error(error)))
                                }
                            }
                        }
                        Ok(PiGlobalExtensionState::Current) => {
                            (PiIntegrationState::Installed, None)
                        }
                        Ok(PiGlobalExtensionState::Missing) => {
                            (PiIntegrationState::NotInstalled, None)
                        }
                        Ok(PiGlobalExtensionState::Foreign) => (PiIntegrationState::Conflict, None),
                        Err(error) => (
                            PiIntegrationState::Unavailable,
                            Some(integration_error(error)),
                        ),
                    }
                })
                .await
                .map_err(|_| internal_error())?;
                (state, Some(manual), error.or(refresh_error))
            }
        };
        Ok(PiIntegrationStatus {
            home: Some(home.to_string_lossy().into_owned()),
            extension_path: Some(extension_path.to_string_lossy().into_owned()),
            manual_source: manual.map(|path| path.to_string_lossy().into_owned()),
            state,
            unintegrated_processes: self.unintegrated_pi_processes().await,
            error,
        })
    }

    /// ADR0418: refreshes an already-installed Vibe global pi extension on startup and background
    /// ticks without ever auto-installing when missing or touching foreign files.
    pub(crate) async fn reconcile_pi_integration(&self) {
        let _guard = self.pi_global_integration.lock().await;
        let Some(extension_path) = self.pi_global_extension_file() else {
            return;
        };
        if matches!(
            std::fs::symlink_metadata(&extension_path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        ) {
            return;
        }
        let Some(GlobalSource {
            home,
            source: Ok((source, _)),
        }) = self.pi_global_source().await
        else {
            return;
        };
        let _ = tokio::task::spawn_blocking(move || {
            if matches!(
                vibe_integrations::pi_global_extension_state(&home, &source),
                Ok(PiGlobalExtensionState::Outdated)
            ) {
                let _ = vibe_integrations::install_pi_global_extension(&home, &source);
            }
        })
        .await;
    }

    pub(crate) async fn configure_pi_integration(
        &self,
        request: PiIntegrationConfigure,
    ) -> Result<PiIntegrationStatus, ApiError> {
        let _guard = self.pi_global_integration.lock().await;
        let Some(GlobalSource { home, source }) = self.pi_global_source().await else {
            return self
                .pi_integration_status_locked(Some(PiIntegrationError::ToolUnavailable))
                .await;
        };
        let outcome = if request.enabled {
            match source {
                Ok((source, _)) => tokio::task::spawn_blocking(move || {
                    vibe_integrations::install_pi_global_extension(&home, &source)
                })
                .await
                .map_err(|_| internal_error())?
                .map_err(integration_error),
                Err(reason) => Err(reason),
            }
        } else {
            tokio::task::spawn_blocking(move || {
                vibe_integrations::remove_pi_global_extension(&home)
            })
            .await
            .map_err(|_| internal_error())?
            .map_err(integration_error)
        };
        self.pi_integration_status_locked(outcome.err()).await
    }

    /// Interactive pi processes that are not, and do not contain, a verified session (macOS).
    pub(crate) async fn unintegrated_pi_processes(&self) -> Option<u32> {
        let candidates = vibe_platform::interactive_pi_processes(UNINTEGRATED_MIN_AGE)
            .await
            .ok()?;
        let live: Vec<_> = self
            .live_pi_sessions()
            .await
            .into_iter()
            .map(|(_, live)| live.process)
            .collect();
        let mut count = 0_u32;
        for candidate in candidates {
            let mut integrated = false;
            for process in &live {
                if *process == candidate
                    || self
                        .hook_processes
                        .is_descendant(*process, candidate)
                        .await
                        .unwrap_or(false)
                {
                    integrated = true;
                    break;
                }
            }
            if !integrated {
                count = count.saturating_add(1);
            }
        }
        Some(count)
    }
}
