//! ADR0401: the shell command agy runs for the private Vibe Hook, and the Hook's parent.
use std::path::Path;

/// `exec '<helper>' '<arg>'…` on macOS, so the Hook process replaces agy's `sh -c` and its
/// parent is agy itself. `None` elsewhere: Windows runs Hooks through `cmd /c`, which keeps an
/// intermediate process, and is not verified, so no Hook is injected there.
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
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (helper, arguments);
        None
    }
}

/// The process that started this Hook helper (agy, given the `exec` command above).
#[must_use]
pub fn hook_parent_process_id() -> Option<u32> {
    #[cfg(unix)]
    {
        Some(std::os::unix::process::parent_id()).filter(|pid| *pid > 1)
    }
    #[cfg(not(unix))]
    {
        None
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
