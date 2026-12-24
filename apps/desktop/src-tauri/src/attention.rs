use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use tauri::{Emitter, Manager};
use vibe_core::attention::{AttentionEvent, AttentionKind, AttentionObservation, AttentionTracker};
use vibe_protocol::{ConversationRuntimeStatus, NotificationChannelKind, TerminalReplyReason};

use super::notification_content::{
    Notification, PendingNotifications, PreparedBatch, observe_pending,
};
use vibe_i18n::attention as text;

const MAX_PENDING_NOTIFICATIONS: usize = 200;

#[derive(Default)]
pub struct AttentionState {
    pub(super) mini: super::mini::MiniCache,
    tracker: AttentionTracker,
    completion_session_ids: Vec<String>,
    policy: Option<NotificationPolicy>,
    notification_generation: u64,
    next_notification_id: u64,
    pending_notifications: VecDeque<QueuedNotification>,
    viewed_turns: VecDeque<(String, String)>,
    queue_ready: Arc<tokio::sync::Notify>,
    preferences_available: bool,
    last_observed_at_ms: Option<u64>,
    degraded: bool,
    terminal_reply_reasons: HashMap<TerminalReplyReason, u64>,
}

pub type SharedAttention = Arc<Mutex<AttentionState>>;

// Notification text and webhook credentials are transient and must not acquire Debug/logging.
struct QueuedNotification {
    id: u64,
    generation: u64,
    created_at_ms: u64,
    notification: Notification,
    system_enabled: bool,
    system_error_enabled: bool,
    targets: Vec<WebhookTarget>,
}

#[derive(Serialize)]
pub struct PendingNotificationSummary {
    id: u64,
    title: String,
    body: String,
    created_at_ms: u64,
    channels: Vec<&'static str>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct NotificationPolicy {
    revision: u64,
    system_enabled: bool,
    system_error_enabled: bool,
    targets: Vec<WebhookTarget>,
}

/// A validated outbound webhook target. Kept only in memory for the active policy.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct WebhookTarget {
    pub kind: NotificationChannelKind,
    pub url: String,
    pub secret: String,
    pub target: String,
    pub error_enabled: bool,
}

impl NotificationPolicy {
    fn delivery_enabled(&self) -> bool {
        self.system_enabled || !self.targets.is_empty()
    }

    fn allows(&self, kind: AttentionKind) -> bool {
        kind != AttentionKind::Failed
            || (self.system_enabled && self.system_error_enabled)
            || self.targets.iter().any(|target| target.error_enabled)
    }
}

impl From<&vibe_protocol::WorkspacePreferences> for NotificationPolicy {
    fn from(value: &vibe_protocol::WorkspacePreferences) -> Self {
        let targets = value
            .notification_channels
            .entries()
            .iter()
            .filter(|(kind, channel)| channel.is_configured(*kind))
            .map(|(kind, channel)| WebhookTarget {
                kind: *kind,
                url: channel.webhook_url.clone(),
                secret: channel.secret.clone(),
                target: channel.target.clone(),
                error_enabled: channel
                    .error_notifications_enabled(value.error_notifications_enabled),
            })
            .collect();
        Self {
            revision: value.revision.get(),
            system_enabled: value.system_notifications_enabled,
            system_error_enabled: value.system_error_notifications_enabled(),
            targets,
        }
    }
}

#[derive(Serialize)]
pub struct AttentionSnapshot {
    completion_session_ids: Vec<String>,
    events: Vec<AttentionEvent>,
    pending_notifications: Vec<PendingNotificationSummary>,
    muted: bool,
    last_observed_at_ms: Option<u64>,
    degraded: bool,
}

impl AttentionState {
    /// Counts non-sensitive terminal reply reason codes for diagnostics and tests.
    pub(super) fn record_terminal_reply_reasons(&mut self, reasons: &[TerminalReplyReason]) {
        for reason in reasons {
            *self.terminal_reply_reasons.entry(*reason).or_default() += 1;
        }
    }

    pub(super) fn apply_policy(&mut self, policy: Option<NotificationPolicy>) {
        let available = policy.is_some();
        self.preferences_available = available;
        let mut changed = !available;
        if let Some(incoming) = policy
            && self
                .policy
                .as_ref()
                .is_none_or(|old| incoming.revision >= old.revision)
        {
            changed = self.policy.as_ref() != Some(&incoming);
            self.policy = Some(incoming);
        }
        if changed {
            self.notification_generation = self.notification_generation.saturating_add(1);
            self.pending_notifications.clear();
        }
        self.tracker.set_muted(!self.delivery_enabled());
    }

    /// System notifications are one delivery channel; webhooks are gated separately.
    pub(super) fn system_notifications_enabled(&self) -> bool {
        self.preferences_available
            && self
                .policy
                .as_ref()
                .is_some_and(|policy| policy.system_enabled)
    }

    /// True when at least one channel can deliver, so attention events must be recorded.
    fn delivery_enabled(&self) -> bool {
        self.preferences_available
            && self
                .policy
                .as_ref()
                .is_some_and(NotificationPolicy::delivery_enabled)
    }

    fn notification_enabled(&self, kind: AttentionKind) -> bool {
        self.preferences_available
            && self
                .policy
                .as_ref()
                .is_some_and(|policy| policy.allows(kind))
    }

    pub(super) fn webhook_targets(&self) -> Vec<WebhookTarget> {
        if !self.delivery_enabled() {
            return Vec::new();
        }
        self.policy
            .as_ref()
            .map(|policy| policy.targets.clone())
            .unwrap_or_default()
    }

    pub(super) fn webhook_target(&self, kind: NotificationChannelKind) -> Option<WebhookTarget> {
        if !self.delivery_enabled() {
            return None;
        }
        self.policy
            .as_ref()?
            .targets
            .iter()
            .find(|target| target.kind == kind)
            .cloned()
    }

