use super::{GatewaySpec, Limits, ServiceServer, ServiceState, unavailable};
use crate::model_gateway::{
    ClaudeRoutingControl, ClaudeRoutingSession, ClaudeRoutingSpec, ClaudeTurnResult,
};
use std::sync::Arc;
use tokio::sync::Mutex;
use vibe_model_router::TurnRequest;
use vibe_protocol::{ApiError, ErrorCode};

pub struct ManagedClaudeRequest {
    pub gateway: GatewaySpec,
    pub limits: Limits,
    pub native: ClaudeRoutingSpec,
}
impl std::fmt::Debug for ManagedClaudeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ManagedClaudeRequest([REDACTED])")
    }
}
pub(super) struct Session {
    pub(super) control: ClaudeRoutingControl,
    pub(super) owner: Arc<Mutex<Option<ClaudeRoutingSession>>>,
    pub(super) product: Option<super::product_claude::Product>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.control.stop();
    }
}
impl Session {
    pub(super) async fn stop(self) {
        self.control.stop();
        // The active run wakes independently of this lock and reaps its child before releasing it.
        let mut owner = self.owner.lock().await;
        if let Some(session) = owner.take() {
            let _ = session.shutdown().await;
        }
    }
}
impl ServiceServer {
    /// Starts a fresh explicitly routed Claude SDK owner; no original TUI or external UUID is enrolled.
    /// # Errors
    /// Changed snapshots, unsafe source/version/files and closed/capacity-limited owners refuse.
    pub async fn start_managed_claude(
        &self,
        request: ManagedClaudeRequest,
    ) -> Result<uuid::Uuid, ApiError> {
        self.state.start_managed_claude(request).await
    }
    /// Runs only a Service-owned session, keeping its entire native tool chain on one turn lease.
    /// # Errors
    /// Unknown completion never grants permission to retry the input.
    pub async fn run_managed_claude(
        &self,
        session: uuid::Uuid,
        prompt: &str,
        routing: &TurnRequest,
    ) -> Result<ClaudeTurnResult, ApiError> {
        let owner = {
            let runtime = self.state.managed_routing.lock().await;
            let session = runtime.claude.get(&session).ok_or_else(unavailable)?;
            if session.product.is_some() {
                return Err(unavailable());
            }
            session.owner.clone()
        };
        let mut owner = owner.try_lock().map_err(|_| {
            ApiError::new(
                ErrorCode::Conflict,
                "Claude routing session already has an active turn",
                false,
            )
        })?;
        let result = owner
            .as_mut()
            .ok_or_else(unavailable)?
            .run_turn(prompt, routing)
            .await;
        result.map_err(|error| match error {
            crate::model_gateway::ClaudeRoutingError::InvalidPlan => {
                crate::invalid_request("Claude routing turn parameters are incompatible")
            }
            _ => ApiError::new(
                ErrorCode::OutcomeUnknown,
                "Claude routing turn completion was not confirmed; input will not be replayed",
                false,
            ),
        })
    }
    /// Stops one exact Service-owned session and awaits its active native child.
    /// # Errors
    /// Unknown/already removed session IDs grant no action.
    pub async fn stop_managed_claude(&self, session: uuid::Uuid) -> Result<(), ApiError> {
        let mut runtime = self.state.managed_routing.lock().await;
        let session = runtime.claude.remove(&session).ok_or_else(unavailable)?;
        session.stop().await;
        if runtime.active_count() == 0
            && let Some(snapshot) = runtime.snapshot.take()
            && let Ok(gateway) = Arc::try_unwrap(snapshot.gateway)
        {
            gateway.shutdown().await;
        }
        Ok(())
    }
}
impl ServiceState {
    pub(super) async fn start_managed_claude(
        &self,
        request: ManagedClaudeRequest,
    ) -> Result<uuid::Uuid, ApiError> {
        if !request.native.trust_directory {
            return Err(crate::invalid_request(
                "explicit directory trust is required for managed routing",
            ));
        }
        let mut runtime = self.managed_routing.lock().await;
        if runtime.closed || *self.managed_routing_stop.borrow() {
            return Err(unavailable());
        }
        runtime.prune().await;
        if runtime.active_count() >= 16 {
            return Err(unavailable());
        }
        let gateway = runtime
            .gateway(self, request.gateway, request.limits)
            .await?;
        let result = async {
            let path = self
                .database
                .lock()
                .map_err(|_| crate::internal_error())?
                .path()
                .ok_or_else(unavailable)?
                .to_owned();
            let database = tokio::task::spawn_blocking(move || vibe_storage::Database::open(path))
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?;
            gateway
                .prepare_claude_session(self.model_config_files.clone(), request.native, database)
                .await
                .map_err(|_| unavailable())
        }
        .await;
        drop(gateway);
        if let Ok(owner) = result {
            let owner = owner.with_owner_stop(self.managed_routing_stop.subscribe());
            let id = owner.session_id().ok_or_else(unavailable)?;
            runtime.claude.insert(
                id,
                Session {
                    control: owner.control(),
                    product: None,
                    owner: Arc::new(Mutex::new(Some(owner))),
                },
            );
            Ok(id)
        } else {
            if runtime.active_count() == 0
                && let Some(snapshot) = runtime.snapshot.take()
                && let Ok(gateway) = Arc::try_unwrap(snapshot.gateway)
            {
                gateway.shutdown().await;
            }
            Err(unavailable())
        }
    }
}
