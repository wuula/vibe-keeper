//! Credential-free, explicitly declared routing policy. Never a native execution capability.
use crate::{ModelConfigSelection, Revision, ToolKind};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_ROUTING_CATALOG_BYTES: usize = 192 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoutingFunction {
    Coding,
    Planning,
    Review,
    Summary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RoutingTarget {
    Route { id: Uuid },
    Group { id: Uuid },
}

/// A user's explicit assertion, not verification inferred from a model name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingSourceContract {
    pub user_declared: bool,
    pub function_tools: bool,
    pub context_window: u32,
    pub output_truncation_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingRoute {
    pub id: Uuid,
    pub name: String,
    pub tool: ToolKind,
    pub config: ModelConfigSelection,
    pub model: String,
    pub contract: RoutingSourceContract,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingFallback {
    pub quota: bool,
    pub rate_limit: bool,
    pub balance: bool,
    pub cooldown_seconds: u32,
}
impl Default for RoutingFallback {
    fn default() -> Self {
        Self {
            quota: true,
            rate_limit: true,
            balance: true,
            cooldown_seconds: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingGroup {
    pub id: Uuid,
    pub name: String,
    pub tool: ToolKind,
    pub members: Vec<Uuid>,
    pub fallback: RoutingFallback,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingBinding {
    pub tool: ToolKind,
    pub function: RoutingFunction,
    pub target: RoutingTarget,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingCatalog {
    pub schema_version: u32,
    pub revision: Revision,
    pub routes: Vec<RoutingRoute>,
    pub groups: Vec<RoutingGroup>,
    pub bindings: Vec<RoutingBinding>,
    pub codex_instructions: String,
    pub claude_instructions: String,
}
impl std::fmt::Debug for RoutingCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoutingCatalog([REDACTED])")
    }
}
impl Default for RoutingCatalog {
    fn default() -> Self {
        Self {
            schema_version: 1,
            revision: Revision::INITIAL,
            routes: vec![],
            groups: vec![],
            bindings: vec![],
            codex_instructions: String::new(),
            claude_instructions: String::new(),
        }
    }
}
impl RoutingCatalog {
    /// Structural validation also applies when loading persisted metadata.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        use std::collections::HashSet;
        let label = |s: &str, limit| {
            !s.trim().is_empty() && s.len() <= limit && !s.chars().any(char::is_control)
        };
        let instructions = |s: &str| s.len() <= 32 * 1024 && !s.contains('\0');
        let mut routes = HashSet::new();
        let mut groups = HashSet::new();
        if self.schema_version != 1
            || self.routes.len() > 128
            || self.groups.len() > 32
            || self.bindings.len() > 8
            || !instructions(&self.codex_instructions)
            || !instructions(&self.claude_instructions)
        {
            return false;
        }
        for route in &self.routes {
            if route.id.is_nil()
                || !routes.insert(route.id)
                || route.config.config_id.is_nil()
                || !label(&route.name, 160)
                || !label(&route.model, 160)
                || !route.contract.user_declared
                || !route.contract.function_tools
                || !(4096..=2_000_000).contains(&route.contract.context_window)
                || !(1024..=100_000).contains(&route.contract.output_truncation_bytes)
            {
                return false;
            }
            let shared = match route.tool {
                ToolKind::Codex => &self.codex_instructions,
                ToolKind::Claude => &self.claude_instructions,
                // ADR0387: model routing stays Codex/Claude-only.
                ToolKind::Antigravity | ToolKind::Pi => return false,
            };
            if shared.trim().is_empty() {
                return false;
            }
        }
        for group in &self.groups {
            let mut members = HashSet::new();
            if group.id.is_nil()
                || !groups.insert(group.id)
                || !label(&group.name, 160)
                || group.members.is_empty()
                || group.members.len() > 8
                || !(1..=3600).contains(&group.fallback.cooldown_seconds)
                || group.members.iter().any(|id| {
                    !members.insert(*id)
                        || !self
                            .routes
                            .iter()
                            .any(|r| r.id == *id && r.tool == group.tool)
                })
            {
                return false;
            }
        }
        for (index, binding) in self.bindings.iter().enumerate() {
            if self.bindings[..index]
                .iter()
                .any(|b| b.tool == binding.tool && b.function == binding.function)
                || !self.has_target(binding.tool, binding.target)
            {
                return false;
            }
        }
        serde_json::to_vec(self).is_ok_and(|v| v.len() <= MAX_ROUTING_CATALOG_BYTES)
    }
    #[must_use]
    pub fn has_target(&self, tool: ToolKind, target: RoutingTarget) -> bool {
        match target {
            RoutingTarget::Route { id } => self.routes.iter().any(|r| r.id == id && r.tool == tool),
            RoutingTarget::Group { id } => self.groups.iter().any(|g| g.id == id && g.tool == tool),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingCatalogSave {
    pub expected_revision: Revision,
    pub catalog: RoutingCatalog,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingChoice {
    pub target: RoutingTarget,
    pub function: Option<RoutingFunction>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingTerminalLaunch {
    pub operation_id: crate::OperationId,
    pub directory: std::path::PathBuf,
    pub catalog_revision: Revision,
    pub choice: RoutingChoice,
    pub trust_directory: bool,
    #[serde(default = "routing_codex")]
    pub tool: ToolKind,
}

fn routing_codex() -> ToolKind {
    ToolKind::Codex
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingTerminalQuery {
    pub terminal_id: crate::TerminalId,
    pub host_generation: crate::HostGeneration,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingTerminalSwitch {
    pub operation_id: crate::OperationId,
    pub terminal: RoutingTerminalQuery,
    pub expected_policy_generation: u64,
    pub choice: RoutingChoice,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RoutingWriter {
    pub route_id: Uuid,
    pub config: ModelConfigSelection,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RoutingTerminalStatus {
    pub tool: ToolKind,
    pub terminal: RoutingTerminalQuery,
    pub catalog: RoutingCatalog,
    pub policy_generation: u64,
    pub choice: RoutingChoice,
    pub busy: bool,
    pub connected: bool,
    pub closed: bool,
    pub thread_id: Option<Uuid>,
    pub last_writer: Option<RoutingWriter>,
    pub last_outcome: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingClaudeAttach {
    pub session_id: Uuid,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingClaudeSend {
    pub operation_id: crate::OperationId,
    pub terminal: RoutingTerminalQuery,
    pub expected_policy_generation: u64,
    pub prompt: String,
}
impl std::fmt::Debug for RoutingClaudeSend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoutingClaudeSend([REDACTED])")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingClaudeQuery {
    pub operation_id: crate::OperationId,
    pub terminal: RoutingTerminalQuery,
    #[serde(default)]
    pub wait_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoutingClaudeTurnState {
    Pending,
    Completed,
    Failed,
    OutcomeUnknown,
    ResultExpired,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct RoutingClaudeTurn {
    pub operation_id: crate::OperationId,
    pub state: RoutingClaudeTurnState,
    pub text: Option<String>,
    pub truncated: bool,
}
impl std::fmt::Debug for RoutingClaudeTurn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoutingClaudeTurn([REDACTED])")
    }
}
