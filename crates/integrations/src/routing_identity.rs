//! Version-scoped native metadata. HTTP identity never grants a new logical turn.
use serde::Deserialize;
use uuid::Uuid;

pub const CODEX_ROUTING_VERSION: &str = "0.166.0";
pub const MAX_CODEX_ROUTING_METADATA: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodexRoutingIdentity {
    pub thread: Uuid,
    pub turn: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("native model routing identity is unavailable or incompatible")]
pub struct RoutingIdentityError;

impl CodexRoutingIdentity {
    /// Parses only the measured root-turn metadata contract. Unknown extensions are ignored;
    /// duplicate identity fields and subagent/background requests are rejected.
    ///
    /// # Errors
    /// Returns a fixed error for unsupported versions, malformed or ambiguous metadata.
    pub fn parse(version: &str, text: &str) -> Result<Self, RoutingIdentityError> {
        #[derive(Deserialize)]
        struct Metadata {
            session_id: Uuid,
            thread_id: Uuid,
            turn_id: Uuid,
            root_turn_id: Uuid,
            agent_name: String,
            request_kind: String,
        }
        if version != CODEX_ROUTING_VERSION || text.len() > MAX_CODEX_ROUTING_METADATA {
            return Err(RoutingIdentityError);
        }
        let value: Metadata = serde_json::from_str(text).map_err(|_| RoutingIdentityError)?;
        if value.thread_id.is_nil()
            || value.turn_id.is_nil()
            || value.session_id != value.thread_id
            || value.root_turn_id != value.turn_id
            || value.agent_name != "/root"
            || value.request_kind != "turn"
        {
            return Err(RoutingIdentityError);
        }
        Ok(Self {
            thread: value.thread_id,
            turn: value.turn_id,
        })
    }

    /// Checks a control-plane identity obtained from the verified native connection.
    /// # Errors
    /// Nil identifiers are never admitted.
    pub fn validate(self) -> Result<Self, RoutingIdentityError> {
        if self.thread.is_nil() || self.turn.is_nil() {
            return Err(RoutingIdentityError);
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn metadata() -> serde_json::Value {
        let thread = Uuid::new_v4();
        let turn = Uuid::new_v4();
        json!({"thread_id":thread,"session_id":thread,"turn_id":turn,
            "root_turn_id":turn,"agent_name":"/root","request_kind":"turn"})
    }

    #[test]
    fn exact_version_root_turn_and_extensions_are_supported() {
        let mut value = metadata();
        value["context_window_id"] = json!(Uuid::new_v4());
        let id = CodexRoutingIdentity::parse(CODEX_ROUTING_VERSION, &value.to_string()).unwrap();
        assert_eq!(id.thread.to_string(), value["thread_id"].as_str().unwrap());
        assert_eq!(id.turn.to_string(), value["turn_id"].as_str().unwrap());
    }

    #[test]
    fn unknown_version_ambiguous_missing_and_non_root_metadata_are_rejected() {
        let value = metadata();
        for version in ["0.164.0", "0.165.1", "unknown"] {
            assert!(CodexRoutingIdentity::parse(version, &value.to_string()).is_err());
        }
        for (field, changed) in [
            ("thread_id", json!(Uuid::nil())),
            ("turn_id", json!(Uuid::nil())),
            ("session_id", json!(Uuid::new_v4())),
            ("root_turn_id", json!(Uuid::new_v4())),
            ("agent_name", json!("/root/child")),
            ("request_kind", json!("compact")),
        ] {
            let mut changed_value = value.clone();
            changed_value[field] = changed;
            assert!(
                CodexRoutingIdentity::parse(CODEX_ROUTING_VERSION, &changed_value.to_string())
                    .is_err()
            );
            changed_value.as_object_mut().unwrap().remove(field);
            assert!(
                CodexRoutingIdentity::parse(CODEX_ROUTING_VERSION, &changed_value.to_string())
                    .is_err()
            );
        }
        let raw = value.to_string();
        let duplicate = format!("{{\"thread_id\":\"{}\",{}", Uuid::new_v4(), &raw[1..]);
        for raw in [duplicate, "x".repeat(MAX_CODEX_ROUTING_METADATA + 1)] {
            assert!(CodexRoutingIdentity::parse(CODEX_ROUTING_VERSION, &raw).is_err());
        }
    }
}
