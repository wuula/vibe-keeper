//! Desktop-only automation commands. Operation identities are generated in Rust.
use super::desktop_client;
use serde::Deserialize;
use vibe_i18n::desktop as text;
use vibe_protocol::{
    AutomationConfig, AutomationControlRequest, AutomationDetail, AutomationGetRequest,
    AutomationListResult, AutomationSaveRequest, AutomationSummary, AutomationTargetsResult,
    ConversationReadRequest, ErrorCode, OperationId, Revision,
};
use vibe_service::ServiceClientError;

fn error(value: ServiceClientError) -> String {
    match value {
        ServiceClientError::Remote(value) => match value.code {
            ErrorCode::Conflict => text::automation_conflict(crate::current_locale()).into(),
            ErrorCode::CapabilityUnavailable | ErrorCode::StaleTarget => {
                text::automation_target_unknown(crate::current_locale()).into()
            }
            ErrorCode::OutcomeUnknown => {
                text::automation_outcome_unknown(crate::current_locale()).into()
            }
            ErrorCode::InvalidRequest => {
                text::automation_unsupported(crate::current_locale()).into()
            }
            _ => text::automation_unfinished(crate::current_locale()).into(),
        },
        _ => text::automation_service_unreachable(crate::current_locale()).into(),
    }
}

#[tauri::command]
pub(super) async fn automation_list() -> Result<AutomationListResult, String> {
    desktop_client()
        .await?
        .call("automation.list", serde_json::json!({}))
        .await
        .map_err(error)
}

#[tauri::command]
pub(super) async fn automation_get(id: String) -> Result<AutomationDetail, String> {
    desktop_client()
        .await?
        .call(
            "automation.get",
            AutomationGetRequest {
                id: id
                    .parse()
                    .map_err(|_| text::invalid_task_id(crate::current_locale()))?,
            },
        )
        .await
        .map_err(error)
}

#[tauri::command]
pub(super) async fn automation_targets(
    session_id: String,
) -> Result<AutomationTargetsResult, String> {
    desktop_client()
        .await?
        .call(
            "automation.targets",
            ConversationReadRequest {
                session_id: super::parse_session_id(&session_id)?,
            },
        )
        .await
        .map_err(error)
}

#[tauri::command]
pub(super) async fn automation_save(
    config: AutomationConfig,
    revision: Option<u64>,
    enabled: bool,
) -> Result<AutomationSummary, String> {
    desktop_client()
        .await?
        .call(
            "automation.save",
            AutomationSaveRequest {
                operation_id: OperationId::new(),
                expected_revision: revision.map(Revision::new),
                config,
                enabled,
            },
        )
        .await
        .map_err(error)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Control {
    SetEnabled,
    Delete,
    Review,
}

#[tauri::command]
pub(super) async fn automation_control(
    id: String,
    revision: u64,
    action: Control,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    let method = match action {
        Control::SetEnabled => "automation.set_enabled",
        Control::Delete => "automation.delete",
        Control::Review => "automation.review",
    };
    desktop_client()
        .await?
        .call(
            method,
            AutomationControlRequest {
                operation_id: OperationId::new(),
                id: id
                    .parse()
                    .map_err(|_| text::invalid_task_id(crate::current_locale()))?,
                expected_revision: Revision::new(revision),
                enabled,
            },
        )
        .await
        .map_err(error)
}
