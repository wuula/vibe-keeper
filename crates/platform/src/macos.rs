mod terminal_pane;

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

use async_trait::async_trait;
use nix::unistd::Uid;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    process::Command,
    sync::Mutex,
};

use crate::{
    CredentialKey, CredentialStore, KeyInput, LocalConnection, LocalEndpoint, LocalListener,
    LocalTransport, PlatformError, PlatformErrorCode, ProcessIdentity, SecretBytes,
    ServiceDefinition, ServiceManager, ServiceStatus, WindowApplicationKind, WindowCapabilities,
    WindowControlLevel, WindowDescriptor, WindowPlatform,
};
use uuid::Uuid;
use vibe_protocol::{CapabilityReason, WindowId};

const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;
const DEFAULT_MAX_FRAME_SIZE: usize = 4 * 1024 * 1024;
const MAX_DISCOVERED_WINDOWS: usize = 1024;
const MAX_PRIVATE_SECRET_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone)]
pub struct MacOsPrivateFileCredentialStore {
    root: Arc<PathBuf>,
    owner_uid: u32,
}

impl MacOsPrivateFileCredentialStore {
    /// Creates a current-user private file store for per-Host random authentication material.
    ///
    /// This store is intentionally not the product API-key store; API keys remain a Keychain
    /// concern. The directory and every secret file are owner-checked and reject symlinks.
    ///
    /// # Errors
    ///
    /// Returns a safe error when the root cannot be established as an owned `0700` directory.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, PlatformError> {
        let root = root.into();
        let owner_uid = Uid::effective().as_raw();
        prepare_private_directory(&root, owner_uid)?;
        Ok(Self {
            root: Arc::new(root.canonicalize().map_err(|_| io_error("secret root"))?),
            owner_uid,
        })
    }

    fn path(&self, key: &CredentialKey) -> PathBuf {
        self.root.join(format!("{}.secret", key.as_str()))
    }

    fn verify_secret_file(&self, path: &Path) -> Result<fs::Metadata, PlatformError> {
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                PlatformError::new(
                    PlatformErrorCode::NotFound,
                    "private secret was not found",
                    false,
                )
            } else {
                io_error("inspect private secret")
            }
        })?;
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.uid() != self.owner_uid
            || metadata.mode() & 0o777 != PRIVATE_FILE_MODE
            || metadata.len() == 0
            || metadata.len() > MAX_PRIVATE_SECRET_BYTES
        {
            return Err(PlatformError::new(
                PlatformErrorCode::PermissionDenied,
                "private secret identity is invalid",
                false,
            ));
        }
        Ok(metadata)
    }
}

