mod crash_log;
pub use crash_log::{
    CRASH_LOG_FILENAME, CRASH_LOG_MAX_BYTES, install_panic_hook, log_stderr_event,
    set_crash_log_root, stderr_logging_enabled,
};
mod continuation_files;
#[cfg(target_os = "macos")]
mod macos_process_identity;
#[cfg(all(test, target_os = "macos"))]
mod process_identity_tests;
pub use continuation_files::{
    CONTINUATION_SOURCE_MAX_BYTES, ClaudeImportSource, continuation_record_fingerprint,
    continuation_snapshots, discard_continuation_snapshot, read_continuation_record,
    read_continuation_source, stage_branch_copy, stage_claude_import_source,
    stage_continuation_snapshot,
};
#[cfg(target_os = "macos")]
mod completion_dock;
#[cfg(target_os = "macos")]
pub use completion_dock::set_completion_dock_dot;
#[cfg(target_os = "macos")]
mod window_fit;
#[cfg(target_os = "macos")]
pub use window_fit::keep_maximized_windows_clear_of_dock;
mod terminal_clipboard;
pub use terminal_clipboard::{read_clipboard_text, write_clipboard_text};
mod terminal_links;
mod workspace_entries;
mod workspace_file_opener;
mod workspace_files;
mod workspace_format;
pub use terminal_links::{
    open_terminal_url, resolve_terminal_path, reveal_terminal_path, validated_terminal_url,
};
pub use workspace_entries::{
    copy_workspace_entry, create_workspace_entry, move_workspace_entry,
    move_workspace_entry_to_trash, rename_workspace_entry, validate_workspace_entry_name,
    write_file_atomic_creating, write_workspace_file_atomic,
};
pub use workspace_file_opener::{
    WorkspaceFileOpener, choose_workspace_file_opener, open_workspace_file_with,
};
pub use workspace_files::{
    open_workspace_file, reveal_workspace_file, workspace_file_openable, workspace_file_path,
};
pub use workspace_format::{FormatOutcome, format_workspace_text};
mod config_fingerprint;
mod system_locale;
pub use system_locale::system_locale;
mod notifications;
pub use notifications::{
    NotificationPermission, NotificationPermissionState, initialize_notifications,
    notification_permission,
};
mod webhook;
#[cfg(target_os = "macos")]
pub use notifications::submit_native_notification;
pub use notifications::{NotificationActivation, NotificationSubmission, submit_notification};
pub use webhook::send_webhook;
mod model_config_files;
pub use config_fingerprint::{native_config_content, native_config_fingerprint};
mod tailscale_https;
pub use model_config_files::{
    MaterializedClaudeSettings, MaterializedCodexCatalog, MaterializedModelHome, ModelConfigFiles,
    config_filename,
};
mod codex_routing_executable;
pub use codex_routing_executable::{
    CodexRoutingExecutable, NativeRoutingExecutable, model_routing_product_supported,
};
pub use tailscale_https::{
    SystemTailscaleHttps, TailscaleHttpNode, TailscaleHttps, TailscaleHttpsError,
    TailscaleHttpsNode, TailscaleServeLease, TailscaleServeProgress, run_tailscale_serve_worker,
    valid_tailscale_authorization_url,
};
mod session_launcher;
pub use session_launcher::{
    NativeDirectoryTerminal, NativeSessionLaunch, choose_project_directory, choose_save_path,
    launch_executable_available, prewarm_project_directory_picker,
};
mod bundled_hook;
pub use bundled_hook::{
    ClaudeHookCleanup, bundled_hook_name, prune_staged_claude_hooks, resolve_claude_config_home,
    stage_claude_hook,
};
mod claude_policy;
mod process_ancestry;
pub use process_ancestry::{process_descends_from_any, process_is_descendant};
mod terminal_tree;
pub use terminal_tree::{TerminalTreeGuard, TerminalTreeTermination};
mod external_process;
mod foreground_tool;
mod terminal_foreground;
pub use external_process::{InteractiveCodexProcess, interactive_codex_processes};
pub use foreground_tool::foreground_tools;
mod agy_hook;
mod agy_launcher;
pub use agy_hook::{
    agy_hook_command, agy_hooks_launch_path, agy_hooks_may_nest, agy_workspace_spellings,
    hook_parent_process_id,
};
pub use agy_launcher::{
    AGY_MODEL_CONFIG_ENV, write_agy_model_config_launcher, write_agy_shell_launcher,
};
mod pi_process;
pub use pi_process::{interactive_agy_processes, interactive_pi_processes};
pub use terminal_foreground::{terminal_foreground, verify_terminal_tool_candidate};
mod shell_env;
pub use shell_env::{
    ShellLoginEnvironment, ShellLoginEnvironmentCache, ShellLoginEnvironmentLookup,
    capture_login_shell_environment, is_npm_launch_environment, missing_locale_environment,
    terminal_type_environment,
};
mod shell_first;
pub use shell_first::{
    AGY_EXECUTABLE_ENV, AGY_LAUNCH_HOOKS_DIR_ENV, BOOTSTRAP_ENDPOINT_ENV, BOOTSTRAP_NONCE_ENV,
    BootstrapEvidenceError, BootstrapLaunchPlan, BootstrapLaunchSpec, BootstrapNonce,
    BootstrapReport, BootstrapStartupFiles, CLAUDE_LAUNCH_SETTINGS_ENV, PI_EXECUTABLE_ENV,
    PI_LAUNCH_EXTENSION_ENV, ShellKind, VerifiedBootstrap, bootstrap_interrupt_guard,
    build_bootstrap_launch_plan, child_directory, deferred_profile_environment,
    prepare_bootstrap_startup, validate_bootstrap_report, verify_bootstrap_report,
};
mod tool_install;
pub use tool_install::{standard_tool_directories, tool_install_command};
mod native_message;
pub use native_message::{
    NativeMessageConnection, native_message_endpoint, native_message_start_matches,
    read_native_message_file,
};
mod contracts;
pub use claude_policy::claude_rule_policy_clear;
#[cfg(target_os = "macos")]
pub mod legacy_tmux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod testing;
#[cfg(target_os = "windows")]
pub mod windows;

