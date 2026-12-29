mod agy_integration;
mod attention;
mod automation;
mod claude_integration;
mod codex_title;
mod completion_badge;
mod continuation;
mod git_workspace;
mod mini;
mod model_configs;
mod notification_content;
mod notifications;
mod pi_integration;
mod projects;
mod release_updates;
mod workspace;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    str::FromStr,
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use vibe_i18n::desktop as text;
use vibe_platform::{PlatformError, PlatformErrorCode, configure_background_command};
use vibe_protocol::{
    AccessBindScope, AccessConfigureRequest, AccessDeviceState, AccessRevokeRequest, CapabilityId,
    CapabilityReason, ComponentKind, ConversationForkRequest, ConversationProcessIdentity,
    ConversationReadRequest, ConversationReadResult, ConversationRuntimeStatus,
    ConversationSendRequest, ConversationStopRequest, ConversationTerminalReplyRequest,
    ConversationTerminalReplyResult, ConversationTerminatePreviewRequest,
    ConversationTerminatePreviewResult, ConversationTerminateRequest, GuardConfigureRequest,
    GuardManagedTerminalTarget, GuardReviewRequest, GuardRuntimePauseReason, GuardRuntimeState,
    HostGeneration, HostInputKind, HostResizeRequest, OperationId, ReleaseMetadata, Revision,
    TerminalCreateRequest, TerminalEndRequest, TerminalId, TerminalInputRequest,
    TerminalOutputRequest, TerminalResizeRequest, ToolKind, ToolSessionId,
};
use vibe_service::{ServiceClient, ServiceClientError};

use notification_content::{ReplyRead, ReplyReader, TerminalTarget};

const SERVICE_START_TIMEOUT: Duration = Duration::from_secs(5);
const SERVICE_START_POLL: Duration = Duration::from_millis(50);
const SERVICE_STOP_TIMEOUT: Duration = Duration::from_secs(15);

static SERVICE_START_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

static INTERFACE_LOCALE: OnceLock<std::sync::Mutex<vibe_protocol::Locale>> = OnceLock::new();

fn locale_cell() -> &'static std::sync::Mutex<vibe_protocol::Locale> {
    INTERFACE_LOCALE.get_or_init(|| {
        std::sync::Mutex::new(vibe_protocol::Locale::resolve(
            vibe_protocol::LocalePreference::Auto,
            vibe_platform::system_locale().as_deref(),
        ))
    })
}

/// The interface language for Desktop-rendered text, kept in sync with the workspace preference.
pub(crate) fn current_locale() -> vibe_protocol::Locale {
    locale_cell()
        .lock()
        .map_or(vibe_protocol::Locale::ZhCn, |value| *value)
}

fn adopt_locale(preferences: Option<&vibe_protocol::WorkspacePreferences>) {
    let preference =
        preferences.map_or(vibe_protocol::LocalePreference::Auto, |value| value.locale);
    let locale =
        vibe_protocol::Locale::resolve(preference, vibe_platform::system_locale().as_deref());
    if let Ok(mut value) = locale_cell().lock() {
        *value = locale;
    }
}

#[tauri::command]
async fn completion_clear(
    targets: Vec<(String, String)>,
    state: tauri::State<'_, attention::SharedAttention>,
) -> Result<usize, String> {
    let result = desktop_client()
        .await?
        .completion_clear(targets.clone())
        .await
        .map_err(desktop_error)?;
    if let Ok(mut state) = state.lock() {
        state.mark_viewed(&targets);
    }
    Ok(result)
}

#[derive(Serialize)]
struct Hello {
    protocol: u16,
    platform: vibe_platform::PlatformKind,
    version: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppSnapshot {
    protocol: u16,
    platform: vibe_platform::PlatformKind,
    version: &'static str,
    connection: &'static str,
    connection_detail: String,
    capabilities: Vec<DesktopCapability>,
    sessions: Vec<DesktopSession>,
    terminals: Vec<DesktopTerminal>,
    remote_enabled: bool,
    remote_lan_url: Option<String>,
    remote_tailscale_url: Option<String>,
    remote_tailscale_enabled: bool,
    remote_tailscale_mode: Option<vibe_protocol::AccessTailscaleMode>,
    remote_tailscale_status: Option<vibe_protocol::AccessTailscaleStatus>,
    remote_tailscale_https: Option<vibe_protocol::AccessTailscaleHttpsStatus>,
    remote_scope: vibe_protocol::AccessBindScope,
    remote_network: Option<vibe_protocol::AccessNetworkResult>,
    remote_certificate: Option<vibe_protocol::AccessCertificate>,
    remote_error: bool,
    remote_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_external_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_external_upstream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_address: Option<String>,
    /// ADR0385 user-owned Cloudflare relay; absent from older Services.
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_relay: Option<vibe_protocol::AccessRelayStatus>,
    devices: Vec<DesktopDevice>,
    last_updated_at_ms: Option<u64>,
    preferences: Option<vibe_protocol::WorkspacePreferences>,
}

#[derive(Serialize)]
pub struct DesktopCapability {
    id: String,
    available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)] // Independent fields in the public desktop projection.
