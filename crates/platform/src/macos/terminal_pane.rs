//! TTY-to-selected-pane matching. No titles, process names, or whole-window guesses.
use super::{MacOsNativeWindow, PlatformError, PlatformErrorCode, ProcessIdentity, run_osascript};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

// Scripting IDs are native window identities. AXWindowNumber is absent on Terminal;
// AXIdentifier and window order cannot identify a target (multiple windows share them).
const NATIVE_WINDOW_HANDLERS: &str = r#"
on focusNativeWindow(bundleId, windowNumber)
    tell application id bundleId
        set index of window id windowNumber to 1
        activate
    end tell
end focusNativeWindow

on verifyFrontWindow(bundleId, windowNumber)
    tell application id bundleId
        if id of front window is not windowNumber then error "front window changed"
    end tell
end verifyFrontWindow
"#;

// Terminal/iTerm expose the selected pane's TTY through their native dictionaries.
// Only an already-selected pane is eligible; this code never switches tabs or panes.
fn pane_handler(window: &MacOsNativeWindow) -> Result<&'static str, PlatformError> {
    match window.application_id.as_str() {
        "com.apple.Terminal" => Ok(r#"
on selectedPane(bundleId, windowNumber, expectedTty)
    tell application "Terminal"
        set actualTty to tty of selected tab of window id windowNumber
        if actualTty is not expectedTty then error "pane changed"
        return "terminal:" & actualTty
    end tell
end selectedPane
"#),
        "com.googlecode.iterm2" => Ok(r#"
on selectedPane(bundleId, windowNumber, expectedTty)
    tell application "iTerm2"
        set targetSession to current session of current tab of window id windowNumber
        if tty of targetSession is not expectedTty then error "pane changed"
        return "iterm:" & (unique ID of targetSession) & ":" & expectedTty
    end tell
end selectedPane
"#),
        _ => Err(changed()),
    }
}

async fn tty(process: ProcessIdentity) -> Result<String, PlatformError> {
    if crate::process_identity(process.process_id).await? != process {
        return Err(changed());
    }
    let output = timeout(
        Duration::from_secs(3),
        Command::new("/bin/ps")
            .kill_on_drop(true)
            .args([
                "-p",
                &process.process_id.to_string(),
                "-o",
                "tty=,pgid=,tpgid=",
            ])
            .output(),
    )
    .await
    .map_err(|_| changed())?
    .map_err(|_| changed())?;
    if !output.status.success() || output.stdout.len() > 128 {
        return Err(changed());
    }
    let name = String::from_utf8(output.stdout).map_err(|_| changed())?;
    let fields: Vec<_> = name.split_whitespace().collect();
    let [name, group, foreground] = fields.as_slice() else {
        return Err(changed());
    };
    if group.parse::<u32>().ok().filter(|value| *value > 0)
        != foreground.parse::<u32>().ok().filter(|value| *value > 0)
        || group
            .parse::<u32>()
            .ok()
            .filter(|value| *value > 0)
            .is_none()
    {
        return Err(changed());
    }
    if !name.starts_with("ttys") || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(changed());
    }
    if crate::process_identity(process.process_id).await? != process {
        return Err(changed());
    }
    Ok(format!("/dev/{name}"))
}

pub(super) async fn inspect(
    window: &MacOsNativeWindow,
    process: ProcessIdentity,
) -> Result<String, PlatformError> {
    let tty = tty(process).await?;
    let pane_handler = pane_handler(window)?;
    let script = format!(
        "{pane_handler}\non run argv\nreturn selectedPane(item 1 of argv, item 2 of argv as integer, item 3 of argv)\nend run\n"
    );
    let pane = timeout(
        Duration::from_secs(5),
        run_osascript(
            &script,
            &[
                window.application_id.clone(),
                window.native_window_id.to_string(),
                tty,
            ],
        ),
    )
    .await
    .map_err(|_| changed())??;
    let pane = pane.trim();
    if pane.is_empty() || pane.len() > 256 || pane.chars().any(char::is_control) {
        return Err(changed());
    }
    if crate::process_identity(process.process_id).await? != process {
        return Err(changed());
    }
    Ok(pane.to_owned())
}