pub use contracts::{
    CredentialKey, CredentialStore, KeyInput, LocalConnection, LocalEndpoint, LocalListener,
    LocalTransport, PlatformError, PlatformErrorCode, PlatformKind, ProcessIdentity,
    ProcessPlatform, SecretBytes, ServiceDefinition, ServiceManager, ServiceStatus,
    TerminalHostIdentity, TerminalLaunchRequest, TerminalPlatform, WindowApplicationKind,
    WindowCapabilities, WindowControlLevel, WindowDescriptor, WindowPlatform,
};
#[cfg(target_os = "macos")]
pub use legacy_tmux::{
    LegacyTmuxBridge, LegacyTmuxExpectation, LegacyTmuxPane, LegacyTmuxRead,
    SystemTmuxCommandRunner, TmuxCommandRunner, process_identity,
};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Read},
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
#[cfg(target_os = "windows")]
pub use windows::process_identity;

#[must_use]
pub const fn current_platform() -> PlatformKind {
    #[cfg(target_os = "macos")]
    {
        PlatformKind::Macos
    }
    #[cfg(target_os = "windows")]
    {
        PlatformKind::Windows
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    compile_error!("Vibe Keeper currently supports only macOS and Windows");
}

/// Runs a short-lived native probe and reaps it when the deadline expires.
///
/// Stdout and stderr are drained concurrently so a noisy probe cannot deadlock on a full pipe.
///
/// # Errors
///
/// Returns the process I/O error, or `TimedOut` after terminating and reaping the child.
pub fn command_output_with_timeout(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("probe stdout unavailable"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("probe stderr unavailable"))?;
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "probe timed out"));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| io::Error::other("probe stdout reader failed"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| io::Error::other("probe stderr reader failed"))??;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Returns sorted local RFC1918 IPv4 addresses suitable for explicit LAN binding.
/// # Errors
/// Returns a safe error when interface discovery is unavailable.
pub fn local_network_addresses() -> Result<Vec<std::net::Ipv4Addr>, PlatformError> {
    let mut addresses = if_addrs::get_if_addrs()
        .map_err(|_| PlatformError::unavailable("network interfaces are unavailable"))?
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            std::net::IpAddr::V4(ip) if ip.is_private() => Some(ip),
            _ => None,
        })
        .collect::<Vec<_>>();
    addresses.sort_unstable();
    addresses.dedup();
    Ok(addresses)
}

