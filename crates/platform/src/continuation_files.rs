//! Private, bounded native-record snapshots. References survive uncertain launches and restart.
use crate::{
    PlatformError,
    model_config_files::{private_directory, verify_private},
};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const CONTINUATION_SNAPSHOT_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Largest native record read as the source of a cross-tool import (ADR0563). Only the smaller
/// selection made from it is ever staged.
pub const CONTINUATION_SOURCE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// An owned discovery Home containing exactly one selected Claude snapshot.
pub struct ClaudeImportSource {
    directory: tempfile::TempDir,
    record: PathBuf,
    source: Uuid,
}
impl ClaudeImportSource {
    #[must_use]
    pub fn home(&self) -> &Path {
        self.directory.path()
    }
    #[must_use]
    pub fn record(&self) -> &Path {
        &self.record
    }
}
impl Drop for ClaudeImportSource {
    fn drop(&mut self) {
        if let Some(parent) = self.record.parent() {
            let _ = discard_continuation_snapshot(parent, self.source);
        }
    }
}

/// Stages one snapshot for native discovery without writing to the user's default Home.
/// # Errors
/// Rejects unsafe roots, nil identities and invalid/oversized snapshot bytes.
pub fn stage_claude_import_source(
    root: &Path,
    source: Uuid,
    bytes: &[u8],
) -> Result<ClaudeImportSource, PlatformError> {
    if source.is_nil() || bytes.is_empty() || !bytes.ends_with(b"\n") {
        return Err(unavailable());
    }
    private_directory(root)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("selected-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(root).map_err(|_| unavailable())?;
    #[cfg(target_os = "windows")]
    crate::windows::private_files::secure_directory(directory.path())?;
    private_directory(directory.path())?;
    let mut folder = directory.path().to_path_buf();
    for component in [".claude", "projects", "vibe-selected"] {
        folder.push(component);
        private_directory(&folder)?;
    }
    let record = stage_continuation_snapshot(&folder, source, bytes)?;
    Ok(ClaudeImportSource {
        directory,
        record,
        source,
    })
}
fn unavailable() -> PlatformError {
    PlatformError::unavailable("continuation resource unavailable")
}

/// Reads exactly one regular native record under an already verified native Home.
/// # Errors
/// Rejects links, escapes, oversized/incomplete records and concurrent replacement.
pub fn read_continuation_record(root: &Path, path: &Path) -> Result<Vec<u8>, PlatformError> {
    read_bounded_record(root, path, CONTINUATION_SNAPSHOT_MAX_BYTES)
}

/// [`read_continuation_record`] with the larger bound of a cross-tool import source.
/// # Errors
/// Same rejections as [`read_continuation_record`].
pub fn read_continuation_source(root: &Path, path: &Path) -> Result<Vec<u8>, PlatformError> {
    read_bounded_record(root, path, CONTINUATION_SOURCE_MAX_BYTES)
}

fn read_bounded_record(root: &Path, path: &Path, limit: u64) -> Result<Vec<u8>, PlatformError> {
    if !path.starts_with(root) || path.canonicalize().ok().as_deref() != Some(path) {
        return Err(unavailable());
    }
    let before = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    crate::config_fingerprint::owner_metadata(&before, false)?;
    if !before.is_file() || before.file_type().is_symlink() || before.len() > limit {
        return Err(unavailable());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path).map_err(|_| unavailable())?;
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if !crate::config_fingerprint::same_snapshot(&before, &metadata) {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    let after = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    if bytes.len() as u64 != before.len()
        || !bytes.ends_with(b"\n")
        || !crate::config_fingerprint::same_snapshot(&before, &after)
    {
        return Err(unavailable());
    }
    Ok(bytes)
}

/// Fingerprints the complete selected file set without reading hidden history beyond its budget.
/// # Errors
/// Rejects links, escapes, non-regular or unstable files, including replacement of an old segment.
pub fn continuation_record_fingerprint(
    root: &Path,
    paths: &[PathBuf],
) -> Result<String, PlatformError> {
    use sha2::{Digest, Sha256};
    if paths.is_empty() {
        return Err(unavailable());
    }
    let mut sorted = paths.to_vec();
    sorted.sort();
    let mut hash = Sha256::new();
    for path in sorted {
        if !path.starts_with(root) || path.canonicalize().ok().as_deref() != Some(&path) {
            return Err(unavailable());
        }
        let metadata = fs::symlink_metadata(&path).map_err(|_| unavailable())?;
        crate::config_fingerprint::owner_metadata(&metadata, false)?;
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(metadata.len().to_be_bytes());
        let time = metadata
            .modified()
            .map_err(|_| unavailable())?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| unavailable())?;
        hash.update(time.as_nanos().to_be_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            hash.update(metadata.dev().to_be_bytes());
            hash.update(metadata.ino().to_be_bytes());
            hash.update(metadata.ctime().to_be_bytes());
            hash.update(metadata.ctime_nsec().to_be_bytes());
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::MetadataExt;
            hash.update(metadata.creation_time().to_be_bytes());
            hash.update(metadata.file_attributes().to_be_bytes());
        }
        let after = fs::symlink_metadata(&path).map_err(|_| unavailable())?;
        if !crate::config_fingerprint::same_snapshot(&metadata, &after) {
            return Err(unavailable());
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// Creates at most eight private snapshots, including retained references from earlier processes.
/// # Errors
/// Rejects unsafe roots, existing files, and capacity before writing any snapshot bytes.
pub fn stage_continuation_snapshot(
    root: &Path,
    plan: Uuid,
    bytes: &[u8],
) -> Result<PathBuf, PlatformError> {
    stage_snapshot(root, plan, bytes, CONTINUATION_SNAPSHOT_MAX_BYTES)
}
/// [`stage_continuation_snapshot`] for the copy of a branched conversation (ADR0582), which may be
/// as large as the record it was cut from.
/// # Errors
/// Same rejections as [`stage_continuation_snapshot`].
pub fn stage_branch_copy(root: &Path, id: Uuid, bytes: &[u8]) -> Result<PathBuf, PlatformError> {
    stage_snapshot(root, id, bytes, CONTINUATION_SOURCE_MAX_BYTES)
}
fn stage_snapshot(
    root: &Path,
    plan: Uuid,
    bytes: &[u8],
    limit: u64,
) -> Result<PathBuf, PlatformError> {
    if bytes.len() as u64 > limit {
        return Err(unavailable());
    }
    private_directory(root)?;
    let entries = fs::read_dir(root)
        .map_err(|_| unavailable())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| unavailable())?;
    let mut count = 0;
    let mut total = 0;
    for entry in entries {
        if entry.path().extension().is_some_and(|ext| ext == "jsonl") {
            verify_snapshot(root, &entry.path())?;
            count += 1;
            total += entry.metadata().map_err(|_| unavailable())?.len();
        }
    }
    if count >= 8 || total + bytes.len() as u64 > 128 * 1024 * 1024 {
        return Err(unavailable());
    }
    let path = root.join(format!("{plan}.jsonl"));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|_| unavailable())?;
    #[cfg(target_os = "windows")]
    crate::windows::private_files::claim_from_administrators(&path)?;
    verify_private(&path, false)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| unavailable())?;
    let mut permissions = file.metadata().map_err(|_| unavailable())?.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)
        .map_err(|_| unavailable())?;
    verify_snapshot(root, &path)?;
    Ok(path)
}

