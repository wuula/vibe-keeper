//! Private bootstrap helper and control messages.
//!
//! The helper runs as the shell's foreground child. It starts the AI tool as its own foreground
//! child and reports authenticated lifecycle events over a private local endpoint. Control data
//! never passes through the PTY, so it cannot appear in terminal output or be injected by a user
//! typing into the shell.

#[cfg(target_os = "macos")]
use std::path::Path;
use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use vibe_platform::{LocalEndpoint, LocalTransport, PlatformError};

/// Environment variable carrying the private bootstrap control endpoint.
pub const BOOTSTRAP_ENDPOINT_ENV: &str = vibe_platform::BOOTSTRAP_ENDPOINT_ENV;
/// Environment variable carrying the single-use bootstrap nonce.
pub const BOOTSTRAP_NONCE_ENV: &str = vibe_platform::BOOTSTRAP_NONCE_ENV;

/// Command-line switch that selects helper mode in the versioned host executable.
pub const BOOTSTRAP_HELPER_ARGUMENT: &str = "--bootstrap-helper";
/// Helper switch that authenticates this shell launch and exits without starting an AI tool.
pub const BOOTSTRAP_SHELL_ONLY_ARGUMENT: &str = "--shell-only";

/// A control event sent from the helper to the Host.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BootstrapEvent {
    /// Authenticates this launch before any tool process exists.
    Hello {
        nonce: String,
        helper_process_id: u32,
    },
    /// Reports the exact AI tool process started by the helper.
    ToolStarted {
        helper_process_id: u32,
        tool_process_id: u32,
    },
    /// Reports that the previously reported AI tool process has exited.
    ToolExited { tool_process_id: u32 },
}

/// A Host response to a bootstrap control event.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BootstrapReply {
    Accepted,
    Rejected { reason: String },
}

impl BootstrapReply {
    #[must_use]
    pub fn accepted() -> Self {
        Self::Accepted
    }

    #[must_use]
    pub fn rejected(reason: &'static str) -> Self {
        Self::Rejected {
            reason: reason.to_owned(),
        }
    }

    #[must_use]
    pub const fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted)
    }
}

/// Runs the helper mode selected by `--bootstrap-helper`.
///
/// The first argument is either [`BOOTSTRAP_SHELL_ONLY_ARGUMENT`] or the AI tool executable;
/// the remainder are the tool's arguments. The helper stays silent on failure so a broken
/// control channel degrades to `foreground=unknown` instead of writing diagnostics into the
/// user's terminal.
#[must_use]
pub async fn run_helper(arguments: Vec<String>) -> ExitCode {
    match helper(arguments).await {
        Ok(code) => ExitCode::from(code),
        Err(_) => ExitCode::FAILURE,
    }
}

async fn helper(arguments: Vec<String>) -> Result<u8, HelperError> {
    let _interrupt = vibe_platform::bootstrap_interrupt_guard()?;
    let shell_only = arguments.first().map(String::as_str) == Some(BOOTSTRAP_SHELL_ONLY_ARGUMENT);
    let endpoint =
        std::env::var(BOOTSTRAP_ENDPOINT_ENV).map_err(|_| HelperError::MissingEndpoint)?;
    let nonce = std::env::var(BOOTSTRAP_NONCE_ENV).map_err(|_| HelperError::MissingNonce)?;
    let endpoint = LocalEndpoint::parse(endpoint).map_err(|_| HelperError::InvalidEndpoint)?;

    let transport = helper_transport(&endpoint)?;
    let connection = transport
        .connect(&endpoint)
        .await
        .map_err(|_| HelperError::Connect)?;

    send(
        connection.as_ref(),
        &BootstrapEvent::Hello {
            nonce,
            helper_process_id: std::process::id(),
        },
    )
    .await?;
    if !receive_reply(connection.as_ref()).await?.is_accepted() {
        return Err(HelperError::Rejected);
    }

    if shell_only {
        // Authentication is the only purpose of a shell-only helper. The shell returns to its
        // interactive prompt once this process exits, and the Host settles `foreground=shell`.
        return Ok(0);
    }

    let (tool, tool_arguments) = arguments.split_first().ok_or(HelperError::MissingTool)?;
    let mut command = tokio::process::Command::new(tool);
    command
        .args(tool_arguments)
        .kill_on_drop(true)
        // The AI tool must not inherit the control channel secrets.
        .env_remove(BOOTSTRAP_ENDPOINT_ENV)
        .env_remove(BOOTSTRAP_NONCE_ENV);
    let mut child = command.spawn().map_err(|_| HelperError::SpawnTool)?;
    let tool_process_id = child.id().ok_or(HelperError::SpawnTool)?;
    send(
        connection.as_ref(),
        &BootstrapEvent::ToolStarted {
            helper_process_id: std::process::id(),
            tool_process_id,
        },
    )
    .await?;
    if !receive_reply(connection.as_ref()).await?.is_accepted() {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return Err(HelperError::Rejected);
    }

    let status = child.wait().await.map_err(|_| HelperError::WaitTool)?;
    send(
        connection.as_ref(),
        &BootstrapEvent::ToolExited { tool_process_id },
    )
    .await?;
    let _ = receive_reply(connection.as_ref()).await;
    Ok(exit_code(status))
}

