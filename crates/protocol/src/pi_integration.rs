//! ADR0392: user-chosen global Vibe extension for pi started in external terminals.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What is at `<pi agent dir>/extensions/vibe-keeper.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PiIntegrationState {
    NotInstalled,
    Installed,
    /// A Vibe file with older content that could not be refreshed.
    Outdated,
    /// Something Vibe did not write is in the way; it is never replaced.
    Conflict,
    /// pi or the bundled helper is unavailable.
    Unavailable,
}

/// Fixed failure classes; no paths or native error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PiIntegrationError {
    PermissionDenied,
    ForeignFile,
    DirectoryUnavailable,
    WriteFailed,
    HelperUnavailable,
    ToolUnavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PiIntegrationConfigure {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PiIntegrationStatus {
    /// The pi agent directory the Service manages (`PI_CODING_AGENT_DIR` or `~/.pi/agent`).
    pub home: Option<String>,
    pub extension_path: Option<String>,
    /// Vibe's generated global copy, for manual installation.
    pub manual_source: Option<String>,
    pub state: PiIntegrationState,
    /// Interactive pi processes not reporting to Vibe; `None` when they cannot be counted.
    pub unintegrated_processes: Option<u32>,
    pub error: Option<PiIntegrationError>,
}
