use crate::{PlatformError, workspace_file_openable};
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

pub struct WorkspaceFileOpener {
    #[cfg(target_os = "macos")]
    application: PathBuf,
}

fn unavailable() -> PlatformError {
    PlatformError::unavailable("application selection or file opening was not confirmed")
}

#[cfg(target_os = "macos")]
const APPLICATION_PICKER: &str = "try\nreturn POSIX path of (choose application as alias)\non error number -128\nreturn \"\"\nend try";

#[cfg(target_os = "macos")]
fn selected_application(output: &[u8]) -> Result<Option<WorkspaceFileOpener>, PlatformError> {
    let value = std::str::from_utf8(output).map_err(|_| unavailable())?;
    let value = value.trim_end_matches(['\r', '\n']);
    if value.is_empty() {
        return Ok(None);
    }
    let path = Path::new(value);
    if value.len() > 32768 || value.chars().any(char::is_control) || !path.is_absolute() {
        return Err(unavailable());
    }
    let application = path.canonicalize().map_err(|_| unavailable())?;
    if !application.is_dir()
        || application
            .extension()
            .is_none_or(|extension| extension != "app")
    {
        return Err(unavailable());
    }
    Ok(Some(WorkspaceFileOpener { application }))
}

/// Selects a system application, or defers selection to the Windows native Open With dialog.
/// # Errors
/// Returns unavailable for selection failure or an unconfirmed timeout.
pub async fn choose_workspace_file_opener() -> Result<Option<WorkspaceFileOpener>, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        let mut command = tokio::process::Command::new("/usr/bin/osascript");
        command
            .args(["-e", APPLICATION_PICKER])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(300), command.output())
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;
        if !output.status.success() {
            return Err(unavailable());
        }
        selected_application(&output.stdout)
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Some(WorkspaceFileOpener {}))
    }
}

#[cfg(target_os = "macos")]
fn open_with_command(path: &Path, opener: &WorkspaceFileOpener) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("/usr/bin/open");
    command
        .arg("-a")
        .arg(&opener.application)
        .arg("--")
        .arg(path);
    command
}

/// Opens a regular file with an explicitly selected system application.
/// # Errors
/// Returns unavailable for missing or non-regular files or unconfirmed native submission.
pub async fn open_workspace_file_with(
    path: &Path,
    opener: WorkspaceFileOpener,
) -> Result<bool, PlatformError> {
    if !workspace_file_openable(path) {
        return Err(unavailable());
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = open_with_command(path, &opener);
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(std::time::Duration::from_secs(10), command.status()).await {
            Ok(Ok(status)) if status.success() => Ok(true),
            _ => Err(unavailable()),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = opener;
        let path = path.to_owned();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("workspace-open-with".into())
            .spawn(move || {
                let _ = sender.send(windows_open_with(&path));
            })
            .map_err(|_| unavailable())?;
        receiver.await.map_err(|_| unavailable())?
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_open_with(path: &Path) -> Result<bool, PlatformError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::{
            Foundation::{E_ABORT, ERROR_CANCELLED},
            System::Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
            },
            UI::Shell::{OAIF_EXEC, OAIF_HIDE_REGISTRATION, OPENASINFO, SHOpenWithDialog},
        },
        core::{HRESULT, PCWSTR},
    };
    let mut file: Vec<u16> = path.as_os_str().encode_wide().collect();
    if file.len() > 32767 || file.contains(&0) {
        return Err(unavailable());
    }
    file.push(0);
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok() }
        .map_err(|_| unavailable())?;
    let info = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_EXEC | OAIF_HIDE_REGISTRATION,
    };
    let result = unsafe { SHOpenWithDialog(None, &raw const info) };
    unsafe { CoUninitialize() };
    match result {
        Ok(()) => Ok(true),
        Err(error)
            if error.code() == E_ABORT
                || error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) =>
        {
            Ok(false)
        }
        Err(_) => Err(unavailable()),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn application_choice_cancel_and_invalid_output_never_fall_back() {
        assert!(selected_application(b"\n").unwrap().is_none());
        for value in [
            "relative.app",
            "/missing.app",
            "/Applications/app\0.app",
            "/Applications/app\n.app",
        ] {
            assert!(selected_application(value.as_bytes()).is_err());
        }
        let temporary = tempfile::tempdir().unwrap();
        assert!(selected_application(temporary.path().to_str().unwrap().as_bytes()).is_err());
    }

    #[test]
    fn selected_application_and_file_remain_separate_literal_arguments() {
        let temporary = tempfile::tempdir().unwrap();
        let application = temporary.path().join("Editor ' ; $.app");
        std::fs::create_dir(&application).unwrap();
        let opener = selected_application(format!("{}/\n", application.display()).as_bytes())
            .unwrap()
            .unwrap();
        let file = temporary.path().join("中文 ' ; $.md");
        let command = open_with_command(&file, &opener);
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(std::ffi::OsStr::to_os_string)
            .collect();
        assert_eq!(command.as_std().get_program(), "/usr/bin/open");
        assert_eq!(
            args,
            [
                std::ffi::OsString::from("-a"),
                application.canonicalize().unwrap().into_os_string(),
                std::ffi::OsString::from("--"),
                file.into_os_string()
            ]
        );
        assert!(!APPLICATION_PICKER.contains("Editor"));
    }
}
