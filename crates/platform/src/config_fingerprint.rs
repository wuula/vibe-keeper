//! Bounded, read-only fingerprints of the main file in a verified native home.
use crate::{PlatformError, config_filename};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};
use vibe_protocol::{MAX_MODEL_CONFIG_BYTES, ToolKind};
use zeroize::Zeroizing;

fn unavailable() -> PlatformError {
    PlatformError::unavailable("native configuration cannot be checked")
}

/// Reads only config.toml/settings.json in a canonical, verified native home.
/// `None` means a confirmed missing file, not a read failure. No plaintext leaves this function.
/// # Errors
/// Rejects unsafe paths, oversized/non-regular files and unstable reads or replacements.
pub fn native_config_fingerprint(
    home: &Path,
    tool: ToolKind,
) -> Result<Option<String>, PlatformError> {
    Ok(native_config_content(home, tool)?.map(|bytes| format!("{:x}", Sha256::digest(&*bytes))))
}

/// Bounded, stable, no-follow read for native connection compatibility checks.
/// Callers must keep plaintext private and must never log it or send it through RPC.
/// # Errors
/// Uses the same ownership, size and replacement checks as the configuration fingerprint.
pub fn native_config_content(
    home: &Path,
    tool: ToolKind,
) -> Result<Option<Zeroizing<Vec<u8>>>, PlatformError> {
    let first = read_once(home, tool)?;
    if read_once(home, tool)? != first {
        return Err(unavailable());
    }
    Ok(first)
}

fn home_metadata(home: &Path) -> Result<fs::Metadata, PlatformError> {
    if !home.is_absolute() || home.canonicalize().map_err(|_| unavailable())? != home {
        return Err(unavailable());
    }
    for path in home.ancestors() {
        let metadata = fs::symlink_metadata(path).map_err(|_| unavailable())?;
        real_metadata(&metadata, true)?;
    }
    let metadata = fs::symlink_metadata(home).map_err(|_| unavailable())?;
    owner_metadata(&metadata, true)?;
    Ok(metadata)
}

fn real_metadata(metadata: &fs::Metadata, directory: bool) -> Result<(), PlatformError> {
    if metadata.file_type().is_symlink()
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(unavailable());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(unavailable());
        }
    }
    Ok(())
}

pub(crate) fn owner_metadata(
    metadata: &fs::Metadata,
    directory: bool,
) -> Result<(), PlatformError> {
    real_metadata(metadata, directory)?;
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != nix::unistd::Uid::effective().as_raw()
            || metadata.mode() & 0o022 != 0
            || (!directory && (metadata.nlink() != 1 || metadata.mode() & 0o400 == 0))
        {
            return Err(unavailable());
        }
    }
    Ok(())
}

fn same_identity(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.uid() == after.uid()
            && before.mode() == after.mode()
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        before.creation_time() == after.creation_time()
            && before.file_attributes() == after.file_attributes()
    }
}

pub(crate) fn same_snapshot(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        if before.ctime() != after.ctime() || before.ctime_nsec() != after.ctime_nsec() {
            return false;
        }
    }
    same_identity(before, after)
        && before.len() == after.len()
        && before
            .modified()
            .is_ok_and(|time| after.modified().is_ok_and(|next| time == next))
}

fn read_once(home: &Path, tool: ToolKind) -> Result<Option<Zeroizing<Vec<u8>>>, PlatformError> {
    let home_before = home_metadata(home)?;
    let path = home.join(config_filename(tool));
    let stamp = match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            owner_metadata(&metadata, false)?;
            if metadata.len() > MAX_MODEL_CONFIG_BYTES as u64 {
                return Err(unavailable());
            }
            let mut options = fs::OpenOptions::new();
            options.read(true);
            #[cfg(target_os = "macos")]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
            }
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.custom_flags(0x0020_0000);
            }
            let file = options.open(&path).map_err(|_| unavailable())?;
            Some(digest_open_file(&path, &file, &metadata)?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(unavailable()),
    };
    if !same_identity(&home_before, &home_metadata(home)?) {
        return Err(unavailable());
    }
    Ok(stamp)
}

