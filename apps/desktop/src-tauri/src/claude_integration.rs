use vibe_i18n::desktop as text;
use vibe_protocol::{
    ClaudeIntegrationConfigure, ClaudeIntegrationQuery, ClaudeIntegrationStatus, ErrorCode,
};
use vibe_service::ServiceClientError;
fn error(error: ServiceClientError) -> String {
    match error {
        ServiceClientError::Remote(e) if e.code == ErrorCode::Conflict => {
            text::claude_settings_changed(crate::current_locale()).into()
        }
        ServiceClientError::Remote(e) if e.code == ErrorCode::InvalidRequest => {
            text::claude_directory_invalid(crate::current_locale()).into()
        }
        _ => text::claude_manage_failed(crate::current_locale()).into(),
    }
}
#[tauri::command]
pub(super) async fn claude_integration_status(
    home: Option<String>,
) -> Result<ClaudeIntegrationStatus, String> {
    super::desktop_client()
        .await?
        .call("claude.integration.status", ClaudeIntegrationQuery { home })
        .await
        .map_err(error)
}
#[tauri::command]
pub(super) async fn claude_integration_configure(
    home: String,
    enabled: bool,
    expected_revision: u64,
) -> Result<ClaudeIntegrationStatus, String> {
    super::desktop_client()
        .await?
        .call(
            "claude.integration.configure",
            ClaudeIntegrationConfigure {
                home,
                enabled,
                expected_revision,
            },
        )
        .await
        .map_err(error)
}
