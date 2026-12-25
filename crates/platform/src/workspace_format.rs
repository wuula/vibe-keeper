//! ADR0462 (M12-T17): bounded, shell-free local code formatting using project/system formatters.
use crate::{PlatformError, PlatformErrorCode};
use std::ffi::{OsStr, OsString};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const FORMAT_TIMEOUT: Duration = Duration::from_secs(10);
const FORMAT_MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatOutcome {
    pub content: Vec<u8>,
    pub formatter: String,
    pub changed: bool,
}

fn find_local_prettier(root: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let name = "prettier.cmd";
    #[cfg(not(windows))]
    let name = "prettier";
    let candidate = root.join("node_modules").join(".bin").join(name);
    if std::fs::symlink_metadata(&candidate).is_ok() {
        Some(candidate)
    } else {
        None
    }
}

/// `base` followed by the toolchains' own install directories, which installers often leave out of
/// the shell's PATH (ADR0589).
fn formatter_path(base: Option<&OsStr>, home: Option<&Path>) -> OsString {
    let mut paths: Vec<PathBuf> = base
        .map(|value| std::env::split_paths(value).collect())
        .unwrap_or_default();
    paths.extend(home.map(|home| home.join(".cargo").join("bin")));
    if cfg!(not(windows)) {
        paths.push(PathBuf::from("/usr/local/go/bin"));
    }
    std::env::join_paths(paths).unwrap_or_else(|_| base.unwrap_or_default().to_owned())
}

/// The caller's login-shell environment with a PATH that also covers [`formatter_path`].
fn formatter_environment(login: &[(String, String)]) -> Vec<(OsString, OsString)> {
    let inherited = std::env::var_os("PATH");
    let base = login
        .iter()
        .rev()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| OsStr::new(value))
        .or(inherited.as_deref());
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let path = formatter_path(base, home.as_deref());
    let mut environment: Vec<(OsString, OsString)> = login
        .iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
    environment.push(("PATH".into(), path));
    environment
}

fn run_stdin_formatter(
    program: &Path,
    args: &[&str],
    cwd: &Path,
    input: &[u8],
    environment: &[(OsString, OsString)],
) -> Result<Vec<u8>, PlatformError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .envs(environment.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PlatformError::unavailable("formatter is not installed")
        } else {
            PlatformError::new(PlatformErrorCode::Io, "formatter could not start", false)
        }
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let bytes = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(out) = stdout {
            let _ = out
                .take((FORMAT_MAX_OUTPUT_BYTES + 1) as u64)
                .read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + FORMAT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(PlatformError::new(
                        PlatformErrorCode::Io,
                        "formatter timed out",
                        false,
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                return Err(PlatformError::new(
                    PlatformErrorCode::Io,
                    "formatter wait failed",
                    false,
                ));
            }
        }
    };
    let output = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(PlatformError::new(
            PlatformErrorCode::InvalidInput,
            "formatter rejected syntax or failed",
            false,
        ));
    }
    if output.len() > FORMAT_MAX_OUTPUT_BYTES
        || output.contains(&0)
        || std::str::from_utf8(&output).is_err()
    {
        return Err(PlatformError::new(
            PlatformErrorCode::Io,
            "formatter returned invalid or oversized output",
            false,
        ));
    }
    Ok(output)
}

