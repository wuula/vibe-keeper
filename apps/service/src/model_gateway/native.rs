use super::{Entry, GatewayError, RunningGateway, Shared, TurnOutcome, TurnReceipt};
use axum::http::HeaderMap;
use sha2::{Digest, Sha256};
use std::{
    sync::{Arc, Mutex, Weak},
    time::Instant,
};
use tokio::sync::watch;
use vibe_integrations::{CODEX_ROUTING_VERSION, CodexRoutingIdentity};
use vibe_model_router::{TurnRequest, WireApi};
use zeroize::Zeroizing;

mod connection;
pub(super) use connection::{CONTROL_METHODS, ThreadHistory};
pub use connection::{
    CodexNativeCallback, CodexNativeEvent, CodexNativeProgress, CodexStdioConnection,
    NativeConnectionError,
};

#[derive(Clone)]
pub(super) enum Access {
    Turn(Arc<Entry>),
    Codex(Arc<CodexClient>),
}

impl Access {
    pub(super) fn alive(&self, now: Instant) -> bool {
        match self {
            Self::Turn(entry) => entry.expires > now && !*entry.revoked.borrow(),
            Self::Codex(client) => client.state.lock().is_ok_and(|state| !state.closed),
        }
    }

    pub(super) fn revoke(&self) {
        match self {
            Self::Turn(entry) => entry.revoke(),
            Self::Codex(client) => client.revoke(),
        }
    }

    pub(super) async fn resolve(
        &self,
        headers: &HeaderMap,
        api: WireApi,
    ) -> Result<Arc<Entry>, &'static str> {
        match self {
            Self::Turn(entry) => Ok(entry.clone()),
            Self::Codex(client) => {
                if api != WireApi::Responses
                    || headers.get_all("x-codex-turn-metadata").iter().count() != 1
                {
                    return Err("native_identity_required");
                }
                let identity = headers
                    .get("x-codex-turn-metadata")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|text| CodexRoutingIdentity::parse(CODEX_ROUTING_VERSION, text).ok())
                    .ok_or("native_identity_rejected")?;
                client.resolve(identity).await
            }
        }
    }
}

impl Shared {
    pub(super) fn insert_access(
        &self,
        access: Access,
    ) -> Result<([u8; 32], Zeroizing<String>), GatewayError> {
        let mut grants = self.grants.lock().map_err(|_| GatewayError::Unavailable)?;
        if *self.stopped.borrow() {
            return Err(GatewayError::Unavailable);
        }
        let now = Instant::now();
        grants.retain(|_, grant| {
            let alive = grant.alive(now);
            if !alive {
                grant.revoke();
            }
            alive
        });
        if grants.len() >= self.limits.grants {
            return Err(GatewayError::Capacity);
        }
        for _ in 0..3 {
            let token = Zeroizing::new(format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            ));
            let digest = Sha256::digest(token.as_bytes()).into();
            if grants.contains_key(&digest) {
                continue;
            }
            grants.insert(digest, access);
            return Ok((digest, token));
        }
        Err(GatewayError::Unavailable)
    }
}

struct Active {
    sequence: u64,
    identity: CodexRoutingIdentity,
    entry: Arc<Entry>,
}

struct Pending {
    sequence: u64,
    thread: uuid::Uuid,
    expires: Instant,
    entry: Arc<Entry>,
    waiting: bool,
}

#[derive(Default)]
struct ClientState {
    closed: bool,
    sequence: u64,
    last: Option<CodexRoutingIdentity>,
    current: Option<Active>,
    pending: Option<Pending>,
}

pub(super) struct CodexClient {
    catalog: Option<vibe_integrations::CodexRoutingCatalog>,
    state: Mutex<ClientState>,
    changed: watch::Sender<()>,
}

