//! ADR0392: Desktop entry points for the user-chosen global pi extension.
use vibe_i18n::desktop as text;
use vibe_protocol::{PiIntegrationConfigure, PiIntegrationStatus};

fn error(_: vibe_service::ServiceClientError) -> String {
    text::pi_manage_failed(crate::current_locale()).into()
}

#[tauri::command]
pub(super) async fn pi_integration_status() -> Result<PiIntegrationStatus, String> {
    super::desktop_client()
        .await?
        .call("pi.integration.status", serde_json::json!({}))
        .await
        .map_err(error)
}

#[tauri::command]
pub(super) async fn pi_integration_configure(enabled: bool) -> Result<PiIntegrationStatus, String> {
    super::desktop_client()
        .await?
        .call(
            "pi.integration.configure",
            PiIntegrationConfigure { enabled },
        )
        .await
        .map_err(error)
}
