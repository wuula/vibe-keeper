//! Explicit, measured capability contracts, not model-name guesses or upstream catalog scraping.
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};

pub const MAX_CODEX_ROUTING_CATALOG_BYTES: usize = 128 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub struct CodexCatalogSource {
    pub route: u128,
    pub config: u128,
    pub revision: u64,
    pub model: String,
}
impl std::fmt::Debug for CodexCatalogSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexCatalogSource([REDACTED])")
    }
}

/// Supplied by trusted composition after verifying this exact model/route and shared tool contract.
/// `reasoning_efforts = None` disables native reasoning parameters; it does not describe or
/// disable a provider's private internal thinking behavior.
#[derive(Clone)]
pub struct CodexModelProfile {
    pub source: CodexCatalogSource,
    pub client_version: String,
    pub instructions: String,
    pub context_window: u32,
    pub output_truncation_bytes: u32,
    pub images: bool,
    pub parallel_tools: bool,
    pub function_tools: bool,
    pub reasoning_efforts: Option<Vec<String>>,
}
impl std::fmt::Debug for CodexModelProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexModelProfile([REDACTED])")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("native routing capability catalog is incompatible")]
pub struct CodexCatalogError;

#[derive(Clone)]
pub struct CodexRoutingCatalog(Arc<CompiledCatalog>);

struct CompiledCatalog {
    model: String,
    sources: Vec<CodexCatalogSource>,
    context_window: u32,
    compact_limit: u32,
    efforts: Vec<String>,
    native_reasoning: bool,
    parallel_tools: bool,
    images: bool,
    encoded: String,
}
impl std::fmt::Debug for CodexRoutingCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexRoutingCatalog([REDACTED])")
    }
}

impl CodexRoutingCatalog {
    /// Compiles the common, explicitly verified contract for all reachable Responses routes.
    /// Sources must already agree on tested instructions and the restricted function-tool setup.
    /// # Errors
    /// Unknown versions, unbounded/ambiguous identities, incompatible instructions or empty
    /// reasoning intersections are rejected. No source files or network services are accessed.
    pub fn compile(
        version: &str,
        model: &str,
        profiles: Vec<CodexModelProfile>,
    ) -> Result<Self, CodexCatalogError> {
        if version != crate::CODEX_ROUTING_VERSION
            || !identifier(model, 160)
            || !model.starts_with("vk-routing-")
            || profiles.is_empty()
            || profiles.len() > 128
        {
            return Err(CodexCatalogError);
        }
        validate_profiles(&profiles, version)?;
        let first = profiles.first().ok_or(CodexCatalogError)?;
        let native_reasoning = profiles.iter().all(|p| p.reasoning_efforts.is_some());
        let efforts: Vec<String> = if native_reasoning {
            first
                .reasoning_efforts
                .iter()
                .flatten()
                .filter(|effort| {
                    profiles.iter().all(|p| {
                        p.reasoning_efforts
                            .as_ref()
                            .is_some_and(|choices| choices.contains(effort))
                    })
                })
                .cloned()
                .collect()
        } else {
            vec!["none".to_owned()]
        };
        if efforts.is_empty() {
            return Err(CodexCatalogError);
        }
        let context_window = profiles
            .iter()
            .map(|p| p.context_window)
            .min()
            .ok_or(CodexCatalogError)?;
        let compact_limit = context_window * 4 / 5;
        let truncation = profiles
            .iter()
            .map(|p| p.output_truncation_bytes)
            .min()
            .ok_or(CodexCatalogError)?;
        let images = profiles.iter().all(|p| p.images);
        let modalities = if images {
            vec!["text", "image"]
        } else {
            vec!["text"]
        };
        let parallel_tools = profiles.iter().all(|p| p.parallel_tools);
        let levels: Vec<_> = efforts
            .iter()
            .map(|effort| json!({"effort":effort,"description":effort}))
            .collect();
        let entry = json!({
            "slug":model,"display_name":"Vibe Keeper model routing",
            "description":"Local routing alias; the actual upstream is recorded per turn",
            "visibility":"list","supported_in_api":true,"priority":0,"upgrade":null,
            "base_instructions":first.instructions,"model_messages":null,
            "shell_type":"shell_command","apply_patch_tool_type":null,
            "support_verbosity":false,"default_verbosity":null,
            "supported_reasoning_levels":levels,"default_reasoning_level":efforts[0],
            "default_reasoning_summary":"none",
            "supports_reasoning_effort_updates":native_reasoning,
            "context_window":context_window,
            "effective_context_window_percent":90,"input_modalities":modalities,
            "truncation_policy":{"mode":"bytes","limit":truncation},
            "experimental_supported_tools":[],"supports_image_detail_original":false,
            "additional_speed_tiers":[],"service_tiers":[],
            "node_repl_disabled":true,"multi_agent_version":null,
            "include_skills_usage_instructions":false,"include_plugin_usage_instructions":false,"include_apps_usage_instructions":false
        });
        let encoded =
            serde_json::to_string(&json!({"models":[entry]})).map_err(|_| CodexCatalogError)?;
        if encoded.len() > MAX_CODEX_ROUTING_CATALOG_BYTES {
            return Err(CodexCatalogError);
        }
        Ok(Self(Arc::new(CompiledCatalog {
            model: model.to_owned(),
            sources: profiles.into_iter().map(|p| p.source).collect(),
            context_window,
            compact_limit,
            efforts,
            native_reasoning,
            parallel_tools,
            images,
            encoded,
        })))
    }

