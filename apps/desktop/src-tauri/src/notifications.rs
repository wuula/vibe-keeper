use std::{future::Future, pin::Pin};

use vibe_i18n::delivery as text;

use super::attention::{AttentionState, SharedAttention};

pub(super) fn initialize(app: &tauri::AppHandle) {
    if vibe_platform::initialize_notifications(&app.config().identifier).is_err() {
        eprintln!("{}", text::initialize_failed(super::current_locale()));
    }
}

fn require_enabled(state: &AttentionState) -> Result<(), String> {
    if state.system_notifications_enabled() {
        Ok(())
    } else {
        Err(text::enable_system_first(super::current_locale()).into())
    }
}

#[tauri::command]
pub async fn notification_permission(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedAttention>,
    request: bool,
) -> Result<vibe_platform::NotificationPermission, String> {
    if request {
        let state = state
            .lock()
            .map_err(|_| text::permission_unknown(super::current_locale()))?;
        require_enabled(&state)?;
    }
    vibe_platform::notification_permission(&app.config().identifier, request)
        .await
        .map_err(|error| {
            eprintln!("notification permission: {error}");
            text::permission_unknown(super::current_locale()).into()
        })
}

type DeliveryReceipt = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// The synchronous part queues the request. Await its receipt without holding the policy lock.
pub(super) fn submit(
    app: &tauri::AppHandle,
    title: &str,
    body: &str,
    session_id: Option<String>,
) -> Result<DeliveryReceipt, String> {
    let delivery_error = text::delivery_unconfirmed(super::current_locale());
    let callback = session_id.map(|id| {
        let app = app.clone();
        Box::new(move || {
            tauri::async_runtime::spawn(async move {
                // Only navigation: re-observe source identity before opening the main view.
                if super::mini::open_notification_session(app.clone(), id)
                    .await
                    .is_err()
                {
                    super::mini::notification_navigation_failed(&app);
                }
            });
        }) as vibe_platform::NotificationActivation
    });
    let receipt =
        vibe_platform::submit_notification(&app.config().identifier, title, body, callback)
            .map_err(|_| delivery_error)?;
    Ok(Box::pin(async move {
        receipt.wait().await.map_err(|_| delivery_error.into())
    }))
}

#[tauri::command]
pub async fn notification_test(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedAttention>,
) -> Result<(), String> {
    let receipt = {
        let locale = super::current_locale();
        let state = state
            .lock()
            .map_err(|_| text::delivery_unconfirmed(locale))?;
        require_enabled(&state)?;
        let notification = super::notification_content::test_notification(locale);
        submit(&app, &notification.title, &notification.body, None)?
    };
    receipt.await
}

/// Asks the local Service to deliver a Web Push notification to every subscribed phone.
pub(super) async fn web_push(
    title: &str,
    body: &str,
) -> Result<vibe_protocol::AccessPushNotifyResult, String> {
    super::desktop_client()
        .await?
        .call(
            "access.push.notify",
            vibe_protocol::AccessPushNotifyRequest {
                title: title.to_owned(),
                body: body.to_owned(),
            },
        )
        .await
        .map_err(super::desktop_error)
}

/// Sends one fixed example message to an enabled outbound channel. Never reads real sessions.
#[tauri::command]
pub async fn notification_channel_test(
    state: tauri::State<'_, SharedAttention>,
    channel: String,
) -> Result<(), String> {
    let Some(kind) = vibe_protocol::NotificationChannelKind::parse(&channel) else {
        return Err(text::unknown_channel(super::current_locale()).into());
    };
    let locale = super::current_locale();
    let target = {
        let state = state
            .lock()
            .map_err(|_| text::channel_unconfirmed(locale))?;
        state
            .webhook_target(kind)
            .ok_or_else(|| text::channel_not_configured(locale).to_string())?
    };
    let notification = super::notification_content::test_notification(locale);
    if kind == vibe_protocol::NotificationChannelKind::WebPush {
        let result = web_push(&notification.title, &notification.body).await?;
        return if result.subscriptions == 0 {
            Err(vibe_i18n::attention::web_push_no_subscription(locale).into())
        } else if result.delivered == 0 {
            Err(text::channel_unconfirmed(locale).into())
        } else {
            Ok(())
        };
    }
    vibe_platform::send_webhook(
        kind,
        &target.url,
        &target.secret,
        &target.target,
        &notification.title,
        &notification.body,
        locale,
    )
    .await
    .map_err(|error| {
        eprintln!("notification channel: {error}");
        text::channel_unconfirmed(locale).into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attention::NotificationPolicy;

    #[test]
    fn explicit_permission_and_test_actions_need_a_current_confirmed_opt_in() {
        let policy = |revision, enabled| {
            NotificationPolicy::from(&vibe_protocol::WorkspacePreferences {
                revision: vibe_protocol::Revision::new(revision),
                system_notifications_enabled: enabled,
                ..vibe_protocol::WorkspacePreferences::default()
            })
        };
        let mut state = AttentionState::default();
        assert!(require_enabled(&state).is_err());
        state.apply_policy(Some(policy(1, true)));
        assert!(require_enabled(&state).is_ok());
        state.apply_policy(Some(policy(2, false)));
        state.apply_policy(Some(policy(1, true)));
        assert!(require_enabled(&state).is_err());
        state.apply_policy(Some(policy(3, true)));
        state.apply_policy(None);
        assert!(require_enabled(&state).is_err());
    }
}