    fn can_submit(&self, generation: u64) -> bool {
        self.delivery_enabled() && self.notification_generation == generation
    }

    pub(super) fn mark_viewed(&mut self, targets: &[(String, String)]) {
        for target in targets {
            if !self.viewed_turns.contains(target) {
                if self.viewed_turns.len() == 4096 {
                    self.viewed_turns.pop_front();
                }
                self.viewed_turns.push_back(target.clone());
            }
        }
        let viewed = &self.viewed_turns;
        self.pending_notifications
            .retain(|queued| !Self::already_viewed(viewed, &queued.notification));
    }

    fn already_viewed(viewed: &VecDeque<(String, String)>, notification: &Notification) -> bool {
        notification.identity.as_ref().is_some_and(|identity| {
            identity.completed_only
                && identity.turn_id.as_ref().is_some_and(|turn| {
                    viewed
                        .iter()
                        .any(|(id, seen)| id == &identity.session_id && seen == turn)
                })
        })
    }

    fn enqueue(&mut self, generation: u64, notifications: Vec<Notification>) -> bool {
        if !self.can_submit(generation) {
            return false;
        }
        let system_enabled = self.system_notifications_enabled();
        let system_error_enabled = self
            .policy
            .as_ref()
            .is_some_and(|policy| policy.system_error_enabled);
        let targets = self.webhook_targets();
        let created_at_ms = super::snapshot_time().unwrap_or_default();
        for notification in notifications {
            if Self::already_viewed(&self.viewed_turns, &notification) {
                continue;
            }
            let deliver_system =
                system_enabled && notification.content(system_error_enabled).is_some();
            let delivery_targets: Vec<_> = targets
                .iter()
                .filter(|target| notification.content(target.error_enabled).is_some())
                .cloned()
                .collect();
            if !deliver_system && delivery_targets.is_empty() {
                continue;
            }
            self.next_notification_id = self.next_notification_id.saturating_add(1);
            if self.pending_notifications.len() == MAX_PENDING_NOTIFICATIONS {
                self.pending_notifications.pop_front();
            }
            self.pending_notifications.push_back(QueuedNotification {
                id: self.next_notification_id,
                generation,
                created_at_ms,
                notification,
                system_enabled: deliver_system,
                system_error_enabled,
                targets: delivery_targets,
            });
        }
        let queued = !self.pending_notifications.is_empty();
        if queued {
            self.queue_ready.notify_one();
        }
        queued
    }

    fn pop_pending(&mut self) -> Option<Dispatch> {
        while let Some(queued) = self.pending_notifications.pop_front() {
            if self.can_submit(queued.generation)
                && !Self::already_viewed(&self.viewed_turns, &queued.notification)
            {
                return Some(Dispatch {
                    system_enabled: queued.system_enabled,
                    system_error_enabled: queued.system_error_enabled,
                    notification: queued.notification,
                    targets: queued.targets,
                });
            }
        }
        None
    }

    fn clear_pending_through(&mut self, through: u64) {
        self.pending_notifications
            .retain(|notification| notification.id > through);
    }

    fn observe(
        &mut self,
        rows: Vec<AttentionObservation>,
        policy: Option<NotificationPolicy>,
        at: u64,
    ) -> Vec<AttentionEvent> {
        let stale = policy.as_ref().is_some_and(|incoming| {
            self.policy
                .as_ref()
                .is_some_and(|current| incoming.revision < current.revision)
        });
        self.apply_policy(policy);
        if stale {
            // A batch read before a settings ACK may contain events from the disabled period.
            self.tracker.set_muted(true);
        }
        self.tracker.observe(rows, at)
    }

