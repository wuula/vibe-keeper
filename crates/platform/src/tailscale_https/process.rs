use super::{
    SystemTailscaleHttps, TailscaleHttps, TailscaleHttpsError as Error, TailscaleHttpsNode,
    TailscaleServeLease, TailscaleServeProgress, authorization_url, exact_foreground,
};
use crate::{
    configure_background_tokio_command, remote_assistance::configure_tailscale_cli_command,
};
use std::{
    io::Read,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
};

const MAX_JSON: u64 = 256 * 1024;
const MAX_OUTPUT: usize = 16 * 1024;

async fn bounded_read(reader: impl AsyncRead + Unpin) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_JSON + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Error::Unavailable)?;
    if bytes.len() as u64 > MAX_JSON {
        return Err(Error::InvalidState);
    }
    Ok(bytes)
}

pub(super) async fn json_command(cli: &Path, args: &[&str]) -> Result<serde_json::Value, Error> {
    let mut command = Command::new(cli);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_tailscale_cli_command(&mut command);
    let mut child = command.spawn().map_err(|_| Error::Unavailable)?;
    let stdout = child.stdout.take().ok_or(Error::Unavailable)?;
    let stderr = child.stderr.take().ok_or(Error::Unavailable)?;
    let result = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::try_join!(bounded_read(stdout), bounded_read(stderr), async {
            child.wait().await.map_err(|_| Error::Unavailable)
        })
    })
    .await
    .map_err(|_| Error::Unavailable)??;
    if !result.2.success() {
        return Err(Error::Unavailable);
    }
    serde_json::from_slice(&result.0).map_err(|_| Error::InvalidState)
}

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    overflow: bool,
}

fn collect(reader: impl AsyncRead + Unpin + Send + 'static, output: Arc<Mutex<Output>>) {
    tokio::spawn(async move {
        let mut reader = reader;
        let mut buffer = [0; 1024];
        while let Ok(count) = reader.read(&mut buffer).await {
            if count == 0 {
                break;
            }
            let Ok(mut state) = output.lock() else {
                break;
            };
            let remaining = MAX_OUTPUT.saturating_sub(state.bytes.len());
            state
                .bytes
                .extend_from_slice(&buffer[..count.min(remaining)]);
            state.overflow |= count > remaining;
        }
    });
}

pub(super) struct ServeProcess {
    system: SystemTailscaleHttps,
    node: TailscaleHttpsNode,
    port: u16,
    child: Child,
    output: Arc<Mutex<Output>>,
}

impl ServeProcess {
    pub(super) fn spawn(
        system: SystemTailscaleHttps,
        node: TailscaleHttpsNode,
        port: u16,
    ) -> Result<Self, Error> {
        let mut command = Command::new(&system.worker);
        command
            .arg("--tailscale-serve-worker")
            .arg(system.cli())
            .arg(port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_background_tokio_command(&mut command);
        let mut child = command.spawn().map_err(|_| Error::Unavailable)?;
        let output = Arc::new(Mutex::new(Output::default()));
        collect(
            child.stdout.take().ok_or(Error::Unavailable)?,
            Arc::clone(&output),
        );
        collect(
            child.stderr.take().ok_or(Error::Unavailable)?,
            Arc::clone(&output),
        );
        Ok(Self {
            system,
            node,
            port,
            child,
            output,
        })
    }
}

impl Drop for ServeProcess {
    fn drop(&mut self) {
        // EOF is the worker's shutdown signal, including when the parent Service is killed.
        // Do not kill the worker before it has reaped the CLI it owns.
        self.child.stdin.take();
    }
}

#[async_trait::async_trait]
impl TailscaleServeLease for ServeProcess {
    async fn check(&mut self) -> Result<TailscaleServeProgress, Error> {
        let authorization = {
            let output = self.output.lock().map_err(|_| Error::InvalidState)?;
            if output.overflow {
                return Err(Error::InvalidState);
            }
            authorization_url(&output.bytes)
        };
        if self
            .child
            .try_wait()
            .map_err(|_| Error::Unavailable)?
            .is_some()
        {
            return Err(Error::Unavailable);
        }
        if self.system.node().await? != self.node {
            return Err(Error::Unavailable);
        }
        if exact_foreground(&self.system.config().await?, &self.node, self.port)? {
            Ok(TailscaleServeProgress::Configured)
        } else if let Some(url) = authorization {
            Ok(TailscaleServeProgress::AuthorizationRequired(url))
        } else {
            Ok(TailscaleServeProgress::Starting)
        }
    }
}

/// Resolves when this process is asked to stop. Handlers are installed before this returns.
#[cfg(unix)]
fn termination_signal() -> Result<impl Future<Output = ()>, Error> {
    use tokio::signal::unix::{SignalKind, signal};
    let listen = |kind| signal(kind).map_err(|_| Error::Unavailable);
    let mut terminate = listen(SignalKind::terminate())?;
    let mut interrupt = listen(SignalKind::interrupt())?;
    let mut hangup = listen(SignalKind::hangup())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
            _ = hangup.recv() => {}
        }
    })
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn termination_signal() -> Result<impl Future<Output = ()>, Error> {
    Ok(std::future::pending())
}

/// Runs only the Serve child owned by this worker, until the parent pipe closes or the worker is
/// told to terminate. Either way the child is stopped first, so it cannot keep holding the port.
/// # Errors
/// Rejects invalid ports, child startup/wait failures, and unsuccessful CLI exits.
pub async fn run_tailscale_serve_worker(cli: &Path, port: u16) -> Result<(), Error> {
    if port == 0 {
        return Err(Error::InvalidState);
    }
    let mut command = Command::new(cli);
    command
        .args(["serve", "--bg=false", "--https=443"])
        .arg(format!("http://127.0.0.1:{port}"))
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    configure_tailscale_cli_command(&mut command);
    let terminated = termination_signal()?;
    let mut child = command.spawn().map_err(|_| Error::Unavailable)?;
    let (closed, receiver) = tokio::sync::oneshot::channel();
    // A dedicated thread avoids leaving a blocking tokio stdin task during runtime shutdown.
    std::thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0; 1]);
        let _ = closed.send(());
    });
    tokio::select! {
        result = child.wait() => {
            if result.map_err(|_| Error::Unavailable)?.success() { Ok(()) }
            else { Err(Error::Unavailable) }
        }
        _ = receiver => {
            child.kill().await.map_err(|_| Error::Unavailable)?;
            Ok(())
        }
        () = terminated => {
            child.kill().await.map_err(|_| Error::Unavailable)?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cli_output_read_is_bounded() {
        let bytes = vec![b'x'; usize::try_from(MAX_JSON).unwrap() + 1];
        assert_eq!(
            bounded_read(bytes.as_slice()).await,
            Err(Error::InvalidState)
        );
        assert_eq!(bounded_read(b"{}".as_slice()).await.unwrap(), b"{}");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn cli_json_does_not_depend_on_a_terminal_launch_environment() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let cli = directory.path().join("tailscale");
        std::fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$TAILSCALE_BE_CLI\" = true ]; then printf '{}'; else printf 'The Tailscale GUI failed to start'; fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            json_command(&cli, &["status", "--json", "--peers=false"]).await,
            Ok(serde_json::json!({}))
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn cli_json_timeout_and_invalid_output_fail_closed() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let cli = directory.path().join("tailscale");
        for source in ["#!/bin/sh\nprintf not-json\n", "#!/bin/sh\nexec sleep 30\n"] {
            std::fs::write(&cli, source).unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(json_command(&cli, &[]).await.is_err());
        }
    }
}
