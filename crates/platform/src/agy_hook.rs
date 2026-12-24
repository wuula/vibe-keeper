//! ADR0401: the shell command agy runs for the private Vibe Hook, and the Hook's parent.
use std::path::{Path, PathBuf};

/// The command text agy hands to its Hook shell, or `None` when a path or argument cannot be
/// quoted safely.
///
/// macOS: `exec '<helper>' '<arg>'…`, so the Hook process replaces agy's `sh -c`. Windows:
/// `"<helper>" <arg>…`, because agy runs `cmd /s /c "<command>"`, which strips only the outer
/// quotes (ADR0575); `cmd.exe` stays between agy and the Hook.
#[must_use]
pub fn agy_hook_command(helper: &Path, arguments: &[&str]) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let quote = |text: &str| format!("'{}'", text.replace('\'', "'\"'\"'"));
        let helper = helper.to_str()?;
        if !helper.starts_with('/')
            || helper.chars().any(char::is_control)
            || arguments
                .iter()
                .any(|argument| argument.is_empty() || argument.chars().any(char::is_control))
        {
            return None;
        }
        let mut command = format!("exec {}", quote(helper));
        for argument in arguments {
            command.push(' ');
            command.push_str(&quote(argument));
        }
        Some(command)
    }
    #[cfg(target_os = "windows")]
    {
        let helper = crate::windows::plain_path(helper);
        // `cmd` expands `%NAME%` even inside quotes, so such a path has no safe spelling.
        let text = helper.to_str().filter(|text| {
            helper.is_absolute()
                && !text.contains(['"', '%'])
                && !text.chars().any(char::is_control)
        })?;
        let plain = |argument: &&str| {
            !argument.is_empty()
                && argument
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        };
        arguments
            .iter()
            .all(plain)
            .then(|| format!("\"{text}\" {}", arguments.join(" ")))
    }
}

/// How the private Hook directory is named to agy (`--add-dir`).
///
/// Windows uses the plain `c:\…` form: agy 1.6.4 keeps that spelling and its own directory
/// first, and a lower-case drive also sorts after every `C:\…` launch directory in versions
/// that order workspaces byte-wise (ADR0401 rule 2, ADR0575).
#[must_use]
pub fn agy_hooks_launch_path(path: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let plain = crate::windows::plain_path(path);
        match plain.to_str() {
            Some(text) if text.as_bytes().get(1) == Some(&b':') => {
                let (drive, rest) = text.split_at(1);
                PathBuf::from(format!("{}{rest}", drive.to_ascii_lowercase()))
            }
            _ => plain,
        }
    }
    #[cfg(not(target_os = "windows"))]
    path.to_path_buf()
}

/// Every spelling of `path` agy may order its workspaces by (ADR0401 rule 2).
#[must_use]
pub fn agy_workspace_spellings(path: &Path) -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        // agy keeps the spelling it was given and never sees Rust's `\\?\` canonical form.
        vec![crate::windows::plain_path(path)]
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut all = vec![path.to_path_buf()];
        if let Ok(canonical) = path.canonicalize()
            && canonical != path
        {
            all.push(canonical);
        }
        all
    }
}

/// Whether the Hook directory may lie inside the launch directory. On Windows both candidates
/// are in the user profile, a common launch directory, and agy still works in the launch
/// directory then (ADR0575).
#[must_use]
pub const fn agy_hooks_may_nest() -> bool {
    cfg!(target_os = "windows")
}

/// The agy process that started this Hook helper, looking past the `cmd.exe` agy uses on
/// Windows. The Service still verifies the live ancestry before trusting it.
#[must_use]
pub fn hook_parent_process_id() -> Option<u32> {
    #[cfg(unix)]
    {
        Some(std::os::unix::process::parent_id()).filter(|pid| *pid > 1)
    }
    #[cfg(windows)]
    {
        crate::windows::hook_host_process_id(std::process::id())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn hook_command_execs_the_quoted_helper_with_quoted_arguments() {
        assert_eq!(
            agy_hook_command(Path::new("/A b/it's"), &["agy-hook", "event"]).as_deref(),
            Some("exec '/A b/it'\"'\"'s' 'agy-hook' 'event'")
        );
        assert_eq!(agy_hook_command(Path::new("relative"), &["x"]), None);
        assert_eq!(agy_hook_command(Path::new("/h"), &["a\nb"]), None);
        assert_eq!(agy_hook_command(Path::new("/h"), &[""]), None);
    }

    #[test]
    fn the_hook_command_really_replaces_the_shell() {
        // `sh -c` with this command must leave the helper's parent as the caller of `sh`.
        let command = agy_hook_command(Path::new("/bin/sh"), &["-c", "echo $PPID"]).unwrap();
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &command])
            .output()
            .unwrap();
        let parent: u32 = String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(parent, std::process::id());
    }

    #[test]
    fn the_parent_of_a_test_process_is_known() {
        assert!(hook_parent_process_id().is_some());
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn the_command_survives_cmd_and_unsafe_text_is_refused() {
        let command = agy_hook_command(
            Path::new(r"\\?\C:\Program Files\Vibe\vibe-keeper.exe"),
            &["agy-hook", "event", "--service-endpoint-hex", "5c2e"],
        )
        .unwrap();
        assert_eq!(
            command,
            r#""C:\Program Files\Vibe\vibe-keeper.exe" agy-hook event --service-endpoint-hex 5c2e"#
        );
        for (helper, argument) in [
            (r"C:\a%PATH%\h.exe", "event"),
            ("relative.exe", "event"),
            (r"C:\h.exe", "a&calc"),
            (r"C:\h.exe", ""),
        ] {
            assert!(agy_hook_command(Path::new(helper), &[argument]).is_none());
        }
    }

    #[test]
    fn a_hook_started_through_cmd_finds_the_process_above_it() {
        // This test process stands in for agy; PowerShell stands in for the helper.
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new("cmd")
            .raw_arg(r#"/s /c "powershell -NoProfile -Command "$PID; [Console]::Out.Flush(); Start-Sleep 20"""#)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().unwrap()),
            &mut line,
        )
        .unwrap();
        let helper: u32 = line.trim().parse().unwrap();
        let found = crate::windows::hook_host_process_id(helper);
        let identity = crate::windows::process_identity_sync(helper).unwrap();
        crate::windows::terminate_for_test(identity);
        let _ = child.wait();
        assert_eq!(found, Some(std::process::id()));
    }
}