#[async_trait]
impl CredentialStore for MacOsPrivateFileCredentialStore {
    async fn store(&self, key: &CredentialKey, secret: &SecretBytes) -> Result<(), PlatformError> {
        let destination = self.path(key);
        match fs::symlink_metadata(&destination) {
            Ok(_) => {
                self.verify_secret_file(&destination)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(io_error("inspect private secret")),
        }
        let temporary = self.root.join(format!(".{}.tmp", Uuid::new_v4().simple()));
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(PRIVATE_FILE_MODE)
                .open(&temporary)
                .map_err(|_| io_error("create private secret"))?;
            file.write_all(secret.expose_secret())
                .and_then(|()| file.sync_all())
                .map_err(|_| io_error("write private secret"))?;
            fs::rename(&temporary, &destination).map_err(|_| io_error("replace private secret"))?;
            self.verify_secret_file(&destination)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    async fn load(&self, key: &CredentialKey) -> Result<SecretBytes, PlatformError> {
        let path = self.path(key);
        let expected = self.verify_secret_file(&path)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(path)
            .map_err(|_| io_error("open private secret"))?;
        let actual = file
            .metadata()
            .map_err(|_| io_error("inspect open private secret"))?;
        if FileIdentity::from_metadata(&actual) != FileIdentity::from_metadata(&expected)
            || actual.uid() != self.owner_uid
            || actual.mode() & 0o777 != PRIVATE_FILE_MODE
            || actual.len() == 0
            || actual.len() > MAX_PRIVATE_SECRET_BYTES
        {
            return Err(PlatformError::new(
                PlatformErrorCode::PermissionDenied,
                "private secret changed during open",
                false,
            ));
        }
        let mut bytes = Vec::with_capacity(
            usize::try_from(actual.len()).map_err(|_| io_error("size private secret"))?,
        );
        file.take(MAX_PRIVATE_SECRET_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| io_error("read private secret"))?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_PRIVATE_SECRET_BYTES {
            bytes.fill(0);
            return Err(io_error("read private secret"));
        }
        SecretBytes::new(bytes)
    }

    async fn delete(&self, key: &CredentialKey) -> Result<(), PlatformError> {
        let path = self.path(key);
        match self.verify_secret_file(&path) {
            Ok(_) => fs::remove_file(path).map_err(|_| io_error("delete private secret")),
            Err(error) if error.code == PlatformErrorCode::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

const DISCOVER_WINDOWS_SCRIPT: &str = r#"
on terminalWindowNumbers(bundleId)
  tell application id bundleId
    return id of every window
  end tell
end terminalWindowNumbers

set discoveredWindowRecords to {}
tell application "System Events"
  -- Fetch both columns in one event. Per-process property reads take seconds on busy desktops.
  set {processIds, bundleIds} to {unix id, bundle identifier} of application processes
end tell
repeat with processIndex from 1 to count of processIds
  try
      set bundleId to item processIndex of bundleIds
      if bundleId is in {"com.apple.Terminal", "com.googlecode.iterm2", "com.microsoft.VSCode", "com.microsoft.VSCodeInsiders", "com.jetbrains.intellij", "com.jetbrains.intellij.ce", "com.jetbrains.pycharm", "com.jetbrains.pycharm.ce", "com.jetbrains.WebStorm", "com.jetbrains.CLion", "com.jetbrains.Rider"} then
        set processId to item processIndex of processIds
        if bundleId is in {"com.apple.Terminal", "com.googlecode.iterm2"} then
          set terminalOwnerCount to 0
          repeat with knownBundle in bundleIds
            if contents of knownBundle is bundleId then set terminalOwnerCount to terminalOwnerCount + 1
          end repeat
          if terminalOwnerCount is not 1 then error "terminal application is ambiguous"
          -- Terminal does not expose AXWindowNumber. Its scripting ID is also used for pane checks.
          set terminalNumbers to my terminalWindowNumbers(bundleId)
          repeat with windowNumber in terminalNumbers
            set end of discoveredWindowRecords to ((processId as text) & tab & bundleId & tab & (windowNumber as text))
          end repeat
        else
          tell application "System Events"
          set candidate to first application process whose unix id is processId
          repeat with candidateWindow in windows of candidate
            try
              set windowNumber to value of attribute "AXWindowNumber" of candidateWindow
              set end of discoveredWindowRecords to ((processId as text) & tab & bundleId & tab & (windowNumber as text))
            end try
          end repeat
          end tell
        end if
      end if
  end try
end repeat
set AppleScript's text item delimiters to linefeed
return discoveredWindowRecords as text
"#;

const ACCESSIBILITY_SCRIPT: &str =
    "tell application \"System Events\" to return UI elements enabled";

const FOCUS_WINDOW_SCRIPT: &str = r#"
on run argv
  set expectedPid to item 1 of argv as integer
  set expectedWindow to item 2 of argv as integer
  tell application "System Events"
    set matches to application processes whose unix id is expectedPid
    if (count of matches) is not 1 then error "target unavailable"
    set targetProcess to item 1 of matches
    set windowMatches to windows of targetProcess whose value of attribute "AXWindowNumber" is expectedWindow
    if (count of windowMatches) is not 1 then error "target unavailable"
    set frontmost of targetProcess to true
    perform action "AXRaise" of item 1 of windowMatches
  end tell
end run
"#;

const SEND_TEXT_SCRIPT: &str = r#"
on run argv
  set expectedPid to item 1 of argv as integer
  set expectedWindow to item 2 of argv as integer
  set submittedText to read POSIX file "/dev/stdin" as «class utf8»
  tell application "System Events"
    set matches to application processes whose unix id is expectedPid
    if (count of matches) is not 1 then error "target unavailable"
    set targetProcess to item 1 of matches
    set windowMatches to windows of targetProcess whose value of attribute "AXWindowNumber" is expectedWindow
    if (count of windowMatches) is not 1 then error "target unavailable"
    set frontmost of targetProcess to true
    perform action "AXRaise" of item 1 of windowMatches
    keystroke submittedText
  end tell
end run
"#;

const SEND_KEY_CODE_SCRIPT: &str = r#"
on run argv
  set expectedPid to item 1 of argv as integer
  set expectedWindow to item 2 of argv as integer
  set submittedKeyCode to item 3 of argv as integer
  tell application "System Events"
    set matches to application processes whose unix id is expectedPid
    if (count of matches) is not 1 then error "target unavailable"
    set targetProcess to item 1 of matches
    set windowMatches to windows of targetProcess whose value of attribute "AXWindowNumber" is expectedWindow
    if (count of windowMatches) is not 1 then error "target unavailable"
    set frontmost of targetProcess to true
    perform action "AXRaise" of item 1 of windowMatches
    key code submittedKeyCode
  end tell
end run
"#;

const SEND_CONTROL_KEY_SCRIPT: &str = r#"
on run argv
  set expectedPid to item 1 of argv as integer
  set expectedWindow to item 2 of argv as integer
  set submittedCharacter to item 3 of argv
  tell application "System Events"
    set matches to application processes whose unix id is expectedPid
    if (count of matches) is not 1 then error "target unavailable"
    set targetProcess to item 1 of matches
    set windowMatches to windows of targetProcess whose value of attribute "AXWindowNumber" is expectedWindow
    if (count of windowMatches) is not 1 then error "target unavailable"
    set frontmost of targetProcess to true
    perform action "AXRaise" of item 1 of windowMatches
    keystroke submittedCharacter using control down
  end tell
end run
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacOsAccessibilityStatus {
    Trusted,
    Denied,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsNativeWindow {
    pub owner: ProcessIdentity,
    pub native_window_id: u64,
    pub application_id: String,
    pub application_kind: WindowApplicationKind,
}

#[async_trait]
pub trait MacOsWindowRunner: Send + Sync {
    async fn terminal_escape(
        &self,
        _window: &MacOsNativeWindow,
        _process: ProcessIdentity,
        _pane: &str,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::unavailable(
            "exact terminal interrupt is unavailable",
        ))
    }

    async fn terminal_pane(
        &self,
        _window: &MacOsNativeWindow,
        _process: ProcessIdentity,
    ) -> Result<String, PlatformError> {
        Err(PlatformError::unavailable(
            "exact terminal pane identity is unavailable",
        ))
    }
    async fn terminal_input(
        &self,
        _window: &MacOsNativeWindow,
        _process: ProcessIdentity,
        _pane: &str,
        _text: Option<&str>,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::unavailable(
            "exact terminal input is unavailable",
        ))
    }
    async fn accessibility_status(&self) -> MacOsAccessibilityStatus;

    async fn windows(&self) -> Result<Vec<MacOsNativeWindow>, PlatformError>;

    async fn focus(&self, window: &MacOsNativeWindow) -> Result<(), PlatformError>;

    async fn send_text(&self, window: &MacOsNativeWindow, text: &str) -> Result<(), PlatformError>;

    async fn send_key(
        &self,
        window: &MacOsNativeWindow,
        key: &KeyInput,
    ) -> Result<(), PlatformError>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemMacOsWindowRunner;

#[async_trait]
impl MacOsWindowRunner for SystemMacOsWindowRunner {
    async fn terminal_escape(
        &self,
        window: &MacOsNativeWindow,
        process: ProcessIdentity,
        pane: &str,
    ) -> Result<(), PlatformError> {
        terminal_pane::escape(window, process, pane).await
    }

    async fn terminal_pane(
        &self,
        window: &MacOsNativeWindow,
        process: ProcessIdentity,
    ) -> Result<String, PlatformError> {
        terminal_pane::inspect(window, process).await
    }
    async fn terminal_input(
        &self,
        window: &MacOsNativeWindow,
        process: ProcessIdentity,
        pane: &str,
        text: Option<&str>,
    ) -> Result<(), PlatformError> {
        terminal_pane::input(window, process, pane, text).await
    }
    async fn accessibility_status(&self) -> MacOsAccessibilityStatus {
        let Ok(output) = Command::new("/usr/bin/osascript")
            .args(["-e", ACCESSIBILITY_SCRIPT])
            .output()
            .await
        else {
            return MacOsAccessibilityStatus::Unavailable;
        };
        if !output.status.success() {
            return MacOsAccessibilityStatus::Denied;
        }
        match String::from_utf8_lossy(&output.stdout).trim() {
            "true" => MacOsAccessibilityStatus::Trusted,
            "false" => MacOsAccessibilityStatus::Denied,
            _ => MacOsAccessibilityStatus::Unavailable,
        }
    }

    async fn windows(&self) -> Result<Vec<MacOsNativeWindow>, PlatformError> {
        let output = run_osascript(DISCOVER_WINDOWS_SCRIPT, &[]).await?;
        parse_native_windows(&output).await
    }

    async fn focus(&self, window: &MacOsNativeWindow) -> Result<(), PlatformError> {
        run_window_script(FOCUS_WINDOW_SCRIPT, window, &[]).await
    }

    async fn send_text(&self, window: &MacOsNativeWindow, text: &str) -> Result<(), PlatformError> {
        if text.is_empty() || text.len() > 16 * 1024 || text.contains('\0') {
            return Err(invalid_input("invalid window text input"));
        }
        run_window_script_with_input(SEND_TEXT_SCRIPT, window, text.as_bytes()).await
    }

    async fn send_key(
        &self,
        window: &MacOsNativeWindow,
        key: &KeyInput,
    ) -> Result<(), PlatformError> {
        match key {
            KeyInput::Control(character)
                if character.is_ascii_alphabetic() && character.is_ascii_lowercase() =>
            {
                run_window_script(SEND_CONTROL_KEY_SCRIPT, window, &[character.to_string()]).await
            }
            _ => {
                let key_code = macos_key_code(key)?;
                run_window_script(SEND_KEY_CODE_SCRIPT, window, &[key_code.to_string()]).await
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct MacOsWindowPlatform<R = SystemMacOsWindowRunner> {
    runner: R,
}

impl Default for MacOsWindowPlatform<SystemMacOsWindowRunner> {
    fn default() -> Self {
        Self {
            runner: SystemMacOsWindowRunner,
        }
    }
}

impl<R> MacOsWindowPlatform<R>
where
    R: MacOsWindowRunner,
{
    #[must_use]
    pub const fn new(runner: R) -> Self {
        Self { runner }
    }

    async fn trusted(&self) -> Result<(), PlatformError> {
        match self.runner.accessibility_status().await {
            MacOsAccessibilityStatus::Trusted => Ok(()),
            MacOsAccessibilityStatus::Denied => Err(PlatformError::new(
                PlatformErrorCode::PermissionDenied,
                "macOS Accessibility permission is required",
                false,
            )),
            MacOsAccessibilityStatus::Unavailable => Err(PlatformError::unavailable(
                "macOS window automation is unavailable",
            )),
        }
    }

    async fn discover(&self) -> Result<Vec<(WindowDescriptor, MacOsNativeWindow)>, PlatformError> {
        self.trusted().await?;
        let native = self.runner.windows().await?;
        if native.len() > MAX_DISCOVERED_WINDOWS {
            return Err(PlatformError::new(
                PlatformErrorCode::Conflict,
                "too many windows were discovered",
                false,
            ));
        }
        let mut identities = HashSet::new();
        let mut windows = Vec::with_capacity(native.len());
        for candidate in native {
            validate_native_window(&candidate)?;
            if !identities.insert((candidate.owner, candidate.native_window_id)) {
                return Err(PlatformError::new(
                    PlatformErrorCode::Conflict,
                    "window identity is ambiguous",
                    false,
                ));
            }
            windows.push((descriptor(&candidate), candidate));
        }
        windows.sort_by_key(|(window, _)| window.window_id.to_string());
        Ok(windows)
    }

    async fn verified_native(
        &self,
        expected: &WindowDescriptor,
    ) -> Result<MacOsNativeWindow, PlatformError> {
        let matching: Vec<_> = self
            .discover()
            .await?
            .into_iter()
            .filter(|(descriptor, _)| descriptor == expected)
            .collect();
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
impl<R> WindowPlatform for MacOsWindowPlatform<R>
where
    R: MacOsWindowRunner,
{
    async fn terminal_pane(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
    ) -> Result<String, PlatformError> {
        require_input_control(window)?;
        let native = self.verified_native(window).await?;
        self.runner.terminal_pane(&native, process).await
    }
    async fn send_terminal_text(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
        text: &str,
    ) -> Result<(), PlatformError> {
        if text.trim().is_empty() || text.len() > 8192 || text.contains('\0') {
            return Err(invalid_input("invalid terminal text"));
        }
        require_input_control(window)?;
        let native = self.verified_native(window).await?;
        self.runner
            .terminal_input(&native, process, pane, Some(text))
            .await
    }
    async fn send_terminal_escape(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
    ) -> Result<(), PlatformError> {
        require_input_control(window)?;
        let native = self.verified_native(window).await?;
        self.runner.terminal_escape(&native, process, pane).await
    }
    async fn send_terminal_enter(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
    ) -> Result<(), PlatformError> {
        require_input_control(window)?;
        let native = self.verified_native(window).await?;
        self.runner
            .terminal_input(&native, process, pane, None)
            .await
    }
    async fn capabilities(&self) -> WindowCapabilities {
        match self.runner.accessibility_status().await {
            MacOsAccessibilityStatus::Trusted => {
                let mut capabilities = WindowCapabilities::all_available();
                capabilities.text_input = capabilities
                    .text_input
                    .with_limit("terminal_windows_only", 1);
                capabilities.key_input = capabilities
                    .key_input
                    .with_limit("terminal_windows_only", 1);
                capabilities
            }
            MacOsAccessibilityStatus::Denied => WindowCapabilities::all_unavailable(
                CapabilityReason::MissingPermission,
                "enable Accessibility access for Vibe Keeper",
            ),
            MacOsAccessibilityStatus::Unavailable => WindowCapabilities::all_unavailable(
                CapabilityReason::MissingDependency,
                "macOS System Events automation is unavailable",
            ),
        }
    }

    async fn windows(&self) -> Result<Vec<WindowDescriptor>, PlatformError> {
        Ok(self
            .discover()
            .await?
            .into_iter()
            .map(|(descriptor, _)| descriptor)
            .collect())
    }

    async fn focus(&self, window: &WindowDescriptor) -> Result<(), PlatformError> {
        require_focus_control(window)?;
        let native = self.verified_native(window).await?;
        self.runner.focus(&native).await
    }

    async fn send_text(&self, window: &WindowDescriptor, text: &str) -> Result<(), PlatformError> {
        if text.is_empty() || text.len() > 16 * 1024 || text.contains('\0') {
            return Err(invalid_input("invalid window text input"));
        }
        require_input_control(window)?;
        let native = self.verified_native(window).await?;
        self.runner.send_text(&native, text).await
    }

    async fn send_key(
        &self,
        window: &WindowDescriptor,
        key: &KeyInput,
    ) -> Result<(), PlatformError> {
        validate_key_input(key)?;
        require_input_control(window)?;
        let native = self.verified_native(window).await?;
        self.runner.send_key(&native, key).await
    }
}

fn descriptor(native: &MacOsNativeWindow) -> WindowDescriptor {
    let mut hasher = Sha256::new();
    hasher.update(b"vibe-keeper-window-v1\0");
    hasher.update(native.owner.process_id.to_be_bytes());
    hasher.update(native.owner.started_at.to_be_bytes());
    hasher.update(native.native_window_id.to_be_bytes());
    hasher.update(native.application_id.as_bytes());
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
        control_level: match native.application_kind {
            WindowApplicationKind::Terminal => WindowControlLevel::TextAndKeys,
            WindowApplicationKind::Ide => WindowControlLevel::FocusOnly,
        },
    }
}

fn validate_native_window(window: &MacOsNativeWindow) -> Result<(), PlatformError> {
    if window.owner.process_id == 0
        || window.owner.started_at == 0
        || window.native_window_id == 0
        || !supported_application(&window.application_id).is_some_and(|kind| {
            kind == window.application_kind
                && window.application_id.len() <= 128
                && window.application_id.is_ascii()
        })
    {
        return Err(PlatformError::new(
            PlatformErrorCode::InvalidInput,
            "invalid native window identity",
            false,
        ));
    }
    Ok(())
}

fn supported_application(application_id: &str) -> Option<WindowApplicationKind> {
    match application_id {
        "com.apple.Terminal" | "com.googlecode.iterm2" => Some(WindowApplicationKind::Terminal),
        "com.microsoft.VSCode"
        | "com.microsoft.VSCodeInsiders"
        | "com.jetbrains.intellij"
        | "com.jetbrains.intellij.ce"
        | "com.jetbrains.pycharm"
        | "com.jetbrains.pycharm.ce"
        | "com.jetbrains.WebStorm"
        | "com.jetbrains.CLion"
        | "com.jetbrains.Rider" => Some(WindowApplicationKind::Ide),
        _ => None,
    }
}

async fn parse_native_windows(output: &str) -> Result<Vec<MacOsNativeWindow>, PlatformError> {
    let mut starts = HashMap::new();
    let mut windows = Vec::new();
    for line in output.lines().filter(|line| !line.is_empty()) {
        if windows.len() == MAX_DISCOVERED_WINDOWS {
            return Err(PlatformError::new(
                PlatformErrorCode::Conflict,
                "too many windows were discovered",
                false,
            ));
        }
        let mut fields = line.split('\t');
        let (Some(pid), Some(application_id), Some(window_id), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(invalid_input("invalid macOS window discovery response"));
        };
        let process_id = pid
            .parse::<u32>()
            .map_err(|_| invalid_input("invalid macOS window process"))?;
        let native_window_id = window_id
            .parse::<u64>()
            .map_err(|_| invalid_input("invalid macOS window number"))?;
        let application_kind = supported_application(application_id)
            .ok_or_else(|| invalid_input("unsupported macOS window application"))?;
        let started_at = if let Some(started_at) = starts.get(&process_id) {
            *started_at
        } else {
            let started_at = process_start_token(process_id).await?;
            starts.insert(process_id, started_at);
            started_at
        };
        windows.push(MacOsNativeWindow {
            owner: ProcessIdentity {
                process_id,
                started_at,
            },
            native_window_id,
            application_id: application_id.to_owned(),
            application_kind,
        });
    }
    Ok(windows)
}

async fn process_start_token(process_id: u32) -> Result<u64, PlatformError> {
    Ok(crate::process_identity(process_id).await?.started_at)
}

async fn run_window_script(
    script: &str,
    window: &MacOsNativeWindow,
    extra: &[String],
) -> Result<(), PlatformError> {
    let mut arguments = vec![
        window.owner.process_id.to_string(),
        window.native_window_id.to_string(),
    ];
    arguments.extend_from_slice(extra);
    run_osascript(script, &arguments).await.map(|_| ())
}

async fn run_window_script_with_input(
    script: &str,
    window: &MacOsNativeWindow,
    input: &[u8],
) -> Result<(), PlatformError> {
    let arguments = [
        window.owner.process_id.to_string(),
        window.native_window_id.to_string(),
    ];
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .arg("--")
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| PlatformError::unavailable("macOS window automation is unavailable"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| PlatformError::unavailable("macOS window automation is unavailable"))?;
    stdin
        .write_all(input)
        .await
        .map_err(|_| io_error("send private window input"))?;
    drop(stdin);
    let output = child
        .wait_with_output()
        .await
        .map_err(|_| io_error("wait for window automation"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(PlatformError::new(
            PlatformErrorCode::IdentityMismatch,
            "window changed during automation",
            false,
        ))
    }
}

async fn run_osascript(script: &str, arguments: &[String]) -> Result<String, PlatformError> {
    let output = Command::new("/usr/bin/osascript")
        .kill_on_drop(true)
        .arg("-e")
        .arg(script)
        .arg("--")
        .args(arguments)
        .output()
        .await
        .map_err(|_| PlatformError::unavailable("macOS window automation is unavailable"))?;
    if !output.status.success() {
        return Err(PlatformError::new(
            PlatformErrorCode::IdentityMismatch,
            "window changed during automation",
            false,
        ));
    }
    if output.stdout.len() > 1024 * 1024 {
        return Err(PlatformError::new(
            PlatformErrorCode::Conflict,
            "window automation response is too large",
            false,
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| invalid_input("window automation returned invalid text"))
}

fn validate_key_input(key: &KeyInput) -> Result<(), PlatformError> {
    match key {
        KeyInput::Control(character)
            if character.is_ascii_alphabetic() && character.is_ascii_lowercase() =>
        {
            Ok(())
        }
        KeyInput::Control(_) => Err(invalid_input("unsupported control key")),
        _ => macos_key_code(key).map(|_| ()),
    }
}

fn require_input_control(window: &WindowDescriptor) -> Result<(), PlatformError> {
    if window.control_level == WindowControlLevel::TextAndKeys {
        Ok(())
    } else {
        Err(PlatformError::new(
            PlatformErrorCode::Unavailable,
            "window input target cannot be uniquely confirmed",
            false,
        ))
    }
}

fn require_focus_control(window: &WindowDescriptor) -> Result<(), PlatformError> {
    if window.control_level == WindowControlLevel::ObserveOnly {
        Err(PlatformError::new(
            PlatformErrorCode::Unavailable,
            "window is available for observation only",
            false,
        ))
    } else {
        Ok(())
    }
}

fn macos_key_code(key: &KeyInput) -> Result<u16, PlatformError> {
    match key {
        KeyInput::Enter => Ok(36),
        KeyInput::Escape => Ok(53),
        KeyInput::Named(name) if name == "tab" => Ok(48),
        KeyInput::Named(name) if name == "backspace" => Ok(51),
        KeyInput::Named(name) if name == "left" => Ok(123),
        KeyInput::Named(name) if name == "right" => Ok(124),
        KeyInput::Named(name) if name == "down" => Ok(125),
        KeyInput::Named(name) if name == "up" => Ok(126),
        _ => Err(invalid_input("unsupported named key")),
    }
}

#[derive(Debug, Clone)]
pub struct MacOsLocalTransport {
    root: Arc<PathBuf>,
    owner_uid: u32,
    max_frame_size: usize,
}

impl MacOsLocalTransport {
    /// Creates or validates a private socket directory owned by the current user.
    ///
    /// # Errors
    ///
    /// Returns a safe platform error if the directory is a symlink, has the wrong owner or mode,
    /// or cannot be created and inspected.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, PlatformError> {
        Self::with_max_frame_size(root, DEFAULT_MAX_FRAME_SIZE)
    }

    /// Creates a transport with an explicit frame limit.
    ///
    /// # Errors
    ///
    /// Returns a safe platform error if the limit or private directory is invalid.
    pub fn with_max_frame_size(
        root: impl Into<PathBuf>,
        max_frame_size: usize,
    ) -> Result<Self, PlatformError> {
        if max_frame_size == 0 || max_frame_size > u32::MAX as usize {
            return Err(invalid_input("invalid local IPC frame limit"));
        }
        let root = root.into();
        let owner_uid = Uid::effective().as_raw();
        prepare_private_directory(&root, owner_uid)?;
        Ok(Self {
            root: Arc::new(root.canonicalize().map_err(|_| io_error("IPC root"))?),
            owner_uid,
            max_frame_size,
        })
    }

    fn endpoint_path(&self, endpoint: &LocalEndpoint) -> Result<PathBuf, PlatformError> {
        let path = PathBuf::from(endpoint.as_str());
        let file_name = path
            .file_name()
            .ok_or_else(|| invalid_input("local endpoint has no file name"))?;
        let parent = path
            .parent()
            .ok_or_else(|| invalid_input("local endpoint has no parent"))?
            .canonicalize()
            .map_err(|_| invalid_input("local endpoint parent is invalid"))?;
        if parent != *self.root {
            return Err(invalid_input("local endpoint is outside the private root"));
        }
        Ok(self.root.join(file_name))
    }
}

#[async_trait]
impl LocalTransport for MacOsLocalTransport {
    async fn bind(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn LocalListener>, PlatformError> {
        let path = self.endpoint_path(endpoint)?;
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                let identity = verify_socket(&path, self.owner_uid)?;
                if socket_has_open_listener(&path).await? {
                    return Err(PlatformError::new(
                        PlatformErrorCode::Conflict,
                        "local endpoint already exists",
                        false,
                    ));
                }
                // A crashed or force-killed Service can leave its pathname behind. Recheck the
                // inode immediately before unlinking so a replacement listener is not removed.
                let current = verify_socket(&path, self.owner_uid)?;
                if current != identity {
                    return Err(PlatformError::new(
                        PlatformErrorCode::Conflict,
                        "local endpoint changed during stale cleanup",
                        false,
                    ));
                }
                fs::remove_file(&path).map_err(|_| io_error("remove stale endpoint"))?;
            }
            Ok(_) => {
                return Err(PlatformError::new(
                    PlatformErrorCode::Conflict,
                    "local endpoint already exists",
                    false,
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(io_error("inspect local endpoint")),
        }
        let listener = UnixListener::bind(&path).map_err(|_| io_error("bind local endpoint"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .map_err(|_| io_error("set local endpoint permissions"))?;
        let identity = verify_socket(&path, self.owner_uid)?;
        Ok(Box::new(MacOsListener {
            listener,
            endpoint: endpoint.clone(),
            path,
            identity,
            owner_uid: self.owner_uid,
            max_frame_size: self.max_frame_size,
        }))
    }

    async fn connect(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn LocalConnection>, PlatformError> {
        let path = self.endpoint_path(endpoint)?;
        verify_socket(&path, self.owner_uid)?;
        let stream = UnixStream::connect(path)
            .await
            .map_err(|_| io_error("connect local endpoint"))?;
        verify_peer(&stream, self.owner_uid)?;
        Ok(Box::new(MacOsConnection::new(stream, self.max_frame_size)))
    }
}

#[derive(Debug)]
struct MacOsListener {
    listener: UnixListener,
    endpoint: LocalEndpoint,
    path: PathBuf,
    identity: FileIdentity,
    owner_uid: u32,
    max_frame_size: usize,
}

#[async_trait]
impl LocalListener for MacOsListener {
    fn endpoint(&self) -> &LocalEndpoint {
        &self.endpoint
    }

    async fn accept(&self) -> Result<Box<dyn LocalConnection>, PlatformError> {
        let (stream, _) = self
            .listener
            .accept()
            .await
            .map_err(|_| io_error("accept local connection"))?;
        verify_peer(&stream, self.owner_uid)?;
        Ok(Box::new(MacOsConnection::new(stream, self.max_frame_size)))
    }
}

impl Drop for MacOsListener {
    fn drop(&mut self) {
        let Ok(metadata) = fs::symlink_metadata(&self.path) else {
            return;
        };
        if metadata.file_type().is_socket()
            && FileIdentity::from_metadata(&metadata) == self.identity
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Debug)]
struct MacOsConnection {
    stream: Mutex<UnixStream>,
    max_frame_size: usize,
}

impl MacOsConnection {
    const fn new(stream: UnixStream, max_frame_size: usize) -> Self {
        Self {
            stream: Mutex::const_new(stream),
            max_frame_size,
        }
    }
}

#[async_trait]
impl LocalConnection for MacOsConnection {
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
        stream
            .write_all(message)
            .await
            .map_err(|_| io_error("send local IPC frame"))?;
        stream
            .flush()
            .await
            .map_err(|_| io_error("flush local IPC frame"))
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

fn prepare_private_directory(path: &Path, owner_uid: u32) -> Result<(), PlatformError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(PlatformError::new(
                    PlatformErrorCode::PermissionDenied,
                    "private IPC root is not a real directory",
                    false,
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path).map_err(|_| io_error("create IPC root"))?;
            fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_DIRECTORY_MODE))
                .map_err(|_| io_error("set IPC root permissions"))?;
        }
        Err(_) => return Err(io_error("inspect IPC root")),
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| io_error("inspect IPC root"))?;
    if metadata.uid() != owner_uid || metadata.mode() & 0o777 != PRIVATE_DIRECTORY_MODE {
        return Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "private IPC root owner or permissions are invalid",
            false,
        ));
    }
    Ok(())
}

fn verify_socket(path: &Path, owner_uid: u32) -> Result<FileIdentity, PlatformError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| io_error("inspect local endpoint"))?;
    if metadata.file_type().is_symlink()
        || !metadata.file_type().is_socket()
        || metadata.uid() != owner_uid
        || metadata.mode() & 0o777 != PRIVATE_FILE_MODE
    {
        return Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "local endpoint identity or permissions are invalid",
            false,
        ));
    }
    Ok(FileIdentity::from_metadata(&metadata))
}

async fn socket_has_open_listener(path: &Path) -> Result<bool, PlatformError> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid_input("local endpoint has no parent"))?;
    let output = Command::new("/usr/sbin/lsof")
        .args(["-n", "-P", "-Fn", "+d"])
        .arg(parent)
        .output()
        .await
        .map_err(|_| io_error("inspect local endpoint listener"))?;
    if !output.status.success() && output.status.code() != Some(1) {
        return Err(io_error("inspect local endpoint listener"));
    }
    let expected = path.to_string_lossy();
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix('n'))
        .any(|name| name == expected))
}

fn verify_peer(stream: &UnixStream, owner_uid: u32) -> Result<(), PlatformError> {
    let peer_uid = stream
        .peer_cred()
        .map_err(|_| io_error("inspect local peer"))?
        .uid();
    verify_peer_uid(owner_uid, peer_uid)
}

fn verify_peer_uid(expected: u32, actual: u32) -> Result<(), PlatformError> {
    if expected == actual {
        Ok(())
    } else {
        Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "local peer belongs to a different user",
            false,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

impl FileIdentity {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchctlOutput {
    pub success: bool,
    pub stdout: String,
}

#[async_trait]
pub trait LaunchctlRunner: Send + Sync {
    async fn run(&self, arguments: &[String]) -> Result<LaunchctlOutput, PlatformError>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemLaunchctlRunner;

#[async_trait]
impl LaunchctlRunner for SystemLaunchctlRunner {
    async fn run(&self, arguments: &[String]) -> Result<LaunchctlOutput, PlatformError> {
        let output = Command::new("/bin/launchctl")
            .args(arguments)
            .output()
            .await
            .map_err(|_| io_error("run launchctl"))?;
        Ok(LaunchctlOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct MacOsServiceManager<R = SystemLaunchctlRunner> {
    launch_agents_directory: PathBuf,
    owner_uid: u32,
    runner: R,
}

impl MacOsServiceManager<SystemLaunchctlRunner> {
    /// Creates a manager for the current user's standard `LaunchAgents` directory.
    ///
    /// # Errors
    ///
    /// Returns a platform error when the home directory is unavailable.
    pub fn for_current_user() -> Result<Self, PlatformError> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| invalid_input("current user home is unavailable"))?;
        Ok(Self::new(
            home.join("Library/LaunchAgents"),
            SystemLaunchctlRunner,
        ))
    }
}

impl<R> MacOsServiceManager<R>
where
    R: LaunchctlRunner,
{
    #[must_use]
    pub fn new(launch_agents_directory: PathBuf, runner: R) -> Self {
        Self {
            launch_agents_directory,
            owner_uid: Uid::effective().as_raw(),
            runner,
        }
    }

    /// Stops and starts an installed user service.
    ///
    /// # Errors
    ///
    /// Returns a safe platform error when either launchctl action fails.
    pub async fn restart(&self, name: &str) -> Result<(), PlatformError> {
        self.stop(name).await?;
        self.start(name).await
    }

    fn service_path(&self, name: &str) -> Result<PathBuf, PlatformError> {
        validate_service_name(name)?;
        Ok(self.launch_agents_directory.join(format!("{name}.plist")))
    }

    fn domain(&self) -> String {
        format!("gui/{}", self.owner_uid)
    }

    fn target(&self, name: &str) -> Result<String, PlatformError> {
        validate_service_name(name)?;
        Ok(format!("{}/{name}", self.domain()))
    }

    async fn run_checked(&self, arguments: Vec<String>) -> Result<(), PlatformError> {
        let output = self.runner.run(&arguments).await?;
        if output.success {
            Ok(())
        } else {
            Err(PlatformError::new(
                PlatformErrorCode::Io,
                "launchctl action failed",
                true,
            ))
        }
    }
}

#[async_trait]
impl<R> ServiceManager for MacOsServiceManager<R>
where
    R: LaunchctlRunner,
{
    async fn install(&self, definition: &ServiceDefinition) -> Result<(), PlatformError> {
        validate_definition(definition)?;
        prepare_launch_agents_directory(&self.launch_agents_directory, self.owner_uid)?;
        let path = self.service_path(&definition.name)?;
        write_plist_atomically(&path, &render_plist(definition))?;
        self.run_checked(vec![
            "bootstrap".to_owned(),
            self.domain(),
            path.to_string_lossy().into_owned(),
        ])
        .await
    }

    async fn uninstall(&self, name: &str) -> Result<(), PlatformError> {
        let path = self.service_path(name)?;
        self.run_checked(vec![
            "bootout".to_owned(),
            self.domain(),
            path.to_string_lossy().into_owned(),
        ])
        .await?;
        remove_regular_owned_file(&path, self.owner_uid)
    }

    async fn start(&self, name: &str) -> Result<(), PlatformError> {
        self.run_checked(vec![
            "kickstart".to_owned(),
            "-k".to_owned(),
            self.target(name)?,
        ])
        .await
    }

    async fn stop(&self, name: &str) -> Result<(), PlatformError> {
        self.run_checked(vec![
            "kill".to_owned(),
            "SIGTERM".to_owned(),
            self.target(name)?,
        ])
        .await
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, PlatformError> {
        let output = self
            .runner
            .run(&["print".to_owned(), self.target(name)?])
            .await?;
        if output.success {
            Ok(ServiceStatus::Running)
        } else if self.service_path(name)?.exists() {
            Ok(ServiceStatus::Stopped)
        } else {
            Ok(ServiceStatus::NotInstalled)
        }
    }
}

fn prepare_launch_agents_directory(path: &Path, owner_uid: u32) -> Result<(), PlatformError> {
    fs::create_dir_all(path).map_err(|_| io_error("create LaunchAgents directory"))?;
    let metadata = fs::symlink_metadata(path).map_err(|_| io_error("inspect LaunchAgents"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() || metadata.uid() != owner_uid {
        return Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "LaunchAgents directory identity is invalid",
            false,
        ));
    }
    Ok(())
}

fn validate_definition(definition: &ServiceDefinition) -> Result<(), PlatformError> {
    validate_service_name(&definition.name)?;
    if !definition.executable.is_absolute() {
        return Err(invalid_input("service executable must be absolute"));
    }
    Ok(())
}

fn validate_service_name(name: &str) -> Result<(), PlatformError> {
    let valid = !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'_')
        });
    if valid {
        Ok(())
    } else {
        Err(invalid_input("invalid service name"))
    }
}

fn render_plist(definition: &ServiceDefinition) -> String {
    let mut arguments = String::new();
    let executable = definition.executable.to_string_lossy();
    for argument in
        std::iter::once(executable.as_ref()).chain(definition.arguments.iter().map(String::as_str))
    {
        arguments.push_str("    <string>");
        arguments.push_str(&escape_xml(argument));
        arguments.push_str("</string>\n");
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>{}</string>\n  \
         <key>ProgramArguments</key>\n  <array>\n{}  </array>\n  <key>RunAtLoad</key>\n  \
         <true/>\n  <key>KeepAlive</key>\n  <false/>\n</dict>\n</plist>\n",
        escape_xml(&definition.name),
        arguments
    )
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn write_plist_atomically(path: &Path, contents: &str) -> Result<(), PlatformError> {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && (metadata.file_type().is_symlink() || !metadata.is_file())
    {
        return Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "service definition target is not a regular file",
            false,
        ));
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid_input("invalid service definition path"))?;
    let temporary = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let mut file = open_private_file(&temporary)?;
    let result = (|| {
        file.write_all(contents.as_bytes())
            .map_err(|_| io_error("write service definition"))?;
        file.sync_all()
            .map_err(|_| io_error("sync service definition"))?;
        fs::rename(&temporary, path).map_err(|_| io_error("publish service definition"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn open_private_file(path: &Path) -> Result<File, PlatformError> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(PRIVATE_FILE_MODE)
        .open(path)
        .map_err(|_| io_error("create private service definition"))
}

fn remove_regular_owned_file(path: &Path, owner_uid: u32) -> Result<(), PlatformError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| io_error("inspect service definition"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.uid() != owner_uid {
        return Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "service definition identity is invalid",
            false,
        ));
    }
    fs::remove_file(path).map_err(|_| io_error("remove service definition"))
}

fn invalid_input(message: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::InvalidInput, message, false)
}

fn io_error(operation: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::Io, format!("{operation} failed"), true)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixListener as StdUnixListener,
        },
        sync::{Mutex as StdMutex, MutexGuard},
    };

    use tempfile::tempdir;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum WindowRunnerCall {
        Focus(MacOsNativeWindow),
        Text(MacOsNativeWindow, String),
        Key(MacOsNativeWindow, KeyInput),
    }

    #[derive(Debug, Clone)]
    struct RecordingWindowRunner {
        state: Arc<StdMutex<WindowRunnerState>>,
    }

    #[derive(Debug)]
    struct WindowRunnerState {
        status: MacOsAccessibilityStatus,
        windows: Vec<MacOsNativeWindow>,
        calls: Vec<WindowRunnerCall>,
    }

    impl RecordingWindowRunner {
        fn new(status: MacOsAccessibilityStatus, windows: Vec<MacOsNativeWindow>) -> Self {
            Self {
                state: Arc::new(StdMutex::new(WindowRunnerState {
                    status,
                    windows,
                    calls: Vec::new(),
                })),
            }
        }

        fn lock(&self) -> MutexGuard<'_, WindowRunnerState> {
            self.state.lock().expect("window runner mutex")
        }

        fn set_windows(&self, windows: Vec<MacOsNativeWindow>) {
            self.lock().windows = windows;
        }

        fn calls(&self) -> Vec<WindowRunnerCall> {
            self.lock().calls.clone()
        }
    }

    #[async_trait]
    impl MacOsWindowRunner for RecordingWindowRunner {
        async fn accessibility_status(&self) -> MacOsAccessibilityStatus {
            self.lock().status
        }

        async fn windows(&self) -> Result<Vec<MacOsNativeWindow>, PlatformError> {
            Ok(self.lock().windows.clone())
        }

        async fn focus(&self, window: &MacOsNativeWindow) -> Result<(), PlatformError> {
            self.lock()
                .calls
                .push(WindowRunnerCall::Focus(window.clone()));
            Ok(())
        }

        async fn send_text(
            &self,
            window: &MacOsNativeWindow,
            text: &str,
        ) -> Result<(), PlatformError> {
            self.lock()
                .calls
                .push(WindowRunnerCall::Text(window.clone(), text.to_owned()));
            Ok(())
        }

        async fn send_key(
            &self,
            window: &MacOsNativeWindow,
            key: &KeyInput,
        ) -> Result<(), PlatformError> {
            self.lock()
                .calls
                .push(WindowRunnerCall::Key(window.clone(), key.clone()));
            Ok(())
        }
    }

    fn native_window(started_at: u64) -> MacOsNativeWindow {
        MacOsNativeWindow {
            owner: ProcessIdentity {
                process_id: 404,
                started_at,
            },
            native_window_id: 91,
            application_id: "com.apple.Terminal".to_owned(),
            application_kind: WindowApplicationKind::Terminal,
        }
    }

    #[tokio::test]
    async fn macos_windows_are_stable_and_every_action_revalidates_identity() {
        let native = native_window(1_000);
        let runner =
            RecordingWindowRunner::new(MacOsAccessibilityStatus::Trusted, vec![native.clone()]);
        let observer = runner.clone();
        let platform = MacOsWindowPlatform::new(runner);
        let capabilities = platform.capabilities().await;
        assert!(capabilities.discovery.available);
        assert!(capabilities.focus.available);

        let first = platform.windows().await.expect("first discovery");
        let second = platform.windows().await.expect("second discovery");
        assert_eq!(first, second);
        let window = first.first().expect("window");
        platform.focus(window).await.expect("focus");
        platform.send_text(window, "continue").await.expect("text");
        platform
            .send_key(window, &KeyInput::Enter)
            .await
            .expect("enter");
        assert_eq!(
            observer.calls(),
            vec![
                WindowRunnerCall::Focus(native.clone()),
                WindowRunnerCall::Text(native.clone(), "continue".to_owned()),
                WindowRunnerCall::Key(native, KeyInput::Enter),
            ]
        );
    }

    #[tokio::test]
    async fn pid_or_window_number_reuse_is_rejected_before_action() {
        let original = native_window(1_000);
        let runner =
            RecordingWindowRunner::new(MacOsAccessibilityStatus::Trusted, vec![original.clone()]);
        let observer = runner.clone();
        let platform = MacOsWindowPlatform::new(runner);
        let descriptor = platform.windows().await.expect("discovery").remove(0);

        let mut reused = original;
        reused.owner.started_at = 1_001;
        observer.set_windows(vec![reused]);
        assert_eq!(
            platform
                .focus(&descriptor)
                .await
                .expect_err("identity reuse")
                .code,
            PlatformErrorCode::IdentityMismatch
        );
        assert!(observer.calls().is_empty());
    }

    #[tokio::test]
    async fn permission_denial_and_ambiguous_identity_degrade_safely() {
        let denied = RecordingWindowRunner::new(MacOsAccessibilityStatus::Denied, Vec::new());
        let denied_platform = MacOsWindowPlatform::new(denied);
        let capabilities = denied_platform.capabilities().await;
        assert!(!capabilities.discovery.available);
        assert_eq!(
            capabilities.discovery.reason,
            Some(CapabilityReason::MissingPermission)
        );
        assert_eq!(
            denied_platform
                .windows()
                .await
                .expect_err("permission denied")
                .code,
            PlatformErrorCode::PermissionDenied
        );

        let native = native_window(1_000);
        let ambiguous = RecordingWindowRunner::new(
            MacOsAccessibilityStatus::Trusted,
            vec![native.clone(), native],
        );
        let ambiguous_platform = MacOsWindowPlatform::new(ambiguous);
        assert_eq!(
            ambiguous_platform
                .windows()
                .await
                .expect_err("ambiguous identity")
                .code,
            PlatformErrorCode::Conflict
        );

        let ide = MacOsNativeWindow {
            owner: ProcessIdentity {
                process_id: 405,
                started_at: 1_000,
            },
            native_window_id: 92,
            application_id: "com.microsoft.VSCode".to_owned(),
            application_kind: WindowApplicationKind::Ide,
        };
        let ide_runner = RecordingWindowRunner::new(MacOsAccessibilityStatus::Trusted, vec![ide]);
        let ide_observer = ide_runner.clone();
        let ide_platform = MacOsWindowPlatform::new(ide_runner);
        let ide_window = ide_platform
            .windows()
            .await
            .expect("IDE discovery")
            .remove(0);
        assert_eq!(ide_window.control_level, WindowControlLevel::FocusOnly);
        assert_eq!(
            ide_platform
                .send_text(&ide_window, "unsafe target")
                .await
                .expect_err("IDE text must degrade")
                .code,
            PlatformErrorCode::Unavailable
        );
        assert!(ide_observer.calls().is_empty());
    }

    #[tokio::test]
    async fn private_socket_has_strict_permissions_and_framed_round_trip() {
        let directory = tempdir().expect("temporary directory");
        let root = directory.path().join("ipc");
        let transport = MacOsLocalTransport::new(&root).expect("transport");
        let endpoint =
            LocalEndpoint::parse(root.join("service.sock").to_string_lossy()).expect("endpoint");
        let listener = transport.bind(&endpoint).await.expect("bind");

        let root_mode = fs::metadata(&root)
            .expect("root metadata")
            .permissions()
            .mode()
            & 0o777;
        let socket_mode = fs::metadata(endpoint.as_str())
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(root_mode, PRIVATE_DIRECTORY_MODE);
        assert_eq!(socket_mode, PRIVATE_FILE_MODE);

        let client = transport.connect(&endpoint).await.expect("connect");
        let server = listener.accept().await.expect("accept");
        client.send(b"request").await.expect("send request");
        assert_eq!(server.receive().await.expect("receive request"), b"request");
        server.send(b"response").await.expect("send response");
        assert_eq!(
            client.receive().await.expect("receive response"),
            b"response"
        );
        drop(listener);
        assert!(!Path::new(endpoint.as_str()).exists());
    }

    #[tokio::test]
    async fn stale_socket_is_replaced_but_active_socket_is_preserved() {
        let directory = tempdir().expect("temporary directory");
        let root = directory.path().join("ipc");
        let transport = MacOsLocalTransport::new(&root).expect("transport");
        let endpoint =
            LocalEndpoint::parse(root.join("service.sock").to_string_lossy()).expect("endpoint");

        let stale = StdUnixListener::bind(endpoint.as_str()).expect("stale socket");
        drop(stale);
        fs::set_permissions(
            endpoint.as_str(),
            fs::Permissions::from_mode(PRIVATE_FILE_MODE),
        )
        .expect("stale socket permissions");
        let recovered = transport
            .bind(&endpoint)
            .await
            .expect("recover stale socket");
        assert!(Path::new(endpoint.as_str()).exists());
        drop(recovered);

        let active = transport.bind(&endpoint).await.expect("active socket");
        let Err(error) = transport.bind(&endpoint).await else {
            panic!("active socket must not be replaced");
        };
        assert_eq!(error.code, PlatformErrorCode::Conflict);
        drop(active);
        assert!(!Path::new(endpoint.as_str()).exists());
    }

    #[tokio::test]
    async fn host_secret_files_are_private_and_reject_symlink_replacement() {
        let directory = tempdir().expect("temporary directory");
        let root = directory.path().join("host-secrets");
        let store = MacOsPrivateFileCredentialStore::new(&root).expect("credential store");
        let key = CredentialKey::parse("terminal-host.test-generation").expect("credential key");
        let secret = SecretBytes::new(b"host-authentication".to_vec()).expect("secret");
        store.store(&key, &secret).await.expect("store secret");

        let path = root.join("terminal-host.test-generation.secret");
        let metadata = fs::symlink_metadata(&path).expect("secret metadata");
        assert_eq!(metadata.uid(), Uid::effective().as_raw());
        assert_eq!(metadata.mode() & 0o777, PRIVATE_FILE_MODE);
        assert_eq!(
            store.load(&key).await.expect("load secret").expose_secret(),
            b"host-authentication"
        );

        fs::remove_file(&path).expect("remove test secret");
        std::os::unix::fs::symlink("/dev/null", &path).expect("replace with symlink");
        let error = store
            .load(&key)
            .await
            .expect_err("symlink must be rejected");
        assert_eq!(error.code, PlatformErrorCode::PermissionDenied);
    }

    #[tokio::test]
    async fn endpoint_symlinks_and_foreign_peers_are_rejected() {
        let directory = tempdir().expect("temporary directory");
        let root = directory.path().join("ipc");
        let transport = MacOsLocalTransport::new(&root).expect("transport");
        let target = directory.path().join("target");
        fs::write(&target, b"evidence").expect("target");
        let socket = root.join("service.sock");
        symlink(&target, &socket).expect("symlink fixture");
        let endpoint = LocalEndpoint::parse(socket.to_string_lossy()).expect("endpoint");
        assert_eq!(
            transport
                .bind(&endpoint)
                .await
                .err()
                .expect("reject symlink")
                .code,
            PlatformErrorCode::Conflict
        );
        assert_eq!(fs::read(&target).expect("target unchanged"), b"evidence");
        assert_eq!(
            verify_peer_uid(501, 502).expect_err("foreign peer").code,
            PlatformErrorCode::PermissionDenied
        );
    }

    #[derive(Debug, Clone, Default)]
    struct RecordingRunner {
        state: Arc<StdMutex<RunnerState>>,
    }

    #[derive(Debug, Default)]
    struct RunnerState {
        calls: Vec<Vec<String>>,
        outcomes: VecDeque<LaunchctlOutput>,
    }

    impl RecordingRunner {
        fn lock(&self) -> MutexGuard<'_, RunnerState> {
            self.state.lock().expect("runner mutex")
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.lock().calls.clone()
        }
    }

    #[async_trait]
    impl LaunchctlRunner for RecordingRunner {
        async fn run(&self, arguments: &[String]) -> Result<LaunchctlOutput, PlatformError> {
            let mut state = self.lock();
            state.calls.push(arguments.to_vec());
            Ok(state.outcomes.pop_front().unwrap_or(LaunchctlOutput {
                success: true,
                stdout: String::new(),
            }))
        }
    }

    #[tokio::test]
    async fn launch_agent_install_restart_status_and_uninstall_are_deterministic() {
        let directory = tempdir().expect("temporary directory");
        let runner = RecordingRunner::default();
        let observer = runner.clone();
        let manager = MacOsServiceManager::new(directory.path().join("LaunchAgents"), runner);
        let definition = ServiceDefinition {
            name: "com.vibe-keeper.test".to_owned(),
            executable: PathBuf::from("/Applications/Vibe Keeper.app/Contents/MacOS/vibe-service"),
            arguments: vec!["--label=<safe>&".to_owned()],
        };

        manager.install(&definition).await.expect("install");
        let plist = manager.service_path(&definition.name).expect("path");
        let metadata = fs::metadata(&plist).expect("plist metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, PRIVATE_FILE_MODE);
        let contents = fs::read_to_string(&plist).expect("plist");
        assert!(contents.contains("--label=&lt;safe&gt;&amp;"));

        manager.start(&definition.name).await.expect("start");
        manager.restart(&definition.name).await.expect("restart");
        assert_eq!(
            manager.status(&definition.name).await.expect("status"),
            ServiceStatus::Running
        );
        manager
            .uninstall(&definition.name)
            .await
            .expect("uninstall");
        assert!(!plist.exists());

        let calls = observer.calls();
        assert_eq!(calls[0][0], "bootstrap");
        assert_eq!(calls[1][0], "kickstart");
        assert_eq!(calls[2][0], "kill");
        assert_eq!(calls[3][0], "kickstart");
        assert_eq!(calls[4][0], "print");
        assert_eq!(calls[5][0], "bootout");
    }
}