impl CodexClient {
    fn revoke(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            if let Some(pending) = state.pending.take() {
                pending.entry.revoke();
            }
            if let Some(active) = state.current.take() {
                active.entry.revoke();
            }
            self.changed.send_replace(());
        }
    }

    fn cancel_pending(&self, sequence: u64) {
        if let Ok(mut state) = self.state.lock()
            && state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.sequence == sequence)
        {
            if let Some(pending) = state.pending.take() {
                pending.entry.revoke();
            }
            self.changed.send_replace(());
        }
    }

    async fn resolve(
        self: &Arc<Self>,
        identity: CodexRoutingIdentity,
    ) -> Result<Arc<Entry>, &'static str> {
        // Subscribe before inspecting state: confirmation cannot be lost between check and await.
        let mut changed = self.changed.subscribe();
        let (sequence, expires) = {
            let mut state = self.state.lock().map_err(|_| "state_unavailable")?;
            if state.closed {
                return Err("native_turn_unconfirmed");
            }
            if let Some(current) = &state.current {
                return if current.identity == identity {
                    Ok(current.entry.clone())
                } else {
                    Err("native_identity_rejected")
                };
            }
            if state.last == Some(identity) {
                return Err("native_identity_rejected");
            }
            let pending = state
                .pending
                .as_mut()
                .filter(|pending| pending.thread == identity.thread)
                .ok_or("native_turn_unconfirmed")?;
            if pending.waiting {
                return Err("native_start_busy");
            }
            pending.waiting = true;
            (pending.sequence, pending.expires)
        };
        let _waiter = StartWaiter {
            client: Arc::downgrade(self),
            sequence,
        };
        loop {
            if Instant::now() >= expires {
                return Err("native_start_expired");
            }
            {
                let state = self.state.lock().map_err(|_| "state_unavailable")?;
                if state.closed {
                    return Err("native_turn_unconfirmed");
                }
                if let Some(current) = &state.current {
                    return if current.sequence == sequence && current.identity == identity {
                        Ok(current.entry.clone())
                    } else {
                        Err("native_identity_rejected")
                    };
                }
                if state
                    .pending
                    .as_ref()
                    .is_none_or(|pending| pending.sequence != sequence)
                {
                    return Err("native_turn_unconfirmed");
                }
            }
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(expires.into()) => return Err("native_start_expired"),
                result = changed.changed() => if result.is_err() { return Err("state_unavailable"); },
            }
        }
    }
}

/// Retained only by a verified native composition owner. Never log or persist its token.
/// Dropping the owner invalidates HTTP access and cancels the active logical turn.
pub struct CodexClientLease {
    owner: Weak<Shared>,
    client: Arc<CodexClient>,
    digest: [u8; 32],
    token: Zeroizing<String>,
}

impl std::fmt::Debug for CodexClientLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexClientLease([REDACTED])")
    }
}

impl RunningGateway {
    /// Creates an opt-in native client capability. This does not authorize any HTTP turn.
    /// # Errors
    /// Unknown client versions, stopped gateways or shared grant capacity fail closed.
    pub fn grant_codex_client(&self, version: &str) -> Result<CodexClientLease, GatewayError> {
        self.grant_codex_client_with_catalog(version, None)
    }

    pub(super) fn grant_codex_client_with_catalog(
        &self,
        version: &str,
        catalog: Option<vibe_integrations::CodexRoutingCatalog>,
    ) -> Result<CodexClientLease, GatewayError> {
        if version != CODEX_ROUTING_VERSION {
            return Err(GatewayError::InvalidNativeState);
        }
        let client = Arc::new(CodexClient {
            catalog,
            state: Mutex::new(ClientState::default()),
            changed: watch::channel(()).0,
        });
        let (digest, token) = self.shared.insert_access(Access::Codex(client.clone()))?;
        Ok(CodexClientLease {
            owner: Arc::downgrade(&self.shared),
            client,
            digest,
            token,
        })
    }
}

impl CodexClientLease {
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Registers one trusted start intent before sending turn/start to the owned native connection.
    /// This fixes routing policy but does not authorize an upstream request.
    /// # Errors
    /// Rejects invalid thread/protocol, overlapping starts, unavailable routing and closed clients.
    pub fn arm_turn(
        &self,
        thread: uuid::Uuid,
        request: &TurnRequest,
    ) -> Result<CodexStartLease, GatewayError> {
        self.arm_replay(thread, request, None)
    }