mod remote_assistance;
pub use remote_assistance::{
    TailscaleStatus, open_accessibility_settings, open_browser_url, open_notification_settings,
    open_tailscale, tailscale_status,
};

/// Configures a non-interactive child process so Windows does not create a visible console.
///
/// This is a no-op on macOS. Callers remain responsible for configuring stdio and lifecycle.
pub fn configure_background_command(command: &mut std::process::Command) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = command;
}

/// Configures a long-lived background child to outlive a Windows console client without opening
/// its own console window.
///
/// This is a no-op on macOS. Callers remain responsible for redirecting standard handles.
pub fn configure_detached_background_command(command: &mut std::process::Command) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = command;
}

/// Detaches a Hook bridge from its original terminal process group on macOS.
/// Windows detachment is configured at spawn time.
/// # Errors
/// Returns an error if the child cannot create its own process session.
pub fn detach_hook_bridge_process() -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    nix::unistd::setsid().map_err(|_| PlatformError::unavailable("detach Hook bridge"))?;
    Ok(())
}

/// Configures a non-interactive Tokio child process without a visible Windows console.
///
/// This is a no-op on macOS. Callers remain responsible for configuring stdio and lifecycle.
pub fn configure_background_tokio_command(command: &mut tokio::process::Command) {
    #[cfg(target_os = "windows")]
    configure_background_command(command.as_std_mut());
    #[cfg(not(target_os = "windows"))]
    let _ = command;
}

/// Returns lock-file stems that are currently held by a live tool process.
///
/// The check is deliberately platform-owned: macOS uses the kernel's `lsof` view and Windows
/// probes exclusive access to each lock file. A file that merely remains on disk is not treated as
/// an active session.
///
/// # Errors
///
/// Returns a platform error when the lock directory cannot be inspected or the platform process
/// query is unavailable.
pub fn active_lock_names(directory: &Path) -> Result<HashSet<String>, PlatformError> {
    active_lock_names_many(&[directory])
        .pop()
        .unwrap_or_else(|| Ok(HashSet::new()))
}

/// Returns held lock-file stems for several private lock directories, in input order.
///
/// macOS inspects every directory with one bounded `lsof` scan instead of one system-wide process
/// scan per directory. A directory without any `*.lock` entry cannot hold a lock and is never
/// scanned. Each element fails independently, so one unreadable directory does not hide others.
#[must_use]
pub fn active_lock_names_many(
    directories: &[&Path],
) -> Vec<Result<HashSet<String>, PlatformError>> {
    #[cfg(target_os = "macos")]
    {
        active_lock_names_macos(directories)
    }
    #[cfg(target_os = "windows")]
    {
        directories
            .iter()
            .map(|directory| active_lock_names_windows(directory))
            .collect()
    }
}

/// Returns live process identities holding each lock file in a tool's private lock directory.
/// Ambiguous owners remain visible to callers so a destructive action can reject them.
/// # Errors
/// Returns an error when lock owners cannot be inspected or identified.
pub fn lock_owners(
    directory: &Path,
) -> Result<HashMap<String, Vec<ProcessIdentity>>, PlatformError> {
    lock_owners_many(&[directory])
        .pop()
        .unwrap_or_else(|| Ok(HashMap::new()))
}

