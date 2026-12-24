use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! uuid_id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            #[must_use]
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            #[must_use]
            pub const fn from_uuid(value: Uuid) -> Self {
                Self(value)
            }

            #[must_use]
            pub const fn as_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(value).map(Self)
            }
        }
    };
}

uuid_id!(RequestId);
uuid_id!(TerminalId);
uuid_id!(HostGeneration);
uuid_id!(WindowId);
uuid_id!(OperationId);
uuid_id!(ProfileId);
uuid_id!(WorkspaceRootId);

#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(transparent)]
pub struct Revision(u64);

impl Revision {
    pub const INITIAL: Self = Self(0);

    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn checked_next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct ToolSessionId(String);

impl ToolSessionId {
    /// Parses `tool:home-digest:native-uuid` into a validated identity.
    ///
    /// # Errors
    ///
    /// Returns [`ToolSessionIdError`] when any component is non-canonical.
    pub fn parse(value: impl Into<String>) -> Result<Self, ToolSessionIdError> {
        let value = value.into();
        validate_tool_session_id(&value)?;
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolSessionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for ToolSessionId {
    type Err = ToolSessionIdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl<'de> Deserialize<'de> for ToolSessionId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::parse(value).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSessionIdError;

impl fmt::Display for ToolSessionIdError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid tool session id")
    }
}

impl std::error::Error for ToolSessionIdError {}

fn validate_tool_session_id(value: &str) -> Result<(), ToolSessionIdError> {
    if value.len() > 128 {
        return Err(ToolSessionIdError);
    }
    let mut parts = value.split(':');
    let (Some(tool), Some(home), Some(native), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ToolSessionIdError);
    };
    let valid_tool = !tool.is_empty()
        && tool.len() <= 32
        && tool.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || (index > 0 && (byte.is_ascii_digit() || byte == b'_' || byte == b'-'))
        });
    let valid_home = home.len() == 12
        && home
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
    if !valid_tool || !valid_home || Uuid::parse_str(native).is_err() {
        return Err(ToolSessionIdError);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_ids_round_trip() {
        let raw = Uuid::new_v4();
        let terminal = TerminalId::from_uuid(raw);
        let encoded = serde_json::to_string(&terminal).expect("serialize terminal id");
        let decoded: TerminalId = serde_json::from_str(&encoded).expect("deserialize terminal id");
        assert_eq!(decoded, terminal);
        assert_eq!(terminal.to_string(), raw.to_string());
    }

    #[test]
    fn tool_session_id_accepts_only_canonical_namespaced_ids() {
        let native = Uuid::new_v4();
        let valid = format!("codex:012345abcdef:{native}");
        assert_eq!(
            ToolSessionId::parse(&valid).expect("valid id").as_str(),
            valid
        );

        for invalid in [
            native.to_string(),
            format!("Codex:012345abcdef:{native}"),
            format!("codex:012345ABCDEf:{native}"),
            format!("codex:short:{native}"),
            "codex:012345abcdef:not-a-uuid".to_owned(),
        ] {
            assert!(ToolSessionId::parse(invalid).is_err());
        }
    }

    #[test]
    fn revision_increment_is_checked() {
        assert_eq!(Revision::INITIAL.checked_next(), Some(Revision::new(1)));
        assert_eq!(Revision::new(u64::MAX).checked_next(), None);
    }
}