    fn accept_completion_projection(&mut self, snapshot: Option<&super::SessionSnapshot>) {
        self.completion_session_ids = snapshot
            .map(|snapshot| {
                snapshot
                    .sessions
                    .iter()
                    .filter(|row| {
                        row.completion_pending
                            && row.status == "completed"
                            && source_available(snapshot, &row.id)
                    })
                    .map(|row| row.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        self.completion_session_ids.sort();
        self.completion_session_ids.dedup();
    }

    pub(super) fn has_completion_dot(&self) -> bool {
        !self.completion_session_ids.is_empty()
    }

    pub(super) fn snapshot(&self) -> AttentionSnapshot {
        AttentionSnapshot {
            completion_session_ids: self.completion_session_ids.clone(),
            events: self.tracker.events(),
            pending_notifications: self
                .pending_notifications
                .iter()
                .map(QueuedNotification::summary)
                .collect(),
            muted: !self.delivery_enabled(),
            last_observed_at_ms: self.last_observed_at_ms,
            degraded: self.degraded,
        }
    }
}

impl QueuedNotification {
    fn summary(&self) -> PendingNotificationSummary {
        let locale = super::current_locale();
        let mut channels = Vec::with_capacity(1 + self.targets.len());
        if self.system_enabled {
            channels.push(text::channel_system(locale));
        }
        channels.extend(self.targets.iter().map(|target| match target.kind {
            NotificationChannelKind::DingTalk => text::channel_dingtalk(locale),
            NotificationChannelKind::WeCom => text::channel_wecom(locale),
            NotificationChannelKind::Discord => "Discord",
            NotificationChannelKind::Slack => "Slack",
            NotificationChannelKind::Telegram => "Telegram",
            NotificationChannelKind::Ntfy => "ntfy",
            NotificationChannelKind::WebPush => text::channel_web_push(locale),
        }));
        let include_failure = (self.system_enabled && self.system_error_enabled)
            || self.targets.iter().any(|target| target.error_enabled);
        let (title, body) = self
            .notification
            .content(include_failure)
            .expect("queued notification has at least one deliverable content variant");
        PendingNotificationSummary {
            id: self.id,
            title: title.to_owned(),
            body: body.to_owned(),
            created_at_ms: self.created_at_ms,
            channels,
        }
    }
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri extracts State as an owned command argument.
pub fn attention_snapshot(
    state: tauri::State<'_, SharedAttention>,
) -> Result<AttentionSnapshot, String> {
    state
        .lock()
        .map(|state| state.snapshot())
        .map_err(|_| text::read_failed(super::current_locale()).into())
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri extracts State as an owned command argument.
pub fn attention_update(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedAttention>,
    read_id: Option<u64>,
    through_id: Option<u64>,
    session_id: Option<String>,
    completed_through_id: Option<u64>,
) -> Result<AttentionSnapshot, String> {
    let mut state = state
        .lock()
        .map_err(|_| text::update_failed(super::current_locale()))?;
    if let Some(id) = read_id {
        state.tracker.mark_read(id);
    }
    if let Some(id) = through_id {
        state.tracker.mark_read_through(id);
    }
    if let (Some(id), Some(through)) = (session_id, completed_through_id) {
        state.tracker.mark_completed_through(&id, through);
    }
    let snapshot = state.snapshot();
    drop(state);
    let _ = app.emit("attention-changed", ());
    Ok(snapshot)
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri extracts State as an owned command argument.
pub fn notification_queue_clear(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedAttention>,
    through_id: u64,
) -> Result<AttentionSnapshot, String> {
    let mut state = state
        .lock()
        .map_err(|_| text::queue_clear_failed(super::current_locale()))?;
    state.clear_pending_through(through_id);
    let snapshot = state.snapshot();
    drop(state);
    let _ = app.emit("attention-changed", ());
    Ok(snapshot)
}

#[tauri::command]
pub async fn notification_settings_open() -> Result<(), String> {
    vibe_platform::open_notification_settings()
        .await
        .map_err(|_| text::settings_open_failed(super::current_locale()).into())
}

pub(super) fn source_available(snapshot: &super::SessionSnapshot, session_id: &str) -> bool {
    snapshot.sources.iter().any(|source| {
        source.available
            && session_id
                .strip_prefix(&source.source_id)
                .is_some_and(|suffix| suffix.starts_with(':'))
    })
}

fn observations(snapshot: &super::SessionSnapshot) -> (Vec<AttentionObservation>, bool) {
    let degraded = snapshot.sources.iter().any(|source| !source.available);
    let rows = snapshot
        .sessions
        .iter()
        .filter(|row| source_available(snapshot, &row.id))
        .map(|row| AttentionObservation {
            session_id: row.id.clone(),
            status: match row.status.as_str() {
                "working" => ConversationRuntimeStatus::InProgress,
                "completed" => ConversationRuntimeStatus::Completed,
                "failed" => ConversationRuntimeStatus::Failed,
                "idle" => ConversationRuntimeStatus::Idle,
                "closed" => ConversationRuntimeStatus::Closed,
                _ => ConversationRuntimeStatus::Unknown,
            },
            turn_id: row.native_turn_id.clone(),
            guard_state: row.guard_state.filter(|_| row.guard_enabled),
        })
        .collect();
    (rows, degraded)
}

/// The observer owns its timer in Rust and is independent of webview visibility or rendering.
async fn observe_loop<F, R, P, T, C>(
    state: SharedAttention,
    mut read: F,
    mut prepare: P,
    interval: Duration,
    mut changed: C,
) where
    F: FnMut() -> R,
    R: Future<
        Output = Result<
            (
                Vec<AttentionObservation>,
                bool,
                Option<NotificationPolicy>,
                Option<super::SessionSnapshot>,
            ),
            String,
        >,
    >,
    P: FnMut(u64, PendingNotifications) -> T,
    T: Future<Output = PreparedBatch>,
    C: FnMut(),
{
    loop {
        let observation = tokio::time::timeout(Duration::from_secs(15), read()).await;
        let pending = {
            let Ok(mut state) = state.lock() else {
                return;
            };
            if let Ok(Ok((rows, degraded, policy, snapshot))) = observation {
                state.last_observed_at_ms = super::snapshot_time();
                state.degraded = degraded || policy.is_none();
                let at = state.last_observed_at_ms.unwrap_or(0);
                let mut events = state.observe(rows, policy, at);
                events.retain(|event| state.notification_enabled(event.kind));
                let pending = observe_pending(&events, snapshot.as_ref());
                state.accept_completion_projection(snapshot.as_ref());
                if let Some(snapshot) = snapshot {
                    state.mini.observe(snapshot);
                }
                (!pending.is_empty()).then_some((state.notification_generation, pending))
            } else {
                state.apply_policy(None);
                state.degraded = true;
                state.tracker.disconnected();
                state.completion_session_ids.clear();
                state.mini.disconnected();
                None
            }
        };
        changed();
        if let Some((generation, pending)) = pending {
            let allowed = state.lock().is_ok_and(|state| state.can_submit(generation));
            if allowed {
                let batch = prepare(generation, pending).await;
                let Ok(mut state) = state.lock() else {
                    return;
                };
                // History work never holds the policy lock. Any policy generation change drops it.
                state.record_terminal_reply_reasons(&batch.reasons);
                if state.enqueue(generation, batch.notifications) {
                    drop(state);
                    changed();
                }
            }
        }
        tokio::time::sleep(interval).await;
    }
}

/// One prepared message removed from the visible queue when submission begins.
pub(super) struct Dispatch {
    pub system_enabled: bool,
    pub system_error_enabled: bool,
    pub notification: Notification,
    pub targets: Vec<WebhookTarget>,
}

async fn dispatch_loop<N, C>(state: SharedAttention, mut submit: N, mut changed: C)
where
    N: FnMut(Dispatch),
    C: FnMut(),
{
    let queue_ready = match state.lock() {
        Ok(state) => state.queue_ready.clone(),
        Err(_) => return,
    };
    loop {
        loop {
            let submitted = match state.lock() {
                Ok(mut state) => match state.pop_pending() {
                    Some(dispatch) => {
                        // Keep preference changes ordered with the first channel submission.
                        // Removal still happens immediately before that submission.
                        submit(dispatch);
                        true
                    }
                    None => false,
                },
                Err(_) => return,
            };
            if !submitted {
                break;
            }
            changed();
        }
        queue_ready.notified().await;
    }
}

/// Fire-and-forget delivery of one notification: a failure is logged without the URL or token
/// and never retried. Web Push goes through the Service to every subscribed phone (M10-T114).
fn spawn_delivery(
    target: WebhookTarget,
    title: String,
    body: String,
    locale: vibe_protocol::Locale,
) {
    tauri::async_runtime::spawn(async move {
        if target.kind == NotificationChannelKind::WebPush {
            if let Err(error) = super::notifications::web_push(&title, &body).await {
                eprintln!("web push: {error}");
            }
            return;
        }
        if let Err(error) = vibe_platform::send_webhook(
            target.kind,
            &target.url,
            &target.secret,
            &target.target,
            &title,
            &body,
            locale,
        )
        .await
        {
            eprintln!("{error}");
        }
    });
}

pub fn start(app: &tauri::AppHandle) {
    let state = app.state::<SharedAttention>().inner().clone();
    let updates = app.clone();
    tauri::async_runtime::spawn(observe_loop(
        state.clone(),
        || async {
            super::read_sessions_snapshot()
                .await
                .map(|(snapshot, preferences)| {
                    let (rows, degraded) = observations(&snapshot);
                    (
                        rows,
                        degraded,
                        preferences.as_ref().map(NotificationPolicy::from),
                        Some(snapshot),
                    )
                })
        },
        {
            let cancel_state = state.clone();
            move |generation, pending| {
                let cancel_state = Arc::clone(&cancel_state);
                pending.prepare(
                    super::terminal_reply_reader(),
                    Arc::new(move || {
                        !cancel_state
                            .lock()
                            .is_ok_and(|state| state.can_submit(generation))
                    }),
                    super::current_locale(),
                )
            }
        },
        Duration::from_secs(1),
        move || {
            super::completion_badge::sync(&updates);
            let _ = updates.emit("attention-changed", ());
        },
    ));
    let app = app.clone();
    let updates = app.clone();
    tauri::async_runtime::spawn(dispatch_loop(
        state,
        move |dispatch| {
            let locale = super::current_locale();
            if dispatch.system_enabled {
                // Await the OS receipt outside the preference lock and dispatcher callback.
                // Neither a successful receipt nor a queued toast proves visibility/Focus settings.
                let (title, body) = dispatch
                    .notification
                    .content(dispatch.system_error_enabled)
                    .expect("queued system delivery has content");
                match super::notifications::submit(
                    &app,
                    title,
                    body,
                    dispatch
                        .notification
                        .identity
                        .as_ref()
                        .map(|identity| identity.session_id.clone()),
                ) {
                    Ok(receipt) => {
                        tauri::async_runtime::spawn(async move {
                            if let Err(error) = receipt.await {
                                eprintln!("{error}");
                            }
                        });
                    }
                    Err(error) => eprintln!("{error}"),
                }
            }
            for target in dispatch.targets {
                let Some((title, body)) = dispatch.notification.content(target.error_enabled)
                else {
                    continue;
                };
                let (title, body) = (title.to_owned(), body.to_owned());
                spawn_delivery(target, title, body, locale);
            }
        },
        move || {
            let _ = updates.emit("attention-changed", ());
        },
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use vibe_core::attention::AttentionKind;
    use vibe_protocol::{GuardRuntimeState, Locale};

    #[test]
    fn viewed_turn_suppresses_queued_and_late_completion_but_not_other_turns_or_failures() {
        let mut state = AttentionState::default();
        state.apply_policy(Some(system_policy(1, true)));
        let generation = state.notification_generation;
        let notification = |turn: &str, completed_only: bool| Notification {
            identity: Some(super::super::notification_content::NotificationIdentity {
                session_id: "session-a".into(),
                turn_id: Some(turn.into()),
                completed_only,
            }),
            title: "title".into(),
            body: "body".into(),
            failure_only: !completed_only,
            without_failure: None,
        };
        state.enqueue(generation, vec![notification("turn-1", true)]);
        assert_eq!(state.pending_notifications.len(), 1);
        state.mark_viewed(&[("session-a".into(), "turn-1".into())]);
        assert!(state.pending_notifications.is_empty());
        state.enqueue(
            generation,
            vec![
                notification("turn-1", true),
                notification("turn-2", true),
                notification("turn-1", false),
            ],
        );
        assert_eq!(state.pending_notifications.len(), 2);
        assert!(
            state
                .pop_pending()
                .unwrap()
                .notification
                .identity
                .unwrap()
                .completed_only
        );
        assert!(
            !state
                .pop_pending()
                .unwrap()
                .notification
                .identity
                .unwrap()
                .completed_only
        );
        assert!(state.pop_pending().is_none());
    }

    fn system_policy(revision: u64, enabled: bool) -> NotificationPolicy {
        NotificationPolicy {
            revision,
            system_enabled: enabled,
            system_error_enabled: true,
            targets: Vec::new(),
        }
    }

    fn webhook_policy(revision: u64, kind: NotificationChannelKind) -> NotificationPolicy {
        let (url, secret) = match kind {
            NotificationChannelKind::DingTalk => (
                "https://oapi.dingtalk.com/robot/send?access_token=abc",
                "SECtest",
            ),
            NotificationChannelKind::WeCom => (
                "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc",
                "",
            ),
            _ => unreachable!("tests only build DingTalk/WeCom policies"),
        };
        NotificationPolicy {
            revision,
            system_enabled: false,
            system_error_enabled: true,
            targets: vec![WebhookTarget {
                kind,
                url: url.into(),
                secret: secret.into(),
                target: String::new(),
                error_enabled: true,
            }],
        }
    }

    #[test]
    fn completion_dot_projection_uses_service_even_on_first_load_and_read_does_not_clear() {
        let summary: vibe_protocol::ConversationSummary =
            serde_json::from_value(serde_json::json!({
                "session_id":"codex:012345abcdef:00000000-0000-4000-8000-000000000001",
                "tool":"codex", "working_directory":"/fixture", "preview":"", "status":"completed",
                "native_turn_id":"a", "completion_pending":true,
                "actions":{"send":false,"stop":false,"fork":false,"guard":false}
            }))
            .unwrap();
        let mut snapshot = super::super::SessionSnapshot {
            sources: vec![vibe_protocol::ConversationSourceStatus {
                tool: vibe_protocol::ToolKind::Codex,
                source_id: "codex:012345abcdef".into(),
                available: true,
                error_code: None,
            }],
            sessions: vec![super::super::desktop_session(summary.clone(), None, None)],
            last_updated_at_ms: Some(1),
            discovery_duration_ms: 0,
            read_duration_ms: 0,
        };
        let mut state = AttentionState::default();
        state.accept_completion_projection(Some(&snapshot));
        assert!(
            state.has_completion_dot(),
            "restored Service dot requires no Desktop baseline"
        );
        state.tracker.mark_read_through(u64::MAX);
        assert!(state.has_completion_dot());
        assert_eq!(
            state.snapshot().completion_session_ids,
            [summary.session_id.as_str()]
        );
        for status in ["working", "unknown", "failed", "idle", "closed"] {
            snapshot.sessions[0].status = status.into();
            state.accept_completion_projection(Some(&snapshot));
            assert!(!state.has_completion_dot());
        }
        snapshot.sessions[0].status = "completed".into();
        snapshot.sources[0].available = false;
        state.accept_completion_projection(Some(&snapshot));
        assert!(!state.has_completion_dot());
        snapshot.sources[0].available = true;
        snapshot.sessions[0].completion_pending = false;
        state.accept_completion_projection(Some(&snapshot));
        assert!(
            !state.has_completion_dot(),
            "no fallback to independent notification history"
        );
        snapshot.sessions[0].completion_pending = true;
        state.accept_completion_projection(Some(&snapshot));
        assert!(state.has_completion_dot());
        state.accept_completion_projection(None);
        assert!(!state.has_completion_dot());
    }

    #[test]
    fn notifications_require_opt_in_and_stale_or_missing_preferences_cannot_reenable_them() {
        let mut state = AttentionState::default();
        let row = |turn: &str| {
            vec![AttentionObservation {
                session_id: "claude:test:id".into(),
                status: ConversationRuntimeStatus::Completed,
                turn_id: Some(turn.into()),
                guard_state: None,
            }]
        };
        let off = Some(system_policy(0, false));
        let on = Some(system_policy(1, true));
        assert!(state.snapshot().muted);
        assert_eq!(state.observe(row("baseline"), off.clone(), 1).len(), 0);
        assert_eq!(state.observe(row("disabled"), off.clone(), 2).len(), 0);
        assert_eq!(
            state.tracker.events().len(),
            1,
            "disabled still records attention"
        );
        state.apply_policy(on.clone()); // Save ACK while an older read is still pending.
        assert_eq!(state.observe(row("in-flight"), off, 3).len(), 0);
        assert_eq!(
            state.observe(row("in-flight"), on.clone(), 4).len(),
            0,
            "enable never replays"
        );
        assert_eq!(state.observe(row("enabled"), on.clone(), 5).len(), 1);
        let disabled = Some(system_policy(2, false));
        state.apply_policy(disabled);
        assert_eq!(state.observe(row("late-enabled"), on, 6).len(), 0);
        assert!(state.snapshot().muted);
        let reenabled = Some(system_policy(3, true));
        assert_eq!(state.observe(row("fresh"), reenabled.clone(), 7).len(), 1);
        assert_eq!(state.observe(row("missing"), None, 8).len(), 0);
        assert!(state.snapshot().muted);
        assert_eq!(state.observe(row("missing"), reenabled.clone(), 9).len(), 0);
        assert_eq!(state.observe(row("recovered"), reenabled, 10).len(), 1);
    }

    #[tokio::test]
    async fn native_observer_runs_without_a_webview_and_preserves_events_after_disconnect() {
        let state = SharedAttention::default();
        let reads = Arc::new(AtomicUsize::new(0));
        let reads_for_source = reads.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let observer = tokio::spawn(observe_loop(
            state.clone(),
            move || {
                let step = reads_for_source.fetch_add(1, Ordering::SeqCst);
                async move {
                    if step >= 2 {
                        return Err("disconnected".into());
                    }
                    Ok((
                        vec![AttentionObservation {
                            session_id: "codex:test:id".into(),
                            status: if step == 0 {
                                ConversationRuntimeStatus::InProgress
                            } else {
                                ConversationRuntimeStatus::Failed
                            },
                            turn_id: Some("turn".into()),
                            guard_state: None,
                        }],
                        false,
                        Some(system_policy(1, true)),
                        None,
                    ))
                }
            },
            |_generation, pending| async move {
                PreparedBatch {
                    notifications: pending.prepare_without_reply(Locale::ZhCn).await,
                    reasons: Vec::new(),
                }
            },
            Duration::from_millis(1),
            move || {
                let _ = tx.send(1);
            },
        ));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap(),
            Some(1)
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            while reads.load(Ordering::SeqCst) < 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        observer.abort();
        let snapshot = state.lock().unwrap().snapshot();
        assert!(snapshot.degraded);
        assert_eq!(snapshot.events.len(), 1);
        assert_eq!(snapshot.events[0].kind, AttentionKind::Failed);
    }

    #[tokio::test]
    async fn pending_notifications_respect_policy_generation_changes() {
        for transition in [
            "disable",
            "reenable",
            "unavailable",
            "recover",
            "policy_change",
        ] {
            let state = SharedAttention::default();
            let read_count = Arc::new(AtomicUsize::new(0));
            let reads = read_count.clone();
            let entered = Arc::new(tokio::sync::Notify::new());
            let preparing = entered.clone();
            let release = Arc::new(tokio::sync::Notify::new());
            let gate = release.clone();
            let (changed, mut observations) = tokio::sync::mpsc::unbounded_channel();
            let observer = tokio::spawn(observe_loop(
                state.clone(),
                move || {
                    let step = reads.fetch_add(1, Ordering::SeqCst);
                    async move {
                        Ok((
                            vec![AttentionObservation {
                                session_id: "codex:test:id".into(),
                                status: if step == 0 {
                                    ConversationRuntimeStatus::InProgress
                                } else {
                                    ConversationRuntimeStatus::Completed
                                },
                                turn_id: Some("turn".into()),
                                guard_state: None,
                            }],
                            false,
                            Some(system_policy(1, true)),
                            None,
                        ))
                    }
                },
                move |_generation, pending| {
                    let entered = preparing.clone();
                    let release = gate.clone();
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        PreparedBatch {
                            notifications: pending.prepare_without_reply(Locale::ZhCn).await,
                            reasons: Vec::new(),
                        }
                    }
                },
                Duration::from_millis(1),
                move || {
                    changed.send(()).unwrap();
                },
            ));
            tokio::time::timeout(Duration::from_secs(1), entered.notified())
                .await
                .unwrap();
            {
                let mut state = state
                    .try_lock()
                    .expect("preparing must not hold the preference lock");
                change_policy_during_preparation(&mut state, transition);
            }
            release.notify_one();
            for _ in 0..3 {
                tokio::time::timeout(Duration::from_secs(1), observations.recv())
                    .await
                    .unwrap()
                    .unwrap();
            }
            observer.abort();
            assert!(observer.await.unwrap_err().is_cancelled());
            let snapshot = serde_json::to_value(state.lock().unwrap().snapshot()).unwrap();
            let events = snapshot["events"].as_array().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(
                events[0].as_object().unwrap().len(),
                5,
                "attention keeps only event metadata"
            );
            assert_eq!(
                snapshot["pending_notifications"].as_array().unwrap().len(),
                0,
                "old prepared message must not survive {transition}"
            );
        }
    }

    fn change_policy_during_preparation(state: &mut AttentionState, transition: &str) {
        match transition {
            "disable" | "reenable" => {
                state.apply_policy(Some(system_policy(2, false)));
                if transition == "reenable" {
                    state.apply_policy(Some(system_policy(3, true)));
                }
            }
            "unavailable" | "recover" => {
                state.apply_policy(None);
                if transition == "recover" {
                    state.apply_policy(Some(system_policy(1, true)));
                }
            }
            "policy_change" => state.apply_policy(Some(system_policy(2, true))),
            _ => unreachable!(),
        }
    }

    #[tokio::test]
    async fn baseline_muted_and_recovered_events_never_prepare_notification_content() {
        let state = SharedAttention::default();
        let reads = Arc::new(AtomicUsize::new(0));
        let source_reads = reads.clone();
        let preparations = Arc::new(AtomicUsize::new(0));
        let prepare_count = preparations.clone();
        let (changed, mut observations) = tokio::sync::mpsc::unbounded_channel();
        let observer = tokio::spawn(observe_loop(
            state,
            move || {
                let step = source_reads.fetch_add(1, Ordering::SeqCst);
                async move {
                    if step == 3 {
                        return Err("disconnected".into());
                    }
                    Ok((
                        if step == 5 {
                            vec![]
                        } else {
                            vec![AttentionObservation {
                                session_id: "codex:test:id".into(),
                                status: if step == 0 {
                                    ConversationRuntimeStatus::InProgress
                                } else {
                                    ConversationRuntimeStatus::Completed
                                },
                                turn_id: Some(
                                    match step {
                                        0..=2 => "one",
                                        4 => "two",
                                        _ => "three",
                                    }
                                    .into(),
                                ),
                                guard_state: None,
                            }]
                        },
                        step == 5,
                        Some(system_policy(
                            match step {
                                0 => 0,
                                1 => 1,
                                _ => 2,
                            },
                            step != 1,
                        )),
                        None,
                    ))
                }
            },
            move |_generation, pending| {
                prepare_count.fetch_add(1, Ordering::SeqCst);
                async move {
                    PreparedBatch {
                        notifications: pending.prepare_without_reply(Locale::ZhCn).await,
                        reasons: Vec::new(),
                    }
                }
            },
            Duration::from_millis(1),
            move || {
                changed.send(()).unwrap();
            },
        ));
        for _ in 0..8 {
            tokio::time::timeout(Duration::from_secs(1), observations.recv())
                .await
                .unwrap()
                .unwrap();
        }
        observer.abort();
        assert!(observer.await.unwrap_err().is_cancelled());
        assert_eq!(preparations.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn queue_exposes_only_waiting_messages_and_clear_preserves_attention_events() {
        let state = SharedAttention::default();
        let first_id = {
            let mut state = state.lock().unwrap();
            state.apply_policy(Some(NotificationPolicy {
                revision: 1,
                system_enabled: true,
                system_error_enabled: true,
                targets: vec![WebhookTarget {
                    kind: NotificationChannelKind::DingTalk,
                    url: "https://oapi.dingtalk.com/robot/send?access_token=PRIVATE".into(),
                    secret: "SECRET".into(),
                    target: String::new(),
                    error_enabled: true,
                }],
            }));
            state.tracker.observe(
                vec![AttentionObservation {
                    session_id: "codex:test:id".into(),
                    status: ConversationRuntimeStatus::Completed,
                    turn_id: Some("baseline".into()),
                    guard_state: None,
                }],
                1,
            );
            state.tracker.observe(
                vec![AttentionObservation {
                    session_id: "codex:test:id".into(),
                    status: ConversationRuntimeStatus::Completed,
                    turn_id: Some("fresh".into()),
                    guard_state: None,
                }],
                2,
            );
            let generation = state.notification_generation;
            assert!(state.enqueue(
                generation,
                vec![
                    Notification {
                        identity: None,
                        title: "第一条".into(),
                        body: "项目 A\n等待提交".into(),
                        failure_only: false,
                        without_failure: None,
                    },
                    Notification {
                        identity: None,
                        title: "第二条".into(),
                        body: "项目 B\n等待提交".into(),
                        failure_only: false,
                        without_failure: None,
                    },
                ],
            ));
            let snapshot = state.snapshot();
            assert_eq!(snapshot.events.len(), 1);
            assert_eq!(snapshot.pending_notifications.len(), 2);
            assert_eq!(
                snapshot.pending_notifications[0].channels,
                [
                    text::channel_system(crate::current_locale()),
                    text::channel_dingtalk(crate::current_locale())
                ]
            );
            let serialized = serde_json::to_string(&snapshot).unwrap();
            assert!(!serialized.contains("PRIVATE"));
            assert!(!serialized.contains("SECRET"));
            let first_id = snapshot.pending_notifications[0].id;
            state.clear_pending_through(first_id);
            let snapshot = state.snapshot();
            assert_eq!(
                snapshot.events.len(),
                1,
                "queue clear is not attention read"
            );
            assert_eq!(snapshot.pending_notifications.len(), 1);
            first_id
        };

        let (submitted, mut submissions) = tokio::sync::mpsc::unbounded_channel();
        let worker = tokio::spawn(dispatch_loop(
            state.clone(),
            move |dispatch| submitted.send(dispatch.notification.title).unwrap(),
            || {},
        ));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), submissions.recv())
                .await
                .unwrap()
                .as_deref(),
            Some("第二条")
        );
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
        let snapshot = state.lock().unwrap().snapshot();
        assert!(snapshot.pending_notifications.is_empty());
        assert_eq!(snapshot.events.len(), 1);
        assert!(snapshot.events[0].id >= first_id);
    }

    #[test]
    fn failure_only_queue_entries_include_only_channels_that_allow_errors() {
        let mut state = AttentionState::default();
        state.apply_policy(Some(NotificationPolicy {
            revision: 1,
            system_enabled: true,
            system_error_enabled: false,
            targets: vec![WebhookTarget {
                kind: NotificationChannelKind::DingTalk,
                url: "https://oapi.dingtalk.com/robot/send?access_token=PRIVATE".into(),
                secret: "SECRET".into(),
                target: String::new(),
                error_enabled: true,
            }],
        }));
        let generation = state.notification_generation;
        assert!(state.enqueue(
            generation,
            vec![Notification {
                identity: None,
                title: "回复失败".into(),
                body: "本轮回复发生错误".into(),
                failure_only: true,
                without_failure: None,
            }],
        ));
        let snapshot = state.snapshot();
        assert_eq!(snapshot.pending_notifications.len(), 1);
        assert_eq!(
            snapshot.pending_notifications[0].channels,
            [text::channel_dingtalk(crate::current_locale())]
        );
    }

    #[test]
    fn failed_sources_and_disabled_guards_are_excluded() {
        use vibe_protocol::{
            ConversationActions, ConversationSummary, GuardRuntimeState, ToolKind, ToolSessionId,
        };
        let make_session = || {
            let mut session = super::super::desktop_session(
                ConversationSummary {
                    completion_pending: false,
                    not_started: false,
                    embedded_terminal: false,
                    guard_enabled: false,
                    config_file_state: None,
                    session_config: None,
                    launch_config: None,
                    display_name: None,
                    latest_message_id: None,
                    session_id: ToolSessionId::parse(
                        "codex:012345abcdef:00000000-0000-4000-8000-000000000001",
                    )
                    .unwrap(),
                    tool: ToolKind::Codex,
                    working_directory: std::path::PathBuf::from("/private/project"),
                    created_at: None,
                    updated_at: None,
                    preview: "PRIVATE BODY".into(),
                    status: ConversationRuntimeStatus::Completed,
                    actions: ConversationActions {
                        send: false,
                        stop: false,
                        fork: false,
                        guard: false,
                        send_unavailable_reason: None,
                    },
                    native_turn_id: Some("turn".into()),
                },
                None,
                None,
            );
            session.guard_state = Some(GuardRuntimeState::Paused);
            session
        };

        let snapshot = super::super::SessionSnapshot {
            sources: vec![vibe_protocol::ConversationSourceStatus {
                tool: vibe_protocol::ToolKind::Codex,
                source_id: "codex:012345abcdef".into(),
                available: false,
                error_code: None,
            }],
            sessions: vec![make_session()],
            last_updated_at_ms: None,
            discovery_duration_ms: 0,
            read_duration_ms: 0,
        };
        let mut available = super::super::SessionSnapshot {
            sources: snapshot.sources.clone(),
            sessions: vec![make_session()],
            last_updated_at_ms: None,
            discovery_duration_ms: 0,
            read_duration_ms: 0,
        };
        available.sources[0].available = true;
        let (fresh, failed) = observations(&available);
        assert!(!failed);
        assert_eq!(fresh.len(), 1);
        assert!(fresh[0].guard_state.is_none());
        let (rows, degraded) = observations(&snapshot);
        assert!(rows.is_empty());
        assert!(degraded);
    }

    #[test]
    fn webhook_channels_deliver_independently_of_system_notifications() {
        let row = |turn: &str| {
            vec![AttentionObservation {
                session_id: "codex:test:id".into(),
                status: ConversationRuntimeStatus::Completed,
                turn_id: Some(turn.into()),
                guard_state: None,
            }]
        };
        let mut state = AttentionState::default();
        assert!(state.snapshot().muted);
        state.observe(row("baseline"), Some(system_policy(0, false)), 1);

        // Enabling only a webhook channel records events without enabling system notifications.
        let dingtalk = Some(webhook_policy(1, NotificationChannelKind::DingTalk));
        assert_eq!(state.observe(row("dingtalk"), dingtalk, 2).len(), 1);
        assert!(!state.snapshot().muted);
        assert!(!state.system_notifications_enabled());
        assert_eq!(state.webhook_targets().len(), 1);
        assert!(
            state
                .webhook_target(NotificationChannelKind::DingTalk)
                .is_some()
        );
        assert!(
            state
                .webhook_target(NotificationChannelKind::WeCom)
                .is_none()
        );

        // Adding the system channel keeps delivery enabled and never replays the old turn.
        let both = Some(NotificationPolicy {
            revision: 2,
            system_enabled: true,
            system_error_enabled: true,
            targets: vec![WebhookTarget {
                kind: NotificationChannelKind::WeCom,
                url: "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc".into(),
                secret: String::new(),
                target: String::new(),
                error_enabled: true,
            }],
        });
        assert_eq!(state.observe(row("dingtalk"), both.clone(), 3).len(), 0);
        assert!(state.system_notifications_enabled());
        assert_eq!(state.observe(row("both"), both, 4).len(), 1);

        // Turning everything off mutes recording again.
        state.apply_policy(Some(system_policy(3, false)));
        assert!(state.snapshot().muted);
        assert_eq!(
            state
                .observe(row("off"), Some(system_policy(3, false)), 5)
                .len(),
            0
        );
        assert!(state.webhook_targets().is_empty());
    }

    #[test]
    fn policy_keeps_only_enabled_and_valid_targets() {
        let mut preferences = vibe_protocol::WorkspacePreferences::default();
        preferences.notification_channels.dingtalk.enabled = true;
        preferences.notification_channels.dingtalk.webhook_url =
            "https://oapi.dingtalk.com/robot/send?access_token=abc".into();
        preferences.notification_channels.wecom.enabled = true;
        preferences.notification_channels.wecom.webhook_url =
            "https://evil.example.com/cgi-bin/webhook/send?key=abc".into();
        let policy = NotificationPolicy::from(&preferences);
        assert_eq!(policy.targets.len(), 1);
        assert_eq!(policy.targets[0].kind, NotificationChannelKind::DingTalk);
        assert!(policy.delivery_enabled());
        assert!(policy.allows(AttentionKind::Failed));

        preferences.system_error_notifications_enabled = Some(false);
        preferences
            .notification_channels
            .dingtalk
            .error_notifications_enabled = Some(false);
        let policy = NotificationPolicy::from(&preferences);
        assert!(!policy.allows(AttentionKind::Failed));
        assert!(policy.allows(AttentionKind::Completed));
        assert!(policy.allows(AttentionKind::GuardPaused));
        assert!(
            policy.delivery_enabled(),
            "the content filter is not a delivery channel switch"
        );

        preferences.notification_channels.dingtalk.enabled = false;
        let policy = NotificationPolicy::from(&preferences);
        assert!(policy.targets.is_empty());
        assert!(!policy.delivery_enabled());
    }

    #[test]
    fn disabled_error_notifications_keep_in_app_failures_and_other_notification_kinds() {
        let mut policy = system_policy(1, true);
        policy.system_error_enabled = false;
        let mut state = AttentionState::default();
        let row = |status, turn: &str, guard_state| {
            vec![AttentionObservation {
                session_id: "codex:test:id".into(),
                status,
                turn_id: Some(turn.into()),
                guard_state,
            }]
        };

        assert!(
            state
                .observe(
                    row(
                        ConversationRuntimeStatus::InProgress,
                        "failed-turn",
                        Some(GuardRuntimeState::Armed),
                    ),
                    Some(policy.clone()),
                    1,
                )
                .is_empty()
        );
        let mut notifications = state.observe(
            row(
                ConversationRuntimeStatus::Failed,
                "failed-turn",
                Some(GuardRuntimeState::Paused),
            ),
            Some(policy.clone()),
            2,
        );
        assert_eq!(notifications.len(), 2);
        notifications.retain(|event| state.notification_enabled(event.kind));
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].kind, AttentionKind::GuardPaused);
        assert!(
            state
                .tracker
                .events()
                .iter()
                .any(|event| event.kind == AttentionKind::Failed),
            "the application must retain the failed attention event"
        );

        let notifications = state.observe(
            row(
                ConversationRuntimeStatus::Completed,
                "completed-turn",
                Some(GuardRuntimeState::Paused),
            ),
            Some(policy),
            3,
        );
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].kind, AttentionKind::Completed);
        assert!(state.notification_enabled(AttentionKind::Completed));
    }
}