    pub(super) fn arm_replay(
        &self,
        thread: uuid::Uuid,
        request: &TurnRequest,
        expected: Option<super::replay::ReplayProof>,
    ) -> Result<CodexStartLease, GatewayError> {
        if thread.is_nil() || request.api != WireApi::Responses {
            return Err(GatewayError::InvalidNativeState);
        }
        let owner = self.owner.upgrade().ok_or(GatewayError::Unavailable)?;
        let mut state = self
            .client
            .state
            .lock()
            .map_err(|_| GatewayError::Unavailable)?;
        if state.closed || *owner.stopped.borrow() {
            return Err(GatewayError::Unavailable);
        }
        if state
            .pending
            .as_ref()
            .is_some_and(|pending| pending.expires <= Instant::now())
            && let Some(pending) = state.pending.take()
        {
            pending.entry.revoke();
        }
        if state.current.is_some() || state.pending.is_some() {
            return Err(GatewayError::InvalidNativeState);
        }
        let sequence = state
            .sequence
            .checked_add(1)
            .ok_or(GatewayError::InvalidNativeState)?;
        let entry = Entry::new_replay(&owner, request, self.client.catalog.clone(), expected)?;
        let expires = Instant::now()
            .checked_add(owner.limits.native_start_timeout)
            .ok_or(GatewayError::InvalidLimits)?
            .min(entry.expires);
        state.sequence = sequence;
        state.pending = Some(Pending {
            sequence,
            thread,
            expires,
            entry,
            waiting: false,
        });
        self.client.changed.send_replace(());
        Ok(CodexStartLease {
            client: Arc::downgrade(&self.client),
            sequence,
        })
    }

    /// Confirms one turn from this owner's authenticated native event stream, never from HTTP.
    /// The caller must reconcile native history, model/parameter capabilities and event ordering.
    /// # Errors
    /// Rejects protocol/identity mismatches, repeated starts and overlapping turns.
    pub fn begin_turn(
        &self,
        identity: CodexRoutingIdentity,
        request: &TurnRequest,
    ) -> Result<CodexTurnLease, GatewayError> {
        identity
            .validate()
            .map_err(|_| GatewayError::InvalidNativeState)?;
        if request.api != WireApi::Responses {
            return Err(GatewayError::InvalidNativeState);
        }
        let owner = self.owner.upgrade().ok_or(GatewayError::Unavailable)?;
        let mut state = self
            .client
            .state
            .lock()
            .map_err(|_| GatewayError::Unavailable)?;
        if state.closed || *owner.stopped.borrow() {
            return Err(GatewayError::Unavailable);
        }
        if state.current.is_some() || state.pending.is_some() || state.last == Some(identity) {
            return Err(GatewayError::InvalidNativeState);
        }
        let sequence = state
            .sequence
            .checked_add(1)
            .ok_or(GatewayError::InvalidNativeState)?;
        let entry = Entry::new(&owner, request, self.client.catalog.clone())?;
        state.sequence = sequence;
        state.last = Some(identity);
        state.current = Some(Active {
            sequence,
            identity,
            entry: entry.clone(),
        });
        Ok(CodexTurnLease {
            client: Arc::downgrade(&self.client),
            sequence,
            identity,
            entry,
        })
    }

    pub fn revoke(&self) {
        self.client.revoke();
        if let Some(owner) = self.owner.upgrade()
            && let Ok(mut grants) = owner.grants.lock()
        {
            grants.remove(&self.digest);
        }
    }
}

impl Drop for CodexClientLease {
    fn drop(&mut self) {
        self.revoke();
    }
}

struct StartWaiter {
    client: Weak<CodexClient>,
    sequence: u64,
}

impl Drop for StartWaiter {
    fn drop(&mut self) {
        if let Some(client) = self.client.upgrade() {
            client.cancel_pending(self.sequence);
        }
    }
}

