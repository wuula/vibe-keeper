use std::collections::HashMap;
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Command as StdCommand, Stdio},
    sync::{Arc, OnceLock},
    time::Duration,
};

use async_trait::async_trait;
use interprocess::{
    ConnectWaitMode,
    os::windows::{
        named_pipe::{
            PipeListenerOptions, PipeMode, pipe_mode,
            tokio::{DuplexPipeStream, PipeListener},
        },
        security_descriptor::SecurityDescriptor,
    },
};
use keyring_core::api::CredentialStoreApi;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Mutex,
    time::sleep,
};
use uuid::Uuid;
use vibe_protocol::{Capability, CapabilityId, CapabilityReason, WindowId};
use widestring::U16CString;
use winreg::{RegKey, enums::HKEY_CURRENT_USER};

use crate::{
    CredentialKey, CredentialStore, LocalConnection, LocalEndpoint, LocalListener, LocalTransport,
    PlatformError, PlatformErrorCode, ProcessIdentity, SecretBytes, ServiceDefinition,
    ServiceManager, ServiceStatus, WindowApplicationKind, WindowCapabilities, WindowControlLevel,
    WindowDescriptor, WindowPlatform, configure_background_command,
    configure_background_tokio_command,
};

mod console_interrupt;
mod native_lock;
mod native_process;
mod native_session;
mod native_window;
mod native_window_control;
pub(crate) mod private_files;
mod tool_process;

const DEFAULT_MAX_FRAME_SIZE: usize = 4 * 1024 * 1024;
const PIPE_PREFIX: &str = r"\\.\pipe\vibe-keeper-";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SERVICE_START_TIMEOUT: Duration = Duration::from_secs(10);
const SERVICE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const HKCU_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const POWERSHELL: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
const CREDENTIAL_SERVICE: &str = "vibe-keeper.secret.v1";
const MAX_DISCOVERED_WINDOWS: usize = 1024;
const MAX_WINDOW_TEXT_BYTES: usize = 16 * 1024;
const WINDOWS_TERMINAL_APPLICATION_ID: &str = "Microsoft.WindowsTerminal";
const WINDOWS_TERMINAL_PREVIEW_APPLICATION_ID: &str = "Microsoft.WindowsTerminalPreview";
const WINDOWS_TERMINAL_PACKAGE_FAMILY: &str = "Microsoft.WindowsTerminal_8wekyb3d8bbwe";
const WINDOWS_TERMINAL_PREVIEW_PACKAGE_FAMILY: &str =
    "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe";
const WINDOWS_TERMINAL_WINDOW_CLASS: &str = "CASCADIA_HOSTING_WINDOW_CLASS";
const ELECTRON_WINDOW_CLASS: &str = "Chrome_WidgetWin_1";
const JETBRAINS_WINDOW_CLASS: &str = "SunAwtFrame";

type BytePipeListener = PipeListener<pipe_mode::Bytes, pipe_mode::Bytes>;
type BytePipeStream = DuplexPipeStream<pipe_mode::Bytes>;

/// Reads a Windows process creation token suitable for PID-reuse detection.
///
/// # Errors
///
/// Returns a safe not-found or query error when the process cannot be identified.
pub async fn process_identity(process_id: u32) -> Result<ProcessIdentity, PlatformError> {
    tokio::task::spawn_blocking(move || native_window::query_process_identity(process_id))
        .await
        .map_err(|_| io_error("inspect Windows process"))?
}

/// Synchronous [`process_identity`] for cheap display checks (ADR0517).
pub(crate) fn process_identity_sync(process_id: u32) -> Result<ProcessIdentity, PlatformError> {
    native_window::query_process_identity(process_id)
}

pub(crate) async fn process_is_descendant(
    child: ProcessIdentity,
    ancestor: ProcessIdentity,
) -> Result<bool, PlatformError> {
    tokio::task::spawn_blocking(move || native_process::is_descendant(child, ancestor))
        .await
        .map_err(|_| io_error("inspect Windows process ancestry"))?
}

pub(crate) async fn process_parents() -> Result<std::collections::HashMap<u32, u32>, PlatformError>
{
    tokio::task::spawn_blocking(native_process::parents)
        .await
        .map_err(|_| io_error("inspect Windows process ancestry"))?
}

pub(crate) async fn terminal_foreground(
    shell: ProcessIdentity,
    tool: Option<ProcessIdentity>,
) -> Result<vibe_protocol::HostForeground, PlatformError> {
    tokio::task::spawn_blocking(move || native_process::terminal_foreground(shell, tool))
        .await
        .map_err(|_| io_error("inspect Windows terminal foreground"))?
}

