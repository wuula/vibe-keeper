use std::process::ExitCode;
use std::sync::Arc;

use vibe_protocol::{ComponentKind, ReleaseMetadata};
use vibe_service::{ServiceConfig, ServiceError, ServiceServer};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    vibe_platform::install_panic_hook(
        "vibe-service",
        env!("CARGO_PKG_VERSION"),
        ServiceConfig::for_current_user()
            .ok()
            .map(|config| config.state_root().to_path_buf()),
    );
    if std::env::args().nth(1).as_deref() == Some("--tailscale-serve-worker") {
        let args: Vec<_> = std::env::args_os().collect();
        if args.len() != 4 {
            return ExitCode::FAILURE;
        }
        let Some(port) = args[3].to_str().and_then(|v| v.parse::<u16>().ok()) else {
            return ExitCode::FAILURE;
        };
        return match vibe_platform::run_tailscale_serve_worker(std::path::Path::new(&args[2]), port)
            .await
        {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::args().nth(1).as_deref() == Some("--release-metadata") {
        let metadata = ReleaseMetadata::current(ComponentKind::Service, env!("CARGO_PKG_VERSION"));
        println!(
            "{}",
            serde_json::to_string(&metadata).expect("serialize release metadata")
        );
        return ExitCode::SUCCESS;
    }
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("vibe-service failed: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), ServiceError> {
    let config = ServiceConfig::for_current_user()?;
    #[cfg(target_os = "macos")]
    let transport = vibe_platform::macos::MacOsLocalTransport::new(config.ipc_root())?;
    #[cfg(target_os = "windows")]
    let transport = vibe_platform::windows::WindowsLocalTransport::for_current_user()?;
    ServiceServer::bind(Arc::new(transport), &config)
        .await?
        .run()
        .await
}
