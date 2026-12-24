//! ADR0402: user-chosen global Vibe plugin for agy started in external terminals.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What agy has installed under the `vibe-keeper` plugin name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgyIntegrationState {
    NotInstalled,
    Installed,
    /// Vibe's plugin with older Hooks that could not be reinstalled.
    Outdated,
    /// A plugin Vibe did not write uses the name; it is never replaced or uninstalled.
    Conflict,
    /// agy, the bundled helper, or Hook commands on this platform are unavailable.
    Unavailable,
}

/// Fixed failure classes; no paths or native error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgyIntegrationError {
    ForeignPlugin,
    CommandFailed,
    HelperUnavailable,
    ToolUnavailable,
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgyIntegrationConfigure {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgyIntegrationStatus {
    /// Where agy keeps the installed plugin (`~/.gemini/config/plugins/vibe-keeper`).
    pub plugin_path: Option<String>,
    /// Vibe's generated plugin source directory, for manual installation.
    pub manual_source: Option<String>,
    pub state: AgyIntegrationState,
    /// Interactive external agy processes not reporting to Vibe (ADR0414), for a hint only.
    #[serde(default)]
    pub unintegrated_processes: Option<u32>,
    pub error: Option<AgyIntegrationError>,
}