#[cfg(target_os = "macos")]
fn helper_transport(
    endpoint: &LocalEndpoint,
) -> Result<vibe_platform::macos::MacOsLocalTransport, HelperError> {
    let root = Path::new(endpoint.as_str())
        .parent()
        .ok_or(HelperError::InvalidEndpoint)?;
    vibe_platform::macos::MacOsLocalTransport::new(root).map_err(|_| HelperError::Transport)
}

#[cfg(target_os = "windows")]
fn helper_transport(
    _endpoint: &LocalEndpoint,
) -> Result<vibe_platform::windows::WindowsLocalTransport, HelperError> {
    vibe_platform::windows::WindowsLocalTransport::for_current_user()
        .map_err(|_| HelperError::Transport)
}

async fn send(
    connection: &dyn vibe_platform::LocalConnection,
    event: &BootstrapEvent,
) -> Result<(), HelperError> {
    let bytes = serde_json::to_vec(event).map_err(|_| HelperError::Protocol)?;
    tokio::time::timeout(std::time::Duration::from_secs(5), connection.send(&bytes))
        .await
        .map_err(|_| HelperError::Protocol)?
        .map_err(|_| HelperError::Protocol)
}

async fn receive_reply(
    connection: &dyn vibe_platform::LocalConnection,
) -> Result<BootstrapReply, HelperError> {
    let bytes = tokio::time::timeout(std::time::Duration::from_secs(5), connection.receive())
        .await
        .map_err(|_| HelperError::Protocol)?
        .map_err(|_| HelperError::Protocol)?;
    serde_json::from_slice(&bytes).map_err(|_| HelperError::Protocol)
}

#[cfg(unix)]
fn exit_code(status: std::process::ExitStatus) -> u8 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .or_else(|| status.signal().map(|_| 1))
        .unwrap_or(1)
}

#[cfg(windows)]
fn exit_code(status: std::process::ExitStatus) -> u8 {
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1)
}

#[derive(Debug, thiserror::Error)]
enum HelperError {
    #[error("bootstrap tool command is missing")]
    MissingTool,
    #[error("bootstrap endpoint is missing")]
    MissingEndpoint,
    #[error("bootstrap nonce is missing")]
    MissingNonce,
    #[error("bootstrap endpoint is invalid")]
    InvalidEndpoint,
    #[error("bootstrap transport is unavailable")]
    Transport,
    #[error("bootstrap control connection failed")]
    Connect,
    #[error("bootstrap control protocol failed")]
    Protocol,
    #[error("bootstrap control event was rejected")]
    Rejected,
    #[error("bootstrap tool could not start")]
    SpawnTool,
    #[error("bootstrap tool wait failed")]
    WaitTool,
}

impl From<PlatformError> for HelperError {
    fn from(_: PlatformError) -> Self {
        Self::Transport
    }
}
