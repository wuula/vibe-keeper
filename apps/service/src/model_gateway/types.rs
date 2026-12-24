use std::time::Duration;
use vibe_integrations::GatewayConnection;
use vibe_model_router::{Capabilities, FunctionBinding, Group, Route, RouteId};
use vibe_protocol::{ModelConfigSelection, ToolKind};

/// Internal trusted control plane, never deserialized from the model HTTP endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteSpec {
    pub id: RouteId,
    pub config: ModelConfigSelection,
    pub tool: ToolKind,
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewaySpec {
    pub routes: Vec<RouteSpec>,
    pub groups: Vec<Group>,
    pub bindings: Vec<FunctionBinding>,
    pub max_concurrent_turns: usize,
}

pub(super) struct ResolvedRoute {
    pub route: Route,
    pub connection: GatewayConnection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub connections: usize,
    pub requests: usize,
    pub grants: usize,
    pub request_bytes: usize,
    pub error_bytes: usize,
    pub response_bytes: usize,
    pub grant_ttl: Duration,
    pub request_timeout: Duration,
    pub idle_timeout: Duration,
    pub body_timeout: Duration,
    pub header_timeout: Duration,
    pub native_start_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 32,
            requests: 8,
            grants: 16,
            request_bytes: 512 * 1024,
            error_bytes: 16 * 1024,
            response_bytes: 32 * 1024 * 1024,
            grant_ttl: Duration::from_secs(900),
            request_timeout: Duration::from_secs(180),
            idle_timeout: Duration::from_secs(45),
            body_timeout: Duration::from_secs(10),
            header_timeout: Duration::from_secs(5),
            native_start_timeout: Duration::from_secs(5),
        }
    }
}

impl Limits {
    pub(super) fn validate(self) -> Result<Self, GatewayError> {
        if !(1..=64).contains(&self.connections)
            || !(1..=64).contains(&self.requests)
            || !(1..=64).contains(&self.grants)
            || !(1..=2 * 1024 * 1024).contains(&self.request_bytes)
            || !(1..=64 * 1024).contains(&self.error_bytes)
            || !(1..=64 * 1024 * 1024).contains(&self.response_bytes)
            || [
                self.grant_ttl,
                self.request_timeout,
                self.idle_timeout,
                self.body_timeout,
                self.header_timeout,
                self.native_start_timeout,
            ]
            .iter()
            .any(Duration::is_zero)
            || self.grant_ttl > Duration::from_secs(3600)
            || self.request_timeout > Duration::from_secs(600)
            || self.idle_timeout > Duration::from_secs(120)
            || self.body_timeout > Duration::from_secs(30)
            || self.header_timeout > Duration::from_secs(30)
            || self.native_start_timeout > Duration::from_secs(10)
        {
            return Err(GatewayError::InvalidLimits);
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GatewayError {
    #[error("model gateway limits are invalid")]
    InvalidLimits,
    #[error("model gateway snapshot is invalid")]
    InvalidSnapshot,
    #[error("model gateway configuration changed")]
    ConfigurationChanged,
    #[error("model gateway configuration is unavailable")]
    ConfigurationUnavailable,
    #[error("model gateway configuration has unsupported native behavior")]
    UnsupportedConfiguration,
    #[error("model gateway capacity reached")]
    Capacity,
    #[error("model gateway is unavailable")]
    Unavailable,
    #[error("native model routing state or identity is incompatible")]
    InvalidNativeState,
    #[error("model gateway routing rejected the turn")]
    Routing(#[from] vibe_model_router::RouterError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub grants: usize,
    pub requests: usize,
    pub connections: usize,
}
