//! ADR0453: Git process execution for the Git workbench.
//!
//! Three access classes share one runner:
//! - `Read` keeps the ADR0323 hardening (no hooks, filters, fsmonitor, textconv, network or
//!   optional index locks; inherited `GIT_*` removed) and is the only class background work uses.
//! - `Write` runs the user's own Git configuration (hooks, filters, signing) with the supplied
//!   login-shell environment, only for explicit user actions composed by the Service.
//! - `Network` is `Write` without a default time limit, with streamed progress.
//!
//! Every child runs in its own process group (Windows: new process group, tree kill), so a
//! timeout or a dropped future also ends hooks, filters, ssh and credential helpers it spawned.
//! Timeouts and cancellations are reported as such; callers must treat the outcome as unknown
//! and re-read repository state instead of retrying.
use std::{
    ffi::OsString,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{OnceCell, Semaphore, mpsc},
};

/// Concurrent read-only Git processes across the Service (ADR0453 §3).
pub(crate) static READ_SLOTS: Semaphore = Semaphore::const_new(4);
const PROGRESS_LINE_MAX: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitAccess {
    Read,
    Write,
    Network,
}

/// Per-call output and time bounds. Output beyond a bound is drained and discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitBudget {
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub timeout: Option<Duration>,
}

impl GitBudget {
    /// Small read-only queries such as `rev-parse` and `config`.
    pub const QUERY: Self = Self {
        stdout_bytes: 64 * 1024,
        stderr_bytes: 0,
        timeout: Some(Duration::from_secs(5)),
    };
    /// The legacy `workspace.git_diff` bound (ADR0324).
    pub const LEGACY_DIFF: Self = Self {
        stdout_bytes: 256 * 1024,
        stderr_bytes: 0,
        timeout: Some(Duration::from_secs(10)),
    };
    /// Default bound for user-triggered write operations; shown output is capped at 64 KiB.
    pub const WRITE: Self = Self {
        stdout_bytes: 64 * 1024,
        stderr_bytes: 64 * 1024,
        timeout: Some(Duration::from_secs(60)),
    };
    /// Network operations end only by completion or user cancellation.
    pub const NETWORK: Self = Self {
        stdout_bytes: 64 * 1024,
        stderr_bytes: 64 * 1024,
        timeout: None,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GitExecError {
    #[error("invalid Git request")]
    Invalid,
    #[error("Git is unavailable")]
    Unavailable,
    /// The child was ended after its time budget; the operation outcome is unknown.
    #[error("Git operation timed out")]
    TimedOut,
}

/// One Git invocation. Arguments are passed as an array, never through a shell.
#[derive(Debug)]
pub struct GitCommand {
    access: GitAccess,
    root: PathBuf,
    args: Vec<OsString>,
    stdin: Option<Vec<u8>>,
    environment: Vec<(OsString, OsString)>,
    budget: GitBudget,
    progress: Option<mpsc::UnboundedSender<String>>,
}

impl GitCommand {
    /// `root` must be an existing absolute directory without `..` components.
    ///
    /// # Errors
    /// Rejects relative, non-UTF-8, oversized or control-character paths and missing directories.
    pub fn new(access: GitAccess, root: &Path) -> Result<Self, GitExecError> {
        Ok(Self {
            access,
            root: git_directory(root)?,
            args: Vec::new(),
            stdin: None,
            environment: Vec::new(),
            budget: match access {
                GitAccess::Read => GitBudget::QUERY,
                GitAccess::Write => GitBudget::WRITE,
                GitAccess::Network => GitBudget::NETWORK,
            },
            progress: None,
        })
    }

    #[must_use]
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub fn stdin(mut self, bytes: Vec<u8>) -> Self {
        self.stdin = Some(bytes);
        self
    }

    #[must_use]
    pub fn budget(mut self, budget: GitBudget) -> Self {
        self.budget = budget;
        self
    }

    /// Environment for `Write`/`Network` (login-shell snapshot, helper variables). Ignored for
    /// `Read`, which never takes caller-supplied environment.
    #[must_use]
    pub fn environment<I, K, V>(mut self, entries: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        self.environment
            .extend(entries.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    /// Streams stderr lines (split on `\r`/`\n`, each at most 512 bytes) while the child runs.
    #[must_use]
    pub fn progress(mut self, sender: mpsc::UnboundedSender<String>) -> Self {
        self.progress = Some(sender);
        self
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitOutput {
    /// `None` when the child was ended by a signal.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr: Vec<u8>,
    pub stderr_truncated: bool,
    /// A `Read` neutralized at least one configured clean/smudge/process filter, so content-based
    /// results (status, worktree diffs) may differ from what the user's own Git would report.
    pub filters_neutralized: bool,
}

impl GitOutput {
    #[must_use]
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Validates and canonicalizes an existing directory for Git execution.
pub(crate) fn git_directory(path: &Path) -> Result<PathBuf, GitExecError> {
    if !path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || path
            .to_str()
            .is_none_or(|s| s.len() > 32768 || s.chars().any(char::is_control))
    {
        return Err(GitExecError::Invalid);
    }
    let canonical = path.canonicalize().map_err(|_| GitExecError::Unavailable)?;
    if !canonical.is_dir() {
        return Err(GitExecError::Unavailable);
    }
    Ok(canonical)
}

/// A pathspec that matches `path` literally without changing the environment hooks inherit
/// (`--literal-pathspecs` would export `GIT_LITERAL_PATHSPECS` to them).
#[must_use]
pub fn literal_pathspec(path: &str) -> String {
    format!(":(literal){path}")
}

fn base_command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    isolate_process_group(&mut command);
    command
}

#[cfg(unix)]
fn isolate_process_group(command: &mut Command) {
    command.process_group(0);
}

#[cfg(windows)]
fn isolate_process_group(command: &mut Command) {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

/// Ends the whole child process group unless the child already exited.
struct GroupGuard {
    pid: Option<u32>,
}

impl GroupGuard {
    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            kill_group(pid);
        }
    }
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

#[cfg(windows)]
fn kill_group(pid: u32) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

/// Hardened read-only configuration. `hooks` must be an empty private directory.
fn read_command(root: &Path, hooks: &Path) -> Command {
    let mut command = base_command(root);
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C");
    command.args([
        "--no-pager",
        "--literal-pathspecs",
        "-c",
        "protocol.allow=never",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "submodule.recurse=false",
        "-c",
        "color.ui=false",
        "-c",
    ]);
    command.arg(format!("core.hooksPath={}", hooks.display()));
    command
}

/// User-configuration command for explicit actions. Interactive prompts are disabled; editors
/// default to a no-op unless the caller supplies helper variables.
fn write_command(root: &Path, environment: &[(OsString, OsString)]) -> Command {
    let mut command = base_command(root);
    command
        .env("GIT_EDITOR", ":")
        .env("GIT_SEQUENCE_EDITOR", ":")
        .env("GIT_MERGE_AUTOEDIT", "no");
    for (key, value) in environment {
        command.env(key, value);
    }
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.args(["--no-pager", "-c", "color.ui=false"]);
    command
}

/// Lists configured clean/smudge/process filters and neutralizes them for one read.
async fn disable_filters(
    command: &mut Command,
    root: &Path,
    hooks: &Path,
) -> Result<bool, GitExecError> {
    let mut query = read_command(root, hooks);
    query.stdin(Stdio::null()).args([
        "config",
        "--name-only",
        "--get-regexp",
        "^filter\\..*\\.(clean|smudge|process|required)$",
    ]);
    let output = execute(query, None, GitBudget::QUERY, None).await?;
    if !(output.success() || output.code == Some(1)) {
        return Err(GitExecError::Unavailable);
    }
    let config = String::from_utf8(output.stdout).map_err(|_| GitExecError::Unavailable)?;
    if output.stdout_truncated || config.lines().count() > 256 {
        return Err(GitExecError::Unavailable);
    }
    for key in config.lines() {
        if key.chars().any(char::is_control) || key.len() > 1024 || !key.starts_with("filter.") {
            return Err(GitExecError::Unavailable);
        }
        let value = if key.ends_with(".required") {
            "false"
        } else {
            ""
        };
        command.arg("-c").arg(format!("{key}={value}"));
    }
    Ok(!config.trim().is_empty())
}

/// Runs one Git command under its access class and budget.
///
/// # Errors
/// `Unavailable` when Git cannot start (or no read slot frees within the budget), `TimedOut`
/// when the budget expired and the process group was ended (outcome unknown).
pub async fn run_git(request: GitCommand) -> Result<GitOutput, GitExecError> {
    let GitCommand {
        access,
        root,
        args,
        stdin,
        environment,
        budget,
        progress,
    } = request;
    match access {
        GitAccess::Read => {
            let wait = budget.timeout.unwrap_or(Duration::from_secs(10));
            let _slot = tokio::time::timeout(wait, READ_SLOTS.acquire())
                .await
                .map_err(|_| GitExecError::Unavailable)?
                .map_err(|_| GitExecError::Unavailable)?;
            let hooks = tempfile::tempdir().map_err(|_| GitExecError::Unavailable)?;
            let mut command = read_command(&root, hooks.path());
            let neutralized = disable_filters(&mut command, &root, hooks.path()).await?;
            command.args(&args);
            let mut output = execute(command, stdin, budget, progress).await?;
            output.filters_neutralized = neutralized;
            Ok(output)
        }
        GitAccess::Write | GitAccess::Network => {
            let mut command = write_command(&root, &environment);
            command.args(&args);
            execute(command, stdin, budget, progress).await
        }
    }
}

/// Legacy entry for `git_workspace`: hardened read with an explicit hooks directory and without
/// waiting for a read slot (the caller already holds one).
pub(crate) async fn run_legacy_read(
    root: &Path,
    hooks: &Path,
    args: &[&str],
    filters: bool,
) -> Result<GitOutput, GitExecError> {
    let mut command = read_command(root, hooks);
    if filters {
        disable_filters(&mut command, root, hooks).await?;
    }
    command.args(args);
    execute(command, None, GitBudget::LEGACY_DIFF, None).await
}

async fn drain(
    mut reader: impl AsyncRead + Unpin,
    limit: usize,
    progress: Option<mpsc::UnboundedSender<String>>,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    let mut truncated = false;
    // Heap buffer keeps the joined stdout/stderr futures small.
    let mut chunk = vec![0u8; 8192];
    let mut line = Vec::new();
    loop {
        let count = reader.read(&mut chunk).await?;
        if count == 0 {
            break;
        }
        let retained = count.min(limit.saturating_sub(bytes.len()));
        bytes.extend_from_slice(&chunk[..retained]);
        truncated |= retained < count;
        if let Some(sender) = &progress {
            for byte in &chunk[..count] {
                if matches!(byte, b'\r' | b'\n') {
                    if !line.is_empty() {
                        let _ = sender.send(String::from_utf8_lossy(&line).into_owned());
                        line.clear();
                    }
                } else if line.len() < PROGRESS_LINE_MAX {
                    line.push(*byte);
                }
            }
        }
    }
    if let (Some(sender), false) = (&progress, line.is_empty()) {
        let _ = sender.send(String::from_utf8_lossy(&line).into_owned());
    }
    Ok((bytes, truncated))
}

async fn execute(
    mut command: Command,
    stdin: Option<Vec<u8>>,
    budget: GitBudget,
    progress: Option<mpsc::UnboundedSender<String>>,
) -> Result<GitOutput, GitExecError> {
    command.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command.spawn().map_err(|_| GitExecError::Unavailable)?;
    let mut guard = GroupGuard { pid: child.id() };
    let stdout = child.stdout.take().ok_or(GitExecError::Unavailable)?;
    let stderr = child.stderr.take().ok_or(GitExecError::Unavailable)?;
    let input = child.stdin.take();
    let work = async {
        let feed = async {
            if let (Some(mut pipe), Some(bytes)) = (input, stdin) {
                // A child that exits without reading its input is not an error here.
                let _ = pipe.write_all(&bytes).await;
                let _ = pipe.shutdown().await;
            }
        };
        let ((), out, err) = tokio::join!(
            feed,
            drain(stdout, budget.stdout_bytes, None),
            drain(stderr, budget.stderr_bytes, progress)
        );
        let (stdout, stdout_truncated) = out.map_err(|_| GitExecError::Unavailable)?;
        let (stderr, stderr_truncated) = err.map_err(|_| GitExecError::Unavailable)?;
        let status = child.wait().await.map_err(|_| GitExecError::Unavailable)?;
        Ok(GitOutput {
            code: status.code(),
            stdout,
            stdout_truncated,
            stderr,
            stderr_truncated,
            filters_neutralized: false,
        })
    };
    let result = match budget.timeout {
        Some(limit) => tokio::time::timeout(limit, work)
            .await
            .unwrap_or(Err(GitExecError::TimedOut)),
        None => work.await,
    };
    if result.is_ok() {
        guard.disarm();
    }
    result
}

/// Installed Git version (`git --version`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GitVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl GitVersion {
    /// Minimum for the Git workbench (`rebase --update-refs`).
    pub const WORKBENCH: Self = Self::new(2, 38, 0);
    /// `merge-file --object-id` for server-side three-way regions (ADR0454).
    pub const MERGE_FILE_OBJECT_ID: Self = Self::new(2, 43, 0);

    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parses `git version 2.54.0 (Apple Git-157)` or `git version 2.45.1.windows.1`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let number = text
            .trim()
            .strip_prefix("git version ")?
            .split_whitespace()
            .next()?;
        let mut parts = number.split('.').map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u32>().ok()
        });
        let major = parts.next()??;
        let minor = parts.next()??;
        let patch = parts.next().flatten().unwrap_or(0);
        Some(Self::new(major, minor, patch))
    }

    #[must_use]
    pub fn supports(self, required: Self) -> bool {
        self >= required
    }
}

static VERSION: OnceCell<GitVersion> = OnceCell::const_new();

/// Probes and caches the installed Git version; failures are not cached.
///
/// # Errors
/// `Unavailable` when Git is missing or prints an unrecognized version.
pub async fn git_version() -> Result<GitVersion, GitExecError> {
    VERSION
        .get_or_try_init(|| async {
            let mut command = base_command(&std::env::temp_dir());
            command.env("LC_ALL", "C").arg("--version");
            let output = execute(command, None, GitBudget::QUERY, None).await?;
            if !output.success() {
                return Err(GitExecError::Unavailable);
            }
            GitVersion::parse(&String::from_utf8_lossy(&output.stdout))
                .ok_or(GitExecError::Unavailable)
        })
        .await
        .copied()
}

#[cfg(test)]
mod tests;
