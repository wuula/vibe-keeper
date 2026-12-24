//! Opt-in, loopback-only model transport. No production terminal is enrolled automatically.
//! Trusted native composition must grant/finish a real user turn, retaining its lease through
//! all tool continuations. HTTP requests cannot establish or replace that identity.
pub(crate) mod catalog;
mod claude;
mod config;
mod http;
mod messages_replay;
pub use claude::{
    ClaudeRoutingControl, ClaudeRoutingError, ClaudeRoutingSession, ClaudeRoutingSpec,
    ClaudeTurnResult,
};
pub(crate) mod managed;
mod native;
mod native_launch;
pub use managed::{ManagedClaudeRequest, ManagedCodexRequest};
mod payload;
mod receipt;
mod replay;
mod server;
mod tui;
mod types;
pub use tui::{CodexTuiBridge, CodexTuiControl, CodexTuiError, CodexTuiStatus};

pub use native::{
    CodexClientLease, CodexNativeCallback, CodexNativeEvent, CodexNativeProgress, CodexStartLease,
    CodexStdioConnection, CodexTurnLease, NativeConnectionError,
};
pub use native_launch::{
    CodexJournalError, CodexJournaledConnection, CodexLaunchError, CodexLaunchSpec,
    PreparedCodexLaunch, StoppedCodexSession,
};
pub use receipt::{TransportPhase, TurnOutcome, TurnReceipt};
pub use types::*;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Instant,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use vibe_model_router::{Catalog, History, Router, Turn, TurnRequest, WireApi};
use zeroize::Zeroizing;

pub struct PreparedGateway {
    routing: Router,
    endpoints: HashMap<vibe_model_router::RouteId, ResolvedRoute>,
    client: reqwest::Client,
    limits: Limits,
}

impl PreparedGateway {
    fn new(
        catalog: Catalog,
        resolved: Vec<ResolvedRoute>,
        limits: Limits,
    ) -> Result<Self, GatewayError> {
        let limits = limits.validate()?;
        if resolved.len() != catalog.routes.len() {
            return Err(GatewayError::InvalidSnapshot);
        }
        let mut endpoints = HashMap::new();
        for route in resolved {
            if !catalog.routes.contains(&route.route)
                || route.route.model != route.connection.model()
                || endpoints.insert(route.route.id, route).is_some()
            {
                return Err(GatewayError::InvalidSnapshot);
            }
        }
        let routing = Router::new(catalog)?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .http1_only()
            .http1_max_headers(32)
            .connect_timeout(limits.idle_timeout.min(std::time::Duration::from_secs(10)))
            .read_timeout(limits.idle_timeout)
            .pool_max_idle_per_host(1)
            .pool_idle_timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|_| GatewayError::Unavailable)?;
        Ok(Self {
            routing,
            endpoints,
            client,
            limits,
        })
    }
}

struct Shared {
    routing: Router,
    endpoints: HashMap<vibe_model_router::RouteId, ResolvedRoute>,
    client: reqwest::Client,
    limits: Limits,
    host: String,
    grants: Mutex<HashMap<[u8; 32], native::Access>>,
    requests: Arc<Semaphore>,
    connections: Arc<Semaphore>,
    stopped: watch::Sender<bool>,
}

impl Shared {
    fn stop(&self) {
        self.stopped.send_replace(true);
        if let Ok(mut grants) = self.grants.lock() {
            for entry in grants.values() {
                entry.revoke();
            }
            grants.clear();
        }
    }
}

enum Slot {
    Ready(Turn),
    Busy,
    Finished,
}

struct Entry {
    catalog: Option<vibe_integrations::CodexRoutingCatalog>,
    slot: Mutex<Slot>,
    api: WireApi,
    required: vibe_model_router::Capabilities,
    pinned: bool,
    expires: Instant,
    revoked: watch::Sender<bool>,
    receipt: Mutex<TurnReceipt>,
    expected_replay: Option<replay::ReplayProof>,
    replay: Mutex<Option<replay::ReplayProof>>,
    messages: Option<MessagesHistory>,
}

struct MessagesHistory {
    expected: Option<messages_replay::Witness>,
    failed: watch::Sender<bool>,
    proof: Mutex<Option<messages_replay::Witness>>,
}

impl Entry {
    fn new(
        owner: &Shared,
        request: &TurnRequest,
        catalog: Option<vibe_integrations::CodexRoutingCatalog>,
    ) -> Result<Arc<Self>, GatewayError> {
        Self::new_replay(owner, request, catalog, None)
    }

    fn new_replay(
        owner: &Shared,
        request: &TurnRequest,
        catalog: Option<vibe_integrations::CodexRoutingCatalog>,
        expected_replay: Option<replay::ReplayProof>,
    ) -> Result<Arc<Self>, GatewayError> {
        let turn = owner.routing.begin(request)?;
        let (revoked, _) = watch::channel(false);
        Ok(Arc::new(Self {
            catalog,
            slot: Mutex::new(Slot::Ready(turn)),
            api: request.api,
            required: request.required,
            pinned: matches!(&request.history, History::Pinned(_)),
            expires: Instant::now()
                .checked_add(owner.limits.grant_ttl)
                .ok_or(GatewayError::InvalidLimits)?,
            revoked,
            receipt: Mutex::new(TurnReceipt::default()),
            expected_replay,
            replay: Mutex::new(None),
            messages: None,
        }))
    }

