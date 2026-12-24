//! Immutable per-content helper copies keep existing Hook processes valid across upgrades.
use crate::PlatformError;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

const MAX_STAGED_HOOK_VERSIONS: usize = 1024;
const MAX_HOOK_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClaudeHookCleanup {
    pub removed_versions: usize,
    pub removed_bytes: u64,
}

#[must_use]
pub fn bundled_hook_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "vibe-keeper.exe"
    } else {
        "vibe-keeper"
    }
}

/// Stages an application-supplied executable in an already private state directory.
/// # Errors
/// Rejects links, oversized files, corrupted existing versions and I/O failures.
pub fn stage_claude_hook(source: &Path, private_root: &Path) -> Result<PathBuf, PlatformError> {
    stage_helper(source, private_root, "claude-hook")
}

fn stage_helper(
    source: &Path,
    private_root: &Path,
    namespace: &str,
) -> Result<PathBuf, PlatformError> {
    let invalid = || PlatformError::unavailable("bundled helper is unavailable or unsafe");
    let metadata = fs::symlink_metadata(source).map_err(|_| invalid())?;
    if unsafe_metadata(&metadata) || !metadata.is_file() || metadata.len() > MAX_HOOK_BYTES {
        return Err(invalid());
    }
    let root_metadata = fs::symlink_metadata(private_root).map_err(|_| invalid())?;
    if unsafe_metadata(&root_metadata) || !root_metadata.is_dir() {
        return Err(invalid());
    }
    let bytes = fs::read(source).map_err(|_| invalid())?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let mut directory = private_root.to_path_buf();
    for part in [namespace, digest.as_str()] {
        directory.push(part);
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(invalid()),
        }
        let metadata = fs::symlink_metadata(&directory).map_err(|_| invalid())?;
        if unsafe_metadata(&metadata) || !metadata.is_dir() {
            return Err(invalid());
        }
    }
    let destination = directory.join(bundled_hook_name());
    match fs::symlink_metadata(&destination) {
        Ok(metadata) => {
            if unsafe_metadata(&metadata)
                || !metadata.is_file()
                || metadata.len() != bytes.len() as u64
                || fs::read(&destination).map_err(|_| invalid())? != bytes
            {
                return Err(invalid());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let temporary = directory.join(format!(".install-{}", uuid::Uuid::new_v4()));
            let result = (|| {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temporary)
                    .map_err(|_| invalid())?;
                file.write_all(&bytes).map_err(|_| invalid())?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(fs::Permissions::from_mode(0o700))
                        .map_err(|_| invalid())?;
                }
                file.sync_all().map_err(|_| invalid())?;
                fs::rename(&temporary, &destination).map_err(|_| invalid())
            })();
            if result.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            result?;
        }
        Err(_) => return Err(invalid()),
    }
    Ok(destination)
}

/// Removes obsolete, unreferenced content-addressed Claude helpers while keeping one fallback.
///
/// Only directories with a lowercase SHA-256 name and exactly one regular bundled helper are
/// eligible. Unknown entries, links/reparse points and directories with extra content are left
/// untouched. The current helper, every helper accepted by `referenced`, and the newest remaining
/// old helper are retained.
///
/// # Errors
/// Rejects an unsafe root/current helper, excessive directory contents, reference-check failures,
/// or an I/O failure while deleting an otherwise eligible version.
pub fn prune_staged_claude_hooks<F>(
    private_root: &Path,
    current: &Path,
    mut referenced: F,
) -> Result<ClaudeHookCleanup, PlatformError>
where
    F: FnMut(&Path) -> Result<bool, PlatformError>,
{
    let invalid = || PlatformError::unavailable("staged Claude helper cleanup is unavailable");
    let root_metadata = fs::symlink_metadata(private_root).map_err(|_| invalid())?;
    if unsafe_metadata(&root_metadata) || !root_metadata.is_dir() {
        return Err(invalid());
    }
    let versions_root = private_root.join("claude-hook");
    let root_metadata = fs::symlink_metadata(&versions_root).map_err(|_| invalid())?;
    if unsafe_metadata(&root_metadata) || !root_metadata.is_dir() {
        return Err(invalid());
    }

    let mut candidates = Vec::new();
    let mut entries = fs::read_dir(&versions_root).map_err(|_| invalid())?;
    for index in 0..=MAX_STAGED_HOOK_VERSIONS {
        let Some(entry) = entries.next() else {
            break;
        };
        let entry = entry.map_err(|_| invalid())?;
        if index == MAX_STAGED_HOOK_VERSIONS {
            return Err(invalid());
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.len() != 64
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            continue;
        }
        let directory = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&directory) else {
            continue;
        };
        if unsafe_metadata(&metadata) || !metadata.is_dir() {
            continue;
        }
        let Ok(mut contents) = fs::read_dir(&directory) else {
            continue;
        };
        let Some(Ok(helper_entry)) = contents.next() else {
            continue;
        };
        if helper_entry.file_name() != bundled_hook_name() || contents.next().is_some() {
            continue;
        }
        let helper = helper_entry.path();
        let Ok(helper_metadata) = fs::symlink_metadata(&helper) else {
            continue;
        };
        if unsafe_metadata(&helper_metadata)
            || !helper_metadata.is_file()
            || helper_metadata.len() > MAX_HOOK_BYTES
        {
            continue;
        }
        let Ok(helper_digest) = file_digest(&helper) else {
            continue;
        };
        if helper_digest != name {
            continue;
        }
        candidates.push(StagedHookCandidate {
            directory,
            helper,
            bytes: helper_metadata.len(),
            modified: helper_metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        });
    }

    if !candidates
        .iter()
        .any(|candidate| candidate.helper == current)
    {
        return Err(invalid());
    }
    let mut removable = Vec::new();
    for candidate in candidates {
        if candidate.helper != current && !referenced(&candidate.helper)? {
            removable.push(candidate);
        }
    }
    if let Some(fallback) = removable
        .iter()
        .max_by_key(|candidate| candidate.modified)
        .map(|candidate| candidate.helper.clone())
    {
        removable.retain(|candidate| candidate.helper != fallback);
    }

    let mut cleanup = ClaudeHookCleanup::default();
    for candidate in removable {
        fs::remove_file(&candidate.helper).map_err(|_| invalid())?;
        fs::remove_dir(&candidate.directory).map_err(|_| invalid())?;
        cleanup.removed_versions += 1;
        cleanup.removed_bytes = cleanup.removed_bytes.saturating_add(candidate.bytes);
    }
    Ok(cleanup)
}

