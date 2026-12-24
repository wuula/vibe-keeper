use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ApiError, CapabilitySet, ErrorCode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    Desktop,
    Service,
    TerminalHost,
    Cli,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProtocolRange {
    pub min: u16,
    pub max: u16,
}

impl ProtocolRange {
    pub const CURRENT: Self = Self { min: 1, max: 1 };

    /// Creates an inclusive supported protocol range.
    ///
    /// # Errors
    ///
    /// Returns an error when zero is used or `min` is greater than `max`.
    pub fn new(min: u16, max: u16) -> Result<Self, ApiError> {
        if min == 0 || min > max {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "invalid protocol range",
                false,
            ));
        }
        Ok(Self { min, max })
    }

    /// Selects the highest protocol version supported by both peers.
    ///
    /// # Errors
    ///
    /// Returns `protocol_mismatch` when the ranges do not overlap.
    pub fn negotiate(self, peer: Self) -> Result<NegotiatedProtocol, ApiError> {
        let min = self.min.max(peer.min);
        let max = self.max.min(peer.max);
        if min > max {
            return Err(ApiError::new(
                ErrorCode::ProtocolMismatch,
                "components do not share a protocol version",
                false,
            ));
        }
        Ok(NegotiatedProtocol { version: max })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NegotiatedProtocol {
    pub version: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Hello {
    pub component: ComponentKind,
    pub component_version: String,
    pub protocols: ProtocolRange,
    pub capabilities: CapabilitySet,
}

/// Immutable component identity emitted by release binaries without starting their runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseMetadata {
    pub component: ComponentKind,
    pub component_version: String,
    pub protocols: ProtocolRange,
    pub build_commit: String,
    pub target_os: String,
    pub target_arch: String,
}

impl ReleaseMetadata {
    #[must_use]
    pub fn current(component: ComponentKind, component_version: impl Into<String>) -> Self {
        Self {
            component,
            component_version: component_version.into(),
            protocols: ProtocolRange::CURRENT,
            build_commit: option_env!("VIBE_BUILD_COMMIT")
                .unwrap_or("development")
                .to_owned(),
            target_os: std::env::consts::OS.to_owned(),
            target_arch: option_env!("VIBE_RELEASE_ARCH")
                .unwrap_or(std::env::consts::ARCH)
                .to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Capability, CapabilityId};

    #[test]
    fn negotiation_chooses_the_highest_shared_version() {
        let local = ProtocolRange::new(1, 3).expect("local range");
        assert_eq!(
            local
                .negotiate(ProtocolRange::new(2, 4).expect("peer range"))
                .expect("compatible")
                .version,
            3
        );
        assert_eq!(
            local
                .negotiate(ProtocolRange::new(1, 1).expect("legacy range"))
                .expect("compatible legacy")
                .version,
            1
        );
    }

    #[test]
    fn disjoint_and_invalid_ranges_are_rejected() {
        assert!(ProtocolRange::new(0, 1).is_err());
        assert!(ProtocolRange::new(2, 1).is_err());
        let error = ProtocolRange::new(1, 1)
            .expect("range")
            .negotiate(ProtocolRange::new(2, 3).expect("peer"))
            .expect_err("must reject disjoint versions");
        assert_eq!(error.code, ErrorCode::ProtocolMismatch);
    }

    #[test]
    fn hello_round_trips_with_explicit_capabilities() {
        let hello = Hello {
            component: ComponentKind::Service,
            component_version: "0.1.0".to_owned(),
            protocols: ProtocolRange::CURRENT,
            capabilities: CapabilitySet::new(vec![Capability::available(
                CapabilityId::TerminalManaged,
            )])
            .expect("capabilities"),
        };
        let encoded = serde_json::to_string(&hello).expect("serialize hello");
        let decoded: Hello = serde_json::from_str(&encoded).expect("deserialize hello");
        assert_eq!(decoded, hello);
    }

    #[test]
    fn release_metadata_is_explicit_and_serializable() {
        let metadata = ReleaseMetadata::current(ComponentKind::TerminalHost, "1.0.0");
        let value = serde_json::to_value(metadata).expect("serialize release metadata");
        assert_eq!(value["component"], "terminal_host");
        assert_eq!(value["componentVersion"], "1.0.0");
        assert_eq!(value["protocols"]["min"], 1);
        assert_eq!(value["protocols"]["max"], 1);
        assert!(value["buildCommit"].is_string());
        assert!(value["targetOs"].is_string());
        assert!(value["targetArch"].is_string());
    }
}