/// `path` without Rust's `\\\\?\\` canonical prefix, the form other programs expect.
pub(crate) fn plain_path(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    text.strip_prefix(r"\\?\")
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
        .map_or_else(|| path.to_path_buf(), PathBuf::from)
}

pub(crate) fn hook_host_process_id(child: u32) -> Option<u32> {
    native_process::hook_host(child)
}

#[cfg(test)]
pub(crate) fn terminate_for_test(identity: ProcessIdentity) {
    native_window::terminate_verified_process(identity).expect("stop the test child");
}

pub(crate) use native_lock::open_paths_under;
pub(crate) use tool_process::{interactive_codex, interactive_tool, tools_below};

/// Terminates the exact Windows process only while its creation identity still matches.
///
/// # Errors
/// Returns an identity, permission, or native I/O error without targeting a replacement PID.
pub async fn terminate_process(identity: ProcessIdentity) -> Result<(), PlatformError> {
    tokio::task::spawn_blocking(move || native_window::terminate_verified_process(identity))
        .await
        .map_err(|_| io_error("terminate Windows process"))?
}

/// Returns the verified live process identities holding each direct lock file in `directory`.
///
/// # Errors
/// Returns an unavailable error when Restart Manager cannot provide a stable, bounded result.
pub fn lock_owners(
    directory: &std::path::Path,
) -> Result<HashMap<String, Vec<ProcessIdentity>>, PlatformError> {
    native_lock::lock_owners(directory)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsCredentialStore;

type CredentialJob = Box<dyn FnOnce() + Send>;

// The Windows keyring documents cross-thread read-after-write races. Keep native credential
// operations on one thread, with bounded admission and no blocking on a Tokio runtime thread.
async fn credential_operation<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, PlatformError> + Send + 'static,
) -> Result<T, PlatformError> {
    static WORKER: OnceLock<Result<tokio::sync::mpsc::Sender<CredentialJob>, PlatformError>> =
        OnceLock::new();
    let worker = WORKER
        .get_or_init(|| {
            let (sender, mut receiver) = tokio::sync::mpsc::channel::<CredentialJob>(64);
            std::thread::Builder::new()
                .name("vibe-credentials".to_owned())
                .spawn(move || {
                    while let Some(operation) = receiver.blocking_recv() {
                        operation();
                    }
                })
                .map_err(|_| io_error("start Windows credential worker"))?;
            Ok(sender)
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    worker
        .send(Box::new(move || {
            let _ = sender.send(operation());
        }))
        .await
        .map_err(|_| io_error("dispatch Windows credential operation"))?;
    receiver
        .await
        .map_err(|_| io_error("receive Windows credential result"))?
}

impl WindowsCredentialStore {
    fn entry(key: &CredentialKey) -> Result<keyring_core::Entry, PlatformError> {
        let store =
            windows_native_keyring_store::Store::new().map_err(|error| credential_error(&error))?;
        let modifiers = std::collections::HashMap::from([("persistence", "Local")]);
        store
            .build(CREDENTIAL_SERVICE, key.as_str(), Some(&modifiers))
            .map_err(|error| credential_error(&error))
    }
}

#[async_trait]
impl CredentialStore for WindowsCredentialStore {
    async fn store(&self, key: &CredentialKey, secret: &SecretBytes) -> Result<(), PlatformError> {
        let key = key.clone();
        let secret = SecretBytes::new(secret.expose_secret().to_vec())?;
        credential_operation(move || {
            Self::entry(&key)?
                .set_secret(secret.expose_secret())
                .map_err(|error| credential_error(&error))
        })
        .await
    }

    async fn load(&self, key: &CredentialKey) -> Result<SecretBytes, PlatformError> {
        let key = key.clone();
        credential_operation(move || {
            let secret = Self::entry(&key)?
                .get_secret()
                .map_err(|error| credential_error(&error))?;
            SecretBytes::new(secret)
        })
        .await
    }

    async fn delete(&self, key: &CredentialKey) -> Result<(), PlatformError> {
        let key = key.clone();
        credential_operation(move || {
            Self::entry(&key)?
                .delete_credential()
                .map_err(|error| credential_error(&error))
        })
        .await
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsNativeWindow {
    pub owner: ProcessIdentity,
    pub native_window_id: u64,
    pub application_id: String,
    pub application_kind: WindowApplicationKind,
    pub control_level: WindowControlLevel,
    pub automation_runtime_id: Option<Vec<i32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsAutomationStatus {
    Available,
    PermissionDenied,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsInteractionStatus {
    Interactive,
    Locked,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowsApplicationProfile {
    application_id: &'static str,
    application_kind: WindowApplicationKind,
    control_level: WindowControlLevel,
}

#[async_trait]
pub trait WindowsWindowRunner: Send + Sync {
    async fn automation_status(&self) -> WindowsAutomationStatus {
        WindowsAutomationStatus::Unavailable
    }

    async fn interaction_status(&self) -> WindowsInteractionStatus {
        WindowsInteractionStatus::Interactive
    }

    async fn windows(&self) -> Result<Vec<WindowsNativeWindow>, PlatformError>;

    async fn focus(&self, _window: &WindowsNativeWindow) -> Result<(), PlatformError> {
        Err(windows_window_control_unavailable())
    }

    async fn send_text(
        &self,
        _window: &WindowsNativeWindow,
        _text: &str,
    ) -> Result<(), PlatformError> {
        Err(windows_window_control_unavailable())
    }

    async fn send_key(
        &self,
        _window: &WindowsNativeWindow,
        _key: &crate::KeyInput,
    ) -> Result<(), PlatformError> {
        Err(windows_window_control_unavailable())
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemWindowsWindowRunner;

#[async_trait]
impl WindowsWindowRunner for SystemWindowsWindowRunner {
    async fn automation_status(&self) -> WindowsAutomationStatus {
        tokio::task::spawn_blocking(|| match native_window_control::AutomationSession::new() {
            Ok(_) => WindowsAutomationStatus::Available,
            Err(error) if error.code == PlatformErrorCode::PermissionDenied => {
                WindowsAutomationStatus::PermissionDenied
            }
            Err(_) => WindowsAutomationStatus::Unavailable,
        })
        .await
        .unwrap_or(WindowsAutomationStatus::Unavailable)
    }

    async fn interaction_status(&self) -> WindowsInteractionStatus {
        tokio::task::spawn_blocking(|| match native_session::interactive_desktop_available() {
            Ok(true) => WindowsInteractionStatus::Interactive,
            Ok(false) => WindowsInteractionStatus::Locked,
            Err(_) => WindowsInteractionStatus::Unavailable,
        })
        .await
        .unwrap_or(WindowsInteractionStatus::Unavailable)
    }

    async fn windows(&self) -> Result<Vec<WindowsNativeWindow>, PlatformError> {
        tokio::task::spawn_blocking(|| {
            let automation = native_window_control::AutomationSession::new().ok();
            Ok(native_window::discover_top_level_windows()?
                .into_iter()
                .filter_map(|window| {
                    classify_windows_application(
                        &window.image_path,
                        window.package_family.as_deref(),
                        &window.window_class,
                    )
                    .map(|profile| {
                        let automation_runtime_id = (profile.control_level
                            != WindowControlLevel::ObserveOnly)
                            .then(|| {
                                automation
                                    .as_ref()?
                                    .runtime_id(window.native_window_id)
                                    .ok()
                            })
                            .flatten();
                        WindowsNativeWindow {
                            owner: window.owner,
                            native_window_id: window.native_window_id,
                            application_id: profile.application_id.to_owned(),
                            application_kind: profile.application_kind,
                            control_level: profile.control_level,
                            automation_runtime_id,
                        }
                    })
                })
                .collect::<Vec<_>>())
        })
        .await
        .map_err(|_| io_error("join Windows window discovery"))?
    }

    async fn focus(&self, window: &WindowsNativeWindow) -> Result<(), PlatformError> {
        let window = window.clone();
        tokio::task::spawn_blocking(move || {
            let runtime_id = require_automation_runtime_id(&window)?;
            native_window_control::AutomationSession::new()?
                .focus(window.native_window_id, runtime_id)
        })
        .await
        .map_err(|_| io_error("join Windows window focus"))?
    }

    async fn send_text(
        &self,
        window: &WindowsNativeWindow,
        text: &str,
    ) -> Result<(), PlatformError> {
        let window = window.clone();
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || {
            let runtime_id = require_automation_runtime_id(&window)?;
            native_window_control::AutomationSession::new()?.send_text(
                window.native_window_id,
                runtime_id,
                &text,
            )
        })
        .await
        .map_err(|_| io_error("join Windows window text input"))?
    }

    async fn send_key(
        &self,
        window: &WindowsNativeWindow,
        key: &crate::KeyInput,
    ) -> Result<(), PlatformError> {
        let window = window.clone();
        let key = key.clone();
        tokio::task::spawn_blocking(move || {
            let runtime_id = require_automation_runtime_id(&window)?;
            native_window_control::AutomationSession::new()?.send_key(
                window.native_window_id,
                runtime_id,
                &key,
            )
        })
        .await
        .map_err(|_| io_error("join Windows window key input"))?
    }
}

#[derive(Debug, Clone)]
pub struct WindowsWindowPlatform<R = SystemWindowsWindowRunner> {
    runner: R,
}

impl Default for WindowsWindowPlatform<SystemWindowsWindowRunner> {
    fn default() -> Self {
        Self {
            runner: SystemWindowsWindowRunner,
        }
    }
}

impl<R> WindowsWindowPlatform<R>
where
    R: WindowsWindowRunner,
{
    #[must_use]
    pub const fn new(runner: R) -> Self {
        Self { runner }
    }

    async fn discover(&self) -> Result<Vec<WindowDescriptor>, PlatformError> {
        Ok(self
            .discover_native()
            .await?
            .into_iter()
            .map(|(descriptor, _)| descriptor)
            .collect())
    }

    async fn discover_native(
        &self,
    ) -> Result<Vec<(WindowDescriptor, WindowsNativeWindow)>, PlatformError> {
        let native = self.runner.windows().await?;
        if native.len() > MAX_DISCOVERED_WINDOWS {
            return Err(PlatformError::new(
                PlatformErrorCode::Conflict,
                "too many windows were discovered",
                false,
            ));
        }

        let mut identities = std::collections::HashSet::new();
        let mut windows = Vec::with_capacity(native.len());
        for candidate in native {
            validate_windows_native_window(&candidate)?;
            if !identities.insert((candidate.owner, candidate.native_window_id)) {
                return Err(PlatformError::new(
                    PlatformErrorCode::Conflict,
                    "window identity is ambiguous",
                    false,
                ));
            }
            windows.push((windows_window_descriptor(&candidate), candidate));
        }
        windows.sort_by_key(|(window, _)| window.window_id.to_string());
        Ok(windows)
    }

    async fn verified_native(
        &self,
        expected: &WindowDescriptor,
    ) -> Result<WindowsNativeWindow, PlatformError> {
        let matching = self
            .discover_native()
            .await?
            .into_iter()
            .filter(|(descriptor, _)| descriptor == expected)
            .collect::<Vec<_>>();
        let [(_, native)] = matching.as_slice() else {
            return Err(PlatformError::new(
                PlatformErrorCode::IdentityMismatch,
                "window identity changed before operation",
                false,
            ));
        };
        Ok(native.clone())
    }
}

#[async_trait]
impl<R> WindowPlatform for WindowsWindowPlatform<R>
where
    R: WindowsWindowRunner,
{
    async fn terminal_interrupt_target(
        &self,
        process: ProcessIdentity,
    ) -> Result<Option<String>, PlatformError> {
        console_interrupt::inspect(process).await.map(Some)
    }

    async fn send_terminal_interrupt(
        &self,
        process: ProcessIdentity,
        binding: &str,
    ) -> Result<(), PlatformError> {
        console_interrupt::interrupt(process, binding).await
    }

    async fn capabilities(&self) -> WindowCapabilities {
        let discovery = Capability::available(CapabilityId::WindowDiscovery)
            .with_limit("max_windows", MAX_DISCOVERED_WINDOWS as u64)
            .with_limit("observe_only_visible", 1)
            .with_limit("top_level_windows_only", 1);
        match self.runner.automation_status().await {
            WindowsAutomationStatus::Available => WindowCapabilities {
                discovery,
                focus: Capability::available(CapabilityId::WindowFocus)
                    .with_limit("uia_runtime_id_required", 1)
                    .with_limit("interactive_desktop_required", 1),
                text_input: Capability::available(CapabilityId::WindowTextInput)
                    .with_limit("foreground_verified", 1)
                    .with_limit("interactive_desktop_required", 1)
                    .with_limit("max_bytes", MAX_WINDOW_TEXT_BYTES as u64)
                    .with_limit("text_and_keys_only", 1),
                key_input: Capability::available(CapabilityId::WindowKeyInput)
                    .with_limit("foreground_verified", 1)
                    .with_limit("interactive_desktop_required", 1)
                    .with_limit("text_and_keys_only", 1),
            },
            WindowsAutomationStatus::PermissionDenied => WindowCapabilities {
                discovery,
                focus: Capability::unavailable(
                    CapabilityId::WindowFocus,
                    CapabilityReason::MissingPermission,
                    "Windows UI Automation access was denied",
                ),
                text_input: Capability::unavailable(
                    CapabilityId::WindowTextInput,
                    CapabilityReason::MissingPermission,
                    "Windows UI Automation access was denied",
                ),
                key_input: Capability::unavailable(
                    CapabilityId::WindowKeyInput,
                    CapabilityReason::MissingPermission,
                    "Windows UI Automation access was denied",
                ),
            },
            WindowsAutomationStatus::Unavailable => WindowCapabilities {
                discovery,
                focus: Capability::unavailable(
                    CapabilityId::WindowFocus,
                    CapabilityReason::MissingDependency,
                    "Windows UI Automation is unavailable",
                ),
                text_input: Capability::unavailable(
                    CapabilityId::WindowTextInput,
                    CapabilityReason::MissingDependency,
                    "Windows UI Automation is unavailable",
                ),
                key_input: Capability::unavailable(
                    CapabilityId::WindowKeyInput,
                    CapabilityReason::MissingDependency,
                    "Windows UI Automation is unavailable",
                ),
            },
        }
    }

    async fn windows(&self) -> Result<Vec<WindowDescriptor>, PlatformError> {
        self.discover().await
    }

    async fn focus(&self, window: &WindowDescriptor) -> Result<(), PlatformError> {
        require_windows_focus_control(window)?;
        require_windows_interactive_session(self.runner.interaction_status().await)?;
        let native = self.verified_native(window).await?;
        require_automation_runtime_id(&native)?;
        self.runner.focus(&native).await
    }

    async fn send_text(&self, window: &WindowDescriptor, text: &str) -> Result<(), PlatformError> {
        validate_windows_text(text)?;
        require_windows_input_control(window)?;
        require_windows_interactive_session(self.runner.interaction_status().await)?;
        let native = self.verified_native(window).await?;
        require_automation_runtime_id(&native)?;
        self.runner.send_text(&native, text).await
    }

    async fn send_key(
        &self,
        window: &WindowDescriptor,
        key: &crate::KeyInput,
    ) -> Result<(), PlatformError> {
        validate_windows_key(key)?;
        require_windows_input_control(window)?;
        require_windows_interactive_session(self.runner.interaction_status().await)?;
        let native = self.verified_native(window).await?;
        require_automation_runtime_id(&native)?;
        self.runner.send_key(&native, key).await
    }
}

fn classify_windows_application(
    path: &Path,
    package_family: Option<&str>,
    window_class: &str,
) -> Option<WindowsApplicationProfile> {
    let executable = path.file_name()?.to_string_lossy();
    if executable.eq_ignore_ascii_case("WindowsTerminal.exe")
        && window_class == WINDOWS_TERMINAL_WINDOW_CLASS
    {
        return match package_family {
            Some(WINDOWS_TERMINAL_PACKAGE_FAMILY) => {
                profile_for_application_id(WINDOWS_TERMINAL_APPLICATION_ID)
            }
            Some(WINDOWS_TERMINAL_PREVIEW_PACKAGE_FAMILY) => {
                profile_for_application_id(WINDOWS_TERMINAL_PREVIEW_APPLICATION_ID)
            }
            _ => None,
        };
    }

    if window_class == ELECTRON_WINDOW_CLASS {
        let application_id = if executable.eq_ignore_ascii_case("Code.exe") {
            Some("com.microsoft.VSCode")
        } else if executable.eq_ignore_ascii_case("Code - Insiders.exe") {
            Some("com.microsoft.VSCodeInsiders")
        } else if executable.eq_ignore_ascii_case("Tabby.exe") {
            Some("org.tabby")
        } else if executable.eq_ignore_ascii_case("Hyper.exe") {
            Some("co.zeit.hyper")
        } else if executable.eq_ignore_ascii_case("Wave.exe")
            || executable.eq_ignore_ascii_case("waveterm.exe")
        {
            Some("dev.waveterm")
        } else {
            None
        };
        return application_id.and_then(profile_for_application_id);
    }

    if window_class == JETBRAINS_WINDOW_CLASS {
        let application_id = jetbrains_application_id(&executable)?;
        return profile_for_application_id(application_id);
    }

    let application_id = if executable.eq_ignore_ascii_case("wezterm-gui.exe")
        && window_class.eq_ignore_ascii_case("org.wezfurlong.wezterm")
    {
        Some("org.wezfurlong.wezterm")
    } else if executable.eq_ignore_ascii_case("alacritty.exe")
        && window_class.eq_ignore_ascii_case("Alacritty")
    {
        Some("org.alacritty.Alacritty")
    } else if executable.eq_ignore_ascii_case("mintty.exe")
        && window_class.eq_ignore_ascii_case("mintty")
    {
        Some("org.mintty")
    } else if executable.eq_ignore_ascii_case("kitty.exe")
        && window_class.eq_ignore_ascii_case("kitty")
    {
        Some("org.kovidgoyal.kitty")
    } else if (executable.eq_ignore_ascii_case("ConEmu64.exe")
        || executable.eq_ignore_ascii_case("ConEmu.exe"))
        && window_class.eq_ignore_ascii_case("VirtualConsoleClassMain")
    {
        Some("com.maximus5.conemu")
    } else if (executable.eq_ignore_ascii_case("conhost.exe")
        || executable.eq_ignore_ascii_case("OpenConsole.exe"))
        && window_class.eq_ignore_ascii_case("ConsoleWindowClass")
    {
        Some("Microsoft.ConsoleHost")
    } else {
        None
    };
    application_id.and_then(profile_for_application_id)
}

fn jetbrains_application_id(executable: &str) -> Option<&'static str> {
    if executable.eq_ignore_ascii_case("idea64.exe") {
        Some("com.jetbrains.intellij")
    } else if executable.eq_ignore_ascii_case("pycharm64.exe") {
        Some("com.jetbrains.pycharm")
    } else if executable.eq_ignore_ascii_case("webstorm64.exe") {
        Some("com.jetbrains.WebStorm")
    } else if executable.eq_ignore_ascii_case("clion64.exe") {
        Some("com.jetbrains.CLion")
    } else if executable.eq_ignore_ascii_case("rider64.exe") {
        Some("com.jetbrains.Rider")
    } else if executable.eq_ignore_ascii_case("goland64.exe") {
        Some("com.jetbrains.GoLand")
    } else if executable.eq_ignore_ascii_case("rustrover64.exe") {
        Some("com.jetbrains.RustRover")
    } else if executable.eq_ignore_ascii_case("datagrip64.exe") {
        Some("com.jetbrains.DataGrip")
    } else if executable.eq_ignore_ascii_case("rubymine64.exe") {
        Some("com.jetbrains.RubyMine")
    } else if executable.eq_ignore_ascii_case("phpstorm64.exe") {
        Some("com.jetbrains.PhpStorm")
    } else {
        None
    }
}

fn profile_for_application_id(application_id: &str) -> Option<WindowsApplicationProfile> {
    let (application_kind, control_level) = match application_id {
        WINDOWS_TERMINAL_APPLICATION_ID | WINDOWS_TERMINAL_PREVIEW_APPLICATION_ID => (
            WindowApplicationKind::Terminal,
            WindowControlLevel::TextAndKeys,
        ),
        "com.microsoft.VSCode"
        | "com.microsoft.VSCodeInsiders"
        | "com.jetbrains.intellij"
        | "com.jetbrains.pycharm"
        | "com.jetbrains.WebStorm"
        | "com.jetbrains.CLion"
        | "com.jetbrains.Rider"
        | "com.jetbrains.GoLand"
        | "com.jetbrains.RustRover"
        | "com.jetbrains.DataGrip"
        | "com.jetbrains.RubyMine"
        | "com.jetbrains.PhpStorm" => (WindowApplicationKind::Ide, WindowControlLevel::FocusOnly),
        "org.wezfurlong.wezterm"
        | "org.alacritty.Alacritty"
        | "org.mintty"
        | "org.kovidgoyal.kitty"
        | "com.maximus5.conemu"
        | "Microsoft.ConsoleHost"
        | "org.tabby"
        | "co.zeit.hyper"
        | "dev.waveterm" => (
            WindowApplicationKind::Terminal,
            WindowControlLevel::ObserveOnly,
        ),
        _ => return None,
    };
    Some(WindowsApplicationProfile {
        application_id: match application_id {
            WINDOWS_TERMINAL_APPLICATION_ID => WINDOWS_TERMINAL_APPLICATION_ID,
            WINDOWS_TERMINAL_PREVIEW_APPLICATION_ID => WINDOWS_TERMINAL_PREVIEW_APPLICATION_ID,
            "com.microsoft.VSCode" => "com.microsoft.VSCode",
            "com.microsoft.VSCodeInsiders" => "com.microsoft.VSCodeInsiders",
            "com.jetbrains.intellij" => "com.jetbrains.intellij",
            "com.jetbrains.pycharm" => "com.jetbrains.pycharm",
            "com.jetbrains.WebStorm" => "com.jetbrains.WebStorm",
            "com.jetbrains.CLion" => "com.jetbrains.CLion",
            "com.jetbrains.Rider" => "com.jetbrains.Rider",
            "com.jetbrains.GoLand" => "com.jetbrains.GoLand",
            "com.jetbrains.RustRover" => "com.jetbrains.RustRover",
            "com.jetbrains.DataGrip" => "com.jetbrains.DataGrip",
            "com.jetbrains.RubyMine" => "com.jetbrains.RubyMine",
            "com.jetbrains.PhpStorm" => "com.jetbrains.PhpStorm",
            "org.wezfurlong.wezterm" => "org.wezfurlong.wezterm",
            "org.alacritty.Alacritty" => "org.alacritty.Alacritty",
            "org.mintty" => "org.mintty",
            "org.kovidgoyal.kitty" => "org.kovidgoyal.kitty",
            "com.maximus5.conemu" => "com.maximus5.conemu",
            "Microsoft.ConsoleHost" => "Microsoft.ConsoleHost",
            "org.tabby" => "org.tabby",
            "co.zeit.hyper" => "co.zeit.hyper",
            "dev.waveterm" => "dev.waveterm",
            _ => return None,
        },
        application_kind,
        control_level,
    })
}

fn validate_windows_native_window(window: &WindowsNativeWindow) -> Result<(), PlatformError> {
    let supported_application =
        profile_for_application_id(&window.application_id).is_some_and(|profile| {
            profile.application_kind == window.application_kind
                && profile.control_level == window.control_level
        });
    if window.owner.process_id == 0
        || window.owner.started_at == 0
        || window.native_window_id == 0
        || window
            .automation_runtime_id
            .as_ref()
            .is_some_and(|runtime_id| runtime_id.is_empty() || runtime_id.len() > 64)
        || !supported_application
    {
        return Err(invalid_input("invalid native window identity"));
    }
    Ok(())
}

fn windows_window_descriptor(native: &WindowsNativeWindow) -> WindowDescriptor {
    let mut hasher = Sha256::new();
    if native.control_level == WindowControlLevel::ObserveOnly {
        // M04-T03 adds no control identity to unadapted targets, so retain their M04-T02 IDs.
        hasher.update(b"vibe-auto-window-v1\0");
    } else {
        hasher.update(b"vibe-keeper-window-v2\0");
    }
    hasher.update(native.owner.process_id.to_be_bytes());
    hasher.update(native.owner.started_at.to_be_bytes());
    hasher.update(native.native_window_id.to_be_bytes());
    hasher.update(native.application_id.as_bytes());
    if native.control_level != WindowControlLevel::ObserveOnly {
        hasher.update(b"\0uia-runtime-id\0");
        if let Some(runtime_id) = &native.automation_runtime_id {
            for part in runtime_id {
                hasher.update(part.to_be_bytes());
            }
        } else {
            hasher.update(b"unavailable");
        }
    }
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    WindowDescriptor {
        window_id: WindowId::from_uuid(Uuid::from_bytes(bytes)),
        owner: native.owner,
        native_window_id: native.native_window_id,
        application_id: native.application_id.clone(),
        application_kind: native.application_kind,
        control_level: native.control_level,
    }
}

fn windows_window_control_unavailable() -> PlatformError {
    PlatformError::new(
        PlatformErrorCode::Unavailable,
        "window is not available for this control operation",
        false,
    )
}

fn require_windows_interactive_session(
    status: WindowsInteractionStatus,
) -> Result<(), PlatformError> {
    match status {
        WindowsInteractionStatus::Interactive => Ok(()),
        WindowsInteractionStatus::Locked => Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "Windows interactive desktop is unavailable",
            false,
        )),
        WindowsInteractionStatus::Unavailable => Err(PlatformError::new(
            PlatformErrorCode::Unavailable,
            "Windows session state is unavailable",
            true,
        )),
    }
}

fn require_automation_runtime_id(window: &WindowsNativeWindow) -> Result<&[i32], PlatformError> {
    window
        .automation_runtime_id
        .as_deref()
        .filter(|runtime_id| !runtime_id.is_empty())
        .ok_or_else(|| {
            PlatformError::new(
                PlatformErrorCode::PermissionDenied,
                "UI Automation identity is unavailable for this window",
                false,
            )
        })
}

fn require_windows_focus_control(window: &WindowDescriptor) -> Result<(), PlatformError> {
    if window.control_level == WindowControlLevel::ObserveOnly {
        Err(windows_window_control_unavailable())
    } else {
        Ok(())
    }
}

fn require_windows_input_control(window: &WindowDescriptor) -> Result<(), PlatformError> {
    if window.control_level == WindowControlLevel::TextAndKeys {
        Ok(())
    } else {
        Err(windows_window_control_unavailable())
    }
}

fn validate_windows_text(text: &str) -> Result<(), PlatformError> {
    if text.is_empty() || text.len() > MAX_WINDOW_TEXT_BYTES || text.contains('\0') {
        Err(invalid_input("invalid window text input"))
    } else {
        Ok(())
    }
}

fn validate_windows_key(key: &crate::KeyInput) -> Result<(), PlatformError> {
    match key {
        crate::KeyInput::Enter | crate::KeyInput::Escape => Ok(()),
        crate::KeyInput::Control(character)
            if character.is_ascii_alphabetic() && character.is_ascii_lowercase() =>
        {
            Ok(())
        }
        crate::KeyInput::Named(name)
            if matches!(
                name.as_str(),
                "tab" | "backspace" | "left" | "right" | "down" | "up"
            ) =>
        {
            Ok(())
        }
        _ => Err(invalid_input("unsupported window key")),
    }
}

#[derive(Debug, Clone)]
pub struct WindowsLocalTransport {
    user_sid: Arc<str>,
    max_frame_size: usize,
}

impl WindowsLocalTransport {
    /// Creates a private named-pipe transport for the current Windows user.
    ///
    /// # Errors
    ///
    /// Returns a safe platform error when the current SID cannot be determined or the frame limit
    /// is invalid.
    pub fn for_current_user() -> Result<Self, PlatformError> {
        Self::with_max_frame_size(current_user_sid()?, DEFAULT_MAX_FRAME_SIZE)
    }

    /// Creates a transport for an explicit Windows SID.
    ///
    /// This is useful for isolated service identities and security-policy tests. Production desktop
    /// and service callers should normally use [`Self::for_current_user`].
    ///
    /// # Errors
    ///
    /// Returns [`PlatformErrorCode::InvalidInput`] for a malformed SID or frame limit.
    pub fn with_max_frame_size(
        user_sid: impl Into<String>,
        max_frame_size: usize,
    ) -> Result<Self, PlatformError> {
        let user_sid = user_sid.into();
        validate_sid(&user_sid)?;
        if max_frame_size == 0 || max_frame_size > u32::MAX as usize - 4 {
            return Err(invalid_input("invalid local IPC frame limit"));
        }
        Ok(Self {
            user_sid: Arc::from(user_sid),
            max_frame_size,
        })
    }

    fn pipe_name(endpoint: &LocalEndpoint) -> Result<&str, PlatformError> {
        let value = endpoint.as_str();
        let Some(name) = value.strip_prefix(PIPE_PREFIX) else {
            return Err(invalid_input("invalid Windows named-pipe prefix"));
        };
        let valid = !name.is_empty()
            && name.len() <= 128
            && name.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'-' | b'_')
            });
        valid
            .then_some(value)
            .ok_or_else(|| invalid_input("invalid Windows named-pipe name"))
    }

    fn security_descriptor(&self) -> Result<SecurityDescriptor, PlatformError> {
        let sddl = private_pipe_sddl(&self.user_sid);
        let wide = U16CString::from_str(&sddl)
            .map_err(|_| invalid_input("invalid Windows pipe security descriptor"))?;
        SecurityDescriptor::deserialize(wide.as_ucstr())
            .map_err(|_| permission_error("create Windows pipe security descriptor"))
    }
}

#[async_trait]
impl LocalTransport for WindowsLocalTransport {
    async fn bind(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn LocalListener>, PlatformError> {
        let pipe_name = Self::pipe_name(endpoint)?;
        let buffer_size = u32::try_from(self.max_frame_size + 4)
            .map_err(|_| invalid_input("invalid local IPC frame limit"))?;
        let options = PipeListenerOptions::new()
            .path(pipe_name)
            .mode(PipeMode::Bytes)
            .accept_remote(false)
            .input_buffer_size_hint(buffer_size)
            .output_buffer_size_hint(buffer_size)
            .security_descriptor(Some(self.security_descriptor()?))
            .inheritable(false);
        let listener = options
            .create_tokio_duplex::<pipe_mode::Bytes>()
            .map_err(|error| pipe_bind_error(&error))?;
        Ok(Box::new(WindowsListener {
            listener,
            endpoint: endpoint.clone(),
            max_frame_size: self.max_frame_size,
        }))
    }

    async fn connect(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn LocalConnection>, PlatformError> {
        let pipe_name = Self::pipe_name(endpoint)?;
        let stream = BytePipeStream::connect_by_path_with_wait_mode(
            pipe_name,
            ConnectWaitMode::Timeout(CONNECT_TIMEOUT),
        )
        .await
        .map_err(|error| pipe_connect_error(&error))?;
        Ok(Box::new(WindowsConnection::new(
            stream,
            self.max_frame_size,
        )))
    }
}

#[derive(Debug)]
struct WindowsListener {
    listener: BytePipeListener,
    endpoint: LocalEndpoint,
    max_frame_size: usize,
}

#[async_trait]
impl LocalListener for WindowsListener {
    fn endpoint(&self) -> &LocalEndpoint {
        &self.endpoint
    }

    async fn accept(&self) -> Result<Box<dyn LocalConnection>, PlatformError> {
        let stream = self
            .listener
            .accept()
            .await
            .map_err(|_| io_error("accept Windows named-pipe connection"))?;
        Ok(Box::new(WindowsConnection::new(
            stream,
            self.max_frame_size,
        )))
    }
}

#[derive(Debug)]
struct WindowsConnection {
    stream: Mutex<BytePipeStream>,
    max_frame_size: usize,
}

impl WindowsConnection {
    const fn new(stream: BytePipeStream, max_frame_size: usize) -> Self {
        Self {
            stream: Mutex::const_new(stream),
            max_frame_size,
        }
    }
}

#[async_trait]
impl LocalConnection for WindowsConnection {
    async fn send(&self, message: &[u8]) -> Result<(), PlatformError> {
        if message.len() > self.max_frame_size {
            return Err(invalid_input("local IPC frame is too large"));
        }
        let length = u32::try_from(message.len())
            .map_err(|_| invalid_input("local IPC frame is too large"))?;
        let mut stream = self.stream.lock().await;
        stream
            .write_all(&length.to_be_bytes())
            .await
            .map_err(|_| io_error("send local IPC frame length"))?;
        // Windows pipe flushing waits for the peer to drain buffered data, which can deadlock a
        // request/response exchange. `write_all` already commits bytes to this unbuffered stream.
        stream
            .write_all(message)
            .await
            .map_err(|_| io_error("send local IPC frame"))
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        let mut stream = self.stream.lock().await;
        let length = stream
            .read_u32()
            .await
            .map_err(|_| io_error("read local IPC frame length"))?;
        let length = usize::try_from(length).map_err(|_| invalid_input("invalid frame length"))?;
        if length > self.max_frame_size {
            return Err(invalid_input("local IPC frame is too large"));
        }
        let mut message = vec![0; length];
        stream
            .read_exact(&mut message)
            .await
            .map_err(|_| io_error("read local IPC frame"))?;
        Ok(message)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServiceProcessState {
    process_id: u32,
    started_at: u64,
}

impl From<ServiceProcessState> for ProcessIdentity {
    fn from(value: ServiceProcessState) -> Self {
        Self {
            process_id: value.process_id,
            started_at: value.started_at,
        }
    }
}

impl From<ProcessIdentity> for ServiceProcessState {
    fn from(value: ProcessIdentity) -> Self {
        Self {
            process_id: value.process_id,
            started_at: value.started_at,
        }
    }
}

#[async_trait]
pub trait WindowsServiceRunner: Send + Sync {
    async fn secure_directory(&self, path: &Path, user_sid: &str) -> Result<(), PlatformError>;

    async fn set_autostart(&self, name: &str, command_line: &str) -> Result<(), PlatformError>;

    async fn remove_autostart(&self, name: &str) -> Result<(), PlatformError>;

    async fn launch(&self, launcher: &Path, state: &Path) -> Result<(), PlatformError>;

    async fn is_running(&self, identity: ProcessIdentity) -> Result<bool, PlatformError>;

    async fn stop(&self, identity: ProcessIdentity) -> Result<(), PlatformError>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemWindowsServiceRunner;

#[async_trait]
impl WindowsServiceRunner for SystemWindowsServiceRunner {
    async fn secure_directory(&self, path: &Path, user_sid: &str) -> Result<(), PlatformError> {
        let user_grant = format!("*{user_sid}:(OI)(CI)F");
        let system_grant = "*S-1-5-18:(OI)(CI)F";
        let mut command = Command::new("icacls.exe");
        command
            .arg(path)
            .args(["/inheritance:r", "/grant:r"])
            .args([user_grant.as_str(), system_grant]);
        configure_background_tokio_command(&mut command);
        let output = command
            .output()
            .await
            .map_err(|_| io_error("secure Windows service directory"))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(permission_error("secure Windows service directory"))
        }
    }

    async fn set_autostart(&self, name: &str, command_line: &str) -> Result<(), PlatformError> {
        let current_user = RegKey::predef(HKEY_CURRENT_USER);
        let (run, _) = current_user
            .create_subkey(HKCU_RUN_KEY)
            .map_err(|_| io_error("open current-user startup registry"))?;
        run.set_value(name, &command_line)
            .map_err(|_| io_error("write current-user startup registry"))
    }

    async fn remove_autostart(&self, name: &str) -> Result<(), PlatformError> {
        let current_user = RegKey::predef(HKEY_CURRENT_USER);
        let run = current_user
            .open_subkey_with_flags(HKCU_RUN_KEY, winreg::enums::KEY_SET_VALUE)
            .map_err(|_| io_error("open current-user startup registry"))?;
        match run.delete_value(name) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(io_error("remove current-user startup registry")),
        }
    }

    async fn launch(&self, launcher: &Path, _state: &Path) -> Result<(), PlatformError> {
        let mut command = Command::new(POWERSHELL);
        command
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(launcher)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_background_tokio_command(&mut command);
        command
            .spawn()
            .map_err(|_| io_error("launch Windows user service"))?;
        Ok(())
    }

    async fn is_running(&self, identity: ProcessIdentity) -> Result<bool, PlatformError> {
        let script = format!(
            "$p=Get-Process -Id {} -ErrorAction SilentlyContinue; \
             if ($null -eq $p) {{ exit 3 }}; \
             if ([uint64]$p.StartTime.ToFileTimeUtc() -ne [uint64]{}) {{ exit 4 }}; exit 0",
            identity.process_id, identity.started_at
        );
        let mut command = Command::new(POWERSHELL);
        command
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_background_tokio_command(&mut command);
        let status = command
            .status()
            .await
            .map_err(|_| io_error("inspect Windows user service"))?;
        match status.code() {
            Some(0) => Ok(true),
            Some(3 | 4) => Ok(false),
            _ => Err(io_error("inspect Windows user service")),
        }
    }

    async fn stop(&self, identity: ProcessIdentity) -> Result<(), PlatformError> {
        let script = format!(
            "$p=Get-Process -Id {} -ErrorAction SilentlyContinue; \
             if ($null -eq $p) {{ exit 0 }}; \
             if ([uint64]$p.StartTime.ToFileTimeUtc() -ne [uint64]{}) {{ exit 4 }}; \
             try {{ Stop-Process -InputObject $p -Force -ErrorAction Stop }} catch {{ \
               $after=Get-Process -Id {} -ErrorAction SilentlyContinue; \
               if ($null -eq $after) {{ exit 0 }}; \
               if ([uint64]$after.StartTime.ToFileTimeUtc() -ne [uint64]{}) {{ exit 4 }}; \
               exit 5 \
             }}; \
             Wait-Process -Id {} -ErrorAction SilentlyContinue; exit 0",
            identity.process_id,
            identity.started_at,
            identity.process_id,
            identity.started_at,
            identity.process_id
        );
        let mut command = Command::new(POWERSHELL);
        command
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_background_tokio_command(&mut command);
        let status = command
            .status()
            .await
            .map_err(|_| io_error("stop Windows user service"))?;
        match status.code() {
            Some(0) => Ok(()),
            Some(4) => Err(PlatformError::new(
                PlatformErrorCode::IdentityMismatch,
                "Windows service process identity changed",
                false,
            )),
            _ => Err(io_error("stop Windows user service")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WindowsServiceManager<R = SystemWindowsServiceRunner> {
    root: Arc<PathBuf>,
    user_sid: Arc<str>,
    runner: R,
}

impl WindowsServiceManager<SystemWindowsServiceRunner> {
    /// Creates a service manager rooted in the current user's local application-data directory.
    ///
    /// # Errors
    ///
    /// Returns a safe platform error if the local app-data directory or current SID is unavailable.
    pub fn for_current_user() -> Result<Self, PlatformError> {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| invalid_input("current user local app-data directory is unavailable"))?;
        Self::with_root_for_current_user(local_app_data.join("VibeKeeper/Services"))
    }

    /// Creates a system-backed manager for the current SID at an explicit state root.
    ///
    /// This is intended for isolated integration tests and alternate per-user installations.
    ///
    /// # Errors
    ///
    /// Returns a safe platform error when the current user SID cannot be determined.
    pub fn with_root_for_current_user(root: PathBuf) -> Result<Self, PlatformError> {
        Ok(Self::new(
            root,
            current_user_sid()?,
            SystemWindowsServiceRunner,
        ))
    }
}

impl<R> WindowsServiceManager<R>
where
    R: WindowsServiceRunner,
{
    #[must_use]
    pub fn new(root: PathBuf, user_sid: impl Into<String>, runner: R) -> Self {
        Self {
            root: Arc::new(root),
            user_sid: Arc::from(user_sid.into()),
            runner,
        }
    }

    /// Stops and starts an installed user service while preserving its startup registration.
    ///
    /// # Errors
    ///
    /// Returns a platform error if the service is not installed or cannot be stopped or restarted.
    pub async fn restart(&self, name: &str) -> Result<(), PlatformError> {
        self.stop(name).await?;
        self.start(name).await
    }

    fn paths(&self, name: &str) -> Result<ServicePaths, PlatformError> {
        validate_service_name(name)?;
        Ok(ServicePaths {
            launcher: self.root.join(format!("{name}.ps1")),
            state: self.root.join(format!("{name}.state.json")),
        })
    }

    async fn prepare_root(&self) -> Result<(), PlatformError> {
        validate_sid(&self.user_sid)?;
        match fs::symlink_metadata(self.root.as_ref()) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(permission_error("validate Windows service state directory"));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(self.root.as_ref())
                    .map_err(|_| io_error("create Windows service state directory"))?;
            }
            Err(_) => return Err(io_error("inspect Windows service state directory")),
        }
        self.runner
            .secure_directory(self.root.as_ref(), &self.user_sid)
            .await
    }

    fn read_state(path: &Path) -> Result<Option<ProcessIdentity>, PlatformError> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice::<ServiceProcessState>(&bytes)
                .map(ProcessIdentity::from)
                .map(Some)
                .map_err(|_| {
                    PlatformError::new(
                        PlatformErrorCode::Conflict,
                        "Windows service state is invalid",
                        false,
                    )
                }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(io_error("read Windows service state")),
        }
    }

    async fn wait_for_started(&self, path: &Path) -> Result<(), PlatformError> {
        let attempts = SERVICE_START_TIMEOUT
            .as_millis()
            .checked_div(SERVICE_POLL_INTERVAL.as_millis())
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| io_error("calculate Windows service startup timeout"))?;
        for _ in 0..attempts {
            if let Some(identity) = Self::read_state(path)?
                && self.runner.is_running(identity).await?
            {
                return Ok(());
            }
            sleep(SERVICE_POLL_INTERVAL).await;
        }
        Err(PlatformError::new(
            PlatformErrorCode::Unavailable,
            "Windows user service did not become ready",
            true,
        ))
    }
}

#[async_trait]
impl<R> ServiceManager for WindowsServiceManager<R>
where
    R: WindowsServiceRunner,
{
    async fn install(&self, definition: &ServiceDefinition) -> Result<(), PlatformError> {
        validate_definition(definition)?;
        self.prepare_root().await?;
        let paths = self.paths(&definition.name)?;
        if paths.launcher.exists() {
            return Err(PlatformError::new(
                PlatformErrorCode::Conflict,
                "Windows user service is already installed",
                false,
            ));
        }
        let executable = definition
            .executable
            .canonicalize()
            .map_err(|_| invalid_input("service executable is unavailable"))?;
        let launcher = render_launcher(&executable, &definition.arguments, &paths.state)?;
        write_new_file_atomically(&paths.launcher, launcher.as_bytes())?;
        let command_line = windows_command_line([
            OsStr::new(POWERSHELL),
            OsStr::new("-NoLogo"),
            OsStr::new("-NoProfile"),
            OsStr::new("-NonInteractive"),
            OsStr::new("-WindowStyle"),
            OsStr::new("Hidden"),
            OsStr::new("-ExecutionPolicy"),
            OsStr::new("Bypass"),
            OsStr::new("-File"),
            paths.launcher.as_os_str(),
        ])?;
        if let Err(error) = self
            .runner
            .set_autostart(&definition.name, &command_line)
            .await
        {
            let _ = fs::remove_file(&paths.launcher);
            return Err(error);
        }
        Ok(())
    }

    async fn uninstall(&self, name: &str) -> Result<(), PlatformError> {
        let paths = self.paths(name)?;
        if !paths.launcher.exists() {
            return Err(PlatformError::new(
                PlatformErrorCode::NotFound,
                "Windows user service is not installed",
                false,
            ));
        }
        self.stop(name).await?;
        self.runner.remove_autostart(name).await?;
        remove_regular_file(&paths.launcher)?;
        remove_optional_regular_file(&paths.state)
    }

    async fn start(&self, name: &str) -> Result<(), PlatformError> {
        let paths = self.paths(name)?;
        require_regular_file(&paths.launcher)?;
        if let Some(identity) = Self::read_state(&paths.state)? {
            if self.runner.is_running(identity).await? {
                return Ok(());
            }
            remove_optional_regular_file(&paths.state)?;
        }
        self.runner.launch(&paths.launcher, &paths.state).await?;
        self.wait_for_started(&paths.state).await
    }

    async fn stop(&self, name: &str) -> Result<(), PlatformError> {
        let paths = self.paths(name)?;
        require_regular_file(&paths.launcher)?;
        if let Some(identity) = Self::read_state(&paths.state)? {
            if self.runner.is_running(identity).await? {
                self.runner.stop(identity).await?;
            }
            remove_optional_regular_file(&paths.state)?;
        }
        Ok(())
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, PlatformError> {
        let paths = self.paths(name)?;
        match require_regular_file(&paths.launcher) {
            Ok(()) => {}
            Err(error) if error.code == PlatformErrorCode::NotFound => {
                return Ok(ServiceStatus::NotInstalled);
            }
            Err(error) => return Err(error),
        }
        let Some(identity) = Self::read_state(&paths.state)? else {
            return Ok(ServiceStatus::Stopped);
        };
        if self.runner.is_running(identity).await? {
            Ok(ServiceStatus::Running)
        } else {
            Ok(ServiceStatus::Stopped)
        }
    }
}

#[derive(Debug)]
struct ServicePaths {
    launcher: PathBuf,
    state: PathBuf,
}

fn current_user_sid() -> Result<String, PlatformError> {
    let mut command = StdCommand::new("whoami.exe");
    command
        .args(["/user", "/fo", "csv", "/nh"])
        .stdin(Stdio::null());
    configure_background_command(&mut command);
    let output = command
        .output()
        .map_err(|_| io_error("query current Windows user SID"))?;
    if !output.status.success() {
        return Err(io_error("query current Windows user SID"));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.split(|character: char| character == '"' || character == ',' || character.is_whitespace())
        .find(|field| validate_sid(field).is_ok())
        .map(str::to_owned)
        .ok_or_else(|| io_error("parse current Windows user SID"))
}

fn validate_sid(sid: &str) -> Result<(), PlatformError> {
    let mut parts = sid.split('-');
    let valid_prefix = parts.next() == Some("S")
        && parts.next().is_some_and(|revision| {
            !revision.is_empty() && revision.bytes().all(|b| b.is_ascii_digit())
        })
        && parts.next().is_some_and(|authority| {
            !authority.is_empty() && authority.bytes().all(|byte| byte.is_ascii_digit())
        });
    let sub_authorities: Vec<_> = parts.collect();
    let valid = valid_prefix
        && !sub_authorities.is_empty()
        && sub_authorities.len() <= 15
        && sid.len() <= 184
        && sub_authorities.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && part.parse::<u32>().is_ok()
        });
    if valid {
        Ok(())
    } else {
        Err(invalid_input("invalid Windows SID"))
    }
}

fn private_pipe_sddl(user_sid: &str) -> String {
    format!("D:P(A;;GA;;;{user_sid})(A;;GA;;;SY)")
}

fn validate_definition(definition: &ServiceDefinition) -> Result<(), PlatformError> {
    validate_service_name(&definition.name)?;
    if !definition.executable.is_absolute()
        || definition.arguments.len() > 128
        || definition
            .arguments
            .iter()
            .any(|argument| argument.contains('\0') || argument.len() > 32 * 1024)
    {
        return Err(invalid_input("invalid Windows service definition"));
    }
    let metadata = fs::symlink_metadata(&definition.executable)
        .map_err(|_| invalid_input("service executable is unavailable"))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(permission_error("validate Windows service executable"));
    }
    Ok(())
}

fn validate_service_name(name: &str) -> Result<(), PlatformError> {
    let valid = !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'_')
        });
    valid
        .then_some(())
        .ok_or_else(|| invalid_input("invalid service name"))
}

fn render_launcher(
    executable: &Path,
    arguments: &[String],
    state: &Path,
) -> Result<String, PlatformError> {
    let executable = executable
        .to_str()
        .ok_or_else(|| invalid_input("service executable path is not Unicode"))?;
    let state = state
        .to_str()
        .ok_or_else(|| invalid_input("service state path is not Unicode"))?;
    let argument_line = windows_command_line(arguments.iter().map(OsStr::new))?;
    Ok(format!(
        "$ErrorActionPreference='Stop'\n\
         $statePath='{}'\n\
         $process=Start-Process -FilePath '{}' -ArgumentList '{}' -PassThru -WindowStyle Hidden\n\
         $temporaryState=\"$statePath.$PID.tmp\"\n\
         @{{process_id=[uint32]$process.Id;started_at=[uint64]$process.StartTime.ToFileTimeUtc()}} | ConvertTo-Json -Compress | Set-Content -LiteralPath $temporaryState -Encoding Ascii\n\
         Move-Item -LiteralPath $temporaryState -Destination $statePath -Force\n\
         try {{ Wait-Process -InputObject $process }} finally {{\n\
           if (Test-Path -LiteralPath $statePath) {{\n\
             $current=Get-Content -Raw -LiteralPath $statePath | ConvertFrom-Json\n\
             if ([uint32]$current.process_id -eq [uint32]$process.Id -and [uint64]$current.started_at -eq [uint64]$process.StartTime.ToFileTimeUtc()) {{ Remove-Item -LiteralPath $statePath -Force }}\n\
           }}\n\
         }}\n",
        powershell_literal(state),
        powershell_literal(executable),
        powershell_literal(&argument_line),
    ))
}

fn powershell_literal(value: &str) -> String {
    value.replace('\'', "''")
}

fn windows_command_line<'a>(
    arguments: impl IntoIterator<Item = &'a OsStr>,
) -> Result<String, PlatformError> {
    let mut command_line = String::new();
    for argument in arguments {
        let argument = argument
            .to_str()
            .ok_or_else(|| invalid_input("Windows command argument is not Unicode"))?;
        if argument.contains('\0') {
            return Err(invalid_input("Windows command argument contains NUL"));
        }
        if !command_line.is_empty() {
            command_line.push(' ');
        }
        command_line.push_str(&quote_windows_argument(argument));
    }
    if command_line.len() > 32 * 1024 {
        return Err(invalid_input("Windows command line is too long"));
    }
    Ok(command_line)
}

