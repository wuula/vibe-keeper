//! ADR0385 user-owned Cloudflare relay: credentials, deployment and the outbound gateway route.
//!
//! The relay identity, the Worker's desktop token and the Cloudflare API token are stored only
//! through the platform credential store. Settings in `SQLite` keep the host and intent.

pub(super) mod cloudflare;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use tokio::sync::watch;
use vibe_platform::{CredentialKey, PlatformErrorCode, SecretBytes};
use vibe_protocol::{AccessRelayState, AccessRelayStatus, ErrorCode};
use vibe_remote::{
    RemoteGateway, RemotePolicy,
    relay::{RelayClient, RelayEndpoint, RelayIdentity, RelayState},
};
use vibe_storage::{RelaySettings, RemoteAccessRepository};
use zeroize::Zeroizing;

use super::{
    AccessConfigureResult, ApiError, RemoteRuntime, ServiceError, ServiceState, decode_receipt,
    internal_error, storage_api_error, web_assets,
};

const IDENTITY_KEY: &str = "relay.identity";
const DESKTOP_TOKEN_KEY: &str = "relay.desktop-token";
const API_TOKEN_KEY: &str = "relay.cloudflare-api-token";

/// The running outbound relay route, if any.
#[derive(Default)]
pub(super) struct RelayRuntime {
    task: Option<tokio::task::JoinHandle<()>>,
    stop: Option<watch::Sender<bool>>,
    state: Option<watch::Receiver<RelayState>>,
    gateway: Option<RemoteGateway>,
    url: Option<String>,
    pub(super) has_api_token: bool,
}

impl Drop for RelayRuntime {
    fn drop(&mut self) {
        if let Some(gateway) = self.gateway.take() {
            gateway.shutdown();
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl RelayRuntime {
    pub(super) async fn clear(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.send_replace(true);
        }
        if let Some(gateway) = self.gateway.take() {
            gateway.shutdown();
        }
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
        self.state = None;
        self.url = None;
    }

    fn live_state(&self) -> AccessRelayState {
        match self.state.as_ref().map(|state| *state.borrow()) {
            None | Some(RelayState::Stopped) => AccessRelayState::Off,
            Some(RelayState::Connecting) => AccessRelayState::Connecting,
            Some(RelayState::Connected) => AccessRelayState::Connected,
            Some(RelayState::Unauthorized) => AccessRelayState::Unauthorized,
            Some(RelayState::Offline) => AccessRelayState::Offline,
        }
    }

    pub(super) fn connected(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
            && self.live_state() == AccessRelayState::Connected
    }

    pub(super) fn status(&self, settings: &RelaySettings) -> AccessRelayStatus {
        AccessRelayStatus {
            enabled: settings.enabled,
            state: if settings.enabled {
                self.live_state()
            } else {
                AccessRelayState::Off
            },
            host: settings.host.clone(),
            url: self.url.clone().filter(|_| settings.enabled),
            custom_domain: settings.custom_domain.clone(),
            has_api_token: self.has_api_token,
        }
    }
}

fn key(name: &str) -> CredentialKey {
    CredentialKey::parse(name).expect("static relay credential keys are valid")
}

fn relay_error(message: &'static str, retryable: bool) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message, retryable)
}

fn deploy_error(error: cloudflare::DeployError, locale: vibe_protocol::Locale) -> ApiError {
    use cloudflare::DeployError;
    use vibe_i18n::relay as text;
    match error {
        DeployError::InvalidToken => relay_error(text::token_invalid(locale), false),
        DeployError::NoAccount => relay_error(text::no_account(locale), false),
        DeployError::NoSubdomain => relay_error(text::no_subdomain(locale), false),
        DeployError::ZoneNotFound => relay_error(text::zone_not_found(locale), false),
        DeployError::Rejected => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            text::rejected(locale),
            true,
        ),
        DeployError::Unreachable => ApiError::new(
            ErrorCode::CapabilityUnavailable,
            text::unreachable(locale),
            true,
        ),
    }
}

fn random_token() -> Result<Zeroizing<String>, ApiError> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(bytes.as_mut()).map_err(|_| internal_error())?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_ref())))
}

