//! ADR0403: agy continuation sources — the complete transcript bytes, a boundary fingerprint
//! and the CLI version. agy has no fork; continuation is a text handoff only.
use super::{AgyError, MAX_TRANSCRIPT_BYTES, find_agy_transcript_file};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path, process::Command, time::Duration};
use uuid::Uuid;

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// The complete bytes of one transcript, bounded and newline-terminated.
///
/// # Errors
/// `TooLarge` beyond the transcript limit; `Unreadable` for links, non-files, a partial last line
/// or I/O failures.
pub fn agy_continuation_record(path: &Path) -> Result<Vec<u8>, AgyError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| AgyError::Unreadable)?;
    if !metadata.is_file() {
        return Err(AgyError::Unreadable);
    }
    if metadata.len() > MAX_TRANSCRIPT_BYTES {
        return Err(AgyError::TooLarge);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_TRANSCRIPT_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| AgyError::Unreadable)?;
    if bytes.len() as u64 > MAX_TRANSCRIPT_BYTES {
        return Err(AgyError::TooLarge);
    }
    // A transcript being appended may end mid-step; never a stable boundary.
    if bytes.is_empty() || !bytes.ends_with(b"\n") {
        return Err(AgyError::Unreadable);
    }
    // ADR0582: a branched conversation keeps its first steps in the source's transcript only.
    let mut complete = super::branch::inherited_lines(path, &bytes);
    if complete.is_empty() {
        return Ok(bytes);
    }
    complete.append(&mut bytes);
    if complete.len() as u64 > MAX_TRANSCRIPT_BYTES {
        return Err(AgyError::TooLarge);
    }
    Ok(complete)
}

/// Fingerprint of the transcript of `conversation_id`: its path and exact bytes.
#[must_use]
pub fn agy_continuation_fingerprint(home: &Path, conversation_id: Uuid) -> Option<String> {
    let file = find_agy_transcript_file(home, conversation_id)?;
    let bytes = agy_continuation_record(&file.path).ok()?;
    let mut digest = Sha256::new();
    digest.update(file.path.as_os_str().as_encoded_bytes());
    digest.update([0]);
    digest.update(&bytes);
    Some(
        digest
            .finalize()
            .iter()
            .fold(String::with_capacity(64), |mut out, byte| {
                use std::fmt::Write as _;
                let _ = write!(out, "{byte:02x}");
                out
            }),
    )
}

/// `agy --version` (1.5.14 prints `1.5.14` on stdout).
///
/// # Errors
/// `Unreadable` when the executable cannot run, fails, times out or prints no `x.y.z`.
pub fn agy_version(executable: &Path) -> Result<String, AgyError> {
    let mut command = Command::new(executable);
    command.arg("--version");
    vibe_platform::configure_background_command(&mut command);
    let output = vibe_platform::command_output_with_timeout(&mut command, VERSION_TIMEOUT)
        .map_err(|_| AgyError::Unreadable)?;
    if !output.status.success() {
        return Err(AgyError::Unreadable);
    }
    [&output.stdout, &output.stderr]
        .into_iter()
        .filter_map(|stream| std::str::from_utf8(stream).ok())
        .flat_map(str::lines)
        .map(str::trim)
        .find(|line| {
            let parts: Vec<_> = line.split('.').collect();
            parts.len() == 3 && parts.iter().all(|part| part.parse::<u32>().is_ok())
        })
        .map(str::to_owned)
        .ok_or(AgyError::Unreadable)
}