    #[must_use]
    pub fn model(&self) -> &str {
        &self.0.model
    }
    #[must_use]
    pub fn sources(&self) -> &[CodexCatalogSource] {
        &self.0.sources
    }
    #[must_use]
    pub fn context_window(&self) -> u32 {
        self.0.context_window
    }
    #[must_use]
    pub fn compact_limit(&self) -> u32 {
        self.0.compact_limit
    }
    #[must_use]
    pub fn default_effort(&self) -> &str {
        self.0.efforts.first().map_or("none", String::as_str)
    }
    #[must_use]
    pub fn images(&self) -> bool {
        self.0.images
    }
    #[must_use]
    pub fn encoded(&self) -> &str {
        &self.0.encoded
    }

    /// # Errors
    /// Effective model picker data must exactly match the unique compiled alias and its choices.
    pub fn validate_model_list(&self, result: &Value) -> Result<(), CodexCatalogError> {
        let data = result["data"].as_array().ok_or(CodexCatalogError)?;
        let [model] = data.as_slice() else {
            return Err(CodexCatalogError);
        };
        let expected_efforts: Vec<_> = self
            .0
            .efforts
            .iter()
            .map(|e| json!({"reasoningEffort":e,"description":e}))
            .collect();
        let modalities = if self.0.images {
            json!(["text", "image"])
        } else {
            json!(["text"])
        };
        if model["id"] != self.0.model
            || model["model"] != self.0.model
            || model["displayName"] != "Vibe Keeper model routing"
            || model["defaultReasoningEffort"] != self.default_effort()
            || model["supportedReasoningEfforts"] != json!(expected_efforts)
            || model["inputModalities"] != modalities
            || model["hidden"] != false
            || model["isDefault"] != true
            || !model["upgrade"].is_null()
            || !model["upgradeInfo"].is_null()
            || !model["defaultServiceTier"].is_null()
            || model["serviceTiers"] != json!([])
            || model["additionalSpeedTiers"] != json!([])
            || !result["nextCursor"].is_null()
        {
            return Err(CodexCatalogError);
        }
        Ok(())
    }

    /// # Errors
    /// Native overrides may only choose an advertised effort or the disabled summary value.
    pub fn validate_params(&self, params: &Value) -> Result<(), CodexCatalogError> {
        let params = params.as_object().ok_or(CodexCatalogError)?;
        for key in ["effort", "reasoningEffort"] {
            if let Some(value) = params.get(key).filter(|v| !v.is_null())
                && value
                    .as_str()
                    .is_none_or(|effort| !self.0.efforts.iter().any(|e| e == effort))
            {
                return Err(CodexCatalogError);
            }
        }
        for key in ["summary", "reasoningSummary"] {
            if params.get(key).is_some_and(|v| !v.is_null() && v != "none") {
                return Err(CodexCatalogError);
            }
        }
        for key in [
            "serviceTierForTurn",
            "verbosity",
            "modelCatalogJson",
            "modelContextWindow",
            "baseInstructions",
            "outputSchema",
        ] {
            if params.get(key).is_some_and(|v| !v.is_null()) {
                return Err(CodexCatalogError);
            }
        }
        if params
            .get("serviceTier")
            .is_some_and(|value| !value.is_null() && value != "default")
        {
            return Err(CodexCatalogError);
        }
        Ok(())
    }

    #[must_use]
    pub fn parallel_tools(&self) -> bool {
        self.0.parallel_tools
    }

    #[must_use]
    pub fn native_reasoning(&self) -> bool {
        self.0.native_reasoning
    }
}

fn validate_profiles(
    profiles: &[CodexModelProfile],
    version: &str,
) -> Result<(), CodexCatalogError> {
    let first = profiles.first().ok_or(CodexCatalogError)?;
    let mut routes = HashSet::new();
    for profile in profiles {
        if profile.client_version != version
            || profile.source.route == 0
            || profile.source.config == 0
            || !identifier(&profile.source.model, 160)
            || !routes.insert(profile.source.route)
            || !profile.function_tools
            || !(4096..=4_000_000).contains(&profile.context_window)
            || !(1024..=128 * 1024).contains(&profile.output_truncation_bytes)
            || profile.instructions.trim().is_empty()
            || profile.instructions.len() > 64 * 1024
            || profile.instructions.contains('\0')
            || profile.instructions != first.instructions
        {
            return Err(CodexCatalogError);
        }
        if let Some(efforts) = &profile.reasoning_efforts {
            let unique: HashSet<_> = efforts.iter().collect();
            if efforts.is_empty()
                || efforts.len() > 8
                || unique.len() != efforts.len()
                || efforts.iter().any(|effort| !identifier(effort, 32))
            {
                return Err(CodexCatalogError);
            }
        }
    }
    Ok(())
}

fn identifier(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:".contains(&b))
}

#[cfg(test)]
mod tests;
