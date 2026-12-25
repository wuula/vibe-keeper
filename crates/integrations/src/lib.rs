mod claude_codex;
mod codex_claude;
pub use claude_codex::{
    ClaudeCodexImportError, claude_codex_import_evidence, claude_codex_snapshot,
};
pub use codex_claude::{codex_claude_import_evidence, codex_claude_snapshot};
mod continuation;
pub use continuation::{
    HANDOFF_MAX_BYTES, HANDOFF_MAX_MESSAGES, continuation_preview, native_continuation_capability,
    native_fork_evidence,
};
use serde::{Deserialize, Serialize};
use std::fs::Metadata;

mod active_files;
mod branch;
pub use branch::{BranchError, BranchPoint, BranchRecord, claude_branch_history};
mod claude;
mod claude_native;
pub use claude::{
    CLAUDE_LAUNCH_HOOK_SCOPE, CLAUDE_LAUNCH_HOOK_SCOPE_ENV, CLAUDE_LAUNCH_HOOK_SOURCE,
    ClaudeHookConfiguration, ClaudeHookObservation, claude_launch_settings,
    claude_settings_hook_is_shadowed, write_claude_launch_settings,
};
pub use claude_native::{ClaudeNativeInput, ClaudeNativeStatus};
mod antigravity;
pub use antigravity::{
    AGY_HOOK_COMMAND, AGY_HOOK_EVENTS, AGY_HOOK_NAME, AGY_HOOKS_DIRECTORY, AGY_PLUGIN_MARKER,
    AGY_PLUGIN_NAME, AGY_QUESTION_EVENTS, AGY_QUESTION_FLAG, AGY_QUESTION_TOOL, AgyAnswerPlan,
    AgyBrancher, AgyConversationMetadata, AgyError, AgyPluginState, AgyTranscript,
    AgyTranscriptCache, AgyTranscriptFile, agy_answer_plan, agy_branch_point,
    agy_claude_import_evidence, agy_claude_snapshot, agy_codex_import_evidence, agy_codex_snapshot,
    agy_continuation_fingerprint, agy_continuation_record, agy_conversation_metadata,
    agy_conversation_title, agy_endpoint_hex, agy_hooks_directory_sorts_after,
    agy_installed_plugin_path, agy_instance_hooks_directory, agy_launch_hooks,
    agy_model_config_launch, agy_pi_snapshot, agy_plugin_state, agy_transcript_file, agy_version,
    agy_workspace_trusted, find_agy_history_file, find_agy_transcript_file, read_agy_history_page,
    read_agy_question_answers, read_agy_transcript, read_agy_transcript_cached,
    write_agy_launch_hooks, write_agy_plugin_source,
};
mod codex;
mod past_sessions;
pub use past_sessions::{
    PastSession, PastSessionCursor, PastSessionIndex, PastSessionPage, PastSessionQuery,
};
mod pi;
mod pi_model_config;
pub use pi::{
    PI_CONTROL_COMMAND, PI_GLOBAL_EXTENSION_FILE, PI_HOOK_COMMAND, PI_HOOK_EVENTS,
    PI_PRESENCE_DIRECTORY, PiError, PiGlobalError, PiGlobalExtensionState, PiPresenceRecord,
    PiSessionCache, PiSessionFile, PiTranscript, find_pi_session_file, install_pi_global_extension,
    pi_branch_history, pi_branch_record, pi_continuation_fingerprint, pi_continuation_record,
    pi_fork_evidence, pi_global_extension, pi_global_extension_path, pi_global_extension_state,
    pi_global_extension_with_presence, pi_launch_extension, pi_launch_extension_with_presence,
    pi_session_file, pi_session_home, pi_version, read_pi_history_page, read_pi_presence_record,
    read_pi_session, read_pi_session_cached, read_pi_session_cwd, read_recent_pi_session,
    remove_pi_global_extension, write_pi_launch_extension,
};
pub use pi_model_config::{PI_MODEL_PROVIDER, pi_model_config_launch};
mod pi_import;
pub use pi_import::{
    claude_pi_snapshot, codex_pi_snapshot, pi_claude_import_evidence, pi_claude_snapshot,
    pi_codex_import_evidence, pi_codex_snapshot,
};
mod codex_local_plan;
pub use codex_local_plan::{CodexLocalArgvPlan, CodexLocalPlanError, codex_local_argv_plan};
mod codex_owned;
mod codex_owner;
pub use codex_owned::{
    OwnedCodexOriginPage, owned_codex_hook_flags, owned_codex_origin_page, prepare_owned_codex,
};
mod codex_async;
mod codex_close;
mod codex_empty;
mod codex_live;
mod codex_send;
mod compaction;
pub use compaction::{CompactionProgress, CompactionWatch};
mod image_input;
pub use image_input::image_input;
mod codex_stop;
pub use codex_empty::{EmptyCodexObserver, EmptyCodexSession};
mod history;
mod history_page;
pub use history_page::HistoryPageError;
#[cfg(test)]
mod history_projection_tests;
mod history_text;
mod interaction;
mod jsonl;
pub use interaction::{AGY_MAX_WRITE_IN, AgyChoice, InteractionError, NativeInteraction};
mod codex_project_trust;
pub use codex_project_trust::{CodexProjectTrust, codex_project_trust, with_codex_project_trust};
mod codex_title_config;
pub use codex_title_config::{
    CodexTitleConfig, CodexTitleConfigError, CodexTitleConfigState, codex_config_path,
    codex_title_config, enable_codex_title_thread_id,
};
mod native_fork;
mod process;
pub use native_fork::{NativeConfigResume, codex_fork_with_config};

