//! One explicit Tailscale transport. Status is evidence, enabled is saved intent.
mod http;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use vibe_i18n::access as text;
use vibe_platform::{TailscaleHttps, TailscaleHttpsError, TailscaleServeProgress};
use vibe_protocol::Locale;
use vibe_protocol::{
    AccessTailscaleMode as Mode, AccessTailscaleState as Phase, AccessTailscaleStatus, Revision,
};
use vibe_remote::{RemoteGateway, RemotePolicy};
use vibe_storage::{Database, RemoteAccessRepository};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Configuration {
    pub(super) mode: Mode,
    pub(super) revision: Revision,
}

impl Configuration {
    fn verify(self, database: &Database) -> Result<(), TailscaleHttpsError> {
        let repository = RemoteAccessRepository::new(database);
        let current = (|| -> Result<bool, vibe_storage::StorageError> {
            Ok(repository.tailscale_enabled()?
                && repository.tailscale_mode()? == self.mode
                && repository.tailscale_revision()? == self.revision)
        })()
        .map_err(|_| TailscaleHttpsError::Unavailable)?;
        if current {
            Ok(())
        } else {
            Err(TailscaleHttpsError::Unavailable)
        }
    }
}

const fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Https => "HTTPS",
        Mode::Http => "HTTP",
    }
}

/// A locale-neutral reason for the current transport state. Rendering happens per client so the
/// background worker never has to know anyone's interface language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    Disconnected,
    LoginRequired,
    DeviceApproval,
    PortConflict,
    TlsPending,
    IdentityChanged,
    StateUnreadable,
    Unavailable,
}

impl Failure {
    pub(super) fn from_https(error: TailscaleHttpsError) -> Self {
        match error {
            TailscaleHttpsError::Disconnected => Self::Disconnected,
            TailscaleHttpsError::LoginRequired => Self::LoginRequired,
            TailscaleHttpsError::DeviceApprovalRequired => Self::DeviceApproval,
            TailscaleHttpsError::Conflict => Self::PortConflict,
            TailscaleHttpsError::TlsVerification => Self::TlsPending,
            TailscaleHttpsError::IdentityChanged => Self::IdentityChanged,
            TailscaleHttpsError::InvalidState => Self::StateUnreadable,
            TailscaleHttpsError::Unavailable => Self::Unavailable,
        }
    }