/// Fingerprint stored in the operation receipt: never the API token itself.
#[derive(serde::Serialize)]
struct DeployFingerprint<'a> {
    operation_id: vibe_protocol::OperationId,
    new_token: bool,
    custom_domain: Option<&'a str>,
    reset_identity: bool,
}

impl ServiceState {
    async fn load_secret(&self, name: &str) -> Result<Option<SecretBytes>, ServiceError> {
        match self.credentials.load(&key(name)).await {
            Ok(secret) => Ok(Some(secret)),
            Err(error) if error.code == PlatformErrorCode::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn store_secret(&self, name: &str, value: &[u8]) -> Result<(), ServiceError> {
        let secret = SecretBytes::new(value.to_vec())?;
        self.credentials.store(&key(name), &secret).await?;
        Ok(())
    }

    async fn relay_identity(&self, reset: bool) -> Result<RelayIdentity, ServiceError> {
        if !reset && let Some(secret) = self.load_secret(IDENTITY_KEY).await? {
            return RelayIdentity::from_secret_bytes(secret.expose_secret())
                .map_err(|_| ServiceError::RemoteConfiguration);
        }
        let identity = RelayIdentity::generate().map_err(|_| ServiceError::RemoteConfiguration)?;
        self.store_secret(IDENTITY_KEY, &identity.secret_bytes())
            .await?;
        Ok(identity)
    }

    /// Starts (or restarts) the outbound relay route on a branch of the primary gateway.
    /// Failures leave the relay off without affecting other entries.
    pub(super) async fn start_relay_route(
        &self,
        remote: &mut RemoteRuntime,
        gateway: &RemoteGateway,
    ) -> Result<(), ServiceError> {
        remote.relay.clear().await;
        remote.relay.has_api_token = self.load_secret(API_TOKEN_KEY).await?.is_some();
        let settings = {
            let database = self
                .database
                .lock()
                .map_err(|_| ServiceError::RemoteConfiguration)?;
            RemoteAccessRepository::new(&database).relay()?
        };
        let (true, Some(host)) = (settings.enabled, settings.host) else {
            return Ok(());
        };
        let identity = self.relay_identity(false).await?;
        let token = self
            .load_secret(DESKTOP_TOKEN_KEY)
            .await?
            .ok_or(ServiceError::RemoteConfiguration)?;
        let token = Zeroizing::new(
            String::from_utf8(token.expose_secret().to_vec())
                .map_err(|_| ServiceError::RemoteConfiguration)?,
        );
        let endpoint = RelayEndpoint::new(&format!("wss://{host}"), token)
            .map_err(|_| ServiceError::RemoteConfiguration)?;
        let mut policy = RemotePolicy::loopback(host.clone(), format!("https://{host}"));
        policy.enabled = true;
        policy.secure_cookie_hosts.insert(host.clone());
        let branch = gateway
            .fork_with_policy(policy)
            .map_err(|_| ServiceError::RemoteConfiguration)?;
        remote.relay.url = Some(format!(
            "https://{host}/remote#vk1.{}",
            URL_SAFE_NO_PAD.encode(identity.public_bytes())
        ));
        let client = RelayClient::new(endpoint, identity, branch.router(), web_assets::WEB_ASSETS);
        remote.relay.state = Some(client.status());
        let (stop, stopped) = watch::channel(false);
        let mut shutdown = self.remote_shutdown.subscribe();
        remote.relay.task = Some(tokio::spawn(async move {
            tokio::select! { () = client.run(stopped) => {}, _ = shutdown.changed() => {} }
        }));
        remote.relay.stop = Some(stop);
        remote.relay.gateway = Some(branch);
        Ok(())
    }

    /// Re-applies relay settings the same way other entries do: rebuilding the routes starts or
    /// stops the loopback listener as needed and restarts the relay branch from settings.
    async fn apply_relay(&self) -> Result<(), ServiceError> {
        self.refresh_remote_routes().await
    }

    pub(super) async fn deploy_relay(
        &self,
        request: vibe_protocol::AccessRelayDeployRequest,
    ) -> Result<AccessConfigureResult, ApiError> {
        let _operation = self.remote_operations.lock().await;
        let custom_domain = request
            .custom_domain
            .as_deref()
            .map(|domain| domain.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|domain| !domain.is_empty());
        if let Some(result) = self.begin_or_replay(
            "access.relay.deploy",
            "remote_access",
            None,
            request.operation_id,
            &DeployFingerprint {
                operation_id: request.operation_id,
                new_token: request.api_token.is_some(),
                custom_domain: custom_domain.as_deref(),
                reset_identity: request.reset_identity,
            },
        )? {
            return decode_receipt(result);
        }
        let locale = self.locale();
        let outcome = async {
            use vibe_i18n::relay as text;
            if custom_domain
                .as_deref()
                .is_some_and(|domain| !cloudflare::valid_custom_domain(domain))
            {
                return Err(relay_error(text::domain_invalid(locale), false));
            }
            let api_token = match request.api_token.as_deref().map(str::trim) {
                Some(token)
                    if token.is_empty()
                        || token.len() > 256
                        || token.chars().any(char::is_whitespace) =>
                {
                    return Err(relay_error(text::token_invalid(locale), false));
                }
                Some(token) => Zeroizing::new(token.to_owned()),
                None => self
                    .load_secret(API_TOKEN_KEY)
                    .await
                    .map_err(|_| relay_error(text::credentials_unavailable(locale), false))?
                    .and_then(|secret| String::from_utf8(secret.expose_secret().to_vec()).ok())
                    .map(Zeroizing::new)
                    .ok_or_else(|| relay_error(text::token_required(locale), false))?,
            };
            self.relay_identity(request.reset_identity)
                .await
                .map_err(|_| relay_error(text::credentials_unavailable(locale), false))?;
            // The previous token stays valid until the new Worker accepted the rotated one.
            let desktop_token = random_token()?;
            let deployed = cloudflare::Cloudflare::new(api_token.clone())
                .map_err(|error| deploy_error(error, locale))?
                .deploy(&desktop_token, custom_domain.as_deref())
                .await
                .map_err(|error| deploy_error(error, locale))?;
            self.store_secret(DESKTOP_TOKEN_KEY, desktop_token.as_bytes())
                .await
                .map_err(|_| relay_error(text::credentials_unavailable(locale), false))?;
            if request.api_token.is_some() {
                self.store_secret(API_TOKEN_KEY, api_token.as_bytes())
                    .await
                    .map_err(|_| relay_error(text::credentials_unavailable(locale), false))?;
            }
            {
                let database = self.database.lock().map_err(|_| internal_error())?;
                let repository = RemoteAccessRepository::new(&database);
                let revision = repository.get().map_err(storage_api_error)?.revision;
                repository
                    .update_relay(
                        revision,
                        &RelaySettings {
                            enabled: true,
                            host: Some(deployed.host),
                            custom_domain,
                            account_id: Some(deployed.account_id),
                            worker_version: cloudflare::WORKER_VERSION,
                        },
                    )
                    .map_err(storage_api_error)?;
            }
            self.apply_relay()
                .await
                .map_err(|_| super::lan::unavailable())?;
            Ok(AccessConfigureResult {
                status: self.access_status().await?,
            })
        }
        .await;
        self.finish_conversation_action(request.operation_id, outcome)
    }

    pub(super) async fn configure_relay(
        &self,
        request: vibe_protocol::AccessRelayConfigureRequest,
    ) -> Result<AccessConfigureResult, ApiError> {
        let _operation = self.remote_operations.lock().await;
        if let Some(result) = self.begin_or_replay(
            "access.relay.configure",
            "remote_access",
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let locale = self.locale();
        let outcome = async {
            {
                let database = self.database.lock().map_err(|_| internal_error())?;
                let repository = RemoteAccessRepository::new(&database);
                let mut relay = repository.relay().map_err(storage_api_error)?;
                if request.enabled && relay.host.is_none() {
                    return Err(relay_error(vibe_i18n::relay::not_deployed(locale), false));
                }
                relay.enabled = request.enabled;
                repository
                    .update_relay(request.expected_revision, &relay)
                    .map_err(storage_api_error)?;
            }
            self.apply_relay()
                .await
                .map_err(|_| super::lan::unavailable())?;
            Ok(AccessConfigureResult {
                status: self.access_status().await?,
            })
        }
        .await;
        self.finish_conversation_action(request.operation_id, outcome)
    }
}

pub(super) fn relay_settings(database: &vibe_storage::Database) -> Result<RelaySettings, ApiError> {
    RemoteAccessRepository::new(database)
        .relay()
        .map_err(storage_api_error)
}