pub struct DesktopSession {
    pub completion_pending: bool,
    pub not_started: bool,
    /// Native session launched by a Vibe Keeper embedded terminal; hidden from the external list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub embedded_terminal: bool,
    pub id: String,
    pub tool: String,
    pub name: String,
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch_config: Option<vibe_protocol::ConversationLaunchConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_file_state: Option<vibe_protocol::ConversationConfigFileState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_config: Option<vibe_protocol::ConversationSessionConfig>,
    pub status: String,
    pub guard_enabled: bool,
    pub guard_attempt: u32,
    pub updated_label: String,
    pub preview: String,
    pub can_send: bool,
    pub can_guard: bool,
    pub actions: vibe_protocol::ConversationActions,
    pub guard_state: Option<GuardRuntimeState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard_retry_policy: Option<vibe_protocol::GuardRetryPolicy>,
    pub guard_trigger_log: Vec<vibe_protocol::GuardRuleTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard_pause_reason: Option<GuardRuntimePauseReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_turn_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopTerminal {
    pub id: String,
    pub host_generation: String,
    pub name: String,
    pub directory: String,
    pub command: String,
    pub connected: bool,
    pub favorite: bool,
    pub output: Vec<String>,
    pub output_gap: bool,
    pub state: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopDevice {
    pub id: String,
    pub name: String,
    pub last_seen_label: String,
    pub state: String,
    pub revision: u64,
}

#[tauri::command]
fn hello() -> Hello {
    Hello {
        protocol: vibe_protocol::PROTOCOL_VERSION,
        platform: vibe_platform::current_platform(),
        version: env!("CARGO_PKG_VERSION"),
    }
}

#[tauri::command]
async fn app_snapshot() -> Result<AppSnapshot, String> {
    Ok(match connected_snapshot().await {
        Ok(snapshot) => snapshot,
        Err(ServiceClientError::Json(_)) => {
            let mut snapshot = degraded_snapshot();
            text::service_incompatible(current_locale())
                .clone_into(&mut snapshot.connection_detail);
            snapshot
        }
        Err(_) => degraded_snapshot(),
    })
}

#[tauri::command]
async fn tailscale_status() -> vibe_platform::TailscaleStatus {
    vibe_platform::tailscale_status(current_locale()).await
}

#[tauri::command]
async fn tailscale_open() -> Result<(), String> {
    vibe_platform::open_tailscale()
        .await
        .map_err(|_| text::tailscale_open_failed(current_locale()).to_owned())
}

#[tauri::command]
async fn tailscale_https_authorize() -> Result<(), String> {
    let status = desktop_client()
        .await?
        .access_status()
        .await
        .map_err(desktop_error)?;
    let url = status
        .tailscale_https
        .filter(|value| {
            value.state == vibe_protocol::AccessTailscaleHttpsState::AuthorizationRequired
        })
        .and_then(|value| value.authorization_url)
        .filter(|url| vibe_platform::valid_tailscale_authorization_url(url))
        .ok_or_else(|| text::authorization_expired(current_locale()).to_owned())?;
    vibe_platform::open_browser_url(&url)
        .await
        .map_err(|_| text::authorization_open_failed(current_locale()).to_owned())
}

#[tauri::command]
async fn local_browser_open() -> Result<(), String> {
    let client = ensure_service_client().await.map_err(desktop_error)?;
    let access = client.access_status().await.map_err(desktop_error)?;
    if !access.enabled {
        return Err(text::remote_disabled(current_locale()).to_owned());
    }
    let url = access
        .url
        .ok_or_else(|| text::no_access_address(current_locale()).to_owned())?;
    vibe_platform::open_browser_url(&url)
        .await
        .map_err(|_| text::browser_open_failed(current_locale()).to_owned())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionSnapshot {
    sources: Vec<vibe_protocol::ConversationSourceStatus>,
    sessions: Vec<DesktopSession>,
    last_updated_at_ms: Option<u64>,
    discovery_duration_ms: u64,
    read_duration_ms: u64,
}

#[tauri::command]
async fn app_sessions_snapshot() -> Result<SessionSnapshot, String> {
    read_sessions_snapshot().await.map(|(snapshot, _)| snapshot)
}

async fn read_sessions_snapshot()
-> Result<(SessionSnapshot, Option<vibe_protocol::WorkspacePreferences>), String> {
    let started = Instant::now();
    let client = desktop_client().await?;
    let discovery_started = Instant::now();
    let conversations = client.conversation_list().await.map_err(desktop_error)?;
    let discovery_duration_ms = elapsed_millis(discovery_started);
    let guards = client
        .guard_list()
        .await
        .map_err(desktop_error)?
        .guards
        .into_iter()
        .map(|guard| (guard.session_id.to_string(), guard))
        .collect::<HashMap<_, _>>();
    let preferences = client
        .call::<_, vibe_protocol::WorkspacePreferences>(
            "workspace.preferences.get",
            serde_json::json!({}),
        )
        .await
        .ok();
    adopt_locale(preferences.as_ref());
    Ok((
        SessionSnapshot {
            sources: conversations.sources,
            sessions: conversations
                .conversations
                .into_iter()
                .filter(|conversation| {
                    !conversations
                        .hidden_session_ids
                        .contains(&conversation.session_id)
                })
                .map(|conversation| {
                    let guard = guards.get(conversation.session_id.as_str());
                    desktop_session(conversation, guard, preferences.as_ref())
                })
                .collect(),
            last_updated_at_ms: snapshot_time(),
            discovery_duration_ms,
            read_duration_ms: elapsed_millis(started),
        },
        preferences,
    ))
}

fn elapsed_millis(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[allow(clippy::too_many_lines)]
async fn connected_snapshot() -> Result<AppSnapshot, ServiceClientError> {
    let client = ensure_service_client().await?;
    let service_state = client.system_state().await?;
    let access = client.access_status().await?;
    let remote_network = client
        .call::<_, vibe_protocol::AccessNetworkResult>("access.network", serde_json::json!({}))
        .await
        .ok()
        .or_else(|| {
            vibe_platform::local_network_addresses()
                .ok()
                .map(|addresses| vibe_protocol::AccessNetworkResult {
                    addresses: addresses.into_iter().map(|ip| ip.to_string()).collect(),
                })
        });
    let device_list = client.access_devices().await?;
    let preferences = client
        .call::<_, vibe_protocol::WorkspacePreferences>(
            "workspace.preferences.get",
            serde_json::json!({}),
        )
        .await
        .ok();
    adopt_locale(preferences.as_ref());
    Ok(AppSnapshot {
        protocol: vibe_protocol::PROTOCOL_VERSION,
        platform: vibe_platform::current_platform(),
        version: env!("CARGO_PKG_VERSION"),
        connection: "connected",
        connection_detail: text::service_ok_detail(current_locale())
            .replace("{}", &service_state.schema_version.to_string()),
        capabilities: desktop_capabilities(client.hello()),
        sessions: Vec::new(),
        terminals: Vec::new(),
        remote_enabled: access.enabled,
        remote_lan_url: access.lan_url,
        remote_tailscale_url: access.tailscale_url,
        remote_tailscale_enabled: access.tailscale_enabled,
        remote_tailscale_mode: access.tailscale_mode,
        remote_tailscale_status: access.tailscale_status,
        remote_tailscale_https: access.tailscale_https,
        remote_scope: access.scope,
        remote_network,
        remote_certificate: access.certificate,
        remote_error: access.error.is_some(),
        remote_revision: access.revision.get(),
        remote_external_origin: access.external_origin,
        remote_external_upstream: access.external_upstream,
        remote_address: access
            .url
            .or_else(|| access.address.map(|address| format!("http://{address}"))),
        remote_relay: access.relay,
        devices: device_list
            .devices
            .into_iter()
            .map(|device| DesktopDevice {
                id: device.device_id.to_string(),
                name: device.display_name,
                last_seen_label: device.paired_at_ms.to_string(),
                state: match device.state {
                    AccessDeviceState::Active => "active",
                    AccessDeviceState::Expired => "expired",
                    AccessDeviceState::Revoked => "revoked",
                }
                .to_owned(),
                revision: device.revision.get(),
            })
            .collect(),
        last_updated_at_ms: snapshot_time(),
        preferences,
    })
}

#[tauri::command]
async fn terminal_launch(
    tool: String,
    display_name: Option<String>,
    working_directory: Option<String>,
    rows: u16,
    columns: u16,
) -> Result<(), String> {
    let request = vibe_protocol::TerminalLaunchRequest {
        create: TerminalCreateRequest {
            operation_id: OperationId::new(),
            display_name,
            working_directory: working_directory.map(PathBuf::from),
            initial_size: HostResizeRequest {
                rows,
                columns,
                pixel_width: 0,
                pixel_height: 0,
            },
        },
        tool: parse_tool(&tool)?,
        profile_id: None,
        expected_revision: None,
    };
    desktop_client()
        .await?
        .call::<_, vibe_protocol::TerminalCreateResult>("terminal.launch", request)
        .await
        .map_err(desktop_error)?;
    Ok(())
}

fn desktop_session(
    conversation: vibe_protocol::ConversationSummary,
    guard: Option<&vibe_protocol::GuardSummary>,
    preferences: Option<&vibe_protocol::WorkspacePreferences>,
) -> DesktopSession {
    let project = conversation
        .working_directory
        .to_string_lossy()
        .into_owned();
    let name = conversation
        .working_directory
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .map_or_else(
            || tool_label(conversation.tool).to_owned(),
            |value| format!("{} · {value}", tool_label(conversation.tool)),
        );
    DesktopSession {
        completion_pending: conversation.completion_pending,
        not_started: conversation.not_started,
        embedded_terminal: conversation.embedded_terminal,
        id: conversation.session_id.to_string(),
        tool: tool_value(conversation.tool).to_owned(),
        name: preferences
            .and_then(|prefs| prefs.session_names.get(conversation.session_id.as_str()))
            .cloned()
            .unwrap_or(name),
        project,
        status: conversation_state_label(conversation.status).to_owned(),
        guard_enabled: guard.is_some_and(|guard| guard.enabled),
        guard_attempt: guard.map_or(0, |guard| guard.attempts),
        updated_label: conversation
            .updated_at
            .unwrap_or_else(|| text::unknown_time(current_locale()).to_owned()),
        preview: conversation.preview,
        can_send: conversation.actions.send,
        can_guard: conversation.actions.guard,
        actions: conversation.actions,
        guard_state: guard.map(|guard| guard.state),
        guard_retry_policy: guard.and_then(|guard| guard.retry_policy.clone()),
        guard_trigger_log: guard.map_or_else(Vec::new, |guard| guard.trigger_log.clone()),
        guard_pause_reason: guard.and_then(|guard| guard.pause_reason),
        native_turn_id: conversation.native_turn_id,
        launch_config: conversation.launch_config,
        config_file_state: conversation.config_file_state,
        session_config: conversation.session_config,
    }
}

fn snapshot_time() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
}

#[tauri::command]
async fn terminal_create(
    display_name: Option<String>,
    working_directory: Option<String>,
    rows: u16,
    columns: u16,
) -> Result<(), String> {
    let client = desktop_client().await?;
    client
        .terminal_create(TerminalCreateRequest {
            operation_id: OperationId::new(),
            display_name,
            working_directory: working_directory.map(PathBuf::from),
            initial_size: HostResizeRequest {
                rows,
                columns,
                pixel_width: 0,
                pixel_height: 0,
            },
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn terminal_read_output(
    terminal_id: String,
    host_generation: String,
    from_sequence: u64,
) -> Result<vibe_protocol::TerminalOutputResult, String> {
    desktop_client()
        .await?
        .terminal_output_consumed(TerminalOutputRequest {
            terminal_id: parse_terminal_id(&terminal_id)?,
            host_generation: parse_host_generation(&host_generation)?,
            from_sequence,
            max_bytes: 64 * 1024,
            timeout_ms: 1_000,
        })
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn terminal_input(
    terminal_id: String,
    host_generation: String,
    kind: String,
    text: Option<String>,
    control_byte: Option<u8>,
) -> Result<(), String> {
    let input = match kind.as_str() {
        "text" => {
            let text = text
                .filter(|value| !value.is_empty())
                .ok_or_else(|| text::terminal_input_empty(current_locale()).to_owned())?;
            if text.len() > 16 * 1024 || text.contains('\0') {
                return Err(text::terminal_input_invalid(current_locale()).to_owned());
            }
            HostInputKind::Text { text }
        }
        "enter" if text.is_none() && control_byte.is_none() => HostInputKind::Enter,
        "control" if text.is_none() => HostInputKind::Control {
            byte: control_byte
                .ok_or_else(|| text::control_key_invalid(current_locale()).to_owned())?,
        },
        _ => return Err(text::terminal_input_kind_invalid(current_locale()).to_owned()),
    };
    let client = desktop_client().await?;
    client
        .terminal_input(TerminalInputRequest {
            terminal_id: parse_terminal_id(&terminal_id)?,
            host_generation: parse_host_generation(&host_generation)?,
            operation_id: OperationId::new(),
            input,
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn terminal_resize(
    terminal_id: String,
    host_generation: String,
    rows: u16,
    columns: u16,
) -> Result<(), String> {
    let client = desktop_client().await?;
    client
        .terminal_resize(TerminalResizeRequest {
            terminal_id: parse_terminal_id(&terminal_id)?,
            host_generation: parse_host_generation(&host_generation)?,
            operation_id: OperationId::new(),
            size: HostResizeRequest {
                rows,
                columns,
                pixel_width: 0,
                pixel_height: 0,
            },
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn terminal_end(terminal_id: String, host_generation: String) -> Result<(), String> {
    let client = desktop_client().await?;
    client
        .terminal_end(TerminalEndRequest {
            terminal_id: parse_terminal_id(&terminal_id)?,
            host_generation: parse_host_generation(&host_generation)?,
            operation_id: OperationId::new(),
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn conversation_read(session_id: String) -> Result<ConversationReadResult, String> {
    desktop_client()
        .await?
        .conversation_read(ConversationReadRequest {
            session_id: parse_session_id(&session_id)?,
        })
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn uuid_context(
    target: vibe_protocol::UuidTargetRequest,
) -> Result<vibe_protocol::UuidActionContext, String> {
    desktop_client()
        .await?
        .call("conversation.uuid_context", target)
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn uuid_validate(
    target: vibe_protocol::UuidTargetRequest,
) -> Result<serde_json::Value, String> {
    desktop_client()
        .await?
        .call("conversation.uuid_validate", target)
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn uuid_read(
    target: vibe_protocol::UuidTargetRequest,
) -> Result<ConversationReadResult, String> {
    desktop_client()
        .await?
        .call("conversation.uuid_read", target)
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn uuid_guard_configure(
    request: vibe_protocol::UuidGuardConfigureRequest,
) -> Result<vibe_protocol::GuardConfigureResult, String> {
    desktop_client()
        .await?
        .call("guard.uuid_configure", request)
        .await
        .map_err(desktop_error)
}

/// Bounded reply reader for attention notifications.
///
/// It only ever uses the dedicated terminal reply read, so a confirmation comes exclusively from
/// the Service's own terminal-turn evidence and is never derived from a detail read.
fn terminal_reply_reader() -> ReplyReader {
    std::sync::Arc::new(|target: TerminalTarget| {
        Box::pin(async move {
            match terminal_reply_read(&target).await {
                Ok(result) => ReplyRead::terminal(result),
                Err(_) => ReplyRead::Unavailable,
            }
        })
    })
}

async fn terminal_reply_read(
    target: &TerminalTarget,
) -> Result<ConversationTerminalReplyResult, String> {
    let session_id = parse_session_id(&target.session_id)?;
    desktop_client()
        .await?
        .conversation_terminal_reply(ConversationTerminalReplyRequest {
            session_id,
            terminal_turn_id: target.turn_id.clone(),
            terminal_status: target.status,
        })
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn conversation_send(session_id: String, text: String) -> Result<(), String> {
    if text.trim().is_empty() || text.len() > 8 * 1024 || text.contains('\0') {
        return Err(text::conversation_message_invalid(current_locale()).to_owned());
    }
    desktop_client()
        .await?
        .conversation_send(ConversationSendRequest {
            session_id: parse_session_id(&session_id)?,
            operation_id: OperationId::new(),
            text,
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn conversation_stop(session_id: String, native_turn_id: String) -> Result<(), String> {
    if native_turn_id.is_empty() || native_turn_id.len() > 128 {
        return Err(text::native_turn_invalid(current_locale()).to_owned());
    }
    desktop_client()
        .await?
        .conversation_stop(ConversationStopRequest {
            operation_id: OperationId::new(),
            session_id: parse_session_id(&session_id)?,
            native_turn_id,
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn conversation_close(session_id: String) -> Result<(), String> {
    desktop_client()
        .await?
        .conversation_close(vibe_protocol::ConversationCloseRequest {
            operation_id: OperationId::new(),
            session_id: parse_session_id(&session_id)?,
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn conversation_terminate_preview(
    session_id: String,
) -> Result<ConversationTerminatePreviewResult, String> {
    desktop_client()
        .await?
        .conversation_terminate_preview(ConversationTerminatePreviewRequest {
            session_id: parse_session_id(&session_id)?,
        })
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn conversation_terminate(
    session_id: String,
    process: ConversationProcessIdentity,
) -> Result<(), String> {
    desktop_client()
        .await?
        .conversation_terminate(ConversationTerminateRequest {
            operation_id: OperationId::new(),
            session_id: parse_session_id(&session_id)?,
            expected_process: process,
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn conversation_fork(
    session_id: String,
    native_turn_id: String,
    before: bool,
) -> Result<(), String> {
    if native_turn_id.is_empty() || native_turn_id.len() > 128 {
        return Err(text::native_turn_invalid(current_locale()).to_owned());
    }
    desktop_client()
        .await?
        .conversation_fork(ConversationForkRequest {
            operation_id: OperationId::new(),
            session_id: parse_session_id(&session_id)?,
            native_turn_id,
            before,
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn guard_preview(
    request: vibe_protocol::GuardPreviewRequest,
) -> Result<vibe_protocol::GuardPreviewResult, String> {
    desktop_client()
        .await?
        .call("guard.preview", request)
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn guard_review(session_id: String) -> Result<(), String> {
    desktop_client()
        .await?
        .guard_review(GuardReviewRequest {
            operation_id: OperationId::new(),
            session_id: parse_session_id(&session_id)?,
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn guard_configure(
    session_id: String,
    enabled: bool,
    managed_terminal: Option<GuardManagedTerminalTarget>,
    continuation: Option<String>,
    retry_delay_ms: u64,
    max_attempts: u32,
    retry_policy: Option<vibe_protocol::GuardRetryPolicy>,
) -> Result<(), String> {
    if enabled {
        if continuation.as_deref().is_none_or(str::is_empty) {
            return Err(text::guard_identity_required(current_locale()).to_owned());
        }
        if retry_delay_ms == 0 || max_attempts == 0 {
            return Err(text::guard_retry_invalid(current_locale()).to_owned());
        }
    }
    desktop_client()
        .await?
        .guard_configure(GuardConfigureRequest {
            operation_id: OperationId::new(),
            session_id: parse_session_id(&session_id)?,
            enabled,
            managed_terminal,
            continuation,
            retry_delay_ms,
            max_attempts,
            retry_policy,
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri injects the shared attention state.
async fn workspace_preferences_save(
    preferences: vibe_protocol::WorkspacePreferences,
    state: tauri::State<'_, attention::SharedAttention>,
) -> Result<vibe_protocol::WorkspacePreferences, String> {
    let notifications_enabled = preferences.system_notifications_enabled;
    let system_error_notifications_enabled = preferences.system_error_notifications_enabled;
    let notification_channels = preferences.notification_channels.clone();
    let saved = desktop_client()
        .await?
        .call::<_, vibe_protocol::WorkspacePreferences>(
            "workspace.preferences.save",
            vibe_protocol::WorkspacePreferencesSaveRequest {
                operation_id: OperationId::new(),
                expected_revision: preferences.revision,
                preferences,
            },
        )
        .await
        .map_err(desktop_error)?;
    if saved.system_notifications_enabled != notifications_enabled {
        return Err(text::notifications_unconfirmed(current_locale()).into());
    }
    if saved.system_error_notifications_enabled != system_error_notifications_enabled {
        return Err(text::notifications_unconfirmed(current_locale()).into());
    }
    if saved.notification_channels != notification_channels {
        return Err(text::channels_unconfirmed(current_locale()).into());
    }
    adopt_locale(Some(&saved));
    state
        .lock()
        .map_err(|_| text::settings_update_failed(current_locale()))?
        .apply_policy(Some(attention::NotificationPolicy::from(&saved)));
    Ok(saved)
}

#[tauri::command]
async fn accessibility_settings_open() -> Result<(), String> {
    vibe_platform::open_accessibility_settings()
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn access_configure(enabled: bool) -> Result<(), String> {
    desktop_client()
        .await?
        .access_configure(AccessConfigureRequest {
            operation_id: OperationId::new(),
            enabled,
            scope: AccessBindScope::Loopback,
            port: 0,
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn access_lan_configure(address: String) -> Result<(), String> {
    desktop_client()
        .await?
        .call::<_, vibe_protocol::AccessConfigureResult>(
            "access.lan.configure",
            vibe_protocol::AccessLanConfigureRequest {
                operation_id: OperationId::new(),
                address,
                port: 0,
            },
        )
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn access_external_configure(origin: Option<String>, revision: u64) -> Result<(), String> {
    desktop_client()
        .await?
        .call::<_, vibe_protocol::AccessConfigureResult>(
            "access.external.configure",
            vibe_protocol::AccessExternalConfigureRequest {
                operation_id: OperationId::new(),
                expected_revision: Revision::new(revision),
                origin,
            },
        )
        .await
        .map_err(desktop_error)?;
    Ok(())
}

/// Deploys the relay Worker into the user's Cloudflare account (ADR0385). The API token is
/// passed straight to the local Service and never stored by the Desktop.
#[tauri::command]
async fn access_relay_deploy(
    api_token: Option<String>,
    custom_domain: Option<String>,
    reset_identity: bool,
) -> Result<(), String> {
    desktop_client()
        .await?
        .call::<_, vibe_protocol::AccessConfigureResult>(
            "access.relay.deploy",
            vibe_protocol::AccessRelayDeployRequest {
                operation_id: OperationId::new(),
                api_token,
                custom_domain,
                reset_identity,
            },
        )
        .await
        .map_err(relay_error)?;
    Ok(())
}

#[tauri::command]
async fn access_relay_configure(enabled: bool, revision: u64) -> Result<(), String> {
    desktop_client()
        .await?
        .call::<_, vibe_protocol::AccessConfigureResult>(
            "access.relay.configure",
            vibe_protocol::AccessRelayConfigureRequest {
                operation_id: OperationId::new(),
                expected_revision: Revision::new(revision),
                enabled,
            },
        )
        .await
        .map_err(relay_error)?;
    Ok(())
}

#[tauri::command]
async fn access_tailscale_configure(
    enabled: bool,
    revision: u64,
    mode: Option<vibe_protocol::AccessTailscaleMode>,
) -> Result<(), String> {
    let client = desktop_client().await?;
    if mode == Some(vibe_protocol::AccessTailscaleMode::Http)
        && client
            .access_status()
            .await
            .map_err(desktop_error)?
            .tailscale_mode
            .is_none()
    {
        return Err(text::http_fallback_unsupported(current_locale()).to_owned());
    }
    client
        .call::<_, vibe_protocol::AccessConfigureResult>(
            "access.tailscale.configure",
            vibe_protocol::AccessTailscaleConfigureRequest {
                operation_id: OperationId::new(),
                expected_revision: Revision::new(revision),
                enabled,
                mode,
            },
        )
        .await
        .map_err(desktop_error)?;
    Ok(())
}

#[tauri::command]
async fn access_pair() -> Result<vibe_protocol::AccessPairResult, String> {
    desktop_client()
        .await?
        .access_pair()
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn access_pair_status(
    pairing_id: String,
) -> Result<vibe_protocol::AccessPairStatusResult, String> {
    let pairing_id = pairing_id
        .parse()
        .map_err(|_| text::pairing_identity_invalid(current_locale()).to_owned())?;
    desktop_client()
        .await?
        .access_pair_status(pairing_id)
        .await
        .map_err(desktop_error)
}

#[tauri::command]
async fn access_revoke(device_id: String, revision: u64) -> Result<(), String> {
    desktop_client()
        .await?
        .access_revoke(AccessRevokeRequest {
            operation_id: OperationId::new(),
            device_id: device_id
                .parse()
                .map_err(|_| text::device_identity_invalid(current_locale()).to_owned())?,
            expected_revision: Revision::new(revision),
        })
        .await
        .map_err(desktop_error)?;
    Ok(())
}

fn service_bootstrap_error() -> ServiceClientError {
    ServiceClientError::Platform(PlatformError::new(
        PlatformErrorCode::Io,
        "bundled Service could not be started",
        false,
    ))
}

fn service_startable(error: &ServiceClientError) -> bool {
    matches!(
        error,
        ServiceClientError::Platform(platform)
            if matches!(
                platform.code,
                PlatformErrorCode::NotFound
                    | PlatformErrorCode::Unavailable
                    | PlatformErrorCode::Io
            )
    )
}

fn sibling_service_path(current_executable: &Path) -> Option<PathBuf> {
    current_executable.parent().map(|parent| {
        parent.join(if cfg!(windows) {
            "vibe-service.exe"
        } else {
            "vibe-service"
        })
    })
}

fn bundled_service_path() -> Result<PathBuf, ServiceClientError> {
    if let Some(path) = std::env::var_os("VIBE_SERVICE_BIN") {
        return Ok(PathBuf::from(path));
    }
    let current = std::env::current_exe().map_err(|_| service_bootstrap_error())?;
    sibling_service_path(&current).ok_or_else(service_bootstrap_error)
}

async fn ensure_service_client() -> Result<ServiceClient, ServiceClientError> {
    let lock = SERVICE_START_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    match ServiceClient::connect_current_user(ComponentKind::Desktop).await {
        Ok(client) => return Ok(client),
        Err(error) if !service_startable(&error) => return Err(error),
        Err(_) => {}
    }

    let executable = bundled_service_path()?;
    let mut command = Command::new(&executable);
    configure_background_command(&mut command);
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        command.env(
            "PATH",
            desktop_tool_path(&PathBuf::from(home), std::env::var_os("PATH").as_deref()),
        );
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| service_bootstrap_error())?;

    let deadline = tokio::time::Instant::now() + SERVICE_START_TIMEOUT;
    loop {
        match ServiceClient::connect_current_user(ComponentKind::Desktop).await {
            Ok(client) => return Ok(client),
            Err(error) if !service_startable(&error) => return Err(error),
            Err(error) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(error);
                }
                tokio::time::sleep(SERVICE_START_POLL).await;
            }
        }
    }
}

/// Runs `replace` while no Service is running and none can be started from here (ADR0585).
/// Built-in terminals live in their own Hosts and are not touched.
async fn with_service_stopped(
    replace: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let lock = SERVICE_START_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    match ServiceClient::connect_current_user(ComponentKind::Desktop).await {
        Ok(client) => {
            client
                .stop_for_update()
                .await
                .map_err(|_| "service_busy".to_owned())?;
        }
        Err(error) if service_startable(&error) => {}
        Err(_) => return Err("service_busy".into()),
    }
    let deadline = tokio::time::Instant::now() + SERVICE_STOP_TIMEOUT;
    while !matches!(
        ServiceClient::connect_current_user(ComponentKind::Desktop).await,
        Err(error) if service_startable(&error)
    ) {
        if tokio::time::Instant::now() >= deadline {
            return Err("service_busy".into());
        }
        tokio::time::sleep(SERVICE_START_POLL).await;
    }
    tokio::task::spawn_blocking(replace)
        .await
        .map_err(|_| "install_failed".to_owned())?
}

#[cfg(target_os = "macos")]
fn desktop_tool_path(
    home: &std::path::Path,
    inherited: Option<&std::ffi::OsStr>,
) -> std::ffi::OsString {
    let mut paths: Vec<PathBuf> = inherited
        .map(|value| std::env::split_paths(value).collect())
        .unwrap_or_default();
    paths.extend(vibe_platform::standard_tool_directories(home));
    paths.retain(|path| path.is_absolute() && path.is_dir());
    std::env::join_paths(paths).unwrap_or_else(|_| inherited.unwrap_or_default().to_owned())
}

async fn desktop_client() -> Result<ServiceClient, String> {
    ensure_service_client().await.map_err(desktop_error)
}

fn parse_terminal_id(value: &str) -> Result<TerminalId, String> {
    TerminalId::from_str(value)
        .map_err(|_| text::terminal_identity_invalid(current_locale()).to_owned())
}

fn parse_host_generation(value: &str) -> Result<HostGeneration, String> {
    HostGeneration::from_str(value)
        .map_err(|_| text::host_generation_invalid(current_locale()).to_owned())
}

fn parse_session_id(value: &str) -> Result<ToolSessionId, String> {
    ToolSessionId::parse(value)
        .map_err(|_| text::session_identity_invalid(current_locale()).to_owned())
}

fn parse_tool(value: &str) -> Result<ToolKind, String> {
    ToolKind::parse(value).ok_or_else(|| text::tool_kind_invalid(current_locale()).to_owned())
}

/// Relay failures carry a localized, actionable Service message (token, subdomain, network).
fn relay_error(error: ServiceClientError) -> String {
    match error {
        ServiceClientError::Remote(error) => error.message,
        other => desktop_error(other),
    }
}

fn desktop_error(error: ServiceClientError) -> String {
    match error {
        ServiceClientError::Remote(error) => {
            text::service_rejected(current_locale()).replace("{:?}", &format!("{:?}", error.code))
        }
        _ => text::service_unreachable_no_retry(current_locale()).to_owned(),
    }
}

const fn tool_value(tool: ToolKind) -> &'static str {
    tool.as_str()
}

const fn tool_label(tool: ToolKind) -> &'static str {
    tool.label()
}

const fn conversation_state_label(state: ConversationRuntimeStatus) -> &'static str {
    match state {
        ConversationRuntimeStatus::InProgress => "working",
        ConversationRuntimeStatus::Failed => "failed",
        ConversationRuntimeStatus::Idle => "idle",
        ConversationRuntimeStatus::Completed => "completed",
        ConversationRuntimeStatus::Closed => "closed",
        ConversationRuntimeStatus::Unknown => "unknown",
    }
}

const fn capability_id(id: CapabilityId) -> &'static str {
    match id {
        CapabilityId::NativeContinuationV1 => "native_continuation_v1",
        CapabilityId::CodexPostPromptV1 => "codex.post_prompt_v1",
        CapabilityId::TerminalManaged => "terminal.managed",
        CapabilityId::TerminalSharedInputV1 => "terminal.shared_input_v1",
        CapabilityId::TerminalHistoryV1 => "terminal.history_v1",
        CapabilityId::WindowDiscovery => "window.discovery",
        CapabilityId::WindowFocus => "window.focus",
        CapabilityId::WindowTextInput => "window.text_input",
        CapabilityId::WindowKeyInput => "window.key_input",
        CapabilityId::ConversationNativeHistoryV1 => "conversation.native_history_v1",
        CapabilityId::ConversationTerminalReplyV1 => "conversation.terminal_reply_v1",
        CapabilityId::ConversationStopV1 => "conversation.stop_v1",
        CapabilityId::ConversationCloseV1 => "conversation.close_v1",
        CapabilityId::ConversationTerminateV1 => "conversation.terminate_v1",
        CapabilityId::ConversationForkV1 => "conversation.fork_v1",
        CapabilityId::RemoteAccessV1 => "remote.access_v1",
    }
}

const fn capability_reason(reason: CapabilityReason) -> &'static str {
    match reason {
        CapabilityReason::UnsupportedPlatform => "unsupported_platform",
        CapabilityReason::MissingPermission => "missing_permission",
        CapabilityReason::MissingDependency => "missing_dependency",
        CapabilityReason::IncompatibleVersion => "incompatible_version",
        CapabilityReason::TemporarilyUnavailable => "temporarily_unavailable",
        CapabilityReason::PolicyDisabled => "policy_disabled",
    }
}

fn desktop_capabilities(hello: &vibe_protocol::SystemHelloResult) -> Vec<DesktopCapability> {
    const ALL: [CapabilityId; 15] = [
        CapabilityId::NativeContinuationV1,
        CapabilityId::CodexPostPromptV1,
        CapabilityId::TerminalManaged,
        CapabilityId::TerminalSharedInputV1,
        CapabilityId::TerminalHistoryV1,
        CapabilityId::WindowDiscovery,
        CapabilityId::WindowFocus,
        CapabilityId::WindowTextInput,
        CapabilityId::WindowKeyInput,
        CapabilityId::ConversationNativeHistoryV1,
        CapabilityId::ConversationStopV1,
        CapabilityId::ConversationCloseV1,
        CapabilityId::ConversationTerminateV1,
        CapabilityId::ConversationForkV1,
        CapabilityId::RemoteAccessV1,
    ];
    ALL.into_iter()
        .map(|id| {
            hello.service.capabilities.get(id).map_or_else(
                || DesktopCapability {
                    id: capability_id(id).to_owned(),
                    available: false,
                    reason: Some("temporarily_unavailable".to_owned()),
                    detail: Some(text::capability_planned(current_locale()).to_owned()),
                },
                |capability| DesktopCapability {
                    id: capability_id(id).to_owned(),
                    available: capability.available,
                    reason: capability.reason.map(capability_reason).map(str::to_owned),
                    detail: capability.detail.clone(),
                },
            )
        })
        .collect()
}

fn degraded_snapshot() -> AppSnapshot {
    AppSnapshot {
        protocol: vibe_protocol::PROTOCOL_VERSION,
        platform: vibe_platform::current_platform(),
        version: env!("CARGO_PKG_VERSION"),
        connection: "degraded",
        connection_detail: text::service_disconnected(current_locale()).to_owned(),
        capabilities: desktop_capabilities(&vibe_protocol::SystemHelloResult {
            service: vibe_protocol::Hello {
                component: ComponentKind::Service,
                component_version: env!("CARGO_PKG_VERSION").to_owned(),
                protocols: vibe_protocol::ProtocolRange::CURRENT,
                capabilities: vibe_protocol::CapabilitySet::new(Vec::new())
                    .expect("empty capabilities"),
            },
            negotiated: vibe_protocol::ProtocolRange::CURRENT
                .negotiate(vibe_protocol::ProtocolRange::CURRENT)
                .expect("current protocol negotiates"),
        }),
        sessions: Vec::new(),
        terminals: Vec::new(),
        remote_enabled: false,
        remote_lan_url: None,
        remote_tailscale_url: None,
        remote_tailscale_enabled: false,
        remote_tailscale_mode: None,
        remote_tailscale_status: None,
        remote_tailscale_https: None,
        remote_scope: vibe_protocol::AccessBindScope::Loopback,
        remote_network: None,
        remote_certificate: None,
        remote_error: false,
        remote_revision: 0,
        remote_external_origin: None,
        remote_external_upstream: None,
        remote_address: None,
        remote_relay: None,
        devices: Vec::new(),
        last_updated_at_ms: None,
        preferences: None,
    }
}

fn desktop_builder(config: &tauri::Config) -> tauri::Builder<tauri::Wry> {
    #[cfg(target_os = "macos")]
    let release_platform = release_updates::ReleasePlatform::Mac;
    #[cfg(target_os = "windows")]
    let release_platform = release_updates::ReleasePlatform::Windows;
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let release_platform = release_updates::ReleasePlatform::Unsupported;
    let builder =
        tauri::Builder::default().manage(release_updates::ReleaseUpdates::new(release_platform));
    #[cfg(target_os = "windows")]
    let builder = builder.plugin(tauri_plugin_notification::init());
    // Development builds carry no update key, so the plugin would refuse to start.
    if release_updates::updater_configured(config) {
        return builder.plugin(tauri_plugin_updater::Builder::new().build());
    }
    builder
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// Starts the native desktop shell.
///
/// # Panics
///
/// Panics when Tauri cannot initialize or the desktop event loop fails.
pub fn run() {
    vibe_platform::install_panic_hook(
        "vibe-desktop",
        env!("CARGO_PKG_VERSION"),
        vibe_service::ServiceConfig::for_current_user()
            .ok()
            .map(|config| config.state_root().to_path_buf()),
    );
    let context = app_context();
    desktop_builder(context.config())
        .manage(attention::SharedAttention::default())
        .setup(|app| {
            notifications::initialize(app.handle());
            attention::start(app.handle());
            #[cfg(feature = "local-update-test")]
            release_updates::run_update_test(app.handle());
            vibe_platform::prewarm_project_directory_picker(current_locale());
            #[cfg(target_os = "macos")]
            workspace::install_save_as_menu(app.handle())?;
            #[cfg(target_os = "macos")]
            vibe_platform::keep_maximized_windows_clear_of_dock()?;
            Ok(())
        })
        .on_menu_event(|app, event| workspace::forward_menu_event(app, &event))
        .on_window_event(|window, event| {
            workspace::hold_close_with_unsaved_edits(window, event);
            mini::restore_main_after_mini(window, event);
        })
        .invoke_handler(desktop_handlers())
        .build(context)
        .expect("failed to build Vibe Keeper desktop")
        .run(|app, event| {
            // ADR0512: a Dock click brings back a main window the mini window hid.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                mini::show_hidden_main(app);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}

// Tauri requires one command registry; entries contain no branching logic.
#[allow(clippy::too_many_lines)]
fn desktop_handlers() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        git_workspace::workspace_git_diff,
        git_workspace::git_invoke,
        release_updates::release_update_info,
        release_updates::release_update_check,
        release_updates::release_update_open,
        release_updates::release_update_install,
        codex_title::codex_title_config_status,
        codex_title::codex_title_config_enable,
        claude_integration::claude_integration_status,
        claude_integration::claude_integration_configure,
        pi_integration::pi_integration_status,
        pi_integration::pi_integration_configure,
        agy_integration::agy_integration_status,
        agy_integration::agy_integration_configure,
        automation::automation_list,
        automation::automation_get,
        automation::automation_targets,
        automation::automation_save,
        automation::automation_control,
        mini::mini_open,
        mini::mini_show_main,
        mini::mini_pin,
        mini::mini_snapshot,
        mini::mini_reply_preview,
        mini::mini_main_action,
        mini::mini_main_action_take,
        mini::mini_refresh,
        mini::mini_session_open,
        mini::session_navigation,
        mini::session_navigation_failure,
        mini::session_navigation_result,
        attention::attention_snapshot,
        attention::attention_update,
        completion_clear,
        attention::notification_queue_clear,
        attention::notification_settings_open,
        accessibility_settings_open,
        notifications::notification_permission,
        notifications::notification_test,
        notifications::notification_channel_test,
        hello,
        app_snapshot,
        app_sessions_snapshot,
        tailscale_status,
        tailscale_https_authorize,
        tailscale_open,
        local_browser_open,
        workspace::workspace_list,
        workspace::workspace_launch,
        workspace::workspace_shell,
        workspace::workspace_shell_launch,
        workspace::workspace_operation,
        workspace::workspace_status,
        workspace::workspace_files,
        workspace::workspace_open_file,
        workspace::workspace_open_file_with,
        workspace::workspace_reveal_file,
        workspace::workspace_roots_list,
        workspace::workspace_roots_choose,
        workspace::workspace_roots_add_target,
        workspace::workspace_roots_remove,
        workspace::workspace_read_file,
        workspace::workspace_create_entry,
        workspace::workspace_write_file,
        workspace::workspace_file_stat,
        workspace::workspace_format_file,
        workspace::workspace_read_file_window,
        workspace::workspace_search_file_lines,
        workspace::workspace_path_stamps,
        workspace::workspace_find_files,
        workspace::workspace_search_text,
        workspace::workspace_replace_text,
        workspace::workspace_undo_replace,
        workspace::workspace_delete_entry,
        workspace::workspace_rename_entry,
        workspace::workspace_move_entry,
        workspace::workspace_copy_entry,
        workspace::scratch_list,
        workspace::scratch_read,
        workspace::scratch_write,
        workspace::scratch_delete,
        workspace::workspace_save_as,
        workspace::menu_save_as_available,
        workspace::workspace_set_unsaved,
        workspace::workspace_close_discarding,
        workspace::workspace_open_url,
        workspace::workspace_reveal_terminal_path,
        workspace::workspace_clipboard_read,
        workspace::workspace_clipboard_write,
        workspace::workspace_input,
        terminal_create,
        terminal_launch,
        continuation::continuation_prepare,
        continuation::continuation_launch,
        continuation::continuation_operation,
        continuation::continuation_discard,
        projects::project_list,
        model_configs::model_routing_terminal_status,
        model_configs::model_config_list,
        model_configs::model_config_diagnose,
        model_configs::model_config_read,
        model_configs::model_config_preview,
        model_configs::model_config_save,
        model_configs::model_config_remove,
        model_configs::text_translate,
        projects::recent_directory_forget,
        projects::project_choose_directory,
        terminal_input,
        terminal_read_output,
        terminal_resize,
        terminal_end,
        conversation_read,
        uuid_context,
        uuid_validate,
        uuid_read,
        uuid_guard_configure,
        conversation_send,
        conversation_stop,
        conversation_terminate_preview,
        conversation_close,
        conversation_terminate,
        conversation_fork,
        guard_preview,
        guard_review,
        guard_configure,
        workspace_preferences_save,
        access_configure,
        access_lan_configure,
        access_external_configure,
        access_tailscale_configure,
        access_relay_deploy,
        access_relay_configure,
        access_pair,
        access_pair_status,
        access_revoke
    ]
}

#[must_use]
pub fn release_metadata() -> ReleaseMetadata {
    ReleaseMetadata::current(ComponentKind::Desktop, env!("CARGO_PKG_VERSION"))
}

fn app_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_uses_the_shared_protocol() {
        assert_eq!(hello().protocol, vibe_protocol::PROTOCOL_VERSION);
    }

    #[test]
    fn desktop_snapshot_is_safe_when_the_service_is_unavailable() {
        let value = serde_json::to_value(degraded_snapshot()).expect("serialize desktop snapshot");
        assert_eq!(value["protocol"], vibe_protocol::PROTOCOL_VERSION);
        assert_eq!(value["connection"], "degraded");
        assert_eq!(value["remoteEnabled"], false);
        assert!(value["lastUpdatedAtMs"].is_null());
        assert!(
            value["capabilities"]
                .as_array()
                .expect("capabilities")
                .iter()
                .all(|entry| entry["available"] == false)
        );
        assert!(value.get("credentials").is_none());
    }

    #[test]
    fn paused_guard_preserves_native_conversation_status_and_unknown_is_not_idle() {
        let session_id =
            ToolSessionId::parse("codex:012345abcdef:00000000-0000-4000-8000-000000000001")
                .unwrap();
        let guard = vibe_protocol::GuardSummary {
            session_id: session_id.clone(),
            enabled: true,
            state: GuardRuntimeState::Paused,
            attempts: 2,
            pause_reason: Some(vibe_protocol::GuardRuntimePauseReason::OutcomeUnknown),
            revision: Revision::INITIAL,
            retry_policy: None,
            trigger_log: Vec::new(),
        };
        for (status, expected) in [
            (ConversationRuntimeStatus::InProgress, "working"),
            (ConversationRuntimeStatus::Unknown, "unknown"),
            (ConversationRuntimeStatus::Completed, "completed"),
            (ConversationRuntimeStatus::Closed, "closed"),
            (ConversationRuntimeStatus::Failed, "failed"),
            (ConversationRuntimeStatus::Idle, "idle"),
        ] {
            let session = desktop_session(
                vibe_protocol::ConversationSummary {
                    completion_pending: false,
                    not_started: false,
                    embedded_terminal: false,
                    guard_enabled: false,
                    display_name: None,
                    config_file_state: Some(vibe_protocol::ConversationConfigFileState::Changed),
                    session_config: Some(vibe_protocol::ConversationSessionConfig::External {
                        switched_after_creation: true,
                    }),
                    launch_config: Some(vibe_protocol::ConversationLaunchConfig::LocalDefault),
                    latest_message_id: None,
                    session_id: session_id.clone(),
                    tool: ToolKind::Codex,
                    working_directory: PathBuf::from("/tmp/project"),
                    created_at: None,
                    updated_at: None,
                    preview: String::new(),
                    status,
                    actions: vibe_protocol::ConversationActions {
                        send_unavailable_reason: None,
                        send: false,
                        stop: false,
                        fork: false,
                        guard: false,
                    },
                    native_turn_id: None,
                },
                Some(&guard),
                None,
            );
            let value = serde_json::to_value(session).unwrap();
            assert_eq!(value["status"], expected);
            assert_eq!(value["guardState"], "paused");
            assert_eq!(value["guardEnabled"], true);
            assert_eq!(value["canSend"], false);
            assert_eq!(value["launchConfig"]["source"], "local_default");
            assert_eq!(value["configFileState"], "changed");
            assert_eq!(value["sessionConfig"]["source"], "external");
            assert_eq!(value["sessionConfig"]["switched_after_creation"], true);
        }
    }

    #[test]
    fn native_window_contract_preserves_minimum_layout_and_csp() {
        let config: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json"))
            .expect("valid Tauri configuration");
        assert_eq!(config["productName"], "Vibe Keeper");
        assert_eq!(config["identifier"], "local.vibe-keeper.desktop");
        let window = &config["app"]["windows"][0];
        assert_eq!(window["label"], "main");
        assert_eq!(window["title"], "Vibe Keeper");
        assert!(window["minWidth"].as_u64().expect("minimum width") >= 930);
        assert!(window["minHeight"].as_u64().expect("minimum height") >= 650);
        // ADR0570: open maximized, not in native full screen.
        assert_eq!(window["maximized"], true);
        assert!(window["fullscreen"].is_null());
        let csp = config["app"]["security"]["csp"].as_str().expect("CSP");
        assert!(csp.contains("default-src 'self'"));
        assert!(!csp.contains("https:"));
        let icons = config["bundle"]["icon"].as_array().expect("bundle icons");
        assert!(icons.iter().any(|icon| icon == "icons/icon.ico"));

        let windows_icon = include_bytes!("../icons/icon.ico");
        assert_eq!(&windows_icon[..4], &[0, 0, 1, 0]);
        assert_ne!(&windows_icon[4..6], &[0, 0]);
    }

    #[test]
    fn development_entrypoint_uses_a_distinct_application_identity() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.dev.conf.json"))
                .expect("valid development Tauri configuration");
        assert_eq!(config["productName"], "Vibe Keeper Dev");
        assert_eq!(config["identifier"], "local.vibe-keeper.desktop.dev");
        assert_eq!(config["app"]["windows"][0]["label"], "main");
        assert_eq!(config["app"]["windows"][0]["title"], "Vibe Keeper Dev");
        assert_eq!(config["app"]["windows"][0]["maximized"], true);

        let script = include_str!("../../../../scripts/dev-client.sh");
        assert!(
            script.contains("--config \"$root_dir/apps/desktop/src-tauri/tauri.dev.conf.json\"")
        );
        assert!(script.contains("CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER"));
        assert!(script.contains("CARGO_TARGET_X86_64_APPLE_DARWIN_RUNNER"));

        let runner = include_str!("../../../../scripts/run-macos-dev-app.sh");
        assert!(runner.contains("Vibe Keeper Dev.app"));
        assert!(runner.contains("local.vibe-keeper.desktop.dev"));
        let plist = include_str!("../dev-app/Info.plist");
        assert!(plist.contains("<string>Vibe Keeper Dev</string>"));
        assert!(plist.contains("<string>local.vibe-keeper.desktop.dev</string>"));
    }

    #[test]
    fn service_bootstrap_uses_the_desktop_sibling_binary() {
        let desktop =
            Path::new("bundle").join(format!("vibe-desktop{}", std::env::consts::EXE_SUFFIX));
        let path = sibling_service_path(&desktop).expect("desktop parent");
        assert_eq!(
            path,
            PathBuf::from("bundle").join(format!("vibe-service{}", std::env::consts::EXE_SUFFIX))
        );
    }
}