/// Deletes only an unconsumed snapshot whose caller still owns its plan.
/// # Errors
/// Rejects links, wrong roots, or changed permissions. Unknown/running references must not call this.
pub fn discard_continuation_snapshot(root: &Path, plan: Uuid) -> Result<(), PlatformError> {
    verify_private(root, true)?;
    let path = root.join(format!("{plan}.jsonl"));
    verify_snapshot(root, &path)?;
    #[cfg(target_os = "windows")]
    {
        let mut permissions = fs::metadata(&path)
            .map_err(|_| unavailable())?
            .permissions();
        // Windows only: this clears the read-only attribute and does not change the ACL.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&path, permissions).map_err(|_| unavailable())?;
    }
    fs::remove_file(path).map_err(|_| unavailable())
}

fn verify_snapshot(root: &Path, path: &Path) -> Result<(), PlatformError> {
    verify_private(root, true)?;
    if path.parent() != Some(root) || path.canonicalize().ok().as_deref() != Some(path) {
        return Err(unavailable());
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    crate::config_fingerprint::owner_metadata(&metadata, false)?;
    if !metadata.permissions().readonly() {
        return Err(unavailable());
    }
    #[cfg(target_os = "windows")]
    crate::windows::private_files::check(path)?;
    Ok(())
}
/// Returns private snapshot identities and creation times, without reading history bytes.
/// # Errors
/// Rejects unrecognized entries and unsafe roots; retained unknown files are never deleted here.
pub fn continuation_snapshots(
    root: &Path,
) -> Result<Vec<(Uuid, std::time::SystemTime)>, PlatformError> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    verify_private(root, true)?;
    let mut result = Vec::new();
    for entry in fs::read_dir(root).map_err(|_| unavailable())?.take(9) {
        let path = entry.map_err(|_| unavailable())?.path();
        verify_snapshot(root, &path)?;
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse().ok())
            .ok_or_else(unavailable)?;
        let time = fs::metadata(&path)
            .and_then(|m| m.modified())
            .map_err(|_| unavailable())?;
        result.push((id, time));
    }
    if result.len() > 8 {
        return Err(unavailable());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_claude_discovery_is_private_single_file_and_reclaimed() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap().join("imports");
        let source = Uuid::new_v4();
        let staged = stage_claude_import_source(&root, source, b"{}\n").unwrap();
        let home = staged.home().to_path_buf();
        assert_eq!(
            staged.record().file_name().unwrap(),
            format!("{source}.jsonl").as_str()
        );
        assert_eq!(
            read_continuation_record(staged.record().parent().unwrap(), staged.record()).unwrap(),
            b"{}\n"
        );
        verify_private(&home, true).unwrap();
        assert!(!home.join(".claude/settings.json").exists());
        drop(staged);
        assert!(!home.exists());
    }
    #[test]
    fn preserves_original_bytes_and_counts_restart_references() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("snapshots");
        let bytes = b"{\"sessionId\":\"original\",\"thinking\":\"opaque\"}\n";
        let first = Uuid::new_v4();
        let path = stage_continuation_snapshot(&root, first, bytes).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(read_continuation_record(&root, &path).unwrap(), bytes);
        assert!(stage_continuation_snapshot(&root, first, bytes).is_err());
        for _ in 1..8 {
            stage_continuation_snapshot(&root, Uuid::new_v4(), bytes).unwrap();
        }
        assert!(stage_continuation_snapshot(&root, Uuid::new_v4(), bytes).is_err());
        discard_continuation_snapshot(&root, first).unwrap();
        stage_continuation_snapshot(&root, Uuid::new_v4(), bytes).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn rejects_source_links_and_partial_or_oversized_records() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let path = root.join("record");
        fs::write(&path, b"partial").unwrap();
        assert!(read_continuation_record(&root, &path).is_err());
        fs::write(&path, b"complete\n").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read_continuation_record(&root, &link).is_err());
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(CONTINUATION_SNAPSHOT_MAX_BYTES + 1)
            .unwrap();
        assert!(read_continuation_record(&root, &path).is_err());
    }
}