pub(super) async fn input(
    window: &MacOsNativeWindow,
    process: ProcessIdentity,
    pane: &str,
    text: Option<&str>,
) -> Result<(), PlatformError> {
    input_key(window, process, pane, text, 36).await
}

pub(super) async fn escape(
    window: &MacOsNativeWindow,
    process: ProcessIdentity,
    pane: &str,
) -> Result<(), PlatformError> {
    input_key(window, process, pane, None, 53).await
}

async fn input_key(
    window: &MacOsNativeWindow,
    process: ProcessIdentity,
    pane: &str,
    text: Option<&str>,
    key: u8,
) -> Result<(), PlatformError> {
    if inspect(window, process).await? != pane {
        return Err(changed());
    }
    let tty = tty(process).await?;
    let pane_handler = pane_handler(window)?;
    // Both checks and the input live in the same script, immediately around the side effect.
    let input = if text.is_some() {
        "keystroke submittedText".to_owned()
    } else {
        format!("key code {key}")
    };
    let read_text = if text.is_some() {
        "set submittedText to read POSIX file \"/dev/stdin\" as «class utf8»"
    } else {
        ""
    };
    let script = format!(
        r#"{pane_handler}
{NATIVE_WINDOW_HANDLERS}
on run argv
  set expectedPid to item 1 of argv as integer
  set expectedWindow to item 2 of argv as integer
  set bundleId to item 3 of argv
  set expectedTty to item 4 of argv
  set expectedPane to item 5 of argv
  {read_text}
  if selectedPane(bundleId, expectedWindow, expectedTty) is not expectedPane then error "pane changed"
  tell application "System Events"
    set matches to application processes whose unix id is expectedPid
    if (count of matches) is not 1 then error "process changed"
    set targetProcess to item 1 of matches
    if bundle identifier of targetProcess is not bundleId then error "application changed"
  end tell
  focusNativeWindow(bundleId, expectedWindow)
  tell application "System Events"
    set frontmost of targetProcess to true
  end tell
  verifyFrontWindow(bundleId, expectedWindow)
  if selectedPane(bundleId, expectedWindow, expectedTty) is not expectedPane then error "pane changed"
  tell application "System Events"
    if frontmost of targetProcess is not true then error "focus changed"
    {input}
  end tell
  verifyFrontWindow(bundleId, expectedWindow)
  if selectedPane(bundleId, expectedWindow, expectedTty) is not expectedPane then error "pane changed"
end run
"#
    );
    let mut child = Command::new("/usr/bin/osascript")
        .kill_on_drop(true)
        .args(["-e", &script, "--"])
        .args([
            window.owner.process_id.to_string(),
            window.native_window_id.to_string(),
            window.application_id.clone(),
            tty,
            pane.to_owned(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| changed())?;
    let mut stdin = child.stdin.take().ok_or_else(changed)?;
    stdin
        .write_all(text.unwrap_or("").as_bytes())
        .await
        .map_err(|_| changed())?;
    drop(stdin);
    let status = timeout(Duration::from_secs(5), child.wait())
        .await
        .map_err(|_| changed())?
        .map_err(|_| changed())?;
    if !status.success() || inspect(window, process).await? != pane {
        return Err(changed());
    }
    Ok(())
}

fn changed() -> PlatformError {
    PlatformError::new(
        PlatformErrorCode::IdentityMismatch,
        "exact terminal pane could not be verified",
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn nonexistent_process_never_reaches_automation() {
        assert!(
            tty(ProcessIdentity {
                process_id: u32::MAX,
                started_at: 1
            })
            .await
            .is_err()
        );
    }
}
