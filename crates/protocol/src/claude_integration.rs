use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaudeIntegrationQuery {
    pub home: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaudeIntegrationConfigure {
    pub home: String,
    pub enabled: bool,
    pub expected_revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeIntegrationStatus {
    pub home: String,
    pub revision: u64,
    pub enabled: bool,
    pub configuration: String,
    pub helper_available: bool,
    pub error: Option<String>,
    pub managed_homes: Vec<String>,
}
