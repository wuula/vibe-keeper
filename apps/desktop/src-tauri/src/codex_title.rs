//! ADR0358: local Codex terminal-title thread-id item (status and explicit one-click enable).
use vibe_protocol::{CodexTitleConfigEnable, CodexTitleConfigStatus, ErrorCode};
use vibe_service::ServiceClientError;

/// Stable machine reasons; the main window localizes them.
fn error(error: ServiceClientError) -> String {
    match error {
        ServiceClientError::Remote(e) if e.code == ErrorCode::Conflict => {
            "codex_title_config_changed".into()
        }
        ServiceClientError::Remote(e) if e.code == ErrorCode::CapabilityUnavailable => {
            "codex_title_config_unavailable".into()
        }
        _ => "codex_title_config_failed".into(),
    }
}

#[tauri::command]
pub(super) async fn codex_title_config_status() -> Result<CodexTitleConfigStatus, String> {
    super::desktop_client()
        .await?
        .call("codex.title_config.status", serde_json::json!({}))
        .await
        .map_err(error)
}

#[tauri::command]
pub(super) async fn codex_title_config_enable(
    expected_revision: String,
) -> Result<CodexTitleConfigStatus, String> {
    super::desktop_client()
        .await?
        .call(
            "codex.title_config.enable",
            CodexTitleConfigEnable { expected_revision },
        )
        .await
        .map_err(error)
}
