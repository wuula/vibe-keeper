use super::{Configuration, Failure, GatewayLease, Message, Phase, Status, publish};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::net::TcpListener;
use vibe_platform::{TailscaleHttps, TailscaleHttpsError};
use vibe_remote::{BindScope, RemoteGateway, RemotePolicy};
use vibe_storage::{Database, RemoteAccessRepository};

pub(super) fn failed(error: TailscaleHttpsError) -> Status {
    use TailscaleHttpsError as Error;
    let failure = match error {
        Error::Disconnected => Failure::Disconnected,
        Error::LoginRequired => Failure::LoginRequired,
        Error::DeviceApprovalRequired => Failure::DeviceApproval,
        Error::Conflict => Failure::PortConflict,
        Error::IdentityChanged => Failure::IdentityChanged,
        Error::InvalidState => Failure::StateUnreadable,
        Error::Unavailable | Error::TlsVerification => Failure::Unavailable,
    };
    Status::new(failure.phase(), Message::Http(failure))
}

pub(super) async fn serve(
    configuration: Configuration,
    database: &Mutex<Database>,
    platform: &dyn TailscaleHttps,
    gateway: &RemoteGateway,
    status: &Mutex<Status>,
) -> Result<(), TailscaleHttpsError> {
    use TailscaleHttpsError::{IdentityChanged, Unavailable};
    let node = platform.http_node().await?;
    let port = {
        let database = database.lock().map_err(|_| Unavailable)?;
        configuration.verify(&database)?;
        let repository = RemoteAccessRepository::new(&database);
        if !repository
            .confirm_tailscale_http_identity(&node.id, node.ipv4)
            .map_err(|_| Unavailable)?
        {
            return Err(IdentityChanged);
        }
        repository
            .tailscale_http_port()
            .map_err(|_| Unavailable)?
            .unwrap_or(0)
    };
    let listener = TcpListener::bind((node.ipv4, port))
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AddrInUse {
                TailscaleHttpsError::Conflict
            } else {
                Unavailable
            }
        })?;
    let address = listener.local_addr().map_err(|_| Unavailable)?;
    {
        let database = database.lock().map_err(|_| Unavailable)?;
        configuration.verify(&database)?;
        RemoteAccessRepository::new(&database)
            .save_tailscale_http_port(address.port())
            .map_err(|_| Unavailable)?;
    }
    let origin = format!("http://{address}");
    let mut policy = RemotePolicy::loopback(address.to_string(), &origin);
    policy.enabled = true;
    policy.bind_scope = BindScope::LocalNetwork;
    let gateway = gateway.fork_with_policy(policy).map_err(|_| Unavailable)?;
    let serving = gateway.clone();
    let _gateway = GatewayLease(gateway);
    let observe = async {
        loop {
            configuration.verify(&*database.lock().map_err(|_| Unavailable)?)?;
            if platform.http_node().await? != node {
                return Err(IdentityChanged);
            }
            let mut value = Status::new(Phase::Ready, Message::ReadyHttp);
            value.url = Some(origin.clone());
            value.verified_at = Some(Instant::now());
            publish(status, value);
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    };
    tokio::select! {
        result = observe => result,
        _ = serving.serve_with_web(listener, super::super::web_assets::WEB_ASSETS) => Err(Unavailable),
    }
}
