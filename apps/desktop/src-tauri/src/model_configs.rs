use super::desktop_client;
use vibe_i18n::desktop as text;
use vibe_protocol::{
    ErrorCode, ModelConfigContent, ModelConfigDetail, ModelConfigList, ModelConfigPreviewRequest,
    ModelConfigReadRequest, ModelConfigRemoveRequest, ModelConfigSaveRequest,
};

fn main_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err(text::main_window_only(crate::current_locale()).into())
    }
}

fn config_error(error: vibe_service::ServiceClientError) -> String {
    match error {
        vibe_service::ServiceClientError::Remote(error) => match error.code {
            ErrorCode::StaleTarget | ErrorCode::Conflict => {
                text::config_conflict(crate::current_locale()).into()
            }
            ErrorCode::NotFound => text::config_missing(crate::current_locale()).into(),
            ErrorCode::CapabilityUnavailable
                if error.message == "configuration has no explicit diagnostic endpoint" =>
            {
                text::config_diagnostic_no_endpoint(crate::current_locale()).into()
            }
            ErrorCode::CapacityExceeded => {
                text::config_diagnostic_busy(crate::current_locale()).into()
            }
            ErrorCode::CapabilityUnavailable => {
                text::config_file_unreadable(crate::current_locale()).into()
            }
            ErrorCode::InvalidRequest if error.message.contains("TOML") => {
                text::config_codex_invalid(crate::current_locale()).into()
            }
            ErrorCode::InvalidRequest if error.message.contains("JSON") => {
                text::config_claude_invalid(crate::current_locale()).into()
            }
            ErrorCode::InvalidRequest if error.message.contains("advanced") => {
                text::config_custom_auth(crate::current_locale()).into()
            }
            ErrorCode::InvalidRequest => {
                text::config_invalid_or_full(crate::current_locale()).into()
            }
            _ => text::config_unconfirmed(crate::current_locale()).into(),
        },
        _ => text::config_service_unreachable(crate::current_locale()).into(),
    }
}

#[tauri::command]
pub(super) async fn model_routing_terminal_status(
    window: tauri::WebviewWindow,
    request: vibe_protocol::RoutingTerminalQuery,
) -> Result<Option<vibe_protocol::RoutingTerminalStatus>, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("model_routing.terminal.status", request)
        .await
        .map_err(config_error)
}

#[tauri::command]
pub(super) async fn model_config_diagnose(
    window: tauri::WebviewWindow,
    request: vibe_protocol::ModelConfigDiagnosticRequest,
) -> Result<vibe_protocol::ModelConfigDiagnosticResult, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("model_config.diagnose", request)
        .await
        .map_err(config_error)
}

#[tauri::command]
pub(super) async fn model_config_list(
    window: tauri::WebviewWindow,
) -> Result<ModelConfigList, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("model_config.list", serde_json::json!({}))
        .await
        .map_err(config_error)
}

#[tauri::command]
pub(super) async fn model_config_read(
    window: tauri::WebviewWindow,
    request: ModelConfigReadRequest,
) -> Result<ModelConfigDetail, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("model_config.read", request)
        .await
        .map_err(config_error)
}

#[tauri::command]
pub(super) async fn model_config_preview(
    window: tauri::WebviewWindow,
    request: ModelConfigPreviewRequest,
) -> Result<ModelConfigContent, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("model_config.preview", request)
        .await
        .map_err(config_error)
}

#[tauri::command]
pub(super) async fn model_config_save(
    window: tauri::WebviewWindow,
    request: ModelConfigSaveRequest,
) -> Result<ModelConfigDetail, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("model_config.save", request)
        .await
        .map_err(config_error)
}

#[tauri::command]
pub(super) async fn model_config_remove(
    window: tauri::WebviewWindow,
    request: ModelConfigRemoveRequest,
) -> Result<ModelConfigList, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("model_config.remove", request)
        .await
        .map_err(config_error)
}

/// ADR0572: notepad translation; expected failures come back as typed results.
#[tauri::command]
pub(super) async fn text_translate(
    window: tauri::WebviewWindow,
    request: vibe_protocol::TextTranslateRequest,
) -> Result<vibe_protocol::TextTranslateResult, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("text.translate", request)
        .await
        .map_err(crate::desktop_error)
}
