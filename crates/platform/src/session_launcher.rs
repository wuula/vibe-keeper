//! Built-in terminal launch plans and explicit Desktop file pickers (ADR0532: no system
//! terminal windows are opened).
#[cfg(target_os = "windows")]
use std::process::Stdio;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
#[cfg(target_os = "windows")]
use tokio::process::Command;
use vibe_i18n::platform as text;
use vibe_protocol::Locale;
use vibe_protocol::ToolKind;

#[derive(Debug, Clone)]
pub struct NativeSessionLaunch {
    /// Adapter-verified native options only. Never conversation text.
    pub arguments: Vec<String>,
    pub tool: ToolKind,
    pub executable: PathBuf,
    pub home: PathBuf,
    pub directory: PathBuf,
}

/// Service-verified tool home and working directory for a plain interactive shell.
#[derive(Debug, Clone)]
pub struct NativeDirectoryTerminal {
    pub tool: ToolKind,
    pub home: PathBuf,
    pub directory: PathBuf,
}

#[must_use]
pub fn launch_executable_available(path: &Path) -> bool {
    if !path.is_absolute() || !path.is_file() {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
}

/// UTF-16LE base64 for `powershell -EncodedCommand`, so paths stay literal.
#[cfg(target_os = "windows")]
fn encoded_script(script: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
}

#[cfg(target_os = "windows")]
fn powershell() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32/WindowsPowerShell/v1.0/powershell.exe")
}

/// Opens a native folder picker on explicit Desktop request. No directory browsing is remote.
/// # Errors
/// Returns a safe error for picker failure; cancellation returns None.
pub async fn choose_project_directory(
    locale: Locale,
) -> Result<Option<PathBuf>, crate::PlatformError> {
    #[cfg(target_os = "macos")]
    let text = macos_folder_panel(locale).await?;
    #[cfg(target_os = "windows")]
    let text = windows_folder_dialog(locale).await?;
    Ok(text
        .filter(|text| !text.is_empty())
        .map(|text| picked_directory(&text)))
}

/// ADR0439: opens the native "save as" panel on explicit Desktop request; the system panel
/// confirms replacing an existing file. Cancellation returns None.
/// # Errors
/// Returns a safe error for picker failure.
pub async fn choose_save_path(
    locale: Locale,
    suggested_name: &str,
) -> Result<Option<PathBuf>, crate::PlatformError> {
    let name = if crate::validate_workspace_entry_name(suggested_name).is_ok() {
        suggested_name.to_owned()
    } else {
        "untitled.txt".to_owned()
    };
    #[cfg(target_os = "macos")]
    let text = macos_save_panel(locale, name).await?;
    #[cfg(target_os = "windows")]
    let text = windows_save_dialog(locale, &name).await?;
    Ok(text.filter(|text| !text.is_empty()).map(PathBuf::from))
}

#[cfg(target_os = "macos")]
thread_local! {
    static SAVE_PANEL_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(target_os = "macos")]
async fn macos_save_panel(
    locale: Locale,
    name: String,
) -> Result<Option<String>, crate::PlatformError> {
    let title = text::save_text_as(locale).to_owned();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    dispatch2::DispatchQueue::main().exec_async(move || {
        let _ = sender.send(run_save_panel(&title, &name));
    });
    receiver
        .await
        .map_err(|_| crate::PlatformError::unavailable("save panel unavailable"))?
}

