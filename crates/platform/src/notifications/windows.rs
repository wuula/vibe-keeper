use super::NotificationSubmission;
use crate::PlatformError;

pub(super) fn submit(
    expected: &str,
    title: &str,
    body: &str,
    id: Option<&str>,
) -> Result<NotificationSubmission, PlatformError> {
    if expected.is_empty()
        || expected.len() > 128
        || !expected
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Err(PlatformError::unavailable(
            "invalid notification application identity",
        ));
    }
    let mut toast = tauri_winrt_notification::Toast::new(expected)
        .title(title)
        .text1(body)
        // About 25 seconds instead of the default 7 (ADR0594).
        .duration(tauri_winrt_notification::Duration::Long);
    if let Some(id) = id {
        let id = id.to_owned();
        toast = toast.on_activated(move |_| {
            super::activation::activate(&id);
            Ok(())
        });
    }
    toast
        .show()
        .map_err(|_| PlatformError::unavailable("notification submission failed"))?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let _ = sender.send(Ok(()));
    Ok(NotificationSubmission { receiver })
}