/// Direct children of `root` that any visible process holds open, including as its working
/// directory or executable (ADR0518). Used only to keep storage cleanup away from live tools.
///
/// macOS runs one bounded read-only `lsof` over all processes. Windows asks Restart Manager
/// about each child's files (ADR0575); a child it cannot answer for counts as open.
///
/// # Errors
/// Returns unavailable when the scan cannot run or the root cannot be resolved.
pub fn open_paths_under(root: &Path) -> Result<HashSet<std::path::PathBuf>, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        let unavailable = || PlatformError::unavailable("open files cannot be inspected");
        let root = root.canonicalize().map_err(|_| unavailable())?;
        let mut command = Command::new("/usr/sbin/lsof");
        command.args(["-n", "-P", "-w", "-Fn"]);
        let output = command_output_with_timeout(&mut command, Duration::from_secs(20))
            .ok()
            .filter(|output| output.status.success() || output.status.code() == Some(1))
            .ok_or_else(unavailable)?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix('n'))
            .filter_map(|value| Path::new(value).strip_prefix(&root).ok())
            .filter_map(|relative| relative.components().next())
            .map(|child| root.join(child))
            .collect())
    }
    #[cfg(target_os = "windows")]
    {
        windows::open_paths_under(root)
    }
}

/// Returns live process identities holding each lock file across several private lock directories,
/// in input order (ADR0420).
///
/// macOS inspects every non-empty directory with one bounded read-only `lsof` scan and resolves
/// each unique holding PID once, avoiding extra subprocesses or lock contention with native tools.
#[must_use]
pub fn lock_owners_many(
    directories: &[&Path],
) -> Vec<Result<HashMap<String, Vec<ProcessIdentity>>, PlatformError>> {
    #[cfg(target_os = "macos")]
    {
        lock_owners_many_macos(directories)
    }
    #[cfg(target_os = "windows")]
    {
        directories
            .iter()
            .map(|directory| windows::lock_owners(directory))
            .collect()
    }
}

/// An OS-backed exclusive presence lock held by a live helper process (ADR0420).
///
/// Dropping this handle (or terminating the process) lets the kernel release the lock immediately.
pub struct PresenceLock {
    _file: std::fs::File,
}

/// Creates or updates `<directory>/<stem>.lock` privately and holds an exclusive lock on it for
/// the lifetime of the returned guard. Other processes may still read the metadata payload.
///
/// # Errors
/// Rejects relative paths, symlinks, invalid stems, oversized payloads, lock contention, or I/O errors.
pub fn acquire_presence_lock(
    directory: &Path,
    stem: &str,
    payload: &[u8],
) -> Result<PresenceLock, PlatformError> {
    use std::io::{Seek, SeekFrom, Write};

    let invalid = || PlatformError::unavailable("presence lock is unavailable");
    if !directory.is_absolute()
        || stem.is_empty()
        || stem.len() > 128
        || !stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || payload.len() > 8192
    {
        return Err(invalid());
    }
    std::fs::create_dir_all(directory).map_err(|_| invalid())?;
    let dir_meta = std::fs::symlink_metadata(directory).map_err(|_| invalid())?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| invalid())?;
    }
    #[cfg(windows)]
    {
        windows::private_files::secure_directory(directory)?;
    }

    let path = directory.join(format!("{stem}.lock"));
    if let Ok(meta) = std::fs::symlink_metadata(&path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(invalid());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        options.share_mode(FILE_SHARE_READ);
    }
    let mut file = options.open(&path).map_err(|_| invalid())?;
    let meta = std::fs::symlink_metadata(&path).map_err(|_| invalid())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(invalid());
    }
    // Windows locks are mandatory and would keep the service from reading the record; the share
    // mode above already keeps every other writer out while this handle is open.
    #[cfg(unix)]
    file.try_lock().map_err(|_| invalid())?;
    file.set_len(0).map_err(|_| invalid())?;
    file.seek(SeekFrom::Start(0)).map_err(|_| invalid())?;
    file.write_all(payload).map_err(|_| invalid())?;
    file.flush().map_err(|_| invalid())?;
    Ok(PresenceLock { _file: file })
}

/// Terminates one process only after its PID/start identity was independently verified.
/// # Errors
/// Returns a platform error when the identity is stale or termination is rejected.
pub async fn terminate_process(identity: ProcessIdentity) -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    {
        use std::process::Command;
        let current = verify_process_identity(identity.process_id).await?;
        if current != identity {
            return Err(PlatformError::new(
                PlatformErrorCode::IdentityMismatch,
                "process identity changed",
                false,
            ));
        }
        let status = Command::new("/bin/kill")
            .args(["-TERM", &identity.process_id.to_string()])
            .status()
            .map_err(|_| PlatformError::unavailable("terminate process"))?;
        if status.success() {
            Ok(())
        } else {
            Err(PlatformError::new(
                PlatformErrorCode::PermissionDenied,
                "process termination was rejected",
                false,
            ))
        }
    }
    #[cfg(target_os = "windows")]
    {
        windows::terminate_process(identity).await
    }
}

