use serde::Serialize;

use crate::PlatformError;
mod activation;
#[cfg(target_os = "windows")]
mod windows;

pub type NotificationActivation = Box<dyn FnOnce() + Send + 'static>;

pub struct NotificationSubmission {
    receiver: tokio::sync::oneshot::Receiver<Result<(), PlatformError>>,
}
impl NotificationSubmission {
    /// Waits for OS acceptance, not proof of visibility or delivery.
    /// # Errors
    /// Returns an error on rejection, timeout, or missing callback.
    pub async fn wait(self) -> Result<(), PlatformError> {
        tokio::time::timeout(std::time::Duration::from_secs(10), self.receiver)
            .await
            .map_err(|_| PlatformError::unavailable("notification callback timed out"))?
            .map_err(|_| PlatformError::unavailable("notification callback unavailable"))?
    }
}

/// Queues a notification with a bounded, single-use, process-local click callback.
/// # Errors
/// Rejects unavailable native APIs or an invalid application identity.
pub fn submit_notification(
    expected: &str,
    title: &str,
    body: &str,
    callback: Option<NotificationActivation>,
) -> Result<NotificationSubmission, PlatformError> {
    let id = callback.map(activation::register);
    #[cfg(target_os = "macos")]
    let result = macos::submit_with_identifier(expected, title, body, id.as_deref());
    #[cfg(target_os = "windows")]
    let result = windows::submit(expected, title, body, id.as_deref());
    if result.is_err()
        && let Some(id) = id
    {
        activation::discard(&id);
    }
    result
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::submit_native_notification;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationPermissionState {
    NotDetermined,
    Denied,
    Authorized,
    Provisional,
    Unknown,
    Unbundled,
    SystemSettings,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct NotificationPermission {
    pub state: NotificationPermissionState,
    pub alerts_enabled: Option<bool>,
}

/// Installs foreground notification presentation for the actual application bundle.
/// Must be called from the application's main thread. Does not request permission.
/// # Errors
/// Returns an error if a bundle is present but its identity cannot be verified.
pub fn initialize_notifications(expected_bundle_id: &str) -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    {
        macos::initialize(expected_bundle_id)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = expected_bundle_id;
        Ok(())
    }
}

/// Reads the OS authorization state, optionally requesting it when still undecided.
/// The caller must verify the user's opt-in before passing `request = true`.
/// # Errors
/// Returns an error for invalid identity, unavailable native APIs, or timed-out callbacks.
pub async fn notification_permission(
    expected_bundle_id: &str,
    request: bool,
) -> Result<NotificationPermission, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        macos::permission(expected_bundle_id, request).await
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (expected_bundle_id, request);
        Ok(NotificationPermission {
            state: NotificationPermissionState::SystemSettings,
            alerts_enabled: None,
        })
    }
}
