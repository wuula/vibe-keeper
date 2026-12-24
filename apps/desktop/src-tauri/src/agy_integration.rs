//! ADR0402: Desktop entry points for the user-chosen global agy plugin.
use vibe_i18n::desktop as text;
use vibe_protocol::{AgyIntegrationConfigure, AgyIntegrationStatus};

fn error(_: vibe_service::ServiceClientError) -> String {
    text::agy_manage_failed(crate::current_locale()).into()
}

#[tauri::command]
pub(super) async fn agy_integration_status() -> Result<AgyIntegrationStatus, String> {
    super::desktop_client()
        .await?
        .call("agy.integration.status", serde_json::json!({}))
        .await
        .map_err(error)
}

#[tauri::command]
pub(super) async fn agy_integration_configure(
    enabled: bool,
) -> Result<AgyIntegrationStatus, String> {
    super::desktop_client()
        .await?
        .call(
            "agy.integration.configure",
            AgyIntegrationConfigure { enabled },
        )
        .await
        .map_err(error)
}