#[cfg(target_os = "macos")]
fn run_save_panel(title: &str, name: &str) -> Result<Option<String>, crate::PlatformError> {
    use objc2_app_kit::NSModalResponseOK;
    struct Open;
    impl Drop for Open {
        fn drop(&mut self) {
            SAVE_PANEL_OPEN.with(|open| open.set(false));
        }
    }
    let main = objc2::MainThreadMarker::new()
        .ok_or_else(|| crate::PlatformError::unavailable("save panel needs main thread"))?;
    if SAVE_PANEL_OPEN.with(|open| open.replace(true)) {
        return Err(crate::PlatformError::unavailable("save panel already open"));
    }
    let _open = Open;
    let panel = objc2_app_kit::NSSavePanel::savePanel(main);
    panel.setCanCreateDirectories(true);
    panel.setMessage(Some(&objc2_foundation::NSString::from_str(title)));
    panel.setNameFieldStringValue(&objc2_foundation::NSString::from_str(name));
    if panel.runModal() != NSModalResponseOK {
        return Ok(None);
    }
    let path = panel
        .URL()
        .and_then(|url| url.path())
        .ok_or_else(|| crate::PlatformError::unavailable("save panel returned no path"))?;
    Ok(Some(path.to_string()))
}

#[cfg(target_os = "windows")]
async fn windows_save_dialog(
    locale: Locale,
    name: &str,
) -> Result<Option<String>, crate::PlatformError> {
    let mut command = Command::new(powershell());
    let title = text::save_text_as(locale).replace('\'', "''");
    let name = name.replace('\'', "''");
    command.args(["-NoLogo", "-NoProfile", "-STA", "-EncodedCommand"])
        .arg(encoded_script(&format!("[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new(); Add-Type -AssemblyName System.Windows.Forms; $d=New-Object System.Windows.Forms.SaveFileDialog; $d.OverwritePrompt=$true; $d.Title='{title}'; $d.FileName='{name}'; $d.Filter='Text (*.txt)|*.txt|All (*.*)|*.*'; if($d.ShowDialog() -eq 'OK'){{[Console]::Write($d.FileName)}}; $d.Dispose()")));
    crate::configure_background_tokio_command(&mut command);
    command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(600), command.output())
        .await
        .map_err(|_| crate::PlatformError::unavailable("save panel timed out"))?
        .map_err(|_| crate::PlatformError::unavailable("save panel unavailable"))?;
    if !output.status.success() {
        return Err(crate::PlatformError::unavailable("save panel failed"));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| crate::PlatformError::unavailable("path is not UTF-8"))?;
    Ok(Some(text.trim_end_matches(['\r', '\n']).to_owned()))
}

