//! Measured 0.165/0.166 compatibility: ignored catalog flags cannot enforce wire capabilities.
use super::Payload;
use serde::Deserialize;
use serde_json::{Value, value::to_raw_value};
use vibe_integrations::CodexRoutingCatalog;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reasoning {
    effort: Option<String>,
    summary: Option<String>,
}

impl Payload {
    pub(in crate::model_gateway) fn replay_input(
        &self,
        expected: Option<crate::model_gateway::replay::ReplayProof>,
    ) -> Result<crate::model_gateway::replay::ReplayProof, ()> {
        if self.0.keys().any(|key| {
            ![
                "model",
                "input",
                "tools",
                "stream",
                "store",
                "parallel_tool_calls",
                "include",
                "reasoning",
                "text",
                "tool_choice",
                "client_metadata",
                "prompt_cache_key",
                "prompt_cache_retention",
            ]
            .contains(&key.as_str())
        }) || self.0.get("store").is_none_or(|raw| raw.get() != "false")
            || self.0.get("stream").is_none_or(|raw| raw.get() != "true")
        {
            return Err(());
        }
        crate::model_gateway::replay::input(
            self.0.get("input").ok_or(())?,
            self.0.get("tools").ok_or(())?,
            expected,
        )
    }

    /// Normalizes only known native-generated defaults under the authenticated client's contract.
    /// Explicit unsupported reasoning/tier/schema parameters fail; history/tools stay byte-exact.
    pub(in crate::model_gateway) fn prepare_codex(
        &mut self,
        catalog: &CodexRoutingCatalog,
    ) -> Result<(), ()> {
        let model: String =
            serde_json::from_str(self.0.get("model").ok_or(())?.get()).map_err(|_| ())?;
        if model != catalog.model() {
            return Err(());
        }
        if let Some(raw) = self.0.get("reasoning").filter(|raw| raw.get() != "null") {
            let reasoning: Reasoning = serde_json::from_str(raw.get()).map_err(|_| ())?;
            if reasoning
                .summary
                .as_deref()
                .is_some_and(|summary| summary != "none")
            {
                return Err(());
            }
            if catalog.native_reasoning() {
                let params =
                    serde_json::json!({"effort":reasoning.effort,"summary":reasoning.summary});
                catalog.validate_params(&params).map_err(|_| ())?;
            } else {
                if reasoning
                    .effort
                    .as_deref()
                    .is_some_and(|effort| effort != "none")
                {
                    return Err(());
                }
                self.0.remove("reasoning");
            }
        }
        if !catalog.native_reasoning() {
            if let Some(raw) = self.0.get("include").filter(|raw| raw.get() != "null") {
                let mut include: Vec<String> = serde_json::from_str(raw.get()).map_err(|_| ())?;
                include.retain(|value| value != "reasoning.encrypted_content");
                self.0.insert(
                    "include".to_owned(),
                    to_raw_value(&include).map_err(|_| ())?,
                );
            }
            self.0.remove("reasoning");
        }
        let parallel = self
            .0
            .get("parallel_tool_calls")
            .map(|raw| serde_json::from_str::<bool>(raw.get()))
            .transpose()
            .map_err(|_| ())?
            .unwrap_or(false);
        self.0.insert(
            "parallel_tool_calls".to_owned(),
            to_raw_value(&(parallel && catalog.parallel_tools())).map_err(|_| ())?,
        );
        if let Some(raw) = self.0.get("service_tier").filter(|raw| raw.get() != "null") {
            let tier: String = serde_json::from_str(raw.get()).map_err(|_| ())?;
            if tier != "default" {
                return Err(());
            }
            // Official TUI sends the standard tier explicitly; these sources have no tier API.
            self.0.remove("service_tier");
        }
        if let Some(text) = self.0.get("text").filter(|raw| raw.get() != "null") {
            let text: Value = serde_json::from_str(text.get()).map_err(|_| ())?;
            if text.get("verbosity").is_some_and(|value| !value.is_null())
                || text
                    .get("format")
                    .is_some_and(|format| !format.is_null() && format["type"] != "text")
            {
                return Err(());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