    fn revoke(&self) {
        self.revoked.send_replace(true);
        if let Ok(mut slot) = self.slot.lock() {
            *slot = Slot::Finished;
        }
        self.record_outcome(TurnOutcome::Cancelled);
    }
}

/// In-memory capability for exactly one trusted logical user turn. Never log or persist it.
pub struct TurnLease {
    owner: Weak<Shared>,
    entry: Arc<Entry>,
    digest: [u8; 32],
    token: Zeroizing<String>,
}

impl std::fmt::Debug for TurnLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TurnLease([REDACTED])")
    }
}

impl TurnLease {
    /// Returns bounded routing evidence without authentication or response content.
    /// # Errors
    /// A poisoned state lock fails closed.
    pub fn receipt(&self) -> Result<TurnReceipt, GatewayError> {
        self.entry.receipt()
    }

    /// Marks a verified native outcome. HTTP EOF alone never completes a user turn.
    /// # Errors
    /// Success is rejected while a request is in flight, or without a complete response.
    pub fn finish(&self, outcome: TurnOutcome) -> Result<TurnReceipt, GatewayError> {
        self.entry.finish(outcome)
    }

    /// The local adapter may use this as Bearer or (Messages only) x-api-key authentication.
    /// This is a capability secret, not a display value.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Revoke the logical turn, cancelling any active upstream request/stream.
    pub fn revoke(&self) {
        self.entry.revoke();
        if let Some(owner) = self.owner.upgrade()
            && let Ok(mut grants) = owner.grants.lock()
        {
            grants.remove(&self.digest);
        }
    }
}

impl Drop for TurnLease {
    fn drop(&mut self) {
        self.revoke();
    }
}

/// One shared listener. Dropping it revokes all grants and stops owned connection tasks.
pub struct RunningGateway {
    shared: Arc<Shared>,
    address: std::net::SocketAddr,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl RunningGateway {
    #[must_use]
    pub const fn address(&self) -> std::net::SocketAddr {
        self.address
    }

    /// Called only by trusted native composition, never by the model HTTP endpoint.
    ///
    /// # Errors
    /// Rejects stopped/over-capacity gateways, unknown history/targets and incompatible routes.
    pub fn grant_turn(&self, request: &TurnRequest) -> Result<TurnLease, GatewayError> {
        let owner = &self.shared;
        let entry = Entry::new(owner, request, None)?;
        let (digest, token) = owner.insert_access(native::Access::Turn(entry.clone()))?;
        Ok(TurnLease {
            owner: Arc::downgrade(owner),
            entry,
            digest,
            token,
        })
    }

    #[must_use]
    pub fn stats(&self) -> Stats {
        Stats {
            grants: self.shared.grants.lock().map_or(0, |grants| grants.len()),
            requests: self.shared.limits.requests - self.shared.requests.available_permits(),
            connections: self.shared.limits.connections
                - self.shared.connections.available_permits(),
        }
    }

    fn stop(&self) {
        self.shared.stop();
    }

    /// Stops only this component's listener/connections, revoking all of its turn capabilities.
    pub async fn shutdown(mut self) {
        self.stop();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for RunningGateway {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Exchange {
    entry: Arc<Entry>,
    turn: Option<Turn>,
    _permit: OwnedSemaphorePermit,
}

impl Exchange {
    fn take(entry: Arc<Entry>, permit: OwnedSemaphorePermit) -> Result<Self, &'static str> {
        let turn = {
            let mut slot = entry.slot.lock().map_err(|_| "state_unavailable")?;
            match &*slot {
                Slot::Busy => return Err("turn_busy"),
                Slot::Finished => return Err("turn_finished"),
                Slot::Ready(_) => {}
            }
            let Slot::Ready(turn) = std::mem::replace(&mut *slot, Slot::Busy) else {
                return Err("state_unavailable");
            };
            turn
        };
        Ok(Self {
            entry,
            turn: Some(turn),
            _permit: permit,
        })
    }

    fn ready(mut self) {
        if !*self.entry.revoked.borrow()
            && self.entry.expires > Instant::now()
            && let Ok(mut slot) = self.entry.slot.lock()
            && matches!(*slot, Slot::Busy)
            && let Some(turn) = self.turn.take()
        {
            if self.entry.response_finished().is_ok() {
                *slot = Slot::Ready(turn);
            } else {
                *slot = Slot::Finished;
                self.entry.record_outcome(TurnOutcome::Failed);
            }
        }
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        if self.turn.is_some()
            && let Ok(mut slot) = self.entry.slot.lock()
        {
            *slot = Slot::Finished;
            self.entry.record_outcome(TurnOutcome::Failed);
        }
    }
}

async fn cancelled(receiver: &mut watch::Receiver<bool>) {
    let _ = receiver.wait_for(|value| *value).await;
}

#[cfg(test)]
mod tests;
