use crate::{PlatformError, ProcessIdentity};
use vibe_protocol::HostForeground;

/// Verifies a native session candidate against the terminal and its tracked tool boundary.
///
/// # Errors
/// Returns native inspection failures rather than inferring foreground ownership.
pub async fn verify_terminal_tool_candidate(
    shell: ProcessIdentity,
    candidate: ProcessIdentity,
    tracked: Option<ProcessIdentity>,
) -> Result<bool, PlatformError> {
    #[cfg(target_os = "windows")]
    if tracked.is_none() {
        return Ok(false);
    }
    if candidate.process_id == 0
        || candidate.started_at == 0
        || crate::process_identity(candidate.process_id).await? != candidate
        || !crate::process_is_descendant(candidate, shell).await?
    {
        return Ok(false);
    }
    if let Some(tracked) = tracked
        && ((candidate != tracked && !crate::process_is_descendant(candidate, tracked).await?)
            || terminal_foreground(shell, Some(tracked)).await? != HostForeground::Tool)
    {
        return Ok(false);
    }
    Ok(terminal_foreground(shell, Some(candidate)).await? == HostForeground::Tool)
}

/// Revalidates a terminal's foreground classification using platform-owned evidence.
///
/// # Errors
/// Returns an identity or native inspection error instead of assuming the shell is idle.
pub async fn terminal_foreground(
    shell: ProcessIdentity,
    tool: Option<ProcessIdentity>,
) -> Result<HostForeground, PlatformError> {
    if crate::process_identity(shell.process_id).await? != shell {
        return Ok(HostForeground::Unknown);
    }
    #[cfg(target_os = "macos")]
    {
        use nix::unistd::{Pid, getpgid};
        let output = tokio::process::Command::new("/bin/ps")
            .args(["-p", &shell.process_id.to_string(), "-o", "tpgid="])
            .output()
            .await
            .map_err(|_| PlatformError::unavailable("inspect terminal foreground"))?;
        if !output.status.success() {
            return Err(PlatformError::unavailable("inspect terminal foreground"));
        }
        let foreground = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<i32>()
            .map_err(|_| PlatformError::unavailable("read terminal foreground"))?;
        let state = if let Some(tool) = tool {
            let process_id = i32::try_from(tool.process_id)
                .map_err(|_| PlatformError::unavailable("invalid tool process"))?;
            if crate::process_identity(tool.process_id).await? == tool
                && getpgid(Some(Pid::from_raw(process_id)))
                    .is_ok_and(|group| group.as_raw() == foreground)
            {
                HostForeground::Tool
            } else {
                HostForeground::Unknown
            }
        } else if u32::try_from(foreground).ok() == Some(shell.process_id) {
            HostForeground::Shell
        } else {
            HostForeground::Unknown
        };
        if crate::process_identity(shell.process_id).await? == shell {
            Ok(state)
        } else {
            Ok(HostForeground::Unknown)
        }
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::terminal_foreground(shell, tool).await
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn untracked_windows_descendant_is_not_foreground_evidence() {
        let shell = crate::process_identity(std::process::id()).await.unwrap();
        let mut child = tokio::process::Command::new("cmd.exe")
            .args(["/D", "/C", "ping -n 30 127.0.0.1 >NUL"])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let candidate = crate::process_identity(child.id().unwrap()).await.unwrap();
        let result = verify_terminal_tool_candidate(shell, candidate, None).await;
        child.kill().await.unwrap();
        child.wait().await.unwrap();
        assert!(!result.unwrap());
    }
}
