//! Legacy process generations use the system timezone, independent of the caller's TZ.
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

use crate::{PlatformError, PlatformErrorCode, ProcessIdentity};

fn start_command(process_id: u32) -> Command {
    let mut command = Command::new("/bin/ps");
    command
        .args(["-p", &process_id.to_string(), "-o", "lstart="])
        .env("LC_ALL", "C")
        // Preserve the persisted system-timezone hash, not the Hook's custom timezone.
        .env_remove("TZ");
    command
}

fn decode_start(process_id: u32, output: &Output) -> Result<ProcessIdentity, PlatformError> {
    if !output.status.success() {
        return Err(PlatformError::new(
            PlatformErrorCode::NotFound,
            "process ended during identity verification",
            true,
        ));
    }
    let started = String::from_utf8_lossy(&output.stdout);
    let started = started.trim();
    if started.is_empty() || started.len() > 128 {
        return Err(PlatformError::unavailable("read process start identity"));
    }
    let digest = Sha256::digest(started.as_bytes());
    let started_at = u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 prefix"));
    if started_at == 0 {
        return Err(PlatformError::unavailable("derive process start identity"));
    }
    Ok(ProcessIdentity {
        process_id,
        started_at,
    })
}

/// Reads the existing system-timezone start token without inheriting the caller's TZ.
/// # Errors
/// Rejects an ended process or an unverifiable start time.
pub async fn process_identity(process_id: u32) -> Result<ProcessIdentity, PlatformError> {
    let output = tokio::process::Command::from(start_command(process_id))
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|_| PlatformError::unavailable("inspect process identity"))?;
    decode_start(process_id, &output)
}

pub(crate) fn process_identity_sync(process_id: u32) -> Result<ProcessIdentity, PlatformError> {
    let output = crate::command_output_with_timeout(
        &mut start_command(process_id),
        std::time::Duration::from_secs(2),
    )
    .map_err(|_| PlatformError::unavailable("inspect process identity"))?;
    decode_start(process_id, &output)
}