    pub(super) const fn phase(self) -> Phase {
        if matches!(self, Self::PortConflict) {
            Phase::Conflict
        } else {
            Phase::Unavailable
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Message {
    Disabled,
    CheckStopped,
    Unconfirmed,
    Connecting(Mode),
    CertificatePreparing,
    AuthorizationRequired,
    Ready,
    ReadyHttp,
    MigrationPending,
    UpdatingMode,
    Https(Failure),
    Http(Failure),
}

impl Message {
    pub(super) fn render(self, locale: Locale) -> String {
        use Failure as F;
        match self {
            Self::Disabled => text::disabled(locale).to_owned(),
            Self::CheckStopped => text::check_stopped(locale).to_owned(),
            Self::Unconfirmed => text::unconfirmed(locale).to_owned(),
            Self::Connecting(mode) => text::connecting(locale).replace("{}", mode_label(mode)),
            Self::CertificatePreparing => text::certificate_preparing(locale).to_owned(),
            Self::AuthorizationRequired => text::authorization_required(locale).to_owned(),
            Self::Ready => text::ready(locale).to_owned(),
            Self::ReadyHttp => text::http_ready(locale).to_owned(),
            Self::MigrationPending => text::migration_pending(locale).to_owned(),
            Self::UpdatingMode => text::updating_mode(locale).to_owned(),
            Self::Https(failure) => match failure {
                F::Disconnected => text::disconnected(locale),
                F::LoginRequired => text::login_required(locale),
                F::DeviceApproval => text::device_approval(locale),
                F::PortConflict => text::port_conflict(locale),
                F::TlsPending => text::tls_pending(locale),
                F::IdentityChanged => text::identity_changed(locale),
                F::StateUnreadable => text::state_unreadable(locale),
                F::Unavailable => text::https_failed(locale),
            }
            .to_owned(),
            Self::Http(failure) => match failure {
                F::Disconnected => text::http_disconnected(locale),
                F::LoginRequired => text::http_login_required(locale),
                F::DeviceApproval => text::http_device_approval(locale),
                F::PortConflict => text::http_port_conflict(locale),
                F::IdentityChanged => text::http_identity_changed(locale),
                F::StateUnreadable => text::http_state_unreadable(locale),
                F::TlsPending | F::Unavailable => text::http_failed(locale),
            }
            .to_owned(),
        }
    }
}

#[derive(Clone)]
pub(super) struct Status {
    state: Phase,
    message: Message,
    authorization_url: Option<String>,
    pub(super) url: Option<String>,
    verified_at: Option<Instant>,
}

impl Default for Status {
    fn default() -> Self {
        Self::new(Phase::Disabled, Message::Disabled)
    }
}

impl Status {
    pub(super) fn new(state: Phase, message: Message) -> Self {
        Self {
            state,
            message,
            authorization_url: None,
            url: None,
            verified_at: None,
        }
    }

    /// Build the protocol value for one client's interface language.
    pub(super) fn rendered(&self, locale: Locale) -> AccessTailscaleStatus {
        AccessTailscaleStatus {
            state: self.state,
            message: self.message.render(locale),
            authorization_url: self.authorization_url.clone(),
        }
    }

    pub(super) fn snapshot(&self, task_live: bool) -> Self {
        if !task_live && !matches!(self.state, Phase::Disabled | Phase::MigrationRequired) {
            return Self::new(Phase::Unavailable, Message::CheckStopped);
        }
        if self.state == Phase::Ready
            && (!task_live
                || self
                    .verified_at
                    .is_none_or(|v| v.elapsed() > Duration::from_secs(25)))
        {
            Self::new(Phase::Unavailable, Message::Unconfirmed)
        } else {
            self.clone()
        }
    }
}

fn publish(target: &Mutex<Status>, value: Status) {
    if let Ok(mut target) = target.lock() {
        *target = value;
    }
}

fn failed(error: TailscaleHttpsError, mode: Mode) -> Status {
    if mode == Mode::Http {
        return http::failed(error);
    }
    let failure = Failure::from_https(error);
    Status::new(failure.phase(), Message::Https(failure))
}

struct GatewayLease(RemoteGateway);
impl Drop for GatewayLease {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

pub(super) fn launch(
    configuration: Configuration,
    database: Arc<Mutex<Database>>,
    platform: Arc<dyn TailscaleHttps>,
    gateway: RemoteGateway,
    status: Arc<Mutex<Status>>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if *shutdown.borrow() {
            return;
        }
        let run = async {
            loop {
                publish(
                    &status,
                    Status::new(Phase::Starting, Message::Connecting(configuration.mode)),
                );
                let result = match configuration.mode {
                    Mode::Https => {
                        serve(
                            configuration,
                            &database,
                            platform.as_ref(),
                            &gateway,
                            &status,
                        )
                        .await
                    }
                    Mode::Http => {
                        http::serve(
                            configuration,
                            &database,
                            platform.as_ref(),
                            &gateway,
                            &status,
                        )
                        .await
                    }
                };
                if let Err(error) = result {
                    publish(&status, failed(error, configuration.mode));
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        };
        tokio::select! { () = run => {}, _ = shutdown.changed() => {} }
    })
}

async fn serve(
    configuration: Configuration,
    database: &Mutex<Database>,
    platform: &dyn TailscaleHttps,
    gateway: &RemoteGateway,
    status: &Mutex<Status>,
) -> Result<(), TailscaleHttpsError> {
    use TailscaleHttpsError::Unavailable;
    let node = platform.node().await?;
    let port = {
        let database = database.lock().map_err(|_| Unavailable)?;
        configuration.verify(&database)?;
        let repository = RemoteAccessRepository::new(&database);
        if !repository
            .confirm_tailscale_identity(&node.id, &node.dns_name)
            .map_err(|_| Unavailable)?
        {
            return Err(TailscaleHttpsError::IdentityChanged);
        }
        repository
            .tailscale_upstream_port()
            .map_err(|_| Unavailable)?
            .unwrap_or(0)
    };
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|_| Unavailable)?;
    let port = listener.local_addr().map_err(|_| Unavailable)?.port();
    {
        let database = database.lock().map_err(|_| Unavailable)?;
        configuration.verify(&database)?;
        RemoteAccessRepository::new(&database)
            .save_tailscale_upstream_port(port)
            .map_err(|_| Unavailable)?;
    }
    let mut policy = RemotePolicy::loopback(&node.dns_name, node.origin());
    policy.enabled = true;
    policy.secure_cookies = true;
    let gateway = gateway.fork_with_policy(policy).map_err(|_| Unavailable)?;
    let nonce = uuid::Uuid::new_v4().to_string();
    let path = format!("/vibe-https-check-{nonce}");
    let answer = nonce.clone();
    let router = gateway
        .router_with_web(super::web_assets::WEB_ASSETS)
        .route(
            &path,
            axum::routing::get(move || {
                let answer = answer.clone();
                async move { answer }
            }),
        );
    let _gateway = GatewayLease(gateway);
    let observe = async {
        let mut lease = platform.start(&node, port).await?;
        let started = Instant::now();
        loop {
            configuration.verify(&*database.lock().map_err(|_| Unavailable)?)?;
            match lease.check().await? {
                TailscaleServeProgress::Starting => {
                    if started.elapsed() > Duration::from_secs(90) {
                        return Err(Unavailable);
                    }
                    publish(
                        status,
                        Status::new(Phase::Starting, Message::CertificatePreparing),
                    );
                }
                TailscaleServeProgress::AuthorizationRequired(url) => {
                    if !vibe_platform::valid_tailscale_authorization_url(&url) {
                        return Err(Unavailable);
                    }
                    let mut value =
                        Status::new(Phase::AuthorizationRequired, Message::AuthorizationRequired);
                    value.authorization_url = Some(url);
                    publish(status, value);
                }
                TailscaleServeProgress::Configured => {
                    platform.probe(&node, &path, &nonce).await?;
                    // Reject a changed route/node even if the previous TLS probe succeeded late.
                    if lease.check().await? != TailscaleServeProgress::Configured {
                        return Err(Unavailable);
                    }
                    let mut value = Status::new(Phase::Ready, Message::Ready);
                    value.url = Some(node.origin());
                    value.verified_at = Some(Instant::now());
                    publish(status, value);
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    };
    tokio::select! {
        result = observe => result,
        _ = axum::serve(listener, router) => Err(Unavailable),
    }
}