fn is_unsafe_link(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

pub use claude::{
    ClaudeAdapter, ClaudeAgent, ClaudeAgentKind, ClaudeError, ClaudeHookEvent, ClaudeHookEventName,
    ClaudeHookInstaller, ClaudeHookRegistry, ClaudeHookResult, ClaudeSessionDiscoveryCache,
    ClaudeSessionStatus, ClaudeSessionSummary, ClaudeTurnEnd, ClaudeTurnEndKind,
};
pub use codex::{
    AppServer, CodexAdapter, CodexError, CodexSessionDiscoveryCache, CodexSessionSummary,
    CodexTurn, CodexTurnStatus,
};
pub use codex_live::{LiveCodex, LiveCodexError, NativePendingRequest};
pub use process::SystemProcessPlatform;

/// Originator tag Vibe Keeper sets on Codex terminals it launches inside its own workspace.
///
/// Codex records this value in the session metadata, so a discovered session can be tied back to
/// the embedded terminal that created it even when the shared app-server daemon still holds the
/// writer lock. Values without this prefix are ordinary native sessions.
pub const EMBEDDED_TERMINAL_ORIGINATOR_PREFIX: &str = "vibe-keeper-embedded-";

#[must_use]
pub fn embedded_terminal_originator(terminal_id: &str, host_generation: &str) -> String {
    format!("{EMBEDDED_TERMINAL_ORIGINATOR_PREFIX}{terminal_id}-{host_generation}")
}

#[must_use]
pub fn is_embedded_terminal_origin(originator: Option<&str>) -> bool {
    originator.is_some_and(|value| value.starts_with(EMBEDDED_TERMINAL_ORIGINATOR_PREFIX))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolId {
    Codex,
    Claude,
}

impl ToolId {
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
        }
    }
}

/// Opaque native home namespace. Never includes a path in a public response.
#[must_use]
pub fn session_home_digest(home: &std::path::Path) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let canonical = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    let hash = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    hash[..6]
        .iter()
        .fold(String::with_capacity(12), |mut output, byte| {
            write!(output, "{byte:02x}").expect("writing to String");
            output
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_stable() {
        assert_eq!(ToolId::Codex.display_name(), "Codex");
        assert_eq!(ToolId::Claude.display_name(), "Claude Code");
    }
}
mod model_config;
pub use model_config::{
    ModelConfigError, model_config_endpoint, model_config_model, preview_model_config,
};
mod gateway_config;
pub use gateway_config::{
    GatewayApi, GatewayAuth, GatewayConfigError, GatewayConnection, gateway_connection,
};
mod codex_routing_config;
mod routing_identity;
pub use codex_routing_config::{CodexRoutingConfig, CodexRoutingConfigError};
mod codex_routing_catalog;
pub use codex_routing_catalog::{
    CodexCatalogError, CodexCatalogSource, CodexModelProfile, CodexRoutingCatalog,
    MAX_CODEX_ROUTING_CATALOG_BYTES,
};
pub use routing_identity::{
    CODEX_ROUTING_VERSION, CodexRoutingIdentity, MAX_CODEX_ROUTING_METADATA, RoutingIdentityError,
};

mod claude_routing_catalog;
pub use claude_routing_catalog::{
    CLAUDE_ROUTING_VERSION, ClaudeCatalogError, ClaudeCatalogSource, ClaudeModelProfile,
    ClaudeRoutingCatalog,
};