fn quote_windows_argument(argument: &str) -> String {
    if !argument.is_empty()
        && !argument
            .bytes()
            .any(|byte| matches!(byte, b' ' | b'\t' | b'"'))
    {
        return argument.to_owned();
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0_usize;
    for character in argument.chars() {
        if character == '\\' {
            backslashes += 1;
            continue;
        }
        if character == '"' {
            quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
            quoted.push('"');
            backslashes = 0;
            continue;
        }
        quoted.extend(std::iter::repeat_n('\\', backslashes));
        backslashes = 0;
        quoted.push(character);
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

fn write_new_file_atomically(path: &Path, contents: &[u8]) -> Result<(), PlatformError> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid_input("invalid Windows service file path"))?;
    let temporary = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)
        .map_err(|_| io_error("create Windows service file"))?;
    let result = (|| {
        file.write_all(contents)
            .map_err(|_| io_error("write Windows service file"))?;
        file.sync_all()
            .map_err(|_| io_error("sync Windows service file"))?;
        fs::rename(&temporary, path).map_err(|_| io_error("publish Windows service file"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn require_regular_file(path: &Path) -> Result<(), PlatformError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(permission_error("validate Windows service file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(PlatformError::new(
            PlatformErrorCode::NotFound,
            "Windows user service is not installed",
            false,
        )),
        Err(_) => Err(io_error("inspect Windows service file")),
    }
}

fn remove_regular_file(path: &Path) -> Result<(), PlatformError> {
    require_regular_file(path)?;
    fs::remove_file(path).map_err(|_| io_error("remove Windows service file"))
}

fn remove_optional_regular_file(path: &Path) -> Result<(), PlatformError> {
    match require_regular_file(path) {
        Ok(()) => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(io_error("remove Windows service state")),
        },
        Err(error) if error.code == PlatformErrorCode::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn pipe_bind_error(error: &std::io::Error) -> PlatformError {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        PlatformError::new(
            PlatformErrorCode::Conflict,
            "Windows named-pipe endpoint is already owned",
            false,
        )
    } else {
        io_error("bind Windows named-pipe endpoint")
    }
}

fn pipe_connect_error(error: &std::io::Error) -> PlatformError {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => {
            permission_error("connect Windows named-pipe endpoint")
        }
        std::io::ErrorKind::NotFound => PlatformError::new(
            PlatformErrorCode::NotFound,
            "Windows named-pipe endpoint is unavailable",
            true,
        ),
        _ => io_error("connect Windows named-pipe endpoint"),
    }
}

fn credential_error(error: &keyring_core::Error) -> PlatformError {
    let (code, message, retryable) = match error {
        keyring_core::Error::NoEntry => (
            PlatformErrorCode::NotFound,
            "Windows credential was not found",
            false,
        ),
        keyring_core::Error::NoStorageAccess(_) => (
            PlatformErrorCode::PermissionDenied,
            "Windows credential access was denied",
            false,
        ),
        keyring_core::Error::Invalid(_, _) | keyring_core::Error::TooLong(_, _) => (
            PlatformErrorCode::InvalidInput,
            "Windows credential identifier is invalid",
            false,
        ),
        keyring_core::Error::BadEncoding(_)
        | keyring_core::Error::BadDataFormat(_, _)
        | keyring_core::Error::BadStoreFormat(_)
        | keyring_core::Error::Ambiguous(_) => (
            PlatformErrorCode::Conflict,
            "Windows credential data is invalid",
            false,
        ),
        keyring_core::Error::NoDefaultStore | keyring_core::Error::NotSupportedByStore(_) => (
            PlatformErrorCode::Unavailable,
            "Windows credential manager is unavailable",
            true,
        ),
        _ => (
            PlatformErrorCode::Io,
            "Windows credential operation failed",
            true,
        ),
    };
    PlatformError::new(code, message, retryable)
}

fn invalid_input(message: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::InvalidInput, message, false)
}

fn permission_error(operation: &'static str) -> PlatformError {
    PlatformError::new(
        PlatformErrorCode::PermissionDenied,
        format!("{operation} failed"),
        false,
    )
}

fn io_error(operation: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::Io, format!("{operation} failed"), true)
}

