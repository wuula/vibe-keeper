//! Main-window-only local continuation bridge. Never accepts history paths or launch text.
use super::desktop_client;
use vibe_protocol::{
    ContinuationDiscard, ContinuationLaunch, ContinuationOperation, ContinuationOperationQuery,
    ContinuationPlan, ContinuationPrepare, ErrorCode,
};
fn main_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("continuation requires main window".into())
    }
}
fn error(error: vibe_service::ServiceClientError) -> String {
    match error {
        vibe_service::ServiceClientError::Remote(error) => {
            // Service continuation errors contain fixed classifications only.
            if error.code == ErrorCode::CapabilityUnavailable {
                serde_json::from_value::<vibe_protocol::ContinuationFailure>(
                    serde_json::Value::String(error.message),
                )
                .ok()
                .and_then(|reason| serde_json::to_value(reason).ok())
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| "unclassified".into())
            } else {
                format!("{:?}", error.code)
            }
        }
        _ => "outcome_unknown".into(),
    }
}
#[tauri::command]
pub(super) async fn continuation_prepare(
    window: tauri::WebviewWindow,
    request: ContinuationPrepare,
) -> Result<ContinuationPlan, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("continuation.prepare", request)
        .await
        .map_err(error)
}
#[tauri::command]
pub(super) async fn continuation_launch(
    window: tauri::WebviewWindow,
    request: ContinuationLaunch,
) -> Result<ContinuationOperation, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("continuation.launch", request)
        .await
        .map_err(error)
}
#[tauri::command]
pub(super) async fn continuation_operation(
    window: tauri::WebviewWindow,
    request: ContinuationOperationQuery,
) -> Result<ContinuationOperation, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("continuation.operation", request)
        .await
        .map_err(error)
}
#[tauri::command]
pub(super) async fn continuation_discard(
    window: tauri::WebviewWindow,
    request: ContinuationDiscard,
) -> Result<bool, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("continuation.discard", request)
        .await
        .map_err(error)
}