/// Formats `input` UTF-8 bytes for `relative_path` inside `root` without invoking a shell.
/// `login` is the user's login-shell environment, or empty when it is not known.
///
/// # Errors
/// Returns [`PlatformError`] if `input` is not valid UTF-8 or exceeds limits, no formatter is
/// available for the extension, the formatter fails/times out, or its output is invalid.
pub fn format_workspace_text(
    root: &Path,
    relative_path: &str,
    input: &[u8],
    login: &[(String, String)],
) -> Result<FormatOutcome, PlatformError> {
    if input.len() > FORMAT_MAX_OUTPUT_BYTES
        || input.contains(&0)
        || std::str::from_utf8(input).is_err()
    {
        return Err(PlatformError::new(
            PlatformErrorCode::InvalidInput,
            "content must be UTF-8 within the format size limit",
            false,
        ));
    }
    let ext = Path::new(relative_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let environment = formatter_environment(login);
    let (formatter_name, output) = match ext.as_str() {
        "rs" => (
            "rustfmt".to_owned(),
            run_stdin_formatter(Path::new("rustfmt"), &[], root, input, &environment)?,
        ),
        "go" => (
            "gofmt".to_owned(),
            run_stdin_formatter(Path::new("gofmt"), &[], root, input, &environment)?,
        ),
        "py" => (
            "ruff".to_owned(),
            run_stdin_formatter(
                Path::new("ruff"),
                &["format", "--stdin-filename", relative_path, "-"],
                root,
                input,
                &environment,
            )?,
        ),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "css" | "scss" | "html" | "md"
        | "markdown" | "yaml" | "yml" => {
            let prettier_bin =
                find_local_prettier(root).unwrap_or_else(|| PathBuf::from("prettier"));
            (
                "prettier".to_owned(),
                run_stdin_formatter(
                    &prettier_bin,
                    &["--stdin-filepath", relative_path],
                    root,
                    input,
                    &environment,
                )?,
            )
        }
        "json" => {
            let prettier = find_local_prettier(root);
            if let Some(prettier_bin) = prettier
                && let Ok(out) = run_stdin_formatter(
                    &prettier_bin,
                    &["--stdin-filepath", relative_path],
                    root,
                    input,
                    &environment,
                )
            {
                ("prettier".to_owned(), out)
            } else {
                let text = std::str::from_utf8(input).map_err(|_| {
                    PlatformError::new(PlatformErrorCode::InvalidInput, "invalid UTF-8", false)
                })?;
                let parsed: serde_json::Value = serde_json::from_str(text).map_err(|_| {
                    PlatformError::new(
                        PlatformErrorCode::InvalidInput,
                        "invalid JSON syntax",
                        false,
                    )
                })?;
                let mut pretty = serde_json::to_string_pretty(&parsed).map_err(|_| {
                    PlatformError::new(PlatformErrorCode::Io, "JSON format failed", false)
                })?;
                pretty.push('\n');
                ("json".to_owned(), pretty.into_bytes())
            }
        }
        _ => {
            return Err(PlatformError::unavailable(
                "no built-in formatter mapping for this file type",
            ));
        }
    };
    let changed = output != input;
    Ok(FormatOutcome {
        content: output,
        formatter: formatter_name,
        changed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_builtin_formatter_formats_and_rejects_bad_syntax() {
        let dir = tempfile::tempdir().unwrap();
        let outcome =
            format_workspace_text(dir.path(), "data.json", br#"{"b":1,"a":[2,3]}"#, &[]).unwrap();
        assert_eq!(outcome.formatter, "json");
        assert!(outcome.changed);
        assert!(
            std::str::from_utf8(&outcome.content)
                .unwrap()
                .contains('\n')
        );
        assert!(format_workspace_text(dir.path(), "bad.json", b"{broken", &[]).is_err());
        assert!(format_workspace_text(dir.path(), "notes.unknown", b"hello", &[]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn system_formatter_is_found_through_the_login_shell_path() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let tool = bin.join("rustfmt");
        std::fs::write(&tool, "#!/bin/sh\n/bin/cat\nprintf \"$MARK\"\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let login = [
            ("PATH".to_owned(), bin.to_string_lossy().into_owned()),
            ("MARK".to_owned(), "from-login".to_owned()),
        ];
        let outcome = format_workspace_text(dir.path(), "a.rs", b"x ", &login).unwrap();
        assert_eq!(outcome.content, b"x from-login");
    }

    #[test]
    fn formatter_path_adds_toolchain_directories_after_the_users_own() {
        let home = std::env::temp_dir();
        let first = home.join("first");
        let path = formatter_path(Some(first.as_os_str()), Some(&home));
        let paths: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(paths[0], first);
        assert_eq!(paths[1], home.join(".cargo").join("bin"));
    }
}
