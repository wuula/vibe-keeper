use crate::PlatformError;
use std::path::{Component, Path, PathBuf};

/// Validates an explicitly selected terminal URL without opening it.
/// # Errors
/// Returns unavailable for unsupported, ambiguous or oversized destinations.
pub fn validated_terminal_url(value: &str) -> Result<String, PlatformError> {
    let unavailable = || PlatformError::unavailable("terminal link is not a safe HTTP(S) URL");
    if value.len() > 4096
        || value.contains('\\')
        || value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(unavailable());
    }
    let (scheme, remainder) = value.split_once("://").ok_or_else(unavailable)?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(unavailable());
    }
    if remainder
        .split(['/', '?', '#'])
        .next()
        .is_none_or(|authority| authority.contains('@'))
    {
        return Err(unavailable());
    }
    let url = reqwest::Url::parse(value).map_err(|_| unavailable())?;
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err(unavailable());
    }
    let normalized = url.to_string();
    if normalized.len() > 4096 {
        return Err(unavailable());
    }
    Ok(normalized)
}

/// Opens a validated terminal link using the system browser handler.
/// # Errors
/// Returns unavailable if validation or bounded system submission fails.
pub async fn open_terminal_url(value: &str) -> Result<(), PlatformError> {
    let url = validated_terminal_url(value)?;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::open_browser_url(&url),
    )
    .await
    .map_err(|_| PlatformError::unavailable("terminal link opening timed out"))?
}

fn current_user_home() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let raw = std::env::var_os("USERPROFILE");
    #[cfg(not(target_os = "windows"))]
    let raw = std::env::var_os("HOME");
    raw.filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn append_normal_segments(base: &Path, relative: &str) -> Result<PathBuf, PlatformError> {
    let unavailable = || PlatformError::unavailable("terminal path is invalid or unavailable");
    #[cfg(not(target_os = "windows"))]
    if relative.contains('\\') {
        return Err(unavailable());
    }
    let mut joined = base.to_path_buf();
    let mut has_segment = false;
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => {
                joined.push(part);
                has_segment = true;
            }
            _ => return Err(unavailable()),
        }
    }
    if !has_segment {
        return Err(unavailable());
    }
    Ok(joined)
}

fn is_local_absolute_path(value: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        let bytes = value.as_bytes();
        bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
    }
    #[cfg(not(target_os = "windows"))]
    {
        value.starts_with('/') && !value.starts_with("//") && !value.contains('\\')
    }
}

fn strip_home_prefix(value: &str) -> Option<&str> {
    if value == "~" {
        return Some("");
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return Some(rest);
    }
    #[cfg(target_os = "windows")]
    if let Some(rest) = value.strip_prefix("~\\") {
        return Some(rest);
    }
    None
}

fn resolve_terminal_path_with_home(
    value: &str,
    working_directory: Option<&str>,
    home: Option<&Path>,
) -> Result<PathBuf, PlatformError> {
    let unavailable = || PlatformError::unavailable("terminal path is invalid or unavailable");
    if value.is_empty()
        || value.len() > 4096
        || value.starts_with("//")
        || value.starts_with("\\\\")
        || value.chars().any(char::is_control)
    {
        return Err(unavailable());
    }
    let (candidate, relative_base) = if let Some(rest) = strip_home_prefix(value) {
        let home_dir = home
            .ok_or_else(unavailable)?
            .canonicalize()
            .map_err(|_| unavailable())?;
        if !home_dir.is_dir() {
            return Err(unavailable());
        }
        let target = if rest.is_empty() {
            home_dir
        } else {
            append_normal_segments(&home_dir, rest)?
        };
        (target, None)
    } else if is_local_absolute_path(value) {
        let path = Path::new(value);
        for component in path.components() {
            if matches!(component, Component::ParentDir | Component::CurDir) {
                return Err(unavailable());
            }
        }
        (path.to_path_buf(), None)
    } else {
        let directory = working_directory
            .filter(|dir| {
                !dir.is_empty() && dir.len() <= 4096 && !dir.chars().any(char::is_control)
            })
            .ok_or_else(unavailable)?;
        let base = Path::new(directory)
            .canonicalize()
            .map_err(|_| unavailable())?;
        if !base.is_dir() {
            return Err(unavailable());
        }
        let trimmed = value.strip_prefix("./").unwrap_or(value);
        #[cfg(target_os = "windows")]
        let trimmed = trimmed.strip_prefix(".\\").unwrap_or(trimmed);
        let target = append_normal_segments(&base, trimmed)?;
        (target, Some(base))
    };

    let canonical = candidate.canonicalize().map_err(|_| unavailable())?;
    if !canonical.is_file() && !canonical.is_dir() {
        return Err(unavailable());
    }
    if let Some(base) = relative_base
        && !canonical.starts_with(&base)
    {
        return Err(unavailable());
    }
    Ok(canonical)
}

/// Validates and resolves an explicitly confirmed terminal local path (regular file or directory).
///
/// Accepts relative paths within `working_directory`, `~/...` home-relative paths, and local
/// absolute paths. Rejects traversal segments, control characters, UNC network paths and missing
/// or non-regular/non-directory targets.
/// # Errors
/// Returns unavailable if validation fails or the target does not exist.
pub fn resolve_terminal_path(
    value: &str,
    working_directory: Option<&str>,
) -> Result<PathBuf, PlatformError> {
    let home = current_user_home();
    resolve_terminal_path_with_home(value, working_directory, home.as_deref())
}