/// One-shot trusted start intent. Drop cancels only its own pending generation.
/// The owner must retain it until an event from the owned native connection confirms the identity.
pub struct CodexStartLease {
    client: Weak<CodexClient>,
    sequence: u64,
}

impl std::fmt::Debug for CodexStartLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexStartLease([REDACTED])")
    }
}

impl CodexStartLease {
    /// Confirms the exact native event identity; HTTP cannot call this control API.
    /// # Errors
    /// Rejects expired/revoked intents, wrong threads, duplicate identities and stale generations.
    pub fn confirm(self, identity: CodexRoutingIdentity) -> Result<CodexTurnLease, GatewayError> {
        identity
            .validate()
            .map_err(|_| GatewayError::InvalidNativeState)?;
        let client = self.client.upgrade().ok_or(GatewayError::Unavailable)?;
        let mut state = client.state.lock().map_err(|_| GatewayError::Unavailable)?;
        if state.closed || state.current.is_some() || state.last == Some(identity) {
            return Err(GatewayError::InvalidNativeState);
        }
        let pending = state
            .pending
            .as_ref()
            .filter(|pending| {
                pending.sequence == self.sequence
                    && pending.thread == identity.thread
                    && pending.expires > Instant::now()
            })
            .ok_or(GatewayError::InvalidNativeState)?;
        let entry = pending.entry.clone();
        state.pending = None;
        state.last = Some(identity);
        state.current = Some(Active {
            sequence: self.sequence,
            identity,
            entry: entry.clone(),
        });
        client.changed.send_replace(());
        Ok(CodexTurnLease {
            client: Arc::downgrade(&client),
            sequence: self.sequence,
            identity,
            entry,
        })
    }
}

impl Drop for CodexStartLease {
    fn drop(&mut self) {
        if let Some(client) = self.client.upgrade() {
            client.cancel_pending(self.sequence);
        }
    }
}

pub struct CodexTurnLease {
    client: Weak<CodexClient>,
    sequence: u64,
    identity: CodexRoutingIdentity,
    entry: Arc<Entry>,
}

impl std::fmt::Debug for CodexTurnLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexTurnLease([REDACTED])")
    }
}

impl CodexTurnLease {
    pub(super) fn replay_proof(&self) -> Option<super::replay::ReplayProof> {
        self.entry.replay.lock().ok().and_then(|proof| *proof)
    }
    /// # Errors
    /// Fails closed if receipt state is unavailable.
    pub fn receipt(&self) -> Result<TurnReceipt, GatewayError> {
        self.entry.receipt()
    }

    /// Completes only the exact current native turn. An HTTP EOF is not a native completion.
    /// # Errors
    /// Stale identities/generations and success during an active HTTP exchange are rejected.
    pub fn finish(
        &self,
        identity: CodexRoutingIdentity,
        outcome: TurnOutcome,
    ) -> Result<TurnReceipt, GatewayError> {
        if identity != self.identity {
            return Err(GatewayError::InvalidNativeState);
        }
        let client = self.client.upgrade().ok_or(GatewayError::Unavailable)?;
        let mut state = client.state.lock().map_err(|_| GatewayError::Unavailable)?;
        if state.closed
            || !state.current.as_ref().is_some_and(|active| {
                active.sequence == self.sequence && Arc::ptr_eq(&active.entry, &self.entry)
            })
        {
            return Err(GatewayError::InvalidNativeState);
        }
        let receipt = self.entry.finish(outcome)?;
        state.current = None;
        Ok(receipt)
    }

    pub fn revoke(&self) {
        self.entry.revoke();
        if let Some(client) = self.client.upgrade()
            && let Ok(mut state) = client.state.lock()
            && state.current.as_ref().is_some_and(|active| {
                active.sequence == self.sequence && Arc::ptr_eq(&active.entry, &self.entry)
            })
        {
            state.current = None;
        }
    }
}

impl Drop for CodexTurnLease {
    fn drop(&mut self) {
        self.revoke();
    }
}
