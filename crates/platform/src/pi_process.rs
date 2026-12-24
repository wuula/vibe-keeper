//! ADR0392: counts running interactive pi processes for a "not integrated" hint only.
//! The result never selects a session or authorizes an operation.
use crate::{PlatformError, ProcessIdentity};
use std::time::Duration;

/// Foreground, terminal-attached `agy` processes of the current user running at least
/// `min_age` (ADR0414). `agy` runs as `<dir>/agy`, so the command basename is the evidence.
///
/// # Errors
/// Returns an error when the process table cannot be read, or on platforms without support.
pub async fn interactive_agy_processes(
    min_age: Duration,
) -> Result<Vec<ProcessIdentity>, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(move || macos::scan(min_age, interactive_agy_row))
            .await
            .map_err(|_| PlatformError::unavailable("inspect agy processes"))?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = min_age;
        Err(PlatformError::unavailable(
            "agy process inspection unavailable",
        ))
    }
}

/// Foreground, terminal-attached `pi` processes of the current user running at least
/// `min_age`. pi sets its process title to `pi`, so the process name is the evidence.
///
/// # Errors
/// Returns an error when the process table cannot be read, or on platforms without support.
pub async fn interactive_pi_processes(
    min_age: Duration,
) -> Result<Vec<ProcessIdentity>, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(move || macos::scan(min_age, interactive_pi_row))
            .await
            .map_err(|_| PlatformError::unavailable("inspect pi processes"))?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = min_age;
        Err(PlatformError::unavailable(
            "pi process inspection unavailable",
        ))
    }
}

/// `ps` elapsed time `[[dd-]hh:]mm:ss` in seconds.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn elapsed_seconds(value: &str) -> Option<u64> {
    let (days, clock) = match value.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, value),
    };
    let parts = clock
        .split(':')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let (hours, minutes, seconds) = match parts.as_slice() {
        [minutes, seconds] => (0, *minutes, *seconds),
        [hours, minutes, seconds] => (*hours, *minutes, *seconds),
        _ => return None,
    };
    Some(((days * 24 + hours) * 60 + minutes) * 60 + seconds)
}

/// Splits the first seven `ps` columns plus the remaining command string (which may hold spaces).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_ps_row(line: &str) -> Option<([&str; 7], &str)> {
    let mut rest = line.trim_start();
    let mut columns = [""; 7];
    for slot in &mut columns {
        let end = rest.find(char::is_whitespace)?;
        *slot = &rest[..end];
        rest = rest[end..].trim_start();
    }
    (!rest.is_empty()).then_some((columns, rest.trim_end()))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn interactive_row(
    line: &str,
    uid: u32,
    min_age: Duration,
    matches_name: impl FnOnce(&str) -> bool,
) -> Option<u32> {
    let ([row_uid, pid, group, foreground, tty, state, elapsed], comm) = parse_ps_row(line)?;
    (row_uid.parse::<u32>().ok()? == uid
        && matches_name(comm)
        && tty != "??"
        && tty != "-"
        && !state.contains('Z')
        && group == foreground
        && elapsed_seconds(elapsed)? >= min_age.as_secs())
    .then(|| pid.parse().ok())
    .flatten()
}

/// One `ps -axo uid=,pid=,pgid=,tpgid=,tty=,stat=,etime=,comm=` row that is an interactive pi.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn interactive_pi_row(line: &str, uid: u32, min_age: Duration) -> Option<u32> {
    interactive_row(line, uid, min_age, |comm| comm == "pi")
}

