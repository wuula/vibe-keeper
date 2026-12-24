//! ADR0430: creating workspace files and folders without ever replacing an existing entry.
//!
//! Names follow the strictest rule set of the supported platforms on every platform, so a name
//! created on macOS can also be checked out on Windows.
use crate::{PlatformError, PlatformErrorCode};
use std::path::{Path, PathBuf};

const MAX_NAME_BYTES: usize = 255;
const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

fn invalid(message: &str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::InvalidInput, message, false)
}

/// Checks one new file or folder name.
///
/// # Errors
/// Returns `InvalidInput` for empty, oversized, dot, separator, control-character, Windows
/// reserved or Windows-invalid names.
pub fn validate_workspace_entry_name(name: &str) -> Result<(), PlatformError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(invalid("name is empty or too long"));
    }
    if name == "." || name == ".." {
        return Err(invalid("name cannot be a dot entry"));
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(invalid("name contains a character that is not allowed"));
    }
    if name.starts_with(' ') || name.ends_with(' ') || name.ends_with('.') {
        return Err(invalid(
            "name cannot start with a space or end with a space or dot",
        ));
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix)
            .is_some_and(|digit| digit.len() == 1 && matches!(digit.as_bytes()[0], b'1'..=b'9'))
    };
    if RESERVED.contains(&stem.as_str()) || numbered("COM") || numbered("LPT") {
        return Err(invalid("name is reserved on Windows"));
    }
    Ok(())
}

/// Creates an empty file or a folder named `name` directly inside `parent`.
///
/// `parent` must already be a verified directory inside a workspace root. Files use
/// `create_new`, which also refuses a dangling or live symbolic link at the final path.
///
/// # Errors
/// Returns `InvalidInput` for a bad name, `Conflict` when the entry already exists, and
/// `Unavailable`/`PermissionDenied`/`Io` for other failures.
pub fn create_workspace_entry(
    parent: &Path,
    name: &str,
    directory: bool,
) -> Result<PathBuf, PlatformError> {
    validate_workspace_entry_name(name)?;
    if !std::fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(PlatformError::unavailable("parent folder is unavailable"));
    }
    let path = parent.join(name);
    let result = if directory {
        std::fs::create_dir(&path)
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map(drop)
    };
    result.map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => {
            PlatformError::new(PlatformErrorCode::Conflict, "entry already exists", false)
        }
        // Windows reports a file name taken by a folder as access denied.
        std::io::ErrorKind::PermissionDenied if std::fs::symlink_metadata(&path).is_ok() => {
            PlatformError::new(PlatformErrorCode::Conflict, "entry already exists", false)
        }
        std::io::ErrorKind::PermissionDenied => PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "permission denied",
            false,
        ),
        std::io::ErrorKind::NotFound => PlatformError::unavailable("parent folder is unavailable"),
        _ => PlatformError::new(PlatformErrorCode::Io, "entry could not be created", false),
    })?;
    Ok(path)
}

fn io_error(error: &std::io::Error, action: &str) -> PlatformError {
    match error.kind() {
        std::io::ErrorKind::AlreadyExists => {
            PlatformError::new(PlatformErrorCode::Conflict, "entry already exists", false)
        }
        std::io::ErrorKind::PermissionDenied => PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "permission denied",
            false,
        ),
        std::io::ErrorKind::NotFound => PlatformError::unavailable("entry is unavailable"),
        _ => PlatformError::new(PlatformErrorCode::Io, action, false),
    }
}