#[cfg(target_os = "macos")]
async fn verify_process_identity(process_id: u32) -> Result<ProcessIdentity, PlatformError> {
    process_identity(process_id).await
}

#[cfg(target_os = "macos")]
fn lock_owners_many_macos(
    directories: &[&Path],
) -> Vec<Result<HashMap<String, Vec<ProcessIdentity>>, PlatformError>> {
    let mut result: Vec<Result<HashMap<String, Vec<ProcessIdentity>>, PlatformError>> =
        directories.iter().map(|_| Ok(HashMap::new())).collect();
    // Canonicalize probed directories so lsof's resolved paths match even when callers pass aliases.
    let mut probed: HashMap<std::path::PathBuf, Vec<usize>> = HashMap::new();
    let mut command = Command::new("/usr/sbin/lsof");
    command.args(["-n", "-P", "-Fpcn"]);
    for (index, directory) in directories.iter().enumerate() {
        if !may_contain_lock_file(directory) {
            continue;
        }
        let canonical = directory
            .canonicalize()
            .unwrap_or_else(|_| (*directory).to_path_buf());
        if let Some(indexes) = probed.get_mut(&canonical) {
            indexes.push(index);
        } else {
            command.arg("+d").arg(&canonical);
            probed.insert(canonical, vec![index]);
        }
    }
    if probed.is_empty() {
        return result;
    }
    let output = command_output_with_timeout(&mut command, Duration::from_secs(3))
        .ok()
        .filter(|output| output.status.success() || output.status.code() == Some(1));
    let Some(output) = output else {
        for index in probed.values().flatten() {
            result[*index] = Err(PlatformError::unavailable(
                "cannot inspect session lock owners",
            ));
        }
        return result;
    };
    let mut current_pid = None;
    // A process can hold several locks. Resolve its start identity once per fresh scan.
    let mut identities: HashMap<u32, Result<ProcessIdentity, PlatformError>> = HashMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(value) = line.strip_prefix('p') {
            current_pid = value.parse::<u32>().ok();
        } else if let (Some(pid), Some(value)) = (current_pid, line.strip_prefix('n')) {
            let path = Path::new(value);
            if path.extension().and_then(|extension| extension.to_str()) != Some("lock") {
                continue;
            }
            let (Some(parent), Some(stem)) = (
                path.parent(),
                path.file_stem().and_then(|stem| stem.to_str()),
            ) else {
                continue;
            };
            let Some(indexes) = probed.get(parent) else {
                continue;
            };
            let identity = identities
                .entry(pid)
                .or_insert_with(|| macos_process_identity::process_identity_sync(pid))
                .clone();
            for index in indexes {
                match (&mut result[*index], &identity) {
                    (Ok(owners), Ok(identity)) => {
                        let entry = owners.entry(stem.to_owned()).or_default();
                        if !entry.contains(identity) {
                            entry.push(*identity);
                        }
                    }
                    (Ok(_), Err(error)) => {
                        result[*index] = Err(error.clone());
                    }
                    (Err(_), _) => {}
                }
            }
        }
    }
    result
}