fn open_terminal_path_command(path: &Path) -> tokio::process::Command {
    #[cfg(target_os = "macos")]
    {
        let mut command = tokio::process::Command::new("/usr/bin/open");
        command.arg("--").arg(path);
        command
    }
    #[cfg(target_os = "windows")]
    {
        let mut command = tokio::process::Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference='Stop'; Invoke-Item -LiteralPath $env:VIBE_TERMINAL_PATH",
        ]);
        command.env("VIBE_TERMINAL_PATH", path);
        crate::configure_background_tokio_command(&mut command);
        command
    }
}

/// Opens a validated local file or directory with the system default handler, never a shell command.
/// # Errors
/// Returns unavailable if validation fails or bounded system submission does not succeed.
pub async fn open_terminal_path(
    value: &str,
    working_directory: Option<&str>,
) -> Result<(), PlatformError> {
    let resolved = resolve_terminal_path(value, working_directory)?;
    let mut command = open_terminal_path_command(&resolved);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(std::time::Duration::from_secs(10), command.status()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => Err(PlatformError::unavailable(
            "default application could not open the terminal path",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_urls_only_allow_explicit_http_destinations() {
        assert_eq!(
            validated_terminal_url("http://localhost:1420").unwrap(),
            "http://localhost:1420/"
        );
        assert_eq!(
            validated_terminal_url("HTTPS://example.com/docs?q=1").unwrap(),
            "https://example.com/docs?q=1"
        );
        for value in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "vscode://file/x",
            "//example.com",
            "https:example.com",
            "https://user:pass@example.com",
            "https://@example.com",
            "https://example.com\\@evil.test",
            "https://example.com\n",
            " https://example.com",
            "https://",
            "-a Calculator",
            "https://example.com/\u{7f}",
        ] {
            assert!(validated_terminal_url(value).is_err(), "accepted {value:?}");
        }
        assert!(
            validated_terminal_url(&format!("https://example.com/{}", "中".repeat(2000))).is_err()
        );
    }

    #[test]
    fn terminal_paths_resolve_files_directories_absolute_and_home_safely() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let ws_root = workspace.path().canonicalize().unwrap();
        let home_root = home.path().canonicalize().unwrap();
        let out_root = outside.path().canonicalize().unwrap();

        let subdir = ws_root.join("backend/storage/pet_dance");
        std::fs::create_dir_all(&subdir).unwrap();
        let video = subdir.join("cat.mp4");
        std::fs::write(&video, b"mp4").unwrap();
        let desktop_video = home_root.join("Desktop/showcase.mp4");
        std::fs::create_dir_all(desktop_video.parent().unwrap()).unwrap();
        std::fs::write(&desktop_video, b"mp4").unwrap();
        let outside_file = out_root.join("note.txt");
        std::fs::write(&outside_file, b"ok").unwrap();

        let wd = ws_root.to_str().unwrap();
        assert_eq!(
            resolve_terminal_path_with_home(
                "backend/storage/pet_dance",
                Some(wd),
                Some(&home_root)
            )
            .unwrap(),
            subdir
        );
        assert_eq!(
            resolve_terminal_path_with_home(
                "./backend/storage/pet_dance/cat.mp4",
                Some(wd),
                Some(&home_root)
            )
            .unwrap(),
            video
        );
        assert_eq!(
            resolve_terminal_path_with_home("~/Desktop/showcase.mp4", Some(wd), Some(&home_root))
                .unwrap(),
            desktop_video
        );
        assert_eq!(
            resolve_terminal_path_with_home("~", Some(wd), Some(&home_root)).unwrap(),
            home_root
        );
        assert_eq!(
            resolve_terminal_path_with_home(
                // Terminals print plain drive paths, not the canonical `\\?\` form.
                outside_file.to_str().unwrap().trim_start_matches(r"\\?\"),
                Some(wd),
                Some(&home_root)
            )
            .unwrap(),
            outside_file
        );

        for rejected in [
            "",
            "../escape",
            "backend/../../escape",
            "~/../escape",
            "//server/share/file.txt",
            "\\\\server\\share\\file.txt",
            "backend/missing.mp4",
            "backend/cat\n.mp4",
            &format!("{}/../escape", ws_root.display()),
        ] {
            assert!(
                resolve_terminal_path_with_home(rejected, Some(wd), Some(&home_root)).is_err(),
                "accepted {rejected:?}"
            );
        }

        #[cfg(target_os = "macos")]
        {
            std::os::unix::fs::symlink(&outside_file, ws_root.join("escape_link")).unwrap();
            assert!(
                resolve_terminal_path_with_home("escape_link", Some(wd), Some(&home_root)).is_err()
            );
            let fifo = ws_root.join("pipe");
            assert!(
                std::process::Command::new("/usr/bin/mkfifo")
                    .arg(&fifo)
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(resolve_terminal_path_with_home("pipe", Some(wd), Some(&home_root)).is_err());

            let command = open_terminal_path_command(&subdir);
            let args: Vec<_> = command
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            assert_eq!(command.as_std().get_program(), "/usr/bin/open");
            assert_eq!(args, ["--", subdir.to_str().unwrap()]);
        }
    }
}