/// One `ps` row that is an interactive `agy` (`comm` ends with path component `agy`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn interactive_agy_row(line: &str, uid: u32, min_age: Duration) -> Option<u32> {
    interactive_row(line, uid, min_age, |comm| {
        std::path::Path::new(comm)
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            == Some("agy")
    })
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{Duration, PlatformError, ProcessIdentity};
    use std::process::Command;

    pub(super) fn scan(
        min_age: Duration,
        parse: fn(&str, u32, Duration) -> Option<u32>,
    ) -> Result<Vec<ProcessIdentity>, PlatformError> {
        let mut command = Command::new("/bin/ps");
        command.args(["-axo", "uid=,pid=,pgid=,tpgid=,tty=,stat=,etime=,comm="]);
        let output = crate::command_output_with_timeout(&mut command, Duration::from_secs(2))
            .map_err(|_| PlatformError::unavailable("inspect interactive tool processes"))?;
        if !output.status.success() {
            return Err(PlatformError::unavailable(
                "inspect interactive tool processes",
            ));
        }
        let uid = nix::unistd::getuid().as_raw();
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| parse(line, uid, min_age))
            // A process that exited in between simply drops out.
            .filter_map(|pid| crate::macos_process_identity::process_identity_sync(pid).ok())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_times_parse_all_ps_forms() {
        assert_eq!(elapsed_seconds("00:09"), Some(9));
        assert_eq!(elapsed_seconds("12:34"), Some(754));
        assert_eq!(elapsed_seconds("01:00:00"), Some(3600));
        assert_eq!(elapsed_seconds("2-00:00:01"), Some(172_801));
        assert_eq!(elapsed_seconds("x"), None);
        assert_eq!(elapsed_seconds("1:2:3:4"), None);
    }

    #[test]
    fn only_foreground_terminal_pi_of_this_user_and_old_enough_counts() {
        let age = Duration::from_secs(10);
        let row = |uid: u32, group: u32, tty: &str, state: &str, elapsed: &str, name: &str| {
            format!("{uid} 4242 {group} 77 {tty} {state} {elapsed} {name}")
        };
        assert_eq!(
            interactive_pi_row(&row(501, 77, "ttys001", "S+", "01:00", "pi"), 501, age),
            Some(4242)
        );
        for line in [
            row(502, 77, "ttys001", "S+", "01:00", "pi"),
            row(501, 76, "ttys001", "S", "01:00", "pi"),
            row(501, 77, "??", "S+", "01:00", "pi"),
            row(501, 77, "ttys001", "Z+", "01:00", "pi"),
            row(501, 77, "ttys001", "S+", "00:05", "pi"),
            row(501, 77, "ttys001", "S+", "01:00", "pip"),
        ] {
            assert_eq!(interactive_pi_row(&line, 501, age), None, "{line}");
        }
        assert_eq!(interactive_pi_row("garbage", 501, age), None);
    }

    #[test]
    fn only_foreground_terminal_agy_of_this_user_and_old_enough_counts() {
        let age = Duration::from_secs(10);
        let row = |uid: u32, group: u32, tty: &str, state: &str, elapsed: &str, comm: &str| {
            format!("{uid} 4242 {group} 77 {tty} {state} {elapsed} {comm}")
        };
        for comm in [
            "agy",
            "/Users/me/.local/bin/agy",
            "/Users/my name/.local/bin/agy",
        ] {
            assert_eq!(
                interactive_agy_row(&row(501, 77, "ttys001", "S+", "01:00", comm), 501, age),
                Some(4242),
                "{comm}"
            );
        }
        for line in [
            row(
                502,
                77,
                "ttys001",
                "S+",
                "01:00",
                "/Users/me/.local/bin/agy",
            ),
            row(501, 76, "ttys001", "S", "01:00", "/Users/me/.local/bin/agy"),
            row(501, 77, "??", "S+", "01:00", "/Users/me/.local/bin/agy"),
            row(
                501,
                77,
                "ttys001",
                "Z+",
                "01:00",
                "/Users/me/.local/bin/agy",
            ),
            row(
                501,
                77,
                "ttys001",
                "S+",
                "00:05",
                "/Users/me/.local/bin/agy",
            ),
            row(
                501,
                77,
                "ttys001",
                "S+",
                "01:00",
                "/Users/me/.local/bin/agy-hook",
            ),
        ] {
            assert_eq!(interactive_agy_row(&line, 501, age), None, "{line}");
        }
    }
}
