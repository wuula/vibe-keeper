use std::{
    io::{Read, Write},
    process::ExitCode,
};

use vibe_protocol::{ComponentKind, HostStartupConfig, ReleaseMetadata};
use vibe_terminal_host::{HostProcessError, HostProcessServer};

const MAX_STARTUP_BYTES: u64 = 1024 * 1024;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    vibe_platform::install_panic_hook("vibe-terminal-host", env!("CARGO_PKG_VERSION"), None);
    if std::env::args().nth(1).as_deref() == Some(vibe_platform::CODEX_OBSERVE_ARGUMENT) {
        let arguments: Vec<_> = std::env::args_os().skip(2).collect();
        if let [path, event] = arguments.as_slice()
            && let Some(event) = event.to_str()
        {
            vibe_platform::run_owned_codex_observer(std::path::Path::new(path), event);
        }
        return ExitCode::SUCCESS;
    }
    if std::env::args().nth(1).as_deref() == Some(vibe_platform::CODEX_ENGINE_EXEC_ARGUMENT) {
        let arguments: Vec<String> = std::env::args().skip(2).collect();
        let Some((executable, rest)) = arguments.split_first() else {
            return ExitCode::FAILURE;
        };
        let _ = vibe_platform::exec_owned_codex_engine(std::path::Path::new(executable), rest);
        return ExitCode::FAILURE;
    }
    if std::env::args().nth(1).as_deref() == Some(vibe_terminal_host::BOOTSTRAP_HELPER_ARGUMENT) {
        let arguments = std::env::args().skip(2).collect();
        return vibe_terminal_host::run_helper(arguments).await;
    }
    let release_argument = std::env::args().nth(1);
    if matches!(
        release_argument.as_deref(),
        Some("--release-metadata" | "--release-smoke-hold")
    ) {
        let metadata =
            ReleaseMetadata::current(ComponentKind::TerminalHost, env!("CARGO_PKG_VERSION"));
        println!(
            "{}",
            serde_json::to_string(&metadata).expect("serialize release metadata")
        );
        if release_argument.as_deref() == Some("--release-smoke-hold") {
            loop {
                std::thread::park();
            }
        }
        return ExitCode::SUCCESS;
    }

    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("vibe-terminal-host failed: {error}");
            let mut source = std::error::Error::source(&error);
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), ProcessMainError> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(MAX_STARTUP_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ProcessMainError::StartupRead)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_STARTUP_BYTES {
        bytes.fill(0);
        return Err(ProcessMainError::StartupRead);
    }
    let startup: HostStartupConfig = match serde_json::from_slice(&bytes) {
        Ok(startup) => startup,
        Err(error) => {
            bytes.fill(0);
            return Err(error.into());
        }
    };
    bytes.fill(0);

    #[cfg(target_os = "macos")]
    let transport = {
        let endpoint = std::path::Path::new(&startup.endpoint);
        let root = endpoint.parent().ok_or(ProcessMainError::Endpoint)?;
        if let Some(state_root) = root.parent() {
            vibe_platform::set_crash_log_root(state_root.to_path_buf());
        }
        vibe_platform::macos::MacOsLocalTransport::new(root)?
    };
    #[cfg(target_os = "windows")]
    let transport = vibe_platform::windows::WindowsLocalTransport::for_current_user()?;

    let server = HostProcessServer::bind(&transport, startup).await?;
    let ready = serde_json::to_vec(server.ready())?;
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(&ready)
        .and_then(|()| stdout.write_all(b"\n"))
        .and_then(|()| stdout.flush())
        .map_err(|_| ProcessMainError::ReadyWrite)?;
    drop(stdout);
    server.run().await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum ProcessMainError {
    #[error("startup configuration could not be read")]
    StartupRead,
    #[cfg(target_os = "macos")]
    #[error("startup endpoint is invalid")]
    Endpoint,
    #[error("startup configuration is invalid")]
    Json(#[from] serde_json::Error),
    #[error("local IPC setup failed")]
    Platform(#[from] vibe_platform::PlatformError),
    #[error("terminal host process failed")]
    Host(#[from] HostProcessError),
    #[error("ready identity could not be written")]
    ReadyWrite,
}
