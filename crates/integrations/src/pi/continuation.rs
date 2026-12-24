//! ADR0391: pi continuation sources — raw session bytes, version, boundary fingerprint and
//! evidence that a new session was created by `pi --fork <source>`.
use super::{MAX_SESSION_BYTES, PiError, find_pi_session_file};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path, process::Command, time::Duration};
use uuid::Uuid;

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// The complete bytes of one pi session file, bounded and newline-terminated.
///
/// # Errors
/// `TooLarge` beyond the session size limit; `Unreadable` for links, non-files, partial lines
/// or I/O failures.
pub fn pi_continuation_record(path: &Path) -> Result<Vec<u8>, PiError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| PiError::Unreadable)?;
    if !metadata.is_file() {
        return Err(PiError::Unreadable);
    }
    if metadata.len() > MAX_SESSION_BYTES {
        return Err(PiError::TooLarge);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_SESSION_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| PiError::Unreadable)?;
    if bytes.len() as u64 > MAX_SESSION_BYTES {
        return Err(PiError::TooLarge);
    }
    // A file being appended may end mid-record; never treat that as a stable boundary.
    if !bytes.ends_with(b"\n") {
        return Err(PiError::Unreadable);
    }
    Ok(bytes)
}

/// Fingerprint of the session file for `session_id`: its path and exact bytes.
#[must_use]
pub fn pi_continuation_fingerprint(home: &Path, session_id: Uuid) -> Option<String> {
    let file = find_pi_session_file(home, session_id)?;
    let bytes = pi_continuation_record(&file.path).ok()?;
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

/// `pi --version` with the given agent directory; pi 0.74.2 prints it on stderr.
///
/// # Errors
/// `Unreadable` when the executable cannot run, fails, times out or prints no `x.y.z`.
pub fn pi_version(executable: &Path, home: &Path) -> Result<String, PiError> {
    let mut command = Command::new(executable);
    command
        .arg("--version")
        .env("PI_CODING_AGENT_DIR", home)
        .env("PI_OFFLINE", "1");
    vibe_platform::configure_background_command(&mut command);
    let output = vibe_platform::command_output_with_timeout(&mut command, VERSION_TIMEOUT)
        .map_err(|_| PiError::Unreadable)?;
    if !output.status.success() {
        return Err(PiError::Unreadable);
    }
    [&output.stderr, &output.stdout]
        .into_iter()
        .filter_map(|stream| std::str::from_utf8(stream).ok())
        .flat_map(str::lines)
        .map(str::trim)
        .find(|line| {
            let parts: Vec<_> = line.split('.').collect();
            parts.len() == 3 && parts.iter().all(|part| part.parse::<u32>().is_ok())
        })
        .map(str::to_owned)
        .ok_or(PiError::Unreadable)
}

fn records(bytes: &[u8]) -> Option<Vec<Value>> {
    if !bytes.ends_with(b"\n") {
        return None;
    }
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(serde_json::from_slice)
        .collect::<Result<Vec<_>, _>>()
        .ok()
}

/// Whether `fork` is a new pi session created from `source_file` by `pi --fork`.
///
/// pi 0.74.2 writes a fresh header (`id` = the new UUID, `parentSession` = the source path as
/// given) and copies the source entries with their ids. The source may have grown since, so the
/// copied entries must equal a non-empty prefix of the source's entries.
#[must_use]
pub fn pi_fork_evidence(
    source_file: &Path,
    source_id: Uuid,
    fork_id: Uuid,
    original: &[u8],
    fork: &[u8],
) -> bool {
    if source_id == fork_id {
        return false;
    }
    let (Some(original), Some(fork)) = (records(original), records(fork)) else {
        return false;
    };
    let (Some((source_header, source_entries)), Some((fork_header, fork_entries))) =
        (original.split_first(), fork.split_first())
    else {
        return false;
    };
    let header_is = |header: &Value, id: Uuid| {
        header["type"] == "session" && header["id"].as_str() == Some(&id.hyphenated().to_string())
    };
    let parent_matches = fork_header["parentSession"]
        .as_str()
        .and_then(|parent| Path::new(parent).canonicalize().ok())
        .zip(source_file.canonicalize().ok())
        .is_some_and(|(parent, source)| parent == source);
    let copied = fork_entries
        .iter()
        .zip(source_entries)
        .take_while(|(fork, source)| fork == source)
        .count();
    header_is(source_header, source_id)
        && header_is(fork_header, fork_id)
        && parent_matches
        && copied > 0
        // Everything after the copied prefix must be new: the fork never re-uses a source entry.
        && fork_entries[copied..].iter().all(|entry| {
            !source_entries
                .iter()
                .any(|source| source["id"] == entry["id"] && !entry["id"].is_null())
        })
}
