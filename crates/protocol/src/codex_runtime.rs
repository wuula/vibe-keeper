//! Public projections contain no endpoint, credential, PID or private Home path.
use crate::{
    ApiError, CapabilityId, ErrorCode, Hello, HostGeneration, Revision, TerminalId, ToolSessionId,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Context belongs to one managed tool launch, never to every later command in a shell.
/// Unknown routes deliberately fail deserialization instead of falling back to legacy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "route", rename_all = "snake_case", deny_unknown_fields)]
pub enum TerminalIntegration {
    #[default]
    Legacy,
    CodexPostPromptV1 {
        runtime_generation: Uuid,
        capabilities: PostPromptCapabilities,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recent: Option<RecentSessionObservation>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        origins: Vec<SessionOrigin>,
    },
}

/// These are independent runtime capabilities, not permission to act on a terminal's view.
/// This route never supplies exact-current or automatic PTY input capability.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PostPromptCapabilities {
    pub recent_observation: bool,
    pub origin_history: bool,
    pub uuid_actions: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecentSessionObservation {
    pub session_id: ToolSessionId,
    pub runtime_generation: Uuid,
    pub sequence: u64,
    pub observed_at_ms: u64,
}

/// Historical provenance alone grants neither ownership nor current-view authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionOrigin {
    pub session_id: ToolSessionId,
    pub runtime_generation: Uuid,
}

/// Pinned target for owner-aware reading and guard configuration.
/// The session ID already includes the tool/Home namespace; paths stay private.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UuidActionContext {
    pub session_id: ToolSessionId,
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub runtime_generation: Uuid,
    pub native_turn_id: Option<String>,
    pub expected_revision: Revision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UuidTargetRequest {
    pub session_id: ToolSessionId,
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub runtime_generation: Uuid,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UuidGuardConfigureRequest {
    pub context: UuidActionContext,
    pub request: crate::GuardConfigureRequest,
}

impl UuidActionContext {
    #[must_use]
    pub fn target(&self) -> UuidTargetRequest {
        UuidTargetRequest {
            session_id: self.session_id.clone(),
            terminal_id: self.terminal_id,
            host_generation: self.host_generation,
            runtime_generation: self.runtime_generation,
        }
    }
}

impl TerminalIntegration {
    #[must_use]
    pub const fn is_legacy(&self) -> bool {
        matches!(self, Self::Legacy)
    }

    /// Clients must explicitly understand recent/origin semantics before seeing this route.
    /// # Errors
    /// Rejects old clients; never projects a recent UUID as a legacy current UUID.
    pub fn require_client(&self, peer: Option<&Hello>) -> Result<(), ApiError> {
        if self.is_legacy()
            || peer
                .and_then(|p| p.capabilities.get(CapabilityId::CodexPostPromptV1))
                .is_some_and(|c| c.available)
        {
            return Ok(());
        }
        Err(ApiError::new(
            ErrorCode::CapabilityUnavailable,
            "client must support codex.post_prompt_v1",
            false,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Capability, CapabilitySet, ComponentKind, ProtocolRange};

    #[test]
    fn unknown_route_and_current_capability_cannot_be_silently_accepted() {
        assert!(
            serde_json::from_value::<TerminalIntegration>(serde_json::json!({"route":"future"}))
                .is_err()
        );
        assert!(serde_json::from_value::<PostPromptCapabilities>(serde_json::json!({
            "recent_observation":true,"origin_history":true,"uuid_actions":true,"exact_current":true
        })).is_err());
    }

    #[test]
    fn post_prompt_route_requires_explicit_client_capability() {
        let integration = TerminalIntegration::CodexPostPromptV1 {
            runtime_generation: Uuid::new_v4(),
            capabilities: PostPromptCapabilities::default(),
            recent: None,
            origins: vec![],
        };
        assert!(TerminalIntegration::Legacy.require_client(None).is_ok());
        assert!(integration.require_client(None).is_err());
        let mut peer = Hello {
            component: ComponentKind::Desktop,
            component_version: "test".into(),
            protocols: ProtocolRange::CURRENT,
            capabilities: CapabilitySet::new(vec![]).unwrap(),
        };
        assert!(integration.require_client(Some(&peer)).is_err());
        peer.capabilities =
            CapabilitySet::new(vec![Capability::available(CapabilityId::CodexPostPromptV1)])
                .unwrap();
        assert!(integration.require_client(Some(&peer)).is_ok());
    }
}
