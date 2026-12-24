//! Read-only-first compatibility access for terminals owned by the 0.11 tmux server.
//!
//! The bridge deliberately has no kill, input, or session-creation operation.  Every operation
//! re-reads the pane and process identity before touching tmux; a PID reuse or an unexpected pane
//! is therefore a hard failure rather than a best-effort retry.

use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

use async_trait::async_trait;
#[cfg(test)]
use sha2::{Digest, Sha256};
use tokio::process::Command;

use crate::{PlatformError, PlatformErrorCode, ProcessIdentity};

const MAX_CAPTURE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTmuxExpectation {
    pub session_name: String,
    pub pane_id: Option<String>,
    pub process: ProcessIdentity,
    pub columns: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTmuxPane {
    pub session_name: String,
    pub pane_id: String,
    pub process: ProcessIdentity,
    pub columns: u16,
    pub rows: u16,
    pub dead: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTmuxRead {
    pub pane: LegacyTmuxPane,
    pub text: String,
    pub truncated: bool,
}

#[async_trait]
pub trait TmuxCommandRunner: Send + Sync {
    async fn run(&self, socket: &Path, arguments: &[String]) -> Result<Vec<u8>, PlatformError>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTmuxCommandRunner;

#[async_trait]
impl TmuxCommandRunner for SystemTmuxCommandRunner {
    async fn run(&self, socket: &Path, arguments: &[String]) -> Result<Vec<u8>, PlatformError> {
        verify_tmux_socket(socket)?;
        let output = Command::new(tmux_binary())
            .arg("-S")
            .arg(socket)
            .args(arguments)
            .env_remove("TMUX")
            .output()
            .await
            .map_err(|_| io_error("run tmux"))?;
        if !output.status.success() {
            return Err(PlatformError::new(
                if output.status.code() == Some(1) {
                    PlatformErrorCode::NotFound
                } else {
                    PlatformErrorCode::Io
                },
                "legacy tmux operation failed",
                true,
            ));
        }
        Ok(output.stdout)
    }
}

fn tmux_binary() -> PathBuf {
    ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux"]
        .iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .map_or_else(|| PathBuf::from("tmux"), Path::to_path_buf)
}

#[derive(Debug, Clone)]
pub struct LegacyTmuxBridge<R = SystemTmuxCommandRunner> {
    socket: PathBuf,
    expected: LegacyTmuxExpectation,
    runner: R,
}

impl LegacyTmuxBridge<SystemTmuxCommandRunner> {
    /// Creates a bridge for an imported `legacy_tmux` terminal.
    ///
    /// # Errors
    ///
    /// Returns an error if the socket is not a current-user `0600` Unix socket or the imported
    /// identity is malformed.
    pub fn for_socket(
        socket: impl Into<PathBuf>,
        expected: LegacyTmuxExpectation,
    ) -> Result<Self, PlatformError> {
        let socket = socket.into();
        verify_tmux_socket(&socket)?;
        validate_expectation(&expected)?;
        Ok(Self {
            socket,
            expected,
            runner: SystemTmuxCommandRunner,
        })
    }
}

impl<R> LegacyTmuxBridge<R>
where
    R: TmuxCommandRunner,
{
    #[must_use]
    pub const fn with_runner(socket: PathBuf, expected: LegacyTmuxExpectation, runner: R) -> Self {
        Self {
            socket,
            expected,
            runner,
        }
    }

    /// Re-reads the single pane and verifies session, pane, PID, process start token and size.
    ///
    /// # Errors
    ///
    /// Returns an identity, tmux, process, or parsing error. No mutation is attempted.
    pub async fn inspect(&self) -> Result<LegacyTmuxPane, PlatformError> {
        validate_expectation(&self.expected)?;
        let target = self.expected.session_name.clone();
        let arguments = vec![
            "list-panes".to_owned(),
            "-t".to_owned(),
            target,
            "-F".to_owned(),
            "#{session_name}|#{pane_id}|#{pane_pid}|#{pane_width}|#{pane_height}|#{pane_dead}"
                .to_owned(),
        ];
        let output = self.runner.run(&self.socket, &arguments).await?;
        let line = String::from_utf8(output)
            .map_err(|_| invalid_input("legacy tmux returned invalid UTF-8"))?;
        let mut rows = line.lines().filter(|row| !row.is_empty());
        let Some(row) = rows.next() else {
            return Err(PlatformError::new(
                PlatformErrorCode::NotFound,
                "legacy tmux pane not found",
                true,
            ));
        };
        if rows.next().is_some() {
            return Err(PlatformError::new(
                PlatformErrorCode::Conflict,
                "legacy tmux target has multiple panes",
                false,
            ));
        }
        let fields: Vec<_> = row.split('|').collect();
        if fields.len() != 6 {
            return Err(invalid_input("legacy tmux returned an invalid pane row"));
        }
        let process_id = fields[2]
            .parse::<u32>()
            .map_err(|_| invalid_input("invalid legacy pane PID"))?;
        let columns = fields[3]
            .parse::<u16>()
            .map_err(|_| invalid_input("invalid legacy pane width"))?;
        let rows = fields[4]
            .parse::<u16>()
            .map_err(|_| invalid_input("invalid legacy pane height"))?;
        let dead = match fields[5] {
            "0" => false,
            "1" => true,
            _ => return Err(invalid_input("invalid legacy pane state")),
        };
        let started_at = process_identity(process_id).await?.started_at;
        let pane = LegacyTmuxPane {
            session_name: fields[0].to_owned(),
            pane_id: fields[1].to_owned(),
            process: ProcessIdentity {
                process_id,
                started_at,
            },
            columns,
            rows,
            dead,
        };
        if pane.session_name != self.expected.session_name
            || self
                .expected
                .pane_id
                .as_deref()
                .is_some_and(|id| id != pane.pane_id)
            || pane.process != self.expected.process
            || pane.columns != self.expected.columns
            || pane.rows != self.expected.rows
            || pane.dead
        {
            return Err(PlatformError::new(
                PlatformErrorCode::IdentityMismatch,
                "legacy tmux pane identity changed",
                false,
            ));
        }
        Ok(pane)
    }

    /// Validates the imported pane without attaching a client or changing tmux state.
    ///
    /// # Errors
    ///
    /// Returns the same verification errors as [`Self::inspect`].
    pub async fn attach(&self) -> Result<LegacyTmuxPane, PlatformError> {
        self.inspect().await
    }

    /// Captures bounded scrollback. Output is never persisted by the bridge.
    ///
    /// # Errors
    ///
    /// Returns an identity, tmux, or UTF-8 decoding error.
    pub async fn read(&self) -> Result<LegacyTmuxRead, PlatformError> {
        let pane = self.inspect().await?;
        let target = pane.pane_id.clone();
        let output = self
            .runner
            .run(
                &self.socket,
                &[
                    "capture-pane".to_owned(),
                    "-p".to_owned(),
                    "-J".to_owned(),
                    "-S".to_owned(),
                    "-5000".to_owned(),
                    "-t".to_owned(),
                    target,
                ],
            )
            .await?;
        if output.len() > MAX_CAPTURE_BYTES {
            return Ok(LegacyTmuxRead {
                pane,
                text: String::from_utf8_lossy(&output[..MAX_CAPTURE_BYTES]).into_owned(),
                truncated: true,
            });
        }
        let text = String::from_utf8(output)
            .map_err(|_| invalid_input("legacy tmux returned invalid UTF-8"))?;
        Ok(LegacyTmuxRead {
            pane,
            text,
            truncated: false,
        })
    }

    /// Resizes only the verified pane, then verifies the resulting dimensions. No retry is done
    /// after a possible tmux write failure because delivery is not knowable.
    ///
    /// # Errors
    ///
    /// Returns an invalid-size, identity, tmux, or post-write verification error.
    pub async fn resize(&self, columns: u16, rows: u16) -> Result<LegacyTmuxPane, PlatformError>
    where
        R: Clone,
    {
        validate_size(columns, rows)?;
        let pane = self.inspect().await?;
        let target = pane.pane_id.clone();
        self.runner
            .run(
                &self.socket,
                &[
                    "resize-pane".to_owned(),
                    "-t".to_owned(),
                    target,
                    "-x".to_owned(),
                    columns.to_string(),
                    "-y".to_owned(),
                    rows.to_string(),
                ],
            )
            .await
            .map_err(|_| {
                PlatformError::new(
                    PlatformErrorCode::Io,
                    "legacy tmux resize result is unknown",
                    false,
                )
            })?;
        let mut expected = self.expected.clone();
        expected.columns = columns;
        expected.rows = rows;
        let verification = Self {
            socket: self.socket.clone(),
            expected,
            runner: self.runner.clone(),
        };
        verification.inspect().await
    }
}

fn validate_expectation(expected: &LegacyTmuxExpectation) -> Result<(), PlatformError> {
    if expected.session_name.is_empty()
        || expected.session_name.len() > 256
        || expected.session_name.contains(['\0', '\n', '\t'])
        || expected.process.process_id == 0
        || expected.process.started_at == 0
    {
        return Err(invalid_input("invalid legacy tmux expectation"));
    }
    validate_size(expected.columns, expected.rows)
}

fn validate_size(columns: u16, rows: u16) -> Result<(), PlatformError> {
    if !(20..=400).contains(&columns) || !(5..=150).contains(&rows) {
        return Err(invalid_input("invalid legacy tmux pane size"));
    }
    Ok(())
}

fn verify_tmux_socket(path: &Path) -> Result<(), PlatformError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| io_error("inspect legacy tmux socket"))?;
    if metadata.file_type().is_symlink()
        || !metadata.file_type().is_socket()
        || metadata.uid() != nix::unistd::Uid::effective().as_raw()
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "legacy tmux socket identity or permissions are invalid",
            false,
        ));
    }
    Ok(())
}