/// ADR0382: creates the folder panel shortly after Desktop start so the first pick skips the
/// ~0.5 s cold `NSOpenPanel` creation; a no-op where the picker is an external dialog.
pub fn prewarm_project_directory_picker(locale: Locale) {
    #[cfg(target_os = "macos")]
    if let Ok(when) = dispatch2::DispatchTime::try_from(Duration::from_secs(3)) {
        let prompt = text::choose_project_directory(locale).to_owned();
        let _ = dispatch2::DispatchQueue::main().after(when, move || {
            if let Some(main) = objc2::MainThreadMarker::new() {
                let _ = folder_panel(main, &prompt);
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    let _ = locale;
}

/// ADR0382: an in-process `NSOpenPanel` on the main queue opens at once; the former
/// `osascript choose folder` cold-started the scripting runtime in another process on every pick.
#[cfg(target_os = "macos")]
async fn macos_folder_panel(locale: Locale) -> Result<Option<String>, crate::PlatformError> {
    let prompt = text::choose_project_directory(locale).to_owned();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    dispatch2::DispatchQueue::main().exec_async(move || {
        let _ = sender.send(run_folder_panel(&prompt));
    });
    receiver
        .await
        .map_err(|_| crate::PlatformError::unavailable("directory picker unavailable"))?
}

#[cfg(target_os = "macos")]
thread_local! {
    // Main thread only. Each `openPanel` costs ~0.2 s warm (~0.5 s cold); a reused panel shows in
    // milliseconds and also reopens at the last chosen folder.
    static FOLDER_PANEL: std::cell::OnceCell<objc2::rc::Retained<objc2_app_kit::NSOpenPanel>> =
        const { std::cell::OnceCell::new() };
    static FOLDER_PANEL_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(target_os = "macos")]
fn folder_panel(
    main: objc2::MainThreadMarker,
    prompt: &str,
) -> objc2::rc::Retained<objc2_app_kit::NSOpenPanel> {
    let panel = FOLDER_PANEL.with(|cell| {
        cell.get_or_init(|| objc2_app_kit::NSOpenPanel::openPanel(main))
            .clone()
    });
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(true);
    panel.setResolvesAliases(true);
    panel.setMessage(Some(&objc2_foundation::NSString::from_str(prompt)));
    panel
}

#[cfg(target_os = "macos")]
struct FolderPanelOpen;

#[cfg(target_os = "macos")]
impl Drop for FolderPanelOpen {
    fn drop(&mut self) {
        FOLDER_PANEL_OPEN.with(|open| open.set(false));
    }
}

#[cfg(target_os = "macos")]
fn run_folder_panel(prompt: &str) -> Result<Option<String>, crate::PlatformError> {
    use objc2_app_kit::NSModalResponseOK;
    let main = objc2::MainThreadMarker::new()
        .ok_or_else(|| crate::PlatformError::unavailable("directory picker needs main thread"))?;
    // Main-queue blocks also run inside the modal loop; never re-enter the shared panel.
    if FOLDER_PANEL_OPEN.with(|open| open.replace(true)) {
        return Err(crate::PlatformError::unavailable(
            "directory picker already open",
        ));
    }
    let _open = FolderPanelOpen;
    let panel = folder_panel(main, prompt);
    if panel.runModal() != NSModalResponseOK {
        return Ok(None);
    }
    let path = panel
        .URL()
        .and_then(|url| url.path())
        .ok_or_else(|| crate::PlatformError::unavailable("directory picker returned no path"))?;
    Ok(Some(path.to_string()))
}

#[cfg(target_os = "windows")]
async fn windows_folder_dialog(locale: Locale) -> Result<Option<String>, crate::PlatformError> {
    let mut command = Command::new(powershell());
    let prompt = text::choose_project_directory(locale).replace('\'', "''");
    command.args(["-NoLogo", "-NoProfile", "-STA", "-EncodedCommand"])
        .arg(encoded_script(&format!("[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new(); Add-Type -AssemblyName System.Windows.Forms; $d=New-Object System.Windows.Forms.FolderBrowserDialog; $d.ShowNewFolderButton=$false; $d.Description='{prompt}'; if($d.ShowDialog() -eq 'OK'){{[Console]::Write($d.SelectedPath)}}; $d.Dispose()")));
    crate::configure_background_tokio_command(&mut command);
    command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(300), command.output())
        .await
        .map_err(|_| crate::PlatformError::unavailable("directory picker timed out"))?
        .map_err(|_| crate::PlatformError::unavailable("directory picker unavailable"))?;
    if !output.status.success() {
        return Err(crate::PlatformError::unavailable("directory picker failed"));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| crate::PlatformError::unavailable("directory is not UTF-8"))?;
    Ok(Some(text.trim_end_matches(['\r', '\n']).to_owned()))
}

/// ADR0368: the macOS folder picker's `POSIX path` ends folders with `/`, so report the canonical form the
/// Service records for recent directories; otherwise one folder is listed twice.
fn picked_directory(text: &str) -> PathBuf {
    let path = PathBuf::from(text);
    // Windows canonical paths use the extended `\\?\` form the Service normalises separately.
    #[cfg(not(target_os = "windows"))]
    if let Ok(canonical) = std::fs::canonicalize(&path) {
        return canonical;
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(target_os = "windows"))]
    #[test]
    fn picked_directory_matches_the_canonical_recent_directory() {
        let root = tempfile::tempdir().unwrap();
        let canonical = root.path().canonicalize().unwrap();
        assert_eq!(
            picked_directory(&format!("{}/", root.path().display())),
            canonical
        );
        assert_eq!(picked_directory(&canonical.to_string_lossy()), canonical);
        let missing = canonical.join("missing");
        assert_eq!(picked_directory(&missing.to_string_lossy()), missing);
    }
}
