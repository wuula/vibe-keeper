//! Default application opening and filesystem boundaries belong to the platform.
use crate::PlatformError;
use std::path::{Component, Path, PathBuf};

/// Resolves a literal child path, rejecting links and platform redirections.
/// # Errors
/// Returns unavailable for invalid, missing or redirected targets.
pub fn workspace_file_path(root: &Path, relative: &str) -> Result<PathBuf, PlatformError> {
    let unavailable =
        || PlatformError::unavailable("project file is unavailable or outside its root");
    if relative.len() > 32768
        || relative.contains(['\\', ':'])
        || relative.chars().any(char::is_control)
        || root.canonicalize().map_err(|_| unavailable())? != root
        || !root.is_dir()
    {
        return Err(unavailable());
    }
    let mut path = root.to_path_buf();
    for part in Path::new(relative).components() {
        let Component::Normal(name) = part else {
            return Err(unavailable());
        };
        path.push(name);
        let metadata = std::fs::symlink_metadata(&path).map_err(|_| unavailable())?;
        if metadata.file_type().is_symlink() {
            return Err(unavailable());
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return Err(unavailable());
            }
        }
    }
    if path.canonicalize().map_err(|_| unavailable())? != path {
        return Err(unavailable());
    }
    Ok(path)
}

#[must_use]
pub fn workspace_file_openable(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// Opens a regular file with the system association, never a shell command string.
/// # Errors
/// Returns unavailable if the target is unsafe or system submission fails.
pub async fn open_workspace_file(path: &Path) -> Result<(), PlatformError> {
    if !workspace_file_openable(path) {
        return Err(PlatformError::unavailable("regular file is unavailable"));
    }
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = tokio::process::Command::new("/usr/bin/open");
        command.arg("--").arg(path);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = tokio::process::Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference='Stop'; Invoke-Item -LiteralPath $env:VIBE_WORKSPACE_FILE",
        ]);
        command.env("VIBE_WORKSPACE_FILE", path);
        crate::configure_background_tokio_command(&mut command);
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), command.status()).await;
    match status {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => Err(PlatformError::unavailable(
            "default application could not open the file",
        )),
    }
}

fn workspace_reveal_directory(path: &Path) -> Result<PathBuf, PlatformError> {
    if std::fs::symlink_metadata(path)
        .map_err(|_| PlatformError::unavailable("project file is unavailable"))?
        .file_type()
        .is_symlink()
    {
        return Err(PlatformError::unavailable("project file is redirected"));
    }
    let directory = if path.is_dir() {
        path
    } else if path.is_file() {
        path.parent()
            .ok_or_else(|| PlatformError::unavailable("project directory is unavailable"))?
    } else {
        return Err(PlatformError::unavailable("project file is unavailable"));
    };
    if directory
        .canonicalize()
        .map_err(|_| PlatformError::unavailable("project directory is unavailable"))?
        != directory
    {
        return Err(PlatformError::unavailable(
            "project directory is redirected",
        ));
    }
    Ok(directory.to_path_buf())
}

fn workspace_reveal_command(path: &Path) -> Result<tokio::process::Command, PlatformError> {
    let directory = workspace_reveal_directory(path)?;
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = tokio::process::Command::new("/usr/bin/open");
        command
            .arg("-R")
            .arg("--")
            .arg(if path.is_file() { path } else { &directory });
        command
    };
    #[cfg(target_os = "windows")]
    let command = {
        let mut command = tokio::process::Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference='Stop'; Invoke-Item -LiteralPath $env:VIBE_WORKSPACE_DIRECTORY",
        ]);
        command.env("VIBE_WORKSPACE_DIRECTORY", &directory);
        crate::configure_background_tokio_command(&mut command);
        command
    };
    Ok(command)
}

/// Reveals a target in the file manager, never executing the selected file itself.
/// # Errors
/// Returns unavailable for missing or redirected targets or unconfirmed system submission.
pub async fn reveal_workspace_file(path: &Path) -> Result<(), PlatformError> {
    let mut command = workspace_reveal_command(path)?;
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(std::time::Duration::from_secs(10), command.status()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => Err(PlatformError::unavailable(
            "project directory opening was not confirmed",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reveal_command_never_launches_app_packages_or_interpolates_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let package = root.join("untrusted ' ; $.app");
        std::fs::create_dir(&package).unwrap();
        let command = workspace_reveal_command(&package).unwrap();
        let arguments = command
            .as_std()
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        #[cfg(target_os = "macos")]
        {
            assert_eq!(command.as_std().get_program(), "/usr/bin/open");
            assert_eq!(arguments, ["-R", "--", package.to_str().unwrap()]);
        }
        #[cfg(target_os = "windows")]
        {
            assert_eq!(command.as_std().get_program(), "powershell.exe");
            assert!(
                arguments
                    .last()
                    .unwrap()
                    .contains("-LiteralPath $env:VIBE_WORKSPACE_DIRECTORY")
            );
            assert!(
                !arguments
                    .iter()
                    .any(|argument| argument.contains("untrusted"))
            );
        }
    }
    #[test]
    fn reveal_only_opens_directories_even_for_scripts_and_rejects_missing_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let script = root.join("中文 ' ; $.sh");
        std::fs::write(&script, "never execute").unwrap();
        assert_eq!(workspace_reveal_directory(&script).unwrap(), root);
        assert_eq!(workspace_reveal_directory(&root).unwrap(), root);
        assert!(workspace_reveal_directory(&root.join("missing")).is_err());
        #[cfg(target_os = "macos")]
        {
            std::os::unix::fs::symlink(&root, root.join("redirect")).unwrap();
            assert!(workspace_reveal_directory(&root.join("redirect")).is_err());
        }
    }
    #[test]
    fn literal_children_only_and_any_regular_file_can_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("中文 ' ; $.md"), "test").unwrap();
        assert!(workspace_file_path(&root, "中文 ' ; $.md").is_ok());
        for name in ["../escape", "/etc/passwd", "C:\\escape", "x\n.md", "./x"] {
            assert!(workspace_file_path(&root, name).is_err());
        }
        for name in [
            ".gitignore",
            ".DS_Store",
            "Dockerfile",
            "unknown.custom",
            "x.exe",
            "x.cmd",
            "x.ps1",
            "x.js",
            "x.py",
            "x.sh",
            "x.lnk",
            "x.url",
            "binary",
        ] {
            let path = root.join(name);
            std::fs::write(&path, "never launch during tests").unwrap();
            assert!(workspace_file_openable(&path), "{name}");
        }
        assert!(!workspace_file_openable(&root));
        assert!(!workspace_file_openable(&root.join("missing")));
        #[cfg(target_os = "macos")]
        {
            std::os::unix::fs::symlink(&root, root.join("link")).unwrap();
            assert!(workspace_file_path(&root, "link/中文 ' ; $.md").is_err());
            std::os::unix::fs::symlink(root.join("binary"), root.join("redirect")).unwrap();
            assert!(!workspace_file_openable(&root.join("redirect")));
            let fifo = root.join("pipe");
            assert!(
                std::process::Command::new("/usr/bin/mkfifo")
                    .arg(&fifo)
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(!workspace_file_openable(&fifo));
        }
    }
}
