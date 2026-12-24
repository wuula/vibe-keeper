use vibe_protocol::{GitDiff, GitDiffRequest};

fn require_main(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("local_main_window_required".into())
    }
}
#[tauri::command]
pub async fn workspace_git_diff(
    window: tauri::WebviewWindow,
    request: GitDiffRequest,
) -> Result<GitDiff, String> {
    require_main(&window)?;
    super::desktop_client()
        .await?
        .call("workspace.git_diff", request)
        .await
        .map_err(|_| "git_read_unavailable".into())
}

/// ADR0453: the main window may call exactly `vibe_protocol::GIT_METHODS`. The Service decodes
/// and validates each method's typed parameters; the list only keeps other namespaces out.
use vibe_protocol::GIT_METHODS;

#[tauri::command]
pub async fn git_invoke(
    window: tauri::WebviewWindow,
    method: String,
    params: serde_json::Value,
) -> Result<serde_json::Value, super::workspace::WorkspaceCommandError> {
    require_main(&window).map_err(super::workspace::not_main)?;
    if !GIT_METHODS.contains(&method.as_str()) {
        return Err(super::workspace::not_main("unknown Git method".into()));
    }
    super::desktop_client()
        .await
        .map_err(super::workspace::unreachable)?
        .call(&method, params)
        .await
        .map_err(super::workspace::coded_error)
}
