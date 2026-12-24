use super::desktop_client;
use vibe_i18n::desktop as text;
use vibe_protocol::{ErrorCode, ProjectListResult, RecentDirectoryForgetRequest};

fn main_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err(text::main_window_only(crate::current_locale()).into())
    }
}

fn project_error(error: vibe_service::ServiceClientError) -> String {
    match error {
        vibe_service::ServiceClientError::Remote(error) => match error.code {
            ErrorCode::Conflict => text::project_conflict(crate::current_locale()).into(),
            ErrorCode::InvalidRequest => text::project_invalid(crate::current_locale()).into(),
            ErrorCode::NotFound => text::project_missing(crate::current_locale()).into(),
            _ => text::operation_unconfirmed(crate::current_locale()).into(),
        },
        _ => text::service_unreachable(crate::current_locale()).into(),
    }
}

#[tauri::command]
pub(super) async fn project_list(
    window: tauri::WebviewWindow,
) -> Result<ProjectListResult, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("project.list", serde_json::json!({}))
        .await
        .map_err(project_error)
}

#[tauri::command]
pub(super) async fn recent_directory_forget(
    window: tauri::WebviewWindow,
    request: RecentDirectoryForgetRequest,
) -> Result<ProjectListResult, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("session.directory_forget", request)
        .await
        .map_err(project_error)
}

#[tauri::command]
pub(super) async fn project_choose_directory(
    window: tauri::WebviewWindow,
) -> Result<Option<std::path::PathBuf>, String> {
    main_window(&window)?;
    vibe_platform::choose_project_directory(crate::current_locale())
        .await
        .map_err(|_| text::directory_pick_failed(crate::current_locale()).into())
}