// Retain this public compatibility path while sharing all identity reads.
pub use crate::macos_process_identity::process_identity;

fn invalid_input(message: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::InvalidInput, message, false)
}
fn io_error(operation: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::Io, format!("{operation} failed"), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Fake {
        rows: Arc<Mutex<Vec<String>>>,
        captures: Arc<Mutex<Vec<u8>>>,
        calls: Arc<Mutex<Vec<Vec<String>>>>,
    }
    #[async_trait]
    impl TmuxCommandRunner for Fake {
        async fn run(&self, _: &Path, arguments: &[String]) -> Result<Vec<u8>, PlatformError> {
            self.calls.lock().unwrap().push(arguments.to_vec());
            if arguments.first().map(String::as_str) == Some("capture-pane") {
                return Ok(self.captures.lock().unwrap().clone());
            }
            Ok(self.rows.lock().unwrap().join("\n").into_bytes())
        }
    }

    #[tokio::test]
    async fn identity_mismatch_is_rejected_before_capture_or_resize() {
        let pid = std::process::id();
        let output = Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "lstart="])
            .env("LC_ALL", "C")
            .env_remove("TZ")
            .output()
            .await
            .unwrap();
        let start = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let digest = Sha256::digest(start.as_bytes());
        let mut bytes = [0_u8; 8];
        bytes.copy_from_slice(&digest[..8]);
        let runner = Fake {
            rows: Arc::new(Mutex::new(vec![format!("s|%1|{pid}|80|24|0")])),
            captures: Arc::new(Mutex::new(b"hello".to_vec())),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let bridge = LegacyTmuxBridge::with_runner(
            PathBuf::from("/tmp/fake.sock"),
            LegacyTmuxExpectation {
                session_name: "s".into(),
                pane_id: Some("%1".into()),
                process: ProcessIdentity {
                    process_id: pid,
                    started_at: u64::from_be_bytes(bytes),
                },
                columns: 80,
                rows: 24,
            },
            runner.clone(),
        );
        assert_eq!(bridge.read().await.unwrap().text, "hello");
        {
            let mut rows = runner.rows.lock().unwrap();
            rows[0] = format!("s|%2|{pid}|80|24|0");
        }
        assert_eq!(
            bridge.attach().await.unwrap_err().code,
            PlatformErrorCode::IdentityMismatch
        );
        assert_eq!(runner.calls.lock().unwrap().len(), 3);
    }
}
