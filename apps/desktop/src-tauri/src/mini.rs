//! Desktop-only window composition and a read-only projection of the existing observer.
use serde::Serialize;
use tauri::{Emitter, Manager};

use super::attention::{AttentionSnapshot, SharedAttention};
use vibe_i18n::desktop as text;

const MAX_ROWS: usize = 4096;
static WINDOW_OPERATIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)] // A display DTO: each flag is an independent row fact.
pub struct MiniSession {
    id: String,
    tool: String,
    name: String,
    project: String,
    status: String,
    updated_label: String,
    stale: bool,
    /// ADR0494: shown as the same "built-in/external terminal" badge as the session list.
    embedded: bool,
    /// ADR0381/ADR0494: an external Claude that Vibe Hooks cannot reach yet.
    unintegrated: bool,
    /// ADR0495: labels the forwarded guard menu item; main rechecks before acting.
    guard_enabled: bool,
    /// ADR0495: the completion boundary the mini broom clears, as in the session list.
    #[serde(skip_serializing_if = "Option::is_none")]
    native_turn_id: Option<String>,
}

/// ADR0495: actions the mini window forwards to the main window, which runs its own handlers.
const SESSION_ACTIONS: [&str; 4] = ["guard", "settings", "same_directory", "close"];
const MAIN_ACTIONS: [&str; 2] = ["rename_group", "new_session"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAction {
    pub sequence: u64,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// ADR0494: the only conversation text the mini window receives — one bounded, single-line excerpt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MiniReplyPreview {
    role: &'static str,
    text: String,
}

const EXCERPT_CHARS: usize = 280;

/// ADR0424 rule, mirrored from the Web catalog: latest nonempty assistant reply, else the latest
/// nonempty user prompt; whitespace collapsed and cut to 280 characters.
fn reply_excerpt(history: &vibe_protocol::ConversationHistory) -> Option<MiniReplyPreview> {
    use vibe_protocol::ConversationRole;
    let latest = |role: ConversationRole| {
        history
            .messages
            .iter()
            .rev()
            .find(|message| message.role == role && !message.text.trim().is_empty())
    };
    let (role, message) = latest(ConversationRole::Assistant)
        .map(|message| ("assistant", message))
        .or_else(|| latest(ConversationRole::User).map(|message| ("user", message)))?;
    let collapsed = message
        .text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut text: String = collapsed.chars().take(EXCERPT_CHARS).collect();
    if collapsed.chars().nth(EXCERPT_CHARS).is_some() {
        text.push('…');
    }
    Some(MiniReplyPreview { role, text })
}

#[derive(Clone, Serialize)]
pub struct Navigation {
    pub id: String,
    pub sequence: u64,
}

#[derive(Default)]
pub struct MiniCache {
    rows: Vec<MiniSession>,
    updated_at_ms: Option<u64>,
    degraded: bool,
    navigation: Option<Navigation>,
    sequence: u64,
    navigation_error: Option<String>,
    notification_navigation_failed: bool,
    action: Option<MiniAction>,
}

impl MiniCache {
    pub fn observe(&mut self, snapshot: super::SessionSnapshot) {
        let available = |id: &str| {
            snapshot.sources.iter().any(|source| {
                source.available
                    && id
                        .strip_prefix(&source.source_id)
                        .is_some_and(|suffix| suffix.starts_with(':'))
            })
        };
        let mut rows: Vec<_> = snapshot
            .sessions
            .into_iter()
            .filter(|row| available(&row.id))
            .take(MAX_ROWS)
            .map(|row| MiniSession {
                guard_enabled: row.guard_enabled,
                native_turn_id: row.native_turn_id,
                embedded: row.embedded_terminal,
                unintegrated: row.tool == "claude"
                    && row.actions.send_unavailable_reason
                        == Some(
                            vibe_protocol::ConversationSendUnavailableReason::ExternalIntegrationDisabled,
                        ),
                id: row.id,
                tool: row.tool,
                name: row.name,
                project: row.project,
                status: row.status,
                updated_label: row.updated_label,
                stale: false,
            })
            .collect();
        for old in &self.rows {
            if rows.len() == MAX_ROWS {
                break;
            }
            if !available(&old.id) && !rows.iter().any(|row| row.id == old.id) {
                let mut stale = old.clone();
                stale.stale = true;
                rows.push(stale);
            }
        }
        self.rows = rows;
        self.updated_at_ms = super::snapshot_time();
        self.degraded = snapshot.sources.iter().any(|source| !source.available);
    }

    pub fn disconnected(&mut self) {
        self.degraded = true;
        for row in &mut self.rows {
            row.stale = true;
        }
    }

    fn expired(&self) -> bool {
        self.updated_at_ms
            .is_none_or(|at| super::snapshot_time().unwrap_or(0).saturating_sub(at) > 30_000)
    }

    fn fresh(&self, id: &str) -> bool {
        !self.expired() && self.rows.iter().any(|row| row.id == id && !row.stale)
    }

    /// Session actions need a fresh cached target; group actions a path some fresh row belongs to.
    fn request_action(
        &mut self,
        kind: &str,
        session_id: Option<String>,
        path: Option<String>,
    ) -> Result<MiniAction, String> {
        let locale = crate::current_locale();
        let valid = if SESSION_ACTIONS.contains(&kind) {
            path.is_none() && session_id.as_deref().is_some_and(|id| self.fresh(id))
        } else if kind == "rename_group" {
            // Main's groups may be custom (moved items), so only the path's shape is checked here;
            // main renames whatever group it lists under that path.
            session_id.is_none()
                && path
                    .as_deref()
                    .is_some_and(|path| path.len() <= 4096 && !path.chars().any(char::is_control))
        } else if MAIN_ACTIONS.contains(&kind) {
            session_id.is_none() && path.is_none()
        } else {
            return Err(text::window_unsupported(locale).into());
        };
        if !valid {
            return Err(text::mini_session_unavailable(locale).into());
        }
        self.sequence = self.sequence.saturating_add(1);
        let action = MiniAction {
            sequence: self.sequence,
            kind: kind.into(),
            session_id,
            path,
        };
        self.action = Some(action.clone());
        Ok(action)
    }

    fn navigate(&mut self, id: &str) -> Result<Navigation, String> {
        if !self.fresh(id) {
            return Err(text::mini_session_unavailable(crate::current_locale()).into());
        }
        self.sequence = self.sequence.saturating_add(1);
        let request = Navigation {
            id: id.into(),
            sequence: self.sequence,
        };
        self.navigation = Some(request.clone());
        self.navigation_error = None;
        Ok(request)
    }

    fn navigation_result(&mut self, sequence: u64, opened: bool) {
        if self
            .navigation
            .as_ref()
            .is_some_and(|request| request.sequence == sequence)
        {
            self.navigation = None;
            self.navigation_error =
                (!opened).then(|| text::mini_open_failed(crate::current_locale()).into());
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniSnapshot {
    sessions: Vec<MiniSession>,
    attention: AttentionSnapshot,
    updated_at_ms: Option<u64>,
    degraded: bool,
    pinned: bool,
    navigation_error: Option<String>,
    locale: String,
}

fn caller(window: &tauri::WebviewWindow, label: &str) -> Result<(), String> {
    if window.label() == label {
        Ok(())
    } else {
        Err(text::window_unsupported(crate::current_locale()).into())
    }
}

#[tauri::command]
pub async fn mini_open(app: tauri::AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    caller(&window, "main")?;
    let _lock = WINDOW_OPERATIONS.lock().await;
    let mini = if let Some(mini) = app.get_webview_window("mini") {
        mini
    } else {
        tauri::WebviewWindowBuilder::new(
            &app,
            "mini",
            tauri::WebviewUrl::App(
                format!(
                    "index.html?view=mini&locale={}",
                    crate::current_locale().code()
                )
                .into(),
            ),
        )
        .title(text::mini_window_title(crate::current_locale()))
        .inner_size(360.0, 480.0)
        .min_inner_size(320.0, 280.0)
        .always_on_top(true)
        .resizable(true)
        .build()
        .map_err(|_| text::mini_create_failed(crate::current_locale()))?
    };
    mini.show()
        .and_then(|()| mini.unminimize())
        .and_then(|()| mini.set_focus())
        .map_err(|_| text::mini_show_failed(crate::current_locale()))?;
    // ADR0512: the mini window replaces main until the user goes back. Main keeps its state
    // (terminals stay connected); only its visibility changes.
    let _ = window.hide();
    Ok(())
}

fn raise(main: &tauri::WebviewWindow) -> tauri::Result<()> {
    main.show()
        .and_then(|()| main.unminimize())
        .and_then(|()| main.set_focus())
}

/// ADR0512: the mini window's "back to main window" button shows main, then closes the mini.
#[tauri::command]
pub async fn mini_show_main(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<(), String> {
    caller(&window, "mini")?;
    let _lock = WINDOW_OPERATIONS.lock().await;
    let main = main_window(&app)?;
    raise(&main).map_err(|_| text::main_window_show_failed(crate::current_locale()))?;
    let _ = window.close();
    Ok(())
}

/// ADR0512: never leave the app with only a hidden main window. Closing the mini window any other
/// way (title bar, shortcut) shows main again; a Dock click also shows a hidden main.
pub(super) fn show_hidden_main(app: &tauri::AppHandle) {
    if let Some(main) = app.get_webview_window("main")
        && !main.is_visible().unwrap_or(true)
    {
        let _ = raise(&main);
    }
}

pub(super) fn restore_main_after_mini(window: &tauri::Window, event: &tauri::WindowEvent) {
    if window.label() == "mini" && matches!(event, tauri::WindowEvent::Destroyed) {
        show_hidden_main(window.app_handle());
    }
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri injects owned window/state handles.
pub async fn mini_pin(window: tauri::WebviewWindow, enabled: bool) -> Result<bool, String> {
    caller(&window, "mini")?;
    let _lock = WINDOW_OPERATIONS.lock().await;
    window
        .set_always_on_top(enabled)
        .map_err(|_| text::pin_failed(crate::current_locale()))?;
    // The setter posts to the native event loop; an immediate getter can still return the old value.
    for _ in 0..50 {
        if window
            .is_always_on_top()
            .map_err(|_| text::pin_read_failed(crate::current_locale()))?
            == enabled
        {
            return Ok(enabled);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Err(text::pin_confirm_failed(crate::current_locale()).into())
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri injects owned window/state handles.
pub fn mini_snapshot(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, SharedAttention>,
) -> Result<MiniSnapshot, String> {
    caller(&window, "mini")?;
    let pinned = window
        .is_always_on_top()
        .map_err(|_| text::window_state_read_failed(crate::current_locale()))?;
    let state = state
        .lock()
        .map_err(|_| text::mini_summary_read_failed(crate::current_locale()))?;
    let cache = &state.mini;
    let expired = cache.expired();
    let mut sessions = cache.rows.clone();
    if expired {
        for row in &mut sessions {
            row.stale = true;
        }
    }
    Ok(MiniSnapshot {
        sessions,
        attention: state.snapshot(),
        updated_at_ms: cache.updated_at_ms,
        degraded: cache.degraded || expired,
        pinned,
        navigation_error: cache.navigation_error.clone(),
        locale: crate::current_locale().code().to_owned(),
    })
}

/// ADR0494: read one fresh cached session and return only its reply excerpt, never the history.
#[tauri::command]
pub async fn mini_reply_preview(
    window: tauri::WebviewWindow,
    session_id: String,
    state: tauri::State<'_, SharedAttention>,
) -> Result<Option<MiniReplyPreview>, String> {
    caller(&window, "mini")?;
    let fresh = state
        .lock()
        .map_err(|_| text::mini_summary_read_failed(crate::current_locale()))?
        .mini
        .fresh(&session_id);
    if !fresh {
        return Err(text::mini_session_unavailable(crate::current_locale()).into());
    }
    let record = super::conversation_read(session_id.clone()).await?;
    if record.conversation.session_id.as_str() != session_id {
        return Err(text::mini_session_unavailable(crate::current_locale()).into());
    }
    Ok(record.history.as_ref().and_then(reply_excerpt))
}

/// ADR0495: queue one menu/header action for main, then raise main. Main takes it and runs the
/// same handler as its own session list, revalidating the live target first.
#[tauri::command]
pub async fn mini_main_action(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    kind: String,
    session_id: Option<String>,
    path: Option<String>,
    state: tauri::State<'_, SharedAttention>,
) -> Result<(), String> {
    caller(&window, "mini")?;
    let _lock = WINDOW_OPERATIONS.lock().await;
    let request = state
        .lock()
        .map_err(|_| text::mini_summary_read_failed(crate::current_locale()))?
        .mini
        .request_action(&kind, session_id, path)?;
    let result = (|| {
        let main = main_window(&app)?;
        raise(&main).map_err(|_| text::main_window_show_failed(crate::current_locale()))?;
        main.emit("mini-action", ())
            .map_err(|_| text::main_window_show_failed(crate::current_locale()))
    })();
    if result.is_err()
        && let Ok(mut state) = state.lock()
        && state
            .mini
            .action
            .as_ref()
            .is_some_and(|action| action.sequence == request.sequence)
    {
        state.mini.action = None;
    }
    result.map_err(str::to_owned)
}

/// ADR0495: main takes the queued action exactly once.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri injects owned window/state handles.
pub fn mini_main_action_take(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, SharedAttention>,
) -> Result<Option<MiniAction>, String> {
    caller(&window, "main")?;
    Ok(state
        .lock()
        .map_err(|_| text::navigation_read_failed(crate::current_locale()))?
        .mini
        .action
        .take())
}

/// ADR0495: the mini refresh button re-reads the live session list into the cache now.
#[tauri::command]
pub async fn mini_refresh(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<(), String> {
    caller(&window, "mini")?;
    let snapshot = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        super::app_sessions_snapshot(),
    )
    .await
    .map_err(|_| text::mini_summary_read_failed(crate::current_locale()).to_owned())??;
    app.state::<SharedAttention>()
        .lock()
        .map_err(|_| text::mini_summary_read_failed(crate::current_locale()).to_owned())?
        .mini
        .observe(snapshot);
    let _ = app.emit("attention-changed", ());
    Ok(())
}

#[tauri::command]
pub async fn mini_session_open(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    session_id: String,
    state: tauri::State<'_, SharedAttention>,
) -> Result<(), String> {
    caller(&window, "mini")?;
    open_session(&app, &session_id, &state).await
}

pub(super) async fn open_notification_session(
    app: tauri::AppHandle,
    session_id: String,
) -> Result<(), String> {
    // Notifications are navigation hints, never retained authorization for actions.
    let snapshot = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        super::app_sessions_snapshot(),
    )
    .await
    .map_err(|_| text::session_open_failed(crate::current_locale()).to_owned())??;
    let state = app.state::<SharedAttention>();
    state
        .lock()
        .map_err(|_| text::session_open_failed(crate::current_locale()).to_owned())?
        .mini
        .observe(snapshot);
    open_session(&app, &session_id, &state).await
}

async fn open_session(
    app: &tauri::AppHandle,
    session_id: &str,
    state: &SharedAttention,
) -> Result<(), String> {
    let _lock = WINDOW_OPERATIONS.lock().await;
    // Check the local cache before creating/focusing a window. Main revalidates the live source.
    let request = state
        .lock()
        .map_err(|_| text::session_open_failed(crate::current_locale()))?
        .mini
        .navigate(session_id)?;
    let result = (|| {
        let main = main_window(app)?;
        raise(&main).map_err(|_| text::main_window_show_failed(crate::current_locale()))?;
        main.emit("session-navigation", ())
            .map_err(|_| text::session_open_failed(crate::current_locale()))
    })();
    if result.is_err() {
        state
            .lock()
            .map_err(|_| text::session_open_failed(crate::current_locale()))?
            .mini
            .navigation_result(request.sequence, false);
    }
    result.map_err(str::to_owned)
}

fn main_window(app: &tauri::AppHandle) -> Result<tauri::WebviewWindow, &'static str> {
    let main = if let Some(main) = app.get_webview_window("main") {
        main
    } else {
        let config = app
            .config()
            .app
            .windows
            .iter()
            .find(|config| config.label == "main")
            .ok_or_else(|| text::main_window_config_unavailable(crate::current_locale()))?;
        tauri::WebviewWindowBuilder::from_config(app, config)
            .map_err(|_| text::main_window_config_unavailable(crate::current_locale()))?
            .build()
            .map_err(|_| text::main_window_create_failed(crate::current_locale()))?
    };
    Ok(main)
}

pub(super) fn notification_navigation_failed(app: &tauri::AppHandle) {
    if let Ok(mut state) = app.state::<SharedAttention>().lock() {
        state.mini.notification_navigation_failed = true;
    }
    if let Ok(main) = main_window(app) {
        let _ = raise(&main);
        let _ = main.emit("session-navigation", ());
    }
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn session_navigation_failure(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, SharedAttention>,
) -> Result<bool, String> {
    caller(&window, "main")?;
    let mut state = state
        .lock()
        .map_err(|_| text::navigation_read_failed(crate::current_locale()))?;
    Ok(std::mem::take(
        &mut state.mini.notification_navigation_failed,
    ))
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri injects owned window/state handles.
pub fn session_navigation(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, SharedAttention>,
) -> Result<Option<Navigation>, String> {
    caller(&window, "main")?;
    Ok(state
        .lock()
        .map_err(|_| text::navigation_read_failed(crate::current_locale()))?
        .mini
        .navigation
        .clone())
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri injects owned window/state handles.
pub fn session_navigation_result(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, SharedAttention>,
    sequence: u64,
    opened: bool,
) -> Result<(), String> {
    caller(&window, "main")?;
    state
        .lock()
        .map_err(|_| text::navigation_confirm_failed(crate::current_locale()))?
        .mini
        .navigation_result(sequence, opened);
    let _ = app.emit("attention-changed", ());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_protocol::{
        ConversationActions, ConversationRuntimeStatus, ConversationSourceStatus,
        ConversationSummary, ToolKind, ToolSessionId,
    };

    fn snapshot(available: bool, present: bool) -> super::super::SessionSnapshot {
        let session = super::super::desktop_session(
            ConversationSummary {
                completion_pending: false,
                not_started: false,
                embedded_terminal: false,
                guard_enabled: false,
                config_file_state: None,
                session_config: None,
                launch_config: None,
                session_id: ToolSessionId::parse(
                    "codex:012345abcdef:00000000-0000-4000-8000-000000000001",
                )
                .unwrap(),
                tool: ToolKind::Codex,
                working_directory: "/private/project".into(),
                display_name: Some("Test".into()),
                latest_message_id: None,
                created_at: None,
                updated_at: None,
                preview: "PRIVATE BODY MUST NOT ENTER MINI CACHE".into(),
                status: ConversationRuntimeStatus::Completed,
                native_turn_id: Some("turn".into()),
                actions: ConversationActions {
                    send: false,
                    stop: false,
                    fork: false,
                    guard: false,
                    send_unavailable_reason: None,
                },
            },
            None,
            None,
        );
        super::super::SessionSnapshot {
            sessions: if present { vec![session] } else { vec![] },
            sources: vec![ConversationSourceStatus {
                tool: ToolKind::Codex,
                source_id: "codex:012345abcdef".into(),
                available,
                error_code: None,
            }],
            last_updated_at_ms: None,
            discovery_duration_ms: 0,
            read_duration_ms: 0,
        }
    }

    #[test]
    fn summary_cache_preserves_failed_sources_without_retaining_private_body() {
        let mut cache = MiniCache::default();
        cache.observe(snapshot(true, true));
        assert_eq!(cache.rows.len(), 1);
        assert!(
            !serde_json::to_string(&cache.rows)
                .unwrap()
                .contains("PRIVATE BODY")
        );
        assert!(!cache.rows[0].stale);
        cache.observe(snapshot(false, false));
        assert!(cache.rows[0].stale);
        assert!(cache.degraded);
        cache.observe(snapshot(true, true));
        assert!(!cache.rows[0].stale);
        cache.disconnected();
        assert!(cache.rows[0].stale);
        cache.observe(snapshot(true, false));
        assert!(cache.rows.is_empty(), "confirmed absence removes a row");
    }

    #[test]
    fn navigation_refuses_stale_or_missing_targets_and_ignores_old_acknowledgements() {
        let mut cache = MiniCache::default();
        assert!(cache.navigate("missing").is_err());
        cache.observe(snapshot(true, true));
        let id = cache.rows[0].id.clone();
        let first = cache.navigate(&id).unwrap();
        let second = cache.navigate(&id).unwrap();
        cache.navigation_result(first.sequence, false);
        assert_eq!(cache.navigation.as_ref().unwrap().sequence, second.sequence);
        assert!(cache.navigation_error.is_none());
        cache.navigation_result(second.sequence, false);
        assert!(cache.navigation.is_none());
        assert!(cache.navigation_error.is_some());
        cache.disconnected();
        assert!(cache.navigate(&id).is_err());
        cache.observe(snapshot(true, true));
        cache.updated_at_ms = Some(0);
        assert!(
            cache.navigate(&id).is_err(),
            "a stalled observer cannot authorize navigation"
        );
    }

    fn history(
        messages: &[(vibe_protocol::ConversationRole, &str)],
    ) -> vibe_protocol::ConversationHistory {
        vibe_protocol::ConversationHistory {
            messages: messages
                .iter()
                .enumerate()
                .map(|(index, (role, text))| {
                    serde_json::from_value(serde_json::json!({
                        "id": index.to_string(),
                        "role": role,
                        "text": text,
                    }))
                    .unwrap()
                })
                .collect(),
            diagnostics: vec![],
            truncated: false,
        }
    }

    #[test]
    fn reply_excerpt_prefers_latest_assistant_then_prompt_and_stays_bounded() {
        use vibe_protocol::ConversationRole::{Assistant, User};
        let excerpt = reply_excerpt(&history(&[
            (Assistant, "old"),
            (User, "ask"),
            (Assistant, " new\n\n line "),
            (Assistant, "  "),
        ]))
        .unwrap();
        assert_eq!(
            excerpt,
            MiniReplyPreview {
                role: "assistant",
                text: "new line".into()
            }
        );
        let prompt = reply_excerpt(&history(&[
            (User, "first"),
            (User, "latest\tprompt"),
            (Assistant, " "),
        ]))
        .unwrap();
        assert_eq!(
            prompt,
            MiniReplyPreview {
                role: "user",
                text: "latest prompt".into()
            }
        );
        assert_eq!(reply_excerpt(&history(&[(User, " ")])), None);
        let long = "字".repeat(300);
        let cut = reply_excerpt(&history(&[(Assistant, &long)])).unwrap();
        assert_eq!(cut.text.chars().count(), 281);
        assert!(cut.text.ends_with('…'));
        let exact = "a".repeat(280);
        assert_eq!(
            reply_excerpt(&history(&[(Assistant, &exact)]))
                .unwrap()
                .text,
            exact
        );
    }

    #[test]
    fn rows_carry_source_badges_and_freshness_gates_reply_reads() {
        let mut cache = MiniCache::default();
        assert!(!cache.fresh("missing"));
        cache.observe(snapshot(true, true));
        let id = cache.rows[0].id.clone();
        assert!(!cache.rows[0].embedded && !cache.rows[0].unintegrated);
        assert!(cache.fresh(&id));
        cache.disconnected();
        assert!(
            !cache.fresh(&id),
            "stale rows cannot authorize a reply read"
        );
    }

    #[test]
    fn forwarded_actions_need_known_kinds_and_fresh_targets() {
        let mut cache = MiniCache::default();
        cache.observe(snapshot(true, true));
        let id = cache.rows[0].id.clone();
        let project = cache.rows[0].project.clone();
        assert!(
            cache
                .request_action("delete_everything", None, None)
                .is_err()
        );
        assert!(cache.request_action("close", None, None).is_err());
        assert!(
            cache
                .request_action("close", Some("missing".into()), None)
                .is_err()
        );
        assert!(
            cache
                .request_action("rename_group", None, Some("/bad\npath".into()))
                .is_err()
        );
        assert!(
            cache
                .request_action("new_session", Some(id.clone()), None)
                .is_err()
        );
        let first = cache
            .request_action("guard", Some(id.clone()), None)
            .unwrap();
        let second = cache
            .request_action("rename_group", None, Some(project))
            .unwrap();
        assert!(second.sequence > first.sequence);
        assert_eq!(
            cache.action.as_ref(),
            Some(&second),
            "only the latest request is pending"
        );
        assert!(cache.request_action("new_session", None, None).is_ok());
        cache.disconnected();
        assert!(cache.request_action("settings", Some(id), None).is_err());
    }
}
