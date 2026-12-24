use std::{collections::BTreeMap, fmt};

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub enum CapabilityId {
    #[serde(rename = "native_continuation_v1")]
    NativeContinuationV1,
    #[serde(rename = "codex.post_prompt_v1")]
    CodexPostPromptV1,
    #[serde(rename = "terminal.managed")]
    TerminalManaged,
    #[serde(rename = "terminal.shared_input_v1")]
    TerminalSharedInputV1,
    #[serde(rename = "terminal.history_v1")]
    TerminalHistoryV1,
    #[serde(rename = "window.discovery")]
    WindowDiscovery,
    #[serde(rename = "window.focus")]
    WindowFocus,
    #[serde(rename = "window.text_input")]
    WindowTextInput,
    #[serde(rename = "window.key_input")]
    WindowKeyInput,
    #[serde(rename = "conversation.native_history_v1")]
    ConversationNativeHistoryV1,
    #[serde(rename = "conversation.terminal_reply_v1")]
    ConversationTerminalReplyV1,
    #[serde(rename = "conversation.stop_v1")]
    ConversationStopV1,
    #[serde(rename = "conversation.close_v1")]
    ConversationCloseV1,
    #[serde(rename = "conversation.terminate_v1")]
    ConversationTerminateV1,
    #[serde(rename = "conversation.fork_v1")]
    ConversationForkV1,
    #[serde(rename = "remote.access_v1")]
    RemoteAccessV1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityReason {
    UnsupportedPlatform,
    MissingPermission,
    MissingDependency,
    IncompatibleVersion,
    TemporarilyUnavailable,
    PolicyDisabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Capability {
    pub id: CapabilityId,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<CapabilityReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub limits: BTreeMap<String, u64>,
}

impl Capability {
    #[must_use]
    pub fn available(id: CapabilityId) -> Self {
        Self {
            id,
            available: true,
            reason: None,
            detail: None,
            limits: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn unavailable(
        id: CapabilityId,
        reason: CapabilityReason,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            id,
            available: false,
            reason: Some(reason),
            detail: Some(detail.into()),
            limits: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn with_limit(mut self, name: impl Into<String>, value: u64) -> Self {
        self.limits.insert(name.into(), value);
        self
    }

    fn validate(self) -> Result<Self, CapabilityStateError> {
        if self.available && (self.reason.is_some() || self.detail.is_some()) {
            return Err(CapabilityStateError);
        }
        if !self.available
            && (self.reason.is_none() || self.detail.as_deref().is_none_or(str::is_empty))
        {
            return Err(CapabilityStateError);
        }
        if self.limits.keys().any(|key| {
            key.is_empty()
                || key.len() > 64
                || !key
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        }) {
            return Err(CapabilityStateError);
        }
        Ok(self)
    }
}

impl<'de> Deserialize<'de> for Capability {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawCapability {
            id: CapabilityId,
            available: bool,
            reason: Option<CapabilityReason>,
            detail: Option<String>,
            #[serde(default)]
            limits: BTreeMap<String, u64>,
        }

        let raw = RawCapability::deserialize(deserializer)?;
        Self {
            id: raw.id,
            available: raw.available,
            reason: raw.reason,
            detail: raw.detail,
            limits: raw.limits,
        }
        .validate()
        .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CapabilityStateError;

impl fmt::Display for CapabilityStateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid capability state")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct CapabilitySet(Vec<Capability>);

impl CapabilitySet {
    /// Creates a deterministic capability set.
    ///
    /// # Errors
    ///
    /// Returns [`CapabilitySetError`] when the same capability appears twice.
    pub fn new(mut capabilities: Vec<Capability>) -> Result<Self, CapabilitySetError> {
        capabilities.sort_by_key(|capability| capability.id);
        if capabilities.windows(2).any(|pair| pair[0].id == pair[1].id) {
            return Err(CapabilitySetError);
        }
        Ok(Self(capabilities))
    }

    #[must_use]
    pub fn get(&self, id: CapabilityId) -> Option<&Capability> {
        self.0
            .binary_search_by_key(&id, |capability| capability.id)
            .ok()
            .map(|index| &self.0[index])
    }

    #[must_use]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Capability> {
        self.0.iter()
    }
}

impl<'de> Deserialize<'de> for CapabilitySet {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(Vec::<Capability>::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilitySetError;

impl fmt::Display for CapabilitySetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("duplicate capability")
    }
}

impl std::error::Error for CapabilitySetError {}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn capability_set_is_sorted_and_rejects_duplicates() {
        let set = CapabilitySet::new(vec![
            Capability::available(CapabilityId::WindowFocus),
            Capability::available(CapabilityId::TerminalManaged).with_limit("max_bytes", 8192),
        ])
        .expect("unique capabilities");
        assert_eq!(
            set.iter().next().expect("first").id,
            CapabilityId::TerminalManaged
        );
        assert_eq!(
            set.get(CapabilityId::TerminalManaged)
                .expect("managed")
                .limits["max_bytes"],
            8192
        );
        assert!(
            CapabilitySet::new(vec![
                Capability::available(CapabilityId::WindowFocus),
                Capability::available(CapabilityId::WindowFocus),
            ])
            .is_err()
        );
    }

    #[test]
    fn contradictory_capability_states_are_rejected_on_input() {
        let available_with_reason = json!({
            "id": "window.focus",
            "available": true,
            "reason": "missing_permission",
            "detail": "permission required"
        });
        let unavailable_without_reason = json!({"id": "window.focus", "available": false});
        assert!(serde_json::from_value::<Capability>(available_with_reason).is_err());
        assert!(serde_json::from_value::<Capability>(unavailable_without_reason).is_err());
    }
}
