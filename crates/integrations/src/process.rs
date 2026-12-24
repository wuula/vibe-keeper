use async_trait::async_trait;
use vibe_platform::{PlatformError, ProcessIdentity, ProcessPlatform};

/// Host process verifier delegating identity and bounded ancestry to the platform boundary.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProcessPlatform;

#[async_trait]
impl ProcessPlatform for SystemProcessPlatform {
    async fn identity(&self, process_id: u32) -> Result<ProcessIdentity, PlatformError> {
        vibe_platform::process_identity(process_id).await
    }
    async fn terminate_process(&self, identity: ProcessIdentity) -> Result<(), PlatformError> {
        vibe_platform::terminate_process(identity).await
    }
    async fn is_descendant(
        &self,
        child: ProcessIdentity,
        ancestor: ProcessIdentity,
    ) -> Result<bool, PlatformError> {
        vibe_platform::process_is_descendant(child, ancestor).await
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, BufReader};

    #[tokio::test]
    async fn windows_hook_ancestry_requires_live_generations_and_real_parent_chain() {
        let platform = SystemProcessPlatform;
        let own = platform.identity(std::process::id()).await.unwrap();
        let script = "$p=Start-Process powershell.exe -ArgumentList '-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 30' -WindowStyle Hidden -PassThru; [Console]::WriteLine($p.Id); $p.WaitForExit()";
        let mut command = tokio::process::Command::new("powershell.exe");
        command
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        vibe_platform::configure_background_tokio_command(&mut command);
        let mut parent = command.kill_on_drop(true).spawn().unwrap();
        let parent_identity = platform.identity(parent.id().unwrap()).await.unwrap();
        let mut line = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            BufReader::new(parent.stdout.take().unwrap()).read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        let child = platform
            .identity(line.trim().parse().unwrap())
            .await
            .unwrap();
        assert!(
            platform
                .is_descendant(child, parent_identity)
                .await
                .unwrap()
        );
        assert!(platform.is_descendant(child, own).await.unwrap());
        assert!(!platform.is_descendant(own, child).await.unwrap_or(false));
        assert!(!platform.is_descendant(child, child).await.unwrap());
        assert!(
            !platform
                .is_descendant(
                    ProcessIdentity {
                        started_at: child.started_at.wrapping_add(1),
                        ..child
                    },
                    own
                )
                .await
                .unwrap()
        );
        assert!(
            !platform
                .is_descendant(
                    child,
                    ProcessIdentity {
                        started_at: own.started_at.wrapping_add(1),
                        ..own
                    }
                )
                .await
                .unwrap()
        );
        platform.terminate_process(child).await.unwrap();
        parent.wait().await.unwrap();
        assert!(!platform.is_descendant(child, own).await.unwrap_or(false));
    }
}
