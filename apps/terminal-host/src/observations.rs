//! Platform composition for bounded ingress. Never handles the user's protocol stream.
#![cfg_attr(not(target_os = "macos"), allow(clippy::unused_self))]
use std::{path::PathBuf, sync::Arc};
use vibe_platform::PlatformError;
use vibe_protocol::{HostCodexObservation, HostCodexRuntimeIdentity, HostCodexRuntimeLaunch};

pub(crate) struct CodexHostObserver {
    #[cfg(target_os = "macos")]
    ingress: vibe_platform::OwnedCodexObserver,
}

impl CodexHostObserver {
    pub(crate) fn stage(plan: &HostCodexRuntimeLaunch) -> Result<Self, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                ingress: vibe_platform::OwnedCodexObserver::stage(plan.runtime_generation)?,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = plan;
            Err(PlatformError::unavailable("owned observer unsupported"))
        }
    }

    #[allow(clippy::unnecessary_wraps)] // The same composition API rejects unsupported platforms.
    pub(crate) fn context_path(&self) -> Result<PathBuf, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            Ok(self.ingress.context_path())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(PlatformError::unavailable("owned observer unsupported"))
        }
    }

    pub(crate) fn register(
        &self,
        identity: &HostCodexRuntimeIdentity,
    ) -> Result<(), PlatformError> {
        #[cfg(target_os = "macos")]
        {
            self.ingress.register(identity)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = identity;
            Err(PlatformError::unavailable("owned observer unsupported"))
        }
    }

    pub(crate) fn spawn(self: &Arc<Self>) -> IngressTask {
        let observer = Arc::clone(self);
        IngressTask(tokio::spawn(async move {
            #[cfg(target_os = "macos")]
            loop {
                observer.ingress.receive_one().await;
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = observer;
                std::future::pending::<()>().await;
            }
        }))
    }

    pub(crate) fn drain(&self) -> Vec<HostCodexObservation> {
        #[cfg(target_os = "macos")]
        {
            self.ingress.drain()
        }
        #[cfg(not(target_os = "macos"))]
        {
            vec![]
        }
    }

    pub(crate) fn cleanup_confirmed(&self) {
        #[cfg(target_os = "macos")]
        let _ = self.ingress.cleanup_confirmed();
    }
}

pub(crate) struct IngressTask(tokio::task::JoinHandle<()>);
impl Drop for IngressTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}