fn digest_open_file(
    path: &Path,
    file: &fs::File,
    before: &fs::Metadata,
) -> Result<Zeroizing<Vec<u8>>, PlatformError> {
    let opened = file.metadata().map_err(|_| unavailable())?;
    owner_metadata(&opened, false)?;
    if !same_snapshot(before, &opened) || opened.len() > MAX_MODEL_CONFIG_BYTES as u64 {
        return Err(unavailable());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_MODEL_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    let after = file.metadata().map_err(|_| unavailable())?;
    let current = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    owner_metadata(&after, false)?;
    owner_metadata(&current, false)?;
    if bytes.len() > MAX_MODEL_CONFIG_BYTES
        || bytes.len() as u64 != opened.len()
        || !same_snapshot(&opened, &after)
        || !same_snapshot(&opened, &current)
    {
        return Err(unavailable());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_fingerprint_compares_content_even_with_equal_size_and_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        for tool in [ToolKind::Codex, ToolKind::Claude] {
            let path = home.join(config_filename(tool));
            assert_eq!(native_config_fingerprint(&home, tool).unwrap(), None);
            fs::write(&path, "old config").unwrap();
            let time = fs::metadata(&path).unwrap().modified().unwrap();
            let original = native_config_fingerprint(&home, tool).unwrap();
            fs::write(&path, "new config").unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(time))
                .unwrap();
            assert_ne!(native_config_fingerprint(&home, tool).unwrap(), original);
            fs::write(&path, "old config").unwrap();
            assert_eq!(native_config_fingerprint(&home, tool).unwrap(), original);
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(std::time::SystemTime::now()))
                .unwrap();
            assert_eq!(native_config_fingerprint(&home, tool).unwrap(), original);
            let replacement = home.join("replacement");
            fs::write(&replacement, "different").unwrap();
            fs::rename(&replacement, &path).unwrap();
            assert_ne!(native_config_fingerprint(&home, tool).unwrap(), original);
            fs::remove_file(&path).unwrap();
            assert_eq!(native_config_fingerprint(&home, tool).unwrap(), None);
            fs::write(&path, "").unwrap();
            assert!(native_config_fingerprint(&home, tool).unwrap().is_some());
        }
    }

    #[test]
    fn config_fingerprint_rejects_oversized_non_files_and_replacements_during_read() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let path = home.join("config.toml");
        fs::create_dir(&path).unwrap();
        assert!(native_config_fingerprint(&home, ToolKind::Codex).is_err());
        fs::remove_dir(&path).unwrap();
        fs::write(&path, vec![255; MAX_MODEL_CONFIG_BYTES]).unwrap();
        assert!(native_config_fingerprint(&home, ToolKind::Codex).is_ok());
        fs::write(&path, vec![255; MAX_MODEL_CONFIG_BYTES + 1]).unwrap();
        assert!(native_config_fingerprint(&home, ToolKind::Codex).is_err());
        fs::write(&path, "original").unwrap();
        let before = fs::metadata(&path).unwrap();
        let file = fs::File::open(&path).unwrap();
        fs::rename(&path, home.join("original")).unwrap();
        // Windows reuses the old creation time and has coarse timestamps.
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&path, "replaced").unwrap();
        assert!(digest_open_file(&path, &file, &before).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn config_fingerprint_rejects_links_and_unsafe_permissions_without_changing_them() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let path = home.join("settings.json");
        let target = home.join("target");
        fs::write(&target, "private").unwrap();
        symlink(&target, &path).unwrap();
        assert!(native_config_fingerprint(&home, ToolKind::Claude).is_err());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&target, &path).unwrap();
        assert!(native_config_fingerprint(&home, ToolKind::Claude).is_err());
        fs::remove_file(&path).unwrap();
        fs::write(&path, "private").unwrap();
        for mode in [0o666, 0o200] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(native_config_fingerprint(&home, ToolKind::Claude).is_err());
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(native_config_fingerprint(&home, ToolKind::Claude).is_ok());
        symlink(&home, home.join("alias")).unwrap();
        assert!(native_config_fingerprint(&home.join("alias"), ToolKind::Claude).is_err());
    }
}
