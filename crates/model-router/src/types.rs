//! Credential-free, normalized metadata. IDs are UUID integer representations.
use std::time::Duration;

pub const MAX_ROUTES: usize = 128;
pub const MAX_GROUPS: usize = 32;
pub const MAX_GROUP_MEMBERS: usize = 8;
pub const MAX_CONCURRENT_TURNS: usize = 64;
pub const MAX_COOLDOWN: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RouteId(pub u128);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GroupId(pub u128);

/// The Service must resolve and verify this exact revision before building a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigRef {
    pub id: u128,
    pub revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireApi {
    Responses,
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ApiSupport {
    pub responses: bool,
    pub messages: bool,
}

impl ApiSupport {
    pub(crate) const fn supports(self, api: WireApi) -> bool {
        match api {
            WireApi::Responses => self.responses,
            WireApi::Messages => self.messages,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub tools: bool,
    pub images: bool,
}

impl Capabilities {
    pub(crate) const fn contains(self, required: Self) -> bool {
        (!required.tools || self.tools) && (!required.images || self.images)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub id: RouteId,
    pub config: ConfigRef,
    pub model: String,
    /// Verified upstream API compatibility, never inferred from the model's name.
    pub apis: ApiSupport,
    pub capabilities: Capabilities,
}

/// The exact writer of opaque native state, stable across catalog edits/replacements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Affinity {
    pub route: RouteId,
    pub config: ConfigRef,
    pub model: String,
    pub api: WireApi,
}

impl Route {
    #[must_use]
    pub fn affinity(&self, api: WireApi) -> Affinity {
        Affinity {
            route: self.id,
            config: self.config,
            model: self.model.clone(),
            api,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Function {
    Coding,
    Planning,
    Review,
    Summary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Group(GroupId),
    /// A strict binding: never falls back to a different route.
    Route(RouteId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionBinding {
    pub function: Function,
    pub target: Target,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// Independent permissions: all combinations are meaningful, not competing runtime states.
#[allow(clippy::struct_excessive_bools)]
pub struct FallbackPolicy {
    pub quota: bool,
    pub rate_limit: bool,
    pub balance: bool,
    pub overload: bool,
    pub connect_before_send: bool,
    pub cooldown: Duration,
}

impl Default for FallbackPolicy {
    fn default() -> Self {
        Self {
            quota: true,
            rate_limit: true,
            balance: true,
            overload: false,
            connect_before_send: false,
            cooldown: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: GroupId,
    pub members: Vec<RouteId>,
    pub fallback: FallbackPolicy,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    pub routes: Vec<Route>,
    pub groups: Vec<Group>,
    pub bindings: Vec<FunctionBinding>,
    pub max_concurrent_turns: usize,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            routes: Vec::new(),
            groups: Vec::new(),
            bindings: Vec::new(),
            max_concurrent_turns: 16,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum History {
    /// The adapter verified complete, portable history for all declared capabilities.
    Portable,
    /// Remote response IDs, encrypted reasoning or opaque summaries cannot migrate.
    Pinned(Affinity),
    Unknown,
}

#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub target: Target,
    pub function: Option<Function>,
    pub api: WireApi,
    pub required: Capabilities,
    pub history: History,
}

/// Stable failure codes only; no provider bodies, error messages or credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouterError {
    InvalidCatalog,
    UnknownTarget,
    HistoryUnavailable,
    NoCompatibleRoute,
    AllUnavailable,
    Busy,
    InvalidState,
    StateUnavailable,
}

impl std::fmt::Display for RouterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "model routing: {self:?}")
    }
}

impl std::error::Error for RouterError {}