#[cfg(target_os = "macos")]
fn active_lock_names_macos(directories: &[&Path]) -> Vec<Result<HashSet<String>, PlatformError>> {
    let mut result: Vec<Result<HashSet<String>, PlatformError>> =
        directories.iter().map(|_| Ok(HashSet::new())).collect();
    // Index probed directories by exact path; lsof reports the same real paths callers pass.
    let mut probed: HashMap<&Path, Vec<usize>> = HashMap::new();
    let mut command = Command::new("/usr/sbin/lsof");
    command.args(["-n", "-P", "-Fpcn"]);
    for (index, directory) in directories.iter().enumerate() {
        if let Some(indexes) = probed.get_mut(directory) {
            indexes.push(index);
        } else if may_contain_lock_file(directory) {
            probed.insert(directory, vec![index]);
            command.arg("+d").arg(directory);
        }
    }
    if probed.is_empty() {
        return result;
    }
    let output = command_output_with_timeout(&mut command, Duration::from_secs(3))
        .ok()
        .filter(|output| output.status.success() || output.status.code() == Some(1));
    let Some(output) = output else {
        for index in probed.values().flatten() {
            result[*index] = Err(PlatformError::unavailable(
                "cannot inspect active session locks",
            ));
        }
        return result;
    };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some(path) = line.strip_prefix('n') else {
            continue;
        };
        let path = Path::new(path);
        if path.extension().and_then(|value| value.to_str()) != Some("lock") {
            continue;
        }
        let (Some(parent), Some(stem)) = (
            path.parent(),
            path.file_stem().and_then(|value| value.to_str()),
        ) else {
            continue;
        };
        for index in probed.get(parent).into_iter().flatten() {
            if let Ok(names) = &mut result[*index] {
                names.insert(stem.to_owned());
            }
        }
    }
    result
}

/// Cheap, best-effort check that a previously identified process still exists, without starting
/// a subprocess (ADR0517). macOS checks the PID only; Windows also compares the start token.
/// For display reuse only, never authority for an action.
#[must_use]
pub fn process_still_running(identity: ProcessIdentity) -> bool {
    #[cfg(target_os = "macos")]
    {
        use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
        let Ok(raw) = i32::try_from(identity.process_id) else {
            return false;
        };
        raw > 0 && matches!(kill(Pid::from_raw(raw), None), Ok(()) | Err(Errno::EPERM))
    }
    #[cfg(target_os = "windows")]
    {
        windows::process_identity_sync(identity.process_id).is_ok_and(|current| current == identity)
    }
}

/// A lock that is not on disk cannot be held. Unreadable directories are still probed so lsof,
/// not a guess, decides whether a writer holds a lock there. Hidden coordination files such as
/// Codex `.coordination.lock` never name a session (ADR0517).
#[cfg(target_os = "macos")]
fn may_contain_lock_file(directory: &Path) -> bool {
    if !directory.is_dir() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return true;
    };
    entries.into_iter().any(|entry| {
        entry.map_or(true, |entry| {
            let name = entry.file_name();
            let name = Path::new(&name);
            !name.to_string_lossy().starts_with('.')
                && name.extension().and_then(|value| value.to_str()) == Some("lock")
        })
    })
}

