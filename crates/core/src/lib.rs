pub mod attention;
pub mod automation;
pub mod completion;
mod retry;
pub use retry::preview_retry_policy;
mod guard;

pub use guard::{
    GuardConfig, GuardCoordinator, GuardError, GuardEvent, GuardExecutorKind, GuardPauseReason,
    GuardSnapshot, GuardState, ManagedTerminalTarget,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use vibe_platform::{PlatformError, TerminalHostIdentity, TerminalLaunchRequest, TerminalPlatform};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceMode {
    Running,
    Paused,
    Stopping,
}

#[must_use]
pub const fn protocol_version() -> u16 {
    vibe_protocol::PROTOCOL_VERSION
}

#[derive(Debug)]
pub struct TerminalCoordinator<P> {
    platform: P,
}

impl<P> TerminalCoordinator<P>
where
    P: TerminalPlatform,
{
    #[must_use]
    pub const fn new(platform: P) -> Self {
        Self { platform }
    }

    /// Launches and revalidates a terminal host through the injected platform boundary.
    ///
    /// # Errors
    ///
    /// Returns a platform error or rejects an identity that does not match the requested terminal
    /// and host generation.
    pub async fn launch_terminal(
        &self,
        request: &TerminalLaunchRequest,
    ) -> Result<TerminalHostIdentity, CoreError> {
        let identity = self.platform.launch(request).await?;
        if identity.terminal_id != request.terminal_id
            || identity.host_generation != request.host_generation
        {
            return Err(CoreError::IdentityMismatch);
        }
        self.platform.validate(&identity).await?;
        Ok(identity)
    }
}

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("platform operation failed")]
    Platform(#[from] PlatformError),
    #[error("platform returned a mismatched terminal identity")]
    IdentityMismatch,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use vibe_platform::testing::{FakePlatform, PlatformCall, PlatformOperation};
    use vibe_protocol::{HostGeneration, TerminalId};

    use super::*;

    #[test]
    fn core_uses_the_shared_protocol_version() {
        assert_eq!(protocol_version(), 1);
    }

    #[tokio::test]
    async fn core_launches_only_through_the_injected_platform_contract() {
        let platform = FakePlatform::new();
        let observer = platform.clone();
        let coordinator = TerminalCoordinator::new(platform);
        let request = TerminalLaunchRequest {
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
            executable: PathBuf::from("test-shell"),
            arguments: Vec::new(),
            working_directory: PathBuf::from("test-workspace"),
        };

        let identity = coordinator
            .launch_terminal(&request)
            .await
            .expect("launch through fake platform");
        assert_eq!(identity.terminal_id, request.terminal_id);
        assert_eq!(
            observer.calls(),
            vec![
                PlatformCall::Terminal(PlatformOperation::LaunchTerminal, request.terminal_id),
                PlatformCall::Terminal(PlatformOperation::ValidateTerminal, request.terminal_id),
            ]
        );
    }
}
