//! Explicit source contracts for the measured per-turn Claude SDK lifecycle.
use std::sync::Arc;

pub const CLAUDE_ROUTING_VERSION: &str = "2.1.302";

#[derive(Clone, PartialEq, Eq)]
pub struct ClaudeCatalogSource {
    pub route: u128,
    pub config: u128,
    pub revision: u64,
    pub model: String,
}
impl std::fmt::Debug for ClaudeCatalogSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaudeCatalogSource([REDACTED])")
    }
}
#[derive(Clone)]
pub struct ClaudeModelProfile {
    pub source: ClaudeCatalogSource,
    pub client_version: String,
    pub instructions: String,
    pub function_tools: bool,
}
impl std::fmt::Debug for ClaudeModelProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaudeModelProfile([REDACTED])")
    }
}
#[derive(Clone)]
pub struct ClaudeRoutingCatalog(Arc<Contract>);
struct Contract {
    sources: Vec<ClaudeCatalogSource>,
    instructions: String,
    tools: bool,
}
impl std::fmt::Debug for ClaudeRoutingCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaudeRoutingCatalog([REDACTED])")
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Claude routing source contract is incompatible")]
pub struct ClaudeCatalogError;
impl ClaudeRoutingCatalog {
    /// Compiles only explicitly supplied, version-matched Messages source contracts.
    /// # Errors
    /// Inconsistent instructions/tools, ambiguous IDs and unbounded metadata fail closed.
    pub fn compile(profiles: Vec<ClaudeModelProfile>) -> Result<Self, ClaudeCatalogError> {
        let first = profiles.first().ok_or(ClaudeCatalogError)?;
        if profiles.len() > 128
            || first.instructions.trim().is_empty()
            || first.instructions.len() > 32 * 1024
            || first.instructions.contains('\0')
        {
            return Err(ClaudeCatalogError);
        }
        let mut ids = std::collections::HashSet::new();
        for profile in &profiles {
            let source = &profile.source;
            if profile.client_version != CLAUDE_ROUTING_VERSION
                || source.route == 0
                || source.config == 0
                || !ids.insert(source.route)
                || source.model.trim().is_empty()
                || source.model.len() > 160
                || source.model.chars().any(char::is_control)
                || profile.instructions != first.instructions
                || profile.function_tools != first.function_tools
            {
                return Err(ClaudeCatalogError);
            }
        }
        Ok(Self(Arc::new(Contract {
            instructions: first.instructions.clone(),
            tools: first.function_tools,
            sources: profiles.into_iter().map(|p| p.source).collect(),
        })))
    }
    #[must_use]
    pub fn sources(&self) -> &[ClaudeCatalogSource] {
        &self.0.sources
    }
    #[must_use]
    pub fn instructions(&self) -> &str {
        &self.0.instructions
    }
    #[must_use]
    pub fn tools(&self) -> bool {
        self.0.tools
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn profile() -> ClaudeModelProfile {
        ClaudeModelProfile {
            source: ClaudeCatalogSource {
                route: 1,
                config: 2,
                revision: 0,
                model: "synthetic".into(),
            },
            client_version: CLAUDE_ROUTING_VERSION.into(),
            instructions: "shared instructions".into(),
            function_tools: false,
        }
    }
    #[test]
    fn exact_sources_and_shared_contract_are_required_without_inference_from_names() {
        assert!(ClaudeRoutingCatalog::compile(vec![]).is_err());
        let first = profile();
        let catalog = ClaudeRoutingCatalog::compile(vec![first.clone()]).unwrap();
        assert_eq!(catalog.sources()[0].revision, 0);
        let mut next = first.clone();
        next.source.route = 2;
        next.instructions.push('x');
        assert!(ClaudeRoutingCatalog::compile(vec![first.clone(), next]).is_err());
        let mut next = first.clone();
        next.client_version = "unknown".into();
        assert!(ClaudeRoutingCatalog::compile(vec![next]).is_err());
        assert!(ClaudeRoutingCatalog::compile(vec![first.clone(), first]).is_err());
        assert!(!format!("{catalog:?}").contains("shared instructions"));
    }
}