/// ADR0444: renames a file or folder within its own folder, never replacing another entry.
///
/// A target that already exists is a conflict, except a case-only change of the same entry on a
/// case-insensitive volume. The existence check and the rename are two steps (known limitation).
///
/// # Errors
/// Returns `InvalidInput` for an invalid name, `Unavailable` for a missing or linked source,
/// `Conflict` when the name is taken and `Io`/`PermissionDenied` when renaming fails.
pub fn rename_workspace_entry(path: &Path, new_name: &str) -> Result<PathBuf, PlatformError> {
    validate_workspace_entry_name(new_name)?;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| PlatformError::unavailable("entry is unavailable"))?;
    if metadata.file_type().is_symlink() {
        return Err(PlatformError::unavailable(
            "linked entries cannot be renamed",
        ));
    }
    let Some(parent) = path.parent() else {
        return Err(PlatformError::unavailable("entry is unavailable"));
    };
    let target = parent.join(new_name);
    if target == path {
        return Ok(target);
    }
    match std::fs::symlink_metadata(&target) {
        Ok(_) => {
            let same = target
                .canonicalize()
                .ok()
                .zip(path.canonicalize().ok())
                .is_some_and(|(target, source)| target == source);
            if !same {
                return Err(PlatformError::new(
                    PlatformErrorCode::Conflict,
                    "entry already exists",
                    false,
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(&error, "entry could not be renamed")),
    }
    std::fs::rename(path, &target)
        .map_err(|error| io_error(&error, "entry could not be renamed"))?;
    Ok(target)
}

const COPY_MAX_ENTRIES: usize = 2_000;
const COPY_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// ADR0461 (M12-T12): moves a file or folder into `dest_parent` as `new_name` without overwriting.
///
/// # Errors
/// Returns [`PlatformError`] if the name is invalid, either path is a symlink or unavailable,
/// `dest_parent` is inside `source`, the target already exists, or the rename fails.
pub fn move_workspace_entry(
    source: &Path,
    dest_parent: &Path,
    new_name: &str,
) -> Result<PathBuf, PlatformError> {
    validate_workspace_entry_name(new_name)?;
    let source_meta = std::fs::symlink_metadata(source)
        .map_err(|_| PlatformError::unavailable("entry is unavailable"))?;
    if source_meta.file_type().is_symlink() {
        return Err(PlatformError::unavailable("linked entries cannot be moved"));
    }
    let parent_meta = std::fs::symlink_metadata(dest_parent)
        .map_err(|_| PlatformError::unavailable("destination folder is unavailable"))?;
    if !parent_meta.is_dir() || parent_meta.file_type().is_symlink() {
        return Err(PlatformError::unavailable("destination must be a folder"));
    }
    if source_meta.is_dir() && dest_parent.starts_with(source) {
        return Err(invalid("cannot move a folder into itself"));
    }
    let target = dest_parent.join(new_name);
    if target == source {
        return Ok(target);
    }
    match std::fs::symlink_metadata(&target) {
        Ok(_) => {
            return Err(PlatformError::new(
                PlatformErrorCode::Conflict,
                "entry already exists",
                false,
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(&error, "entry could not be moved")),
    }
    std::fs::rename(source, &target)
        .map_err(|error| io_error(&error, "entry could not be moved"))?;
    Ok(target)
}

fn copy_tree_bounded(
    source: &Path,
    target: &Path,
    entries: &mut usize,
    bytes: &mut u64,
) -> Result<(), PlatformError> {
    if *entries >= COPY_MAX_ENTRIES {
        return Err(invalid("folder has too many entries to copy"));
    }
    let meta = std::fs::symlink_metadata(source)
        .map_err(|_| PlatformError::unavailable("entry is unavailable"))?;
    if meta.file_type().is_symlink() {
        return Err(PlatformError::unavailable(
            "linked entries cannot be copied",
        ));
    }
    *entries += 1;
    if meta.is_file() {
        *bytes = bytes.saturating_add(meta.len());
        if *bytes > COPY_MAX_BYTES {
            return Err(invalid("entry is too large to copy"));
        }
        std::fs::copy(source, target)
            .map_err(|error| io_error(&error, "entry could not be copied"))?;
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir(target)
            .map_err(|error| io_error(&error, "folder could not be created"))?;
        for child in std::fs::read_dir(source)
            .map_err(|error| io_error(&error, "folder could not be read"))?
        {
            let child = child.map_err(|error| io_error(&error, "folder could not be read"))?;
            copy_tree_bounded(
                &child.path(),
                &target.join(child.file_name()),
                entries,
                bytes,
            )?;
        }
        return Ok(());
    }
    Err(invalid("unsupported entry type"))
}

/// ADR0461 (M12-T12): copies a regular file or folder into `dest_parent` as `new_name` without overwriting.
///
/// # Errors
/// Returns [`PlatformError`] if the name is invalid, a symlink is encountered, `dest_parent` is
/// inside `source`, the copy exceeds size/entry limits, the target exists, or I/O fails.
pub fn copy_workspace_entry(
    source: &Path,
    dest_parent: &Path,
    new_name: &str,
) -> Result<PathBuf, PlatformError> {
    validate_workspace_entry_name(new_name)?;
    let source_meta = std::fs::symlink_metadata(source)
        .map_err(|_| PlatformError::unavailable("entry is unavailable"))?;
    if source_meta.file_type().is_symlink() {
        return Err(PlatformError::unavailable(
            "linked entries cannot be copied",
        ));
    }
    let parent_meta = std::fs::symlink_metadata(dest_parent)
        .map_err(|_| PlatformError::unavailable("destination folder is unavailable"))?;
    if !parent_meta.is_dir() || parent_meta.file_type().is_symlink() {
        return Err(PlatformError::unavailable("destination must be a folder"));
    }
    if source_meta.is_dir() && dest_parent.starts_with(source) {
        return Err(invalid("cannot copy a folder into itself"));
    }
    let target = dest_parent.join(new_name);
    match std::fs::symlink_metadata(&target) {
        Ok(_) => {
            return Err(PlatformError::new(
                PlatformErrorCode::Conflict,
                "entry already exists",
                false,
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(&error, "entry could not be copied")),
    }
    let mut entries = 0_usize;
    let mut bytes = 0_u64;
    copy_tree_bounded(source, &target, &mut entries, &mut bytes)?;
    Ok(target)
}

/// ADR0444: moves a file or folder to the system Trash (macOS) or Recycle Bin (Windows); it is
/// never deleted permanently here.
///
/// # Errors
/// Returns `Unavailable` for a missing or linked entry and `Io` when the system refuses.
pub fn move_workspace_entry_to_trash(path: &Path) -> Result<(), PlatformError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| PlatformError::unavailable("entry is unavailable"))?;
    if metadata.file_type().is_symlink() {
        return Err(PlatformError::unavailable(
            "linked entries cannot be deleted",
        ));
    }
    #[cfg(target_os = "macos")]
    {
        let text = path
            .to_str()
            .ok_or_else(|| PlatformError::unavailable("path is not UTF-8"))?;
        let url =
            objc2_foundation::NSURL::fileURLWithPath(&objc2_foundation::NSString::from_str(text));
        objc2_foundation::NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|_| {
                PlatformError::new(
                    PlatformErrorCode::Io,
                    "entry could not be moved to the Trash",
                    false,
                )
            })
    }
    #[cfg(target_os = "windows")]
    {
        // The path travels in an environment variable, never inside the script text.
        let method = if metadata.is_dir() {
            "DeleteDirectory"
        } else {
            "DeleteFile"
        };
        let script = format!(
            "$ErrorActionPreference='Stop'; Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.FileIO.FileSystem]::{method}($env:VIBE_TRASH_PATH, 'OnlyErrorDialogs', 'SendToRecycleBin')"
        );
        let mut command = std::process::Command::new("powershell.exe");
        command
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &script,
            ])
            .env("VIBE_TRASH_PATH", path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        crate::configure_background_command(&mut command);
        let status = command
            .status()
            .map_err(|_| PlatformError::unavailable("recycle bin is unavailable"))?;
        if status.success() && std::fs::symlink_metadata(path).is_err() {
            Ok(())
        } else {
            Err(PlatformError::new(
                PlatformErrorCode::Io,
                "entry could not be moved to the Recycle Bin",
                false,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_stays_in_the_folder_and_never_replaces_another_entry() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("a.txt");
        std::fs::write(&file, "a").unwrap();
        std::fs::write(root.path().join("taken.txt"), "keep").unwrap();
        std::fs::create_dir(root.path().join("dir")).unwrap();
        let renamed = rename_workspace_entry(&file, "b.txt").unwrap();
        assert_eq!(renamed, root.path().join("b.txt"));
        assert_eq!(std::fs::read(&renamed).unwrap(), b"a");
        assert!(!file.exists());
        let conflict = rename_workspace_entry(&renamed, "taken.txt").unwrap_err();
        assert_eq!(conflict.code, PlatformErrorCode::Conflict);
        assert_eq!(
            std::fs::read(root.path().join("taken.txt")).unwrap(),
            b"keep"
        );
        for invalid in ["", "..", "x/y", "bad:name", "CON"] {
            assert!(rename_workspace_entry(&renamed, invalid).is_err());
        }
        assert!(
            rename_workspace_entry(&root.path().join("dir"), "folder")
                .unwrap()
                .is_dir()
        );
        // A case-only change of the same entry is allowed.
        let upper = rename_workspace_entry(&renamed, "B.txt").unwrap();
        assert_eq!(
            std::fs::read_dir(root.path())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name() == "B.txt")
                .count(),
            1
        );
        assert!(upper.exists());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.path().join("taken.txt"), root.path().join("link"))
                .unwrap();
            assert!(rename_workspace_entry(&root.path().join("link"), "other").is_err());
            assert!(move_workspace_entry_to_trash(&root.path().join("link")).is_err());
        }
        assert!(move_workspace_entry_to_trash(&root.path().join("missing")).is_err());
    }

    /// Moves a real file to the system Trash; run by hand only (`--ignored`).
    #[test]
    #[ignore = "touches the user's Trash"]
    fn trash_moves_an_entry_out_of_its_folder() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("vibe-keeper-trash-probe.txt");
        std::fs::write(&file, "probe").unwrap();
        move_workspace_entry_to_trash(&file).unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn names_follow_the_strictest_platform_rules() {
        for valid in [
            "a.txt",
            "README",
            ".gitignore",
            "中文 名称.md",
            "console.log",
            "COM10",
            "LPT0.txt",
            "a b",
            "x".repeat(255).as_str(),
        ] {
            assert!(validate_workspace_entry_name(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "a:b",
            "a*b",
            "a?b",
            "a\"b",
            "a<b",
            "a>b",
            "a|b",
            "a\nb",
            "a\u{7f}",
            " lead",
            "trail ",
            "trail.",
            "CON",
            "con",
            "Nul.txt",
            "aux.tar.gz",
            "COM1",
            "lpt9.log",
            "x".repeat(256).as_str(),
        ] {
            assert!(
                validate_workspace_entry_name(invalid).is_err(),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn entries_are_created_once_and_never_replace_anything() {
        let root = tempfile::tempdir().unwrap();
        let file = create_workspace_entry(root.path(), "new.txt", false).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"");
        let folder = create_workspace_entry(root.path(), "src", true).unwrap();
        assert!(folder.is_dir());
        std::fs::write(&file, "kept").unwrap();
        for (name, directory) in [
            ("new.txt", false),
            ("new.txt", true),
            ("src", false),
            ("src", true),
        ] {
            let error = create_workspace_entry(root.path(), name, directory).unwrap_err();
            assert_eq!(error.code, PlatformErrorCode::Conflict, "{name}");
        }
        assert_eq!(std::fs::read(&file).unwrap(), b"kept");
        assert!(create_workspace_entry(&root.path().join("missing"), "a", false).is_err());
        assert!(create_workspace_entry(&file, "a", false).is_err());
        assert_eq!(
            create_workspace_entry(root.path(), "bad/name", false)
                .unwrap_err()
                .code,
            PlatformErrorCode::InvalidInput
        );
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("target.txt");
            std::os::unix::fs::symlink(&target, root.path().join("dangling")).unwrap();
            assert_eq!(
                create_workspace_entry(root.path(), "dangling", false)
                    .unwrap_err()
                    .code,
                PlatformErrorCode::Conflict
            );
            assert!(!target.exists());
        }
    }
}

/// ADR0431: replaces a regular file's content atomically.
///
/// The bytes go to a new temporary file in the same folder (`create_new`), are flushed to disk,
/// take the original's permissions and then replace the file with one rename, so readers see
/// either the old or the new content. The temporary file is removed on any failure.
///
/// # Errors
/// Returns `Unavailable` when `path` is not a regular file (symbolic links included) and
/// `Io`/`PermissionDenied` when writing or replacing fails.
pub fn write_workspace_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), PlatformError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| PlatformError::unavailable("file is unavailable"))?;
    if !metadata.is_file() {
        return Err(PlatformError::unavailable(
            "only regular files can be saved",
        ));
    }
    replace_atomic(path, bytes, Some(metadata.permissions()), false)
}

/// ADR0439: creates or replaces a file atomically (scratch texts and "save as").
///
/// An existing target must be a regular file (symbolic links and folders are refused) and keeps
/// its permissions; a new file gets owner-only permissions when `private`, otherwise the system
/// default. The parent folder must already exist.
///
/// # Errors
/// Returns `Unavailable` for a non-regular target or missing parent folder and
/// `Io`/`PermissionDenied` when writing or replacing fails.
pub fn write_file_atomic_creating(
    path: &Path,
    bytes: &[u8],
    private: bool,
) -> Result<(), PlatformError> {
    let permissions = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Some(metadata.permissions()),
        Ok(_) => {
            return Err(PlatformError::unavailable(
                "only regular files can be saved",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(PlatformError::unavailable("file is unavailable")),
    };
    if !path.parent().is_some_and(Path::is_dir) {
        return Err(PlatformError::unavailable("folder is unavailable"));
    }
    replace_atomic(path, bytes, permissions, private)
}

/// Writes `bytes` to a same-folder `create_new` temporary file, flushes it, applies
/// `permissions` (or owner-only when `private` and new) and renames it over `path`.
fn replace_atomic(
    path: &Path,
    bytes: &[u8],
    permissions: Option<std::fs::Permissions>,
    private: bool,
) -> Result<(), PlatformError> {
    use std::io::Write as _;
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(PlatformError::unavailable("file is unavailable"));
    };
    let temporary = parent.join(format!(
        ".{}.vibe-{}.tmp",
        name.to_string_lossy(),
        uuid::Uuid::new_v4().simple()
    ));
    let io = |error: std::io::Error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "permission denied",
            false,
        ),
        _ => PlatformError::new(PlatformErrorCode::Io, "file could not be saved", false),
    };
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private && permissions.is_none() {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if let Some(permissions) = permissions {
            std::fs::set_permissions(&temporary, permissions)?;
        }
        std::fs::rename(&temporary, path)
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(io(error));
    }
    #[cfg(unix)]
    if let Ok(directory) = std::fs::File::open(parent) {
        let _ = directory.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod write_tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_content_keeps_permissions_and_leaves_no_temporary() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("a.txt");
        std::fs::write(&path, "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        write_workspace_file_atomic(&path, b"new content").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new content");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        let names: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("a.txt")]);
        assert!(write_workspace_file_atomic(root.path(), b"x").is_err());
        assert!(write_workspace_file_atomic(&root.path().join("missing"), b"x").is_err());
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("t.txt");
            std::fs::write(&target, "outside").unwrap();
            std::os::unix::fs::symlink(&target, root.path().join("link")).unwrap();
            assert!(write_workspace_file_atomic(&root.path().join("link"), b"x").is_err());
            assert_eq!(std::fs::read(&target).unwrap(), b"outside");
        }
    }

    #[test]
    fn creating_write_makes_private_new_files_replaces_regular_files_and_refuses_others() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("untitled-1.txt");
        write_file_atomic_creating(&path, b"first", true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        write_file_atomic_creating(&path, b"second", true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        let names: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("untitled-1.txt")]);
        assert!(write_file_atomic_creating(root.path(), b"x", false).is_err());
        assert!(
            write_file_atomic_creating(&root.path().join("missing/a.txt"), b"x", false).is_err()
        );
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("t.txt");
            std::fs::write(&target, "outside").unwrap();
            std::os::unix::fs::symlink(&target, root.path().join("link")).unwrap();
            assert!(write_file_atomic_creating(&root.path().join("link"), b"x", false).is_err());
            assert_eq!(std::fs::read(&target).unwrap(), b"outside");
        }
    }

    #[test]
    fn move_and_copy_refuse_conflicts_and_self_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::create_dir_all(root.join("dest")).unwrap();
        std::fs::write(root.join("src/a.txt"), b"hello").unwrap();
        // Copy file and folder
        let copied =
            copy_workspace_entry(&root.join("src/a.txt"), &root.join("dest"), "a.txt").unwrap();
        assert_eq!(std::fs::read(&copied).unwrap(), b"hello");
        assert!(
            copy_workspace_entry(&root.join("src/a.txt"), &root.join("dest"), "a.txt").is_err()
        );
        // Cannot move or copy folder into itself
        assert!(move_workspace_entry(&root.join("src"), &root.join("src/nested"), "src").is_err());
        assert!(copy_workspace_entry(&root.join("src"), &root.join("src/nested"), "src").is_err());
        // Move file cleanly
        let moved =
            move_workspace_entry(&root.join("src/a.txt"), &root.join("dest"), "moved.txt").unwrap();
        assert_eq!(std::fs::read(&moved).unwrap(), b"hello");
        assert!(!root.join("src/a.txt").exists());
    }
}