#[cfg(target_os = "windows")]
fn active_lock_names_windows(directory: &Path) -> Result<HashSet<String>, PlatformError> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    if !directory.is_dir() {
        return Ok(HashSet::new());
    }
    let entries = std::fs::read_dir(directory)
        .map_err(|_| PlatformError::unavailable("cannot inspect active session locks"))?;
    let mut names = HashSet::new();
    for entry in entries {
        let entry =
            entry.map_err(|_| PlatformError::unavailable("cannot inspect active session locks"))?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("lock") {
            continue;
        }
        // Codex holds this file exclusively while the session is open. Any failed open is
        // treated as active; stale files that can be opened are ignored.
        if OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .is_err()
            && let Some(stem) = path.file_stem().and_then(|value| value.to_str())
        {
            names.insert(stem.to_owned());
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_build_platform() {
        #[cfg(target_os = "macos")]
        assert_eq!(current_platform(), PlatformKind::Macos);
        #[cfg(target_os = "windows")]
        assert_eq!(current_platform(), PlatformKind::Windows);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn open_paths_under_reports_children_held_open() {
        let root = tempfile::tempdir().expect("temporary directory");
        let busy = root.path().join("busy");
        let idle = root.path().join("idle");
        std::fs::create_dir_all(busy.join("nested")).expect("busy");
        std::fs::create_dir_all(&idle).expect("idle");
        std::fs::write(idle.join("file"), b"x").expect("idle file");
        let _open = std::fs::File::create(busy.join("nested/held")).expect("held file");
        let open = open_paths_under(root.path()).expect("scan");
        let real = root.path().canonicalize().expect("real root");
        assert!(open.contains(&real.join("busy")));
        assert!(!open.contains(&real.join("idle")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn process_still_running_tracks_exit_without_a_subprocess() {
        let own = ProcessIdentity {
            process_id: std::process::id(),
            started_at: 0,
        };
        assert!(process_still_running(own));
        let mut child = Command::new("/bin/sleep").arg("30").spawn().expect("child");
        let child_identity = ProcessIdentity {
            process_id: child.id(),
            started_at: 0,
        };
        assert!(process_still_running(child_identity));
        child.kill().expect("stop child");
        child.wait().expect("reap child");
        assert!(!process_still_running(child_identity));
        assert!(!process_still_running(ProcessIdentity {
            process_id: 0,
            started_at: 0,
        }));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bounded_command_reaps_a_stalled_probe() {
        let started = Instant::now();
        let error = command_output_with_timeout(
            Command::new("/bin/sleep").arg("30"),
            Duration::from_millis(50),
        )
        .expect_err("stalled probe must time out");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn batched_lock_probe_reports_each_directory_in_input_order() {
        let root = tempfile::tempdir().expect("temporary directory");
        let root = root.path().canonicalize().expect("real temporary path");
        let held = root.join("held");
        let stale = root.join("stale");
        let unlocked = root.join("unlocked");
        for directory in [&held, &stale, &unlocked] {
            std::fs::create_dir(directory).expect("lock directory");
        }
        let _held_lock = std::fs::File::create(held.join("active.lock")).expect("held lock");
        std::fs::write(stale.join("closed.lock"), b"").expect("stale lock");
        let _other = std::fs::File::create(unlocked.join("notes.txt")).expect("non-lock file");
        let missing = root.join("missing");

        let result = active_lock_names_many(&[&held, &stale, &unlocked, &missing, &held]);
        let names: Vec<_> = result
            .into_iter()
            .map(|names| names.expect("lock names"))
            .collect();
        assert_eq!(
            names,
            vec![
                HashSet::from(["active".to_owned()]),
                HashSet::new(),
                HashSet::new(),
                HashSet::new(),
                HashSet::from(["active".to_owned()]),
            ]
        );
        assert_eq!(
            active_lock_names(&held).expect("single directory"),
            HashSet::from(["active".to_owned()])
        );
        assert!(may_contain_lock_file(&stale));
        assert!(!may_contain_lock_file(&unlocked));
        assert!(!may_contain_lock_file(&missing));
        // ADR0517: a hidden coordination lock alone never needs an owner scan.
        let hidden = root.join("hidden");
        std::fs::create_dir_all(&hidden).expect("hidden directory");
        std::fs::write(hidden.join(".coordination.lock"), b"").expect("coordination lock");
        assert!(!may_contain_lock_file(&hidden));
        std::fs::write(hidden.join("thread.lock"), b"").expect("thread lock");
        assert!(may_contain_lock_file(&hidden));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn batched_lock_owners_and_presence_lock_track_exact_live_owner() {
        let root = tempfile::tempdir().expect("temporary directory");
        let root = root.path().canonicalize().expect("real temporary path");
        let first = root.join("first");
        let second = root.join("second");
        let empty = root.join("empty");
        std::fs::create_dir_all(&empty).expect("empty dir");

        let lock_a = acquire_presence_lock(&first, "session-a", br#"{"ok":true}"#)
            .expect("acquire first lock");
        let lock_b = acquire_presence_lock(&second, "session-b", br#"{"ok":2}"#)
            .expect("acquire second lock");
        assert_eq!(
            std::fs::read(first.join("session-a.lock")).expect("payload readable"),
            br#"{"ok":true}"#
        );
        // Exclusive lock rejects a second concurrent owner on the same stem.
        assert!(acquire_presence_lock(&first, "session-a", b"{}").is_err());

        let owners = lock_owners_many(&[&first, &second, &empty, &first]);
        let current = macos_process_identity::process_identity_sync(std::process::id())
            .expect("current identity");
        assert_eq!(
            owners[0].as_ref().expect("first owners").get("session-a"),
            Some(&vec![current])
        );
        assert_eq!(
            owners[1].as_ref().expect("second owners").get("session-b"),
            Some(&vec![current])
        );
        assert!(owners[2].as_ref().expect("empty owners").is_empty());
        assert_eq!(
            owners[3]
                .as_ref()
                .expect("duplicate dir owners")
                .get("session-a"),
            Some(&vec![current])
        );

        drop(lock_a);
        drop(lock_b);
        let after = lock_owners_many(&[&first, &second]);
        assert!(after[0].as_ref().expect("released first").is_empty());
        assert!(after[1].as_ref().expect("released second").is_empty());
        // Re-acquiring succeeds once released.
        let _reacquired =
            acquire_presence_lock(&first, "session-a", b"{}").expect("reacquire after drop");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn active_lock_probe_requires_exclusive_access() {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        const FILE_SHARE_DELETE: u32 = 0x0000_0004;

        let directory = tempfile::tempdir().expect("temporary directory");
        let lock_path = directory.path().join("active.lock");
        let active_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(lock_path)
            .expect("Codex-style shared lock handle");

        assert_eq!(
            active_lock_names(directory.path()).expect("active locks"),
            HashSet::from(["active".to_owned()])
        );
        drop(active_lock);
        assert!(
            active_lock_names(directory.path())
                .expect("released locks")
                .is_empty()
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn termination_rejects_stale_identity_and_stops_exact_child() {
        let mut child = tokio::process::Command::new("/bin/sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .expect("test child");
        let process_id = child.id().expect("child pid");
        let identity = verify_process_identity(process_id)
            .await
            .expect("child identity");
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
        assert!(child.try_wait().expect("child state").is_none());
        terminate_process(identity)
            .await
            .expect("terminate exact child");
        child.wait().await.expect("reap child");
    }
}

mod codex_relay;
pub use codex_relay::CodexRelayListener;
mod codex_executable;
pub use codex_executable::{codex_native_executable, codex_runtime_home};

/// Applies the native current-user privacy boundary before Codex provenance is stored.
/// # Errors
/// Refuses unsafe Windows state directories or ACL failures.
pub fn prepare_codex_state_root(path: &std::path::Path) -> Result<(), PlatformError> {
    #[cfg(windows)]
    windows::private_files::secure_directory(path)?;
    #[cfg(not(windows))]
    let _ = path;
    Ok(())
}

/// Creates the existing current-user authenticated transport for an explicit local diagnostic endpoint.
/// # Errors
/// Rejects unsupported or invalid local endpoints.
pub fn codex_local_transport(
    endpoint: &LocalEndpoint,
) -> Result<Box<dyn LocalTransport>, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        let path = std::path::Path::new(endpoint.as_str())
            .parent()
            .ok_or_else(|| PlatformError::unavailable("invalid local endpoint"))?;
        Ok(Box::new(macos::MacOsLocalTransport::new(path)?))
    }
    #[cfg(windows)]
    {
        let _ = endpoint;
        Ok(Box::new(windows::WindowsLocalTransport::for_current_user()?))
    }
}
mod codex_observation;
mod codex_owned_runtime;
#[cfg(target_os = "macos")]
pub use codex_observation::OwnedCodexObserver;
pub use codex_observation::{
    CODEX_OBSERVE_ARGUMENT, owned_codex_observation_sequence, run_owned_codex_observer,
};
mod native_process;
#[cfg(target_os = "macos")]
mod owned_process_tree;
pub use codex_owned_runtime::{
    CODEX_ENGINE_EXEC_ARGUMENT, OwnedCodexEngine, exec_owned_codex_engine, owned_codex_executable,
    owned_codex_runtime_supported, validate_owned_codex_endpoint,
};
pub use native_process::{
    NativeProcessIdentity, NativeProcessSnapshot, native_process_is_descendant,
    native_process_snapshot,
};

mod git_exec;
pub use git_exec::{
    GitAccess, GitBudget, GitCommand, GitExecError, GitOutput, GitVersion, git_version,
    literal_pathspec, run_git,
};
mod git_workspace;
pub use git_workspace::{GitWorkspaceError, git_diff};
