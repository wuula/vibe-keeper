use std::{env, fs, path::PathBuf};

use schemars::{JsonSchema, schema_for};
use vibe_remote::{
    OutputFrame, PairDeviceRequest, PairDeviceResponse, RemoteClientMessage, RemoteDeviceResponse,
    RemoteErrorResponse, RemoteInputAcknowledgement, RemoteSessionMessageRequest,
    RemoteSocketReady, RemoteStatusResponse, ResumeState, RevokeDeviceRequest,
};

#[derive(JsonSchema)]
#[allow(dead_code)]
struct RemoteV1 {
    events_cursor: vibe_remote::RemoteEventsCursor,
    events: vibe_remote::RemoteEvents,
    conversation_history_page: vibe_protocol::ConversationHistoryPage,
    paged_conversation_read: vibe_remote::RemoteConversationRead,
    // Shared public semantics; transport admission remains closed until owner routing exists.
    terminal_integration: vibe_protocol::TerminalIntegration,
    uuid_action_context: vibe_protocol::UuidActionContext,
    uuid_target: vibe_protocol::UuidTargetRequest,
    uuid_guard_configure: vibe_protocol::UuidGuardConfigureRequest,
    session_read_result: vibe_protocol::ConversationReadResult,
    project_list: vibe_protocol::ProjectListResult,
    directory_terminal: vibe_protocol::ConversationOpenTerminalRequest,
    session_launch: vibe_protocol::ConversationLaunchRequest,
    session_launch_status: vibe_protocol::ConversationLaunchStatus,

    interaction_snapshot: vibe_protocol::InteractionSnapshot,
    interaction_response: vibe_protocol::InteractionRespondRequest,
    interaction_result: vibe_protocol::InteractionRespondResult,
    terminal: vibe_remote::RemoteTerminalSummary,
    status: RemoteStatusResponse,
    pair_request: PairDeviceRequest,
    pair_response: PairDeviceResponse,
    device: RemoteDeviceResponse,
    revoke_request: RevokeDeviceRequest,
    error: RemoteErrorResponse,
    socket_ready: RemoteSocketReady,
    socket_client: RemoteClientMessage,
    input_acknowledgement: RemoteInputAcknowledgement,
    session_send_status: vibe_protocol::ConversationSendStatus,
    session_image_message_request: vibe_remote::RemoteImageMessageRequest,
    session_message_request: RemoteSessionMessageRequest,
    session_stop_request: vibe_remote::RemoteSessionStopRequest,
    session_stop_result: vibe_protocol::ConversationStopResult,
    session_switch_request: vibe_remote::RemoteSessionSwitchRequest,
    session_switch_result: vibe_protocol::ConversationLaunchStatus,
    session_guard_request: vibe_remote::RemoteSessionGuardRequest,
    session_guard_result: vibe_remote::RemoteSessionGuardResult,
    session_compact_request: vibe_remote::RemoteSessionCompactRequest,
    session_compact_result: vibe_remote::RemoteSessionCompactResult,
    session_close_request: vibe_remote::RemoteSessionCloseRequest,
    session_close_result: vibe_remote::RemoteSessionCloseResult,
    past_session_query: vibe_remote::RemotePastSessionQuery,
    past_session_list: vibe_remote::RemotePastSessionList,
    past_session_read: vibe_remote::RemotePastSessionRead,
    past_session_resume_request: vibe_remote::RemotePastSessionResumeRequest,
    session_branch_request: vibe_remote::RemoteSessionBranchRequest,
    model_config_list: vibe_protocol::ModelConfigList,
    model_config_save_request: vibe_protocol::ModelConfigSaveRequest,
    model_config_detail: vibe_protocol::ModelConfigDetail,
    model_config_preview_request: vibe_protocol::ModelConfigPreviewRequest,
    model_config_content: vibe_protocol::ModelConfigContent,
    model_config_target: vibe_remote::RemoteModelConfigTarget,
    model_config_diagnostic: vibe_protocol::ModelConfigDiagnosticResult,
    file_view: vibe_remote::RemoteFileView,
    file_locate_request: vibe_remote::RemoteFileLocateRequest,
    file_location: vibe_remote::RemoteFileLocation,
    file_chunk: vibe_remote::RemoteFileChunk,
    output: OutputFrame,
    resume: ResumeState,
}

fn main() {
    let destination = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .expect("usage: export_remote_schema <destination>");
    let schema = serde_json::to_string_pretty(&schema_for!(RemoteV1)).expect("serialize schema");
    fs::write(destination, format!("{schema}\n")).expect("write schema");
}