struct StagedHookCandidate {
    directory: PathBuf,
    helper: PathBuf,
    bytes: u64,
    modified: SystemTime,
}

fn file_digest(path: &Path) -> Result<String, std::io::Error> {
    let mut file = fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        digest.update(&chunk[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn unsafe_metadata(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// Validates an explicit home and resolves system path aliases without accepting linked homes.
/// # Errors
/// Rejects relative/control paths, links/reparse points and unreadable directories.
pub fn resolve_claude_config_home(home: &Path) -> Result<PathBuf, PlatformError> {
    let invalid = || PlatformError::unavailable("invalid Claude configuration directory");
    if !home.is_absolute()
        || home
            .to_str()
            .is_none_or(|h| h.len() > 4096 || h.chars().any(char::is_control))
        || home.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err(invalid());
    }
    match fs::symlink_metadata(home) {
        Ok(metadata) => {
            if unsafe_metadata(&metadata) || !metadata.is_dir() {
                return Err(invalid());
            }
            fs::canonicalize(home).map_err(|_| invalid())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = home.parent().ok_or_else(invalid)?;
            Ok(resolve_claude_config_home(parent)?.join(home.file_name().ok_or_else(invalid)?))
        }
        Err(_) => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upgrades_keep_previous_helper_and_reject_corruption() {
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        let root = d.path().join("private");
        fs::create_dir(&root).unwrap();
        fs::write(&source, b"first").unwrap();
        let first = stage_claude_hook(&source, &root).unwrap();
        assert_eq!(stage_claude_hook(&source, &root).unwrap(), first);
        fs::write(&source, b"second").unwrap();
        let second = stage_claude_hook(&source, &root).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(first).unwrap(), b"first");
        fs::write(&second, b"broken").unwrap();
        assert!(stage_claude_hook(&source, &root).is_err());
    }

    #[test]
    fn cleanup_removes_only_strict_unreferenced_versions_and_keeps_a_fallback() {
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        let root = d.path().join("private");
        fs::create_dir(&root).unwrap();
        let mut versions = Vec::new();
        for bytes in [
            b"first".as_slice(),
            b"second",
            b"third",
            b"unsafe-extra",
            b"current",
        ] {
            fs::write(&source, bytes).unwrap();
            versions.push(stage_claude_hook(&source, &root).unwrap());
        }
        let referenced = versions[1].clone();
        let current = versions[4].clone();
        let unknown = root.join("claude-hook").join("unknown");
        fs::create_dir(&unknown).unwrap();
        fs::write(unknown.join("keep"), b"keep").unwrap();
        let extra = versions[3].parent().unwrap().join("extra");
        fs::write(&extra, b"keep").unwrap();

        let cleanup =
            prune_staged_claude_hooks(&root, &current, |candidate| Ok(candidate == referenced))
                .unwrap();

        assert_eq!(cleanup.removed_versions, 1);
        assert_ne!(versions[0].exists(), versions[2].exists());
        assert!(referenced.exists());
        assert!(versions[3].exists());
        assert!(current.exists());
        assert!(unknown.exists());
        assert!(extra.exists());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_ignores_linked_and_non_exact_version_directories() {
        use std::os::unix::fs::symlink;

        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        let root = d.path().join("private");
        fs::create_dir(&root).unwrap();
        fs::write(&source, b"current").unwrap();
        let current = stage_claude_hook(&source, &root).unwrap();
        let outside = d.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join(bundled_hook_name()), b"outside").unwrap();
        let linked = root.join("claude-hook").join("a".repeat(64));
        symlink(&outside, &linked).unwrap();

        let cleanup = prune_staged_claude_hooks(&root, &current, |_| Ok(false)).unwrap();

        assert_eq!(cleanup, ClaudeHookCleanup::default());
        assert!(linked.exists());
        assert!(outside.join(bundled_hook_name()).exists());
    }
}