pub(crate) fn current_user_sid_cached() -> Result<String, PlatformError> {
    static SID: OnceLock<String> = OnceLock::new();
    if let Some(sid) = SID.get() {
        return Ok(sid.clone());
    }
    let sid = current_user_sid()?;
    let _ = SID.set(sid.clone());
    Ok(sid)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        fs::File,
        sync::{Mutex as StdMutex, MutexGuard},
    };

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn background_commands_do_not_allocate_a_windows_console() {
        let script = "$source='[DllImport(\"kernel32.dll\")] public static extern IntPtr GetConsoleWindow();'; \
                      Add-Type -MemberDefinition $source -Name NativeConsole -Namespace VibeKeeper; \
                      if ([VibeKeeper.NativeConsole]::GetConsoleWindow() -eq [IntPtr]::Zero) { exit 0 } else { exit 9 }";
        let mut command = StdCommand::new(POWERSHELL);
        command
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_background_command(&mut command);
        assert!(
            command
                .status()
                .expect("background console probe")
                .success(),
            "background helper process allocated a Windows console"
        );
    }

    #[tokio::test]
    async fn termination_rejects_stale_identity_and_stops_only_the_exact_child() {
        let mut command = tokio::process::Command::new(POWERSHELL);
        command.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ]);
        configure_background_tokio_command(&mut command);
        let mut child = command
            .kill_on_drop(true)
            .spawn()
            .expect("isolated test process");
        let process_id = child.id().expect("test process id");
        let identity = process_identity(process_id)
            .await
            .expect("test process identity");
        let stale = ProcessIdentity {
            started_at: identity.started_at.wrapping_add(1),
            ..identity
        };
        assert_eq!(
            terminate_process(stale)
                .await
                .expect_err("stale identity")
                .code,
            PlatformErrorCode::IdentityMismatch
        );
        assert!(child.try_wait().expect("test process state").is_none());

        terminate_process(identity)
            .await
            .expect("terminate exact test process");
        child.wait().await.expect("reap test process");
        drop(child);
        assert_eq!(
            process_identity(process_id)
                .await
                .expect_err("test process exited")
                .code,
            PlatformErrorCode::NotFound
        );
    }

    #[derive(Debug, Clone, Default)]
    struct RecordingServiceRunner {
        state: Arc<StdMutex<RunnerState>>,
    }

    #[derive(Debug, Default)]
    struct RunnerState {
        secured: Vec<(PathBuf, String)>,
        autostart: HashMap<String, String>,
        running: HashSet<ProcessIdentity>,
        next_identity: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum WindowRunnerCall {
        Focus(WindowsNativeWindow),
        Text(WindowsNativeWindow, String),
        Key(WindowsNativeWindow, crate::KeyInput),
    }

    #[derive(Debug)]
    struct WindowRunnerState {
        windows: Vec<WindowsNativeWindow>,
        status: WindowsAutomationStatus,
        interaction_status: WindowsInteractionStatus,
        calls: Vec<WindowRunnerCall>,
        control_failure: Option<PlatformError>,
    }

    #[derive(Debug, Clone)]
    struct RecordingWindowRunner {
        state: Arc<StdMutex<WindowRunnerState>>,
    }

    impl RecordingWindowRunner {
        fn new(windows: Vec<WindowsNativeWindow>) -> Self {
            Self {
                state: Arc::new(StdMutex::new(WindowRunnerState {
                    windows,
                    status: WindowsAutomationStatus::Available,
                    interaction_status: WindowsInteractionStatus::Interactive,
                    calls: Vec::new(),
                    control_failure: None,
                })),
            }
        }

        fn set_windows(&self, windows: Vec<WindowsNativeWindow>) {
            self.state.lock().expect("window runner mutex").windows = windows;
        }

        fn set_status(&self, status: WindowsAutomationStatus) {
            self.state.lock().expect("window runner mutex").status = status;
        }

        fn set_interaction_status(&self, status: WindowsInteractionStatus) {
            self.state
                .lock()
                .expect("window runner mutex")
                .interaction_status = status;
        }

        fn fail_control(&self, error: PlatformError) {
            self.state
                .lock()
                .expect("window runner mutex")
                .control_failure = Some(error);
        }

        fn calls(&self) -> Vec<WindowRunnerCall> {
            self.state
                .lock()
                .expect("window runner mutex")
                .calls
                .clone()
        }

        fn record(&self, call: WindowRunnerCall) -> Result<(), PlatformError> {
            let mut state = self.state.lock().expect("window runner mutex");
            if let Some(error) = state.control_failure.take() {
                return Err(error);
            }
            state.calls.push(call);
            Ok(())
        }
    }

    #[async_trait]
    impl WindowsWindowRunner for RecordingWindowRunner {
        async fn automation_status(&self) -> WindowsAutomationStatus {
            self.state.lock().expect("window runner mutex").status
        }

        async fn interaction_status(&self) -> WindowsInteractionStatus {
            self.state
                .lock()
                .expect("window runner mutex")
                .interaction_status
        }

        async fn windows(&self) -> Result<Vec<WindowsNativeWindow>, PlatformError> {
            Ok(self
                .state
                .lock()
                .expect("window runner mutex")
                .windows
                .clone())
        }

        async fn focus(&self, window: &WindowsNativeWindow) -> Result<(), PlatformError> {
            self.record(WindowRunnerCall::Focus(window.clone()))
        }

        async fn send_text(
            &self,
            window: &WindowsNativeWindow,
            text: &str,
        ) -> Result<(), PlatformError> {
            self.record(WindowRunnerCall::Text(window.clone(), text.to_owned()))
        }

        async fn send_key(
            &self,
            window: &WindowsNativeWindow,
            key: &crate::KeyInput,
        ) -> Result<(), PlatformError> {
            self.record(WindowRunnerCall::Key(window.clone(), key.clone()))
        }
    }

    fn native_window(
        process_id: u32,
        started_at: u64,
        native_window_id: u64,
    ) -> WindowsNativeWindow {
        WindowsNativeWindow {
            owner: ProcessIdentity {
                process_id,
                started_at,
            },
            native_window_id,
            application_id: WINDOWS_TERMINAL_APPLICATION_ID.to_owned(),
            application_kind: WindowApplicationKind::Terminal,
            control_level: WindowControlLevel::TextAndKeys,
            automation_runtime_id: Some(vec![42, i32::try_from(native_window_id).unwrap_or(1)]),
        }
    }

    fn profiled_native_window(
        process_id: u32,
        native_window_id: u64,
        application_id: &str,
    ) -> WindowsNativeWindow {
        let profile = profile_for_application_id(application_id).expect("test application profile");
        WindowsNativeWindow {
            owner: ProcessIdentity {
                process_id,
                started_at: 10_000,
            },
            native_window_id,
            application_id: profile.application_id.to_owned(),
            application_kind: profile.application_kind,
            control_level: profile.control_level,
            automation_runtime_id: (profile.control_level != WindowControlLevel::ObserveOnly)
                .then(|| vec![42, i32::try_from(native_window_id).unwrap_or(1)]),
        }
    }

    impl RecordingServiceRunner {
        fn lock(&self) -> MutexGuard<'_, RunnerState> {
            self.state.lock().expect("runner mutex")
        }
    }

    #[tokio::test]
    async fn windows_terminal_discovery_is_stable_per_top_level_window() {
        let first_native = native_window(4_040, 10_000, 91);
        let second_native = native_window(4_040, 10_000, 92);
        let runner = RecordingWindowRunner::new(vec![second_native.clone(), first_native.clone()]);
        let observer = runner.clone();
        let platform = WindowsWindowPlatform::new(runner);

        let capabilities = platform.capabilities().await;
        assert!(capabilities.discovery.available);
        assert_eq!(
            capabilities.discovery.limits.get("top_level_windows_only"),
            Some(&1)
        );
        assert!(capabilities.focus.available);
        assert!(capabilities.text_input.available);
        assert!(capabilities.key_input.available);

        let first = platform.windows().await.expect("first discovery");
        let second = platform.windows().await.expect("repeat discovery");
        assert_eq!(first, second);
        assert_eq!(first.len(), 2);
        assert_ne!(first[0].window_id, first[1].window_id);
        assert!(first.iter().all(|window| {
            window.application_kind == WindowApplicationKind::Terminal
                && window.control_level == WindowControlLevel::TextAndKeys
        }));

        // Tabs are children of a Windows Terminal top-level HWND and are deliberately absent from
        // the identity digest. A tab switch or additional tab therefore leaves this list stable.
        let target = &first[0];
        platform.focus(target).await.expect("focus");
        platform.send_text(target, "continue").await.expect("text");
        platform
            .send_key(target, &crate::KeyInput::Enter)
            .await
            .expect("enter");
        assert_eq!(observer.calls().len(), 3);
    }

    #[tokio::test]
    async fn pid_reuse_and_ambiguous_windows_are_not_treated_as_the_same_identity() {
        let original = native_window(4_040, 10_000, 91);
        let runner = RecordingWindowRunner::new(vec![original.clone()]);
        let observer = runner.clone();
        let platform = WindowsWindowPlatform::new(runner);
        let first = platform
            .windows()
            .await
            .expect("initial discovery")
            .remove(0);

        let reused = native_window(4_040, 10_001, 91);
        observer.set_windows(vec![reused.clone()]);
        let second = platform
            .windows()
            .await
            .expect("reused PID discovery")
            .remove(0);
        assert_ne!(first, second);
        assert_ne!(first.window_id, second.window_id);
        assert_eq!(first.native_window_id, second.native_window_id);

        observer.set_windows(vec![reused.clone(), reused]);
        assert_eq!(
            platform
                .windows()
                .await
                .expect_err("ambiguous native identity")
                .code,
            PlatformErrorCode::Conflict
        );
    }

    #[tokio::test]
    async fn runtime_id_reuse_and_control_races_are_rejected_before_input() {
        let original = native_window(4_040, 10_000, 91);
        let runner = RecordingWindowRunner::new(vec![original.clone()]);
        let observer = runner.clone();
        let platform = WindowsWindowPlatform::new(runner);
        let descriptor = platform.windows().await.expect("discovery").remove(0);

        let mut reused = original;
        reused.automation_runtime_id = Some(vec![42, 999]);
        observer.set_windows(vec![reused]);
        assert_eq!(
            platform
                .send_text(&descriptor, "must not be sent")
                .await
                .expect_err("runtime identity changed")
                .code,
            PlatformErrorCode::IdentityMismatch
        );
        assert!(observer.calls().is_empty());

        observer.set_windows(vec![native_window(4_040, 10_000, 91)]);
        observer.fail_control(PlatformError::new(
            PlatformErrorCode::IdentityMismatch,
            "focus changed immediately before input",
            false,
        ));
        assert_eq!(
            platform
                .send_key(&descriptor, &crate::KeyInput::Enter)
                .await
                .expect_err("runner caught final race")
                .code,
            PlatformErrorCode::IdentityMismatch
        );
        assert!(observer.calls().is_empty());
    }

    #[tokio::test]
    async fn locked_or_unknown_session_keeps_windows_visible_but_blocks_all_control() {
        let runner = RecordingWindowRunner::new(vec![
            native_window(4_040, 10_000, 91),
            profiled_native_window(4_042, 94, "org.wezfurlong.wezterm"),
        ]);
        let observer = runner.clone();
        let platform = WindowsWindowPlatform::new(runner);
        let windows = platform.windows().await.expect("initial discovery");
        assert_eq!(windows.len(), 2, "locked state must not hide list entries");
        let terminal = windows
            .iter()
            .find(|window| window.control_level == WindowControlLevel::TextAndKeys)
            .expect("adapted terminal");
        let observe_only = windows
            .iter()
            .find(|window| window.control_level == WindowControlLevel::ObserveOnly)
            .expect("unadapted terminal remains visible");

        observer.set_interaction_status(WindowsInteractionStatus::Locked);
        assert_eq!(
            platform
                .windows()
                .await
                .expect("discovery remains available while locked"),
            windows
        );
        for error in [
            platform.focus(terminal).await.expect_err("locked focus"),
            platform
                .send_text(terminal, "must not be sent")
                .await
                .expect_err("locked text"),
            platform
                .send_key(terminal, &crate::KeyInput::Enter)
                .await
                .expect_err("locked key"),
        ] {
            assert_eq!(error.code, PlatformErrorCode::PermissionDenied);
            assert!(!error.retryable);
        }
        assert_eq!(
            platform
                .focus(observe_only)
                .await
                .expect_err("observe-only remains unavailable")
                .code,
            PlatformErrorCode::Unavailable
        );
        assert!(observer.calls().is_empty());

        observer.set_interaction_status(WindowsInteractionStatus::Unavailable);
        let error = platform
            .focus(terminal)
            .await
            .expect_err("unknown session state");
        assert_eq!(error.code, PlatformErrorCode::Unavailable);
        assert!(error.retryable);
        assert!(observer.calls().is_empty());
    }

    #[tokio::test]
    async fn automation_permissions_and_target_control_levels_degrade_safely() {
        let terminal = native_window(4_040, 10_000, 91);
        let ide = profiled_native_window(4_041, 92, "com.microsoft.VSCode");
        let runner = RecordingWindowRunner::new(vec![terminal, ide]);
        let observer = runner.clone();
        let platform = WindowsWindowPlatform::new(runner);

        let windows = platform.windows().await.expect("initial discovery");
        let ide = windows
            .iter()
            .find(|window| window.application_kind == WindowApplicationKind::Ide)
            .expect("IDE");
        platform.focus(ide).await.expect("focus-only IDE can focus");
        assert!(matches!(
            observer.calls().as_slice(),
            [WindowRunnerCall::Focus(_)]
        ));

        observer.set_status(WindowsAutomationStatus::PermissionDenied);
        let capabilities = platform.capabilities().await;
        assert!(capabilities.discovery.available);
        assert_eq!(
            capabilities.focus.reason,
            Some(CapabilityReason::MissingPermission)
        );

        let windows = platform
            .windows()
            .await
            .expect("discovery remains available");
        let ide = windows
            .iter()
            .find(|window| window.application_kind == WindowApplicationKind::Ide)
            .expect("IDE");
        assert_eq!(
            platform
                .send_text(ide, "must not be sent")
                .await
                .expect_err("focus-only IDE rejects text")
                .code,
            PlatformErrorCode::Unavailable
        );
        assert_eq!(observer.calls().len(), 1);
    }

    #[tokio::test]
    async fn invalid_text_keys_and_missing_runtime_identity_are_rejected() {
        let mut native = native_window(4_040, 10_000, 91);
        let runner = RecordingWindowRunner::new(vec![native.clone()]);
        let observer = runner.clone();
        let platform = WindowsWindowPlatform::new(runner);
        let descriptor = platform.windows().await.expect("discovery").remove(0);

        assert_eq!(
            platform
                .send_text(&descriptor, "")
                .await
                .expect_err("empty text")
                .code,
            PlatformErrorCode::InvalidInput
        );
        assert_eq!(
            platform
                .send_text(&descriptor, &"x".repeat(MAX_WINDOW_TEXT_BYTES + 1))
                .await
                .expect_err("oversized text")
                .code,
            PlatformErrorCode::InvalidInput
        );
        assert_eq!(
            platform
                .send_text(&descriptor, "before\0after")
                .await
                .expect_err("NUL text")
                .code,
            PlatformErrorCode::InvalidInput
        );
        assert_eq!(
            platform
                .send_key(&descriptor, &crate::KeyInput::Control('A'))
                .await
                .expect_err("uppercase control")
                .code,
            PlatformErrorCode::InvalidInput
        );
        assert!(observer.calls().is_empty());

        native.automation_runtime_id = None;
        observer.set_windows(vec![native]);
        let unavailable = platform
            .windows()
            .await
            .expect("visible without UIA")
            .remove(0);
        assert_eq!(
            platform
                .focus(&unavailable)
                .await
                .expect_err("runtime identity required")
                .code,
            PlatformErrorCode::PermissionDenied
        );
        assert!(observer.calls().is_empty());
    }

    #[tokio::test]
    async fn unadapted_terminals_remain_visible_as_observe_only() {
        let runner = RecordingWindowRunner::new(vec![
            profiled_native_window(4_041, 93, "com.microsoft.VSCode"),
            profiled_native_window(4_042, 94, "org.wezfurlong.wezterm"),
            native_window(4_040, 10_000, 91),
        ]);
        let platform = WindowsWindowPlatform::new(runner);
        let windows = platform.windows().await.expect("mixed discovery");
        assert_eq!(windows.len(), 3);

        let unadapted = windows
            .iter()
            .find(|window| window.application_id == "org.wezfurlong.wezterm")
            .expect("unadapted terminal remains listed");
        assert_eq!(unadapted.application_kind, WindowApplicationKind::Terminal);
        assert_eq!(unadapted.control_level, WindowControlLevel::ObserveOnly);
        assert_eq!(
            unadapted.window_id.to_string(),
            "b10fa8c6-bf85-5cc3-9293-2a117bf463f1",
            "observe-only IDs must remain compatible with M04-T02"
        );
        assert_eq!(
            platform
                .focus(unadapted)
                .await
                .expect_err("observe-only window cannot be focused")
                .code,
            PlatformErrorCode::Unavailable
        );

        let ide = windows
            .iter()
            .find(|window| window.application_id == "com.microsoft.VSCode")
            .expect("VS Code remains listed");
        assert_eq!(ide.application_kind, WindowApplicationKind::Ide);
        assert_eq!(ide.control_level, WindowControlLevel::FocusOnly);
    }

    #[test]
    fn windows_application_matrix_requires_matching_executable_class_and_package() {
        assert_eq!(
            classify_windows_application(
                Path::new(
                    r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.0\WindowsTerminal.exe"
                ),
                Some(WINDOWS_TERMINAL_PACKAGE_FAMILY),
                WINDOWS_TERMINAL_WINDOW_CLASS,
            )
            .map(|profile| profile.application_id),
            Some(WINDOWS_TERMINAL_APPLICATION_ID),
        );
        assert_eq!(
            classify_windows_application(
                Path::new(
                    r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminalPreview_1.0\WindowsTerminal.exe"
                ),
                Some(WINDOWS_TERMINAL_PREVIEW_PACKAGE_FAMILY),
                WINDOWS_TERMINAL_WINDOW_CLASS,
            )
            .map(|profile| profile.application_id),
            Some(WINDOWS_TERMINAL_PREVIEW_APPLICATION_ID),
        );
        assert_eq!(
            classify_windows_application(
                Path::new(r"C:\Temp\WindowsTerminal.exe"),
                Some("Example.Spoof_8wekyb3d8bbwe"),
                WINDOWS_TERMINAL_WINDOW_CLASS,
            ),
            None
        );
        assert_eq!(
            classify_windows_application(
                Path::new(r"C:\Program Files\Microsoft VS Code\Code.exe"),
                None,
                ELECTRON_WINDOW_CLASS,
            )
            .map(|profile| (profile.application_id, profile.control_level)),
            Some(("com.microsoft.VSCode", WindowControlLevel::FocusOnly))
        );
        assert_eq!(
            classify_windows_application(
                Path::new(r"C:\Program Files\JetBrains\IntelliJ IDEA\bin\idea64.exe"),
                None,
                JETBRAINS_WINDOW_CLASS,
            )
            .map(|profile| (profile.application_id, profile.control_level)),
            Some(("com.jetbrains.intellij", WindowControlLevel::FocusOnly))
        );
        assert_eq!(
            classify_windows_application(
                Path::new(r"C:\Program Files\WezTerm\wezterm-gui.exe"),
                None,
                "org.wezfurlong.wezterm",
            )
            .map(|profile| (profile.application_id, profile.control_level)),
            Some(("org.wezfurlong.wezterm", WindowControlLevel::ObserveOnly,))
        );
        assert_eq!(
            classify_windows_application(
                Path::new(r"C:\Windows\System32\notepad.exe"),
                None,
                ELECTRON_WINDOW_CLASS,
            ),
            None
        );
    }

    #[async_trait]
    impl WindowsServiceRunner for RecordingServiceRunner {
        async fn secure_directory(&self, path: &Path, user_sid: &str) -> Result<(), PlatformError> {
            self.lock()
                .secured
                .push((path.to_path_buf(), user_sid.to_owned()));
            Ok(())
        }

        async fn set_autostart(&self, name: &str, command_line: &str) -> Result<(), PlatformError> {
            self.lock()
                .autostart
                .insert(name.to_owned(), command_line.to_owned());
            Ok(())
        }

        async fn remove_autostart(&self, name: &str) -> Result<(), PlatformError> {
            self.lock().autostart.remove(name);
            Ok(())
        }

        async fn launch(&self, _launcher: &Path, state: &Path) -> Result<(), PlatformError> {
            let identity = {
                let mut runner = self.lock();
                runner.next_identity += 1;
                let identity = ProcessIdentity {
                    process_id: 4_000 + u32::try_from(runner.next_identity).expect("test pid"),
                    started_at: 8_000 + runner.next_identity,
                };
                runner.running.insert(identity);
                identity
            };
            let bytes = serde_json::to_vec(&ServiceProcessState::from(identity))
                .expect("serialize test state");
            fs::write(state, bytes).expect("write test state");
            Ok(())
        }

        async fn is_running(&self, identity: ProcessIdentity) -> Result<bool, PlatformError> {
            Ok(self.lock().running.contains(&identity))
        }

        async fn stop(&self, identity: ProcessIdentity) -> Result<(), PlatformError> {
            self.lock().running.remove(&identity);
            Ok(())
        }
    }

    #[test]
    fn private_pipe_policy_and_command_line_quoting_are_strict() {
        let sid = "S-1-5-21-1-2-3-1000";
        assert_eq!(
            private_pipe_sddl(sid),
            "D:P(A;;GA;;;S-1-5-21-1-2-3-1000)(A;;GA;;;SY)"
        );
        assert!(validate_sid(sid).is_ok());
        assert!(validate_sid("S-1-5-21-everyone").is_err());
        assert_eq!(quote_windows_argument("plain"), "plain");
        assert_eq!(quote_windows_argument(""), "\"\"");
        assert_eq!(
            quote_windows_argument(r#"C:\Program Files\Vibe "Auto"\"#),
            r#""C:\Program Files\Vibe \"Auto\"\\""#
        );
    }

    #[tokio::test]
    async fn user_service_install_restart_status_and_uninstall_are_deterministic() {
        let directory = tempdir().expect("temporary directory");
        let executable = directory.path().join("vibe-service.exe");
        File::create(&executable).expect("test executable");
        let sid = "S-1-5-21-1-2-3-1000";
        let runner = RecordingServiceRunner::default();
        let observer = runner.clone();
        let manager = WindowsServiceManager::new(directory.path().join("state"), sid, runner);
        let definition = ServiceDefinition {
            name: "vibe-keeper.test".to_owned(),
            executable,
            arguments: vec!["--label=safe value".to_owned()],
        };

        manager.install(&definition).await.expect("install");
        assert_eq!(
            manager.status(&definition.name).await.expect("status"),
            ServiceStatus::Stopped
        );
        manager.start(&definition.name).await.expect("start");
        assert_eq!(
            manager.status(&definition.name).await.expect("running"),
            ServiceStatus::Running
        );
        let first = WindowsServiceManager::<RecordingServiceRunner>::read_state(
            &manager.paths(&definition.name).expect("paths").state,
        )
        .expect("state")
        .expect("identity");
        manager.restart(&definition.name).await.expect("restart");
        let second = WindowsServiceManager::<RecordingServiceRunner>::read_state(
            &manager.paths(&definition.name).expect("paths").state,
        )
        .expect("state")
        .expect("identity");
        assert_ne!(first, second);
        manager.stop(&definition.name).await.expect("stop");
        assert_eq!(
            manager.status(&definition.name).await.expect("stopped"),
            ServiceStatus::Stopped
        );
        manager
            .uninstall(&definition.name)
            .await
            .expect("uninstall");
        assert_eq!(
            manager.status(&definition.name).await.expect("removed"),
            ServiceStatus::NotInstalled
        );

        let state = observer.lock();
        assert_eq!(state.secured.len(), 1);
        assert!(state.autostart.is_empty());
        assert!(state.running.is_empty());
    }

    #[test]
    fn credentials_remain_ordered_across_parallel_callers() {
        let workers = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("credential test runtime");
                    runtime.block_on(async {
                        let store = WindowsCredentialStore;
                        for _ in 0..16 {
                            let key = CredentialKey::parse(format!(
                                "test-ordered.{}",
                                Uuid::new_v4().simple()
                            ))
                            .expect("isolated credential key");
                            let original = SecretBytes::new(b"first-test-value".to_vec()).unwrap();
                            let updated = SecretBytes::new(b"updated-test-value".to_vec()).unwrap();
                            let result = async {
                                store.store(&key, &original).await?;
                                let loaded = store.load(&key).await?;
                                assert_eq!(loaded.expose_secret(), original.expose_secret());
                                store.store(&key, &updated).await?;
                                let loaded = store.load(&key).await?;
                                assert_eq!(loaded.expose_secret(), updated.expose_secret());
                                Ok::<(), PlatformError>(())
                            }
                            .await;
                            let cleanup = store.delete(&key).await;
                            result.expect("ordered credential round trip");
                            cleanup.expect("delete test credential");
                            assert_eq!(
                                store.load(&key).await.unwrap_err().code,
                                PlatformErrorCode::NotFound
                            );
                        }
                    });
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().expect("credential test worker");
        }
    }

    #[test]
    fn credential_errors_are_stable_and_never_include_secret_bytes() {
        let missing = credential_error(&keyring_core::Error::NoEntry);
        assert_eq!(missing.code, PlatformErrorCode::NotFound);
        assert!(!missing.retryable);

        let malformed =
            credential_error(&keyring_core::Error::BadEncoding(b"SECRET-VALUE".to_vec()));
        assert_eq!(malformed.code, PlatformErrorCode::Conflict);
        assert!(!malformed.message.contains("SECRET-VALUE"));
    }
}
