//! `UserNotifications` boundary. Native objects stay inside synchronous calls; callbacks copy
//! only safe Rust values into one-shot channels. No bundle swizzling or permission DB writes.
#![allow(unsafe_code)]

use std::{cell::OnceCell, path::Path, ptr::NonNull, sync::Mutex, time::Duration};

use block2::{DynBlock, RcBlock};
use objc2::{
    ClassType, MainThreadMarker, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{Bool, ProtocolObject},
};
use objc2_foundation::{NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_user_notifications::{
    UNAlertStyle, UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent,
    UNNotification, UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSetting, UNNotificationSettings,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use security_framework::os::macos::code_signing::{Flags, SecCode, SecRequirement};
use tokio::sync::oneshot;

use super::{NotificationPermission, NotificationPermissionState, NotificationSubmission};
use crate::{PlatformError, PlatformErrorCode};

const CALLBACK_TIMEOUT: Duration = Duration::from_secs(10);
const AUTHORIZATION_TIMEOUT: Duration = Duration::from_secs(60);
static AUTHORIZATION_REQUEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "VibeKeeperNotificationDelegate"]
    struct NotificationDelegate;

    // SAFETY: the class has no ivars and inherits NSObject's implementation.
    unsafe impl NSObjectProtocol for NotificationDelegate {}

    // SAFETY: the delegate method matches the SDK signature and calls its completion once.
    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion: &DynBlock<dyn Fn()>,
        ) {
            let is_default = response
                .actionIdentifier()
                .isEqualToString(unsafe { UNNotificationDefaultActionIdentifier });
            let id = response.notification().request().identifier().to_string();
            completion.call(());
            if is_default {
                super::activation::activate(&id);
            }
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion
                .call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,));
        }
    }
);

impl NotificationDelegate {
    fn new() -> Retained<Self> {
        // SAFETY: this is an NSObject subclass with no Rust ivars; +new returns an owned object.
        unsafe { msg_send![Self::class(), new] }
    }
}

thread_local! {
    // UNUserNotificationCenter's delegate is weak. The app's main thread retains it for its life.
    static DELEGATE: OnceCell<Retained<NotificationDelegate>> = const { OnceCell::new() };
}

fn is_application(expected: &str) -> Result<bool, PlatformError> {
    autoreleasepool(|_| {
        let bundle = NSBundle::mainBundle();
        let Some(identifier) = bundle.bundleIdentifier() else {
            return Ok(false);
        };
        let bundle_path = bundle.bundlePath().to_string();
        if Path::new(&bundle_path)
            .extension()
            .and_then(|part| part.to_str())
            != Some("app")
        {
            return Ok(false);
        }
        let executable = bundle.executablePath().ok_or_else(identity_error)?;
        let bundled_executable = Path::new(&executable.to_string())
            .canonicalize()
            .map_err(|_| identity_error())?;
        let actual = std::env::current_exe()
            .and_then(|path| path.canonicalize())
            .map_err(|_| identity_error())?;
        if identifier.to_string() != expected || bundled_executable != actual {
            return Err(identity_error());
        }
        // The notification daemon checks the process's signing identity, not just Info.plist.
        // A linker-generated identity must not be mistaken for the named application's permission.
        if expected.is_empty()
            || !expected
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        {
            return Err(identity_error());
        }
        let requirement: SecRequirement =
            format!("identifier \"{expected}\" and info[CFBundleIdentifier] = \"{expected}\"")
                .parse()
                .map_err(|_| identity_error())?;
        SecCode::for_self(Flags::NONE)
            .and_then(|code| code.check_validity(Flags::NO_NETWORK_ACCESS, &requirement))
            .map_err(|_| identity_error())?;
        Ok(true)
    })
}

fn identity_error() -> PlatformError {
    PlatformError::new(
        PlatformErrorCode::IdentityMismatch,
        "notification application identity does not match",
        false,
    )
}

pub(super) fn initialize(expected: &str) -> Result<(), PlatformError> {
    if !is_application(expected)? {
        return Ok(());
    }
    let _main_thread = MainThreadMarker::new().ok_or_else(|| {
        PlatformError::unavailable("notification initialization needs main thread")
    })?;
    autoreleasepool(|_| {
        DELEGATE.with(|slot| {
            let delegate = slot.get_or_init(NotificationDelegate::new);
            UNUserNotificationCenter::currentNotificationCenter()
                .setDelegate(Some(ProtocolObject::from_ref(&**delegate)));
        });
    });
    Ok(())
}

fn map_settings(
    authorization: UNAuthorizationStatus,
    alert: UNNotificationSetting,
    style: UNAlertStyle,
) -> NotificationPermission {
    let state = match authorization {
        UNAuthorizationStatus::NotDetermined => NotificationPermissionState::NotDetermined,
        UNAuthorizationStatus::Denied => NotificationPermissionState::Denied,
        UNAuthorizationStatus::Authorized => NotificationPermissionState::Authorized,
        UNAuthorizationStatus::Provisional => NotificationPermissionState::Provisional,
        _ => NotificationPermissionState::Unknown,
    };
    NotificationPermission {
        state,
        alerts_enabled: match alert {
            UNNotificationSetting::Enabled => match style {
                UNAlertStyle::Banner | UNAlertStyle::Alert => Some(true),
                UNAlertStyle::None => Some(false),
                _ => None,
            },
            UNNotificationSetting::Disabled => Some(false),
            _ => None,
        },
    }
}

fn native_error(error: &NSError, operation: &str) -> PlatformError {
    // Include only the OS domain/code, never localized descriptions or userInfo payloads.
    PlatformError::unavailable(format!(
        "{operation}: {} ({})",
        error.domain(),
        error.code()
    ))
}

fn send_once<T>(sender: &Mutex<Option<oneshot::Sender<T>>>, result: T) {
    if let Ok(mut sender) = sender.lock()
        && let Some(sender) = sender.take()
    {
        let _ = sender.send(result);
    }
}

async fn receive<T>(receiver: oneshot::Receiver<T>, timeout: Duration) -> Result<T, PlatformError> {
    tokio::time::timeout(timeout, receiver)
        .await
        .map_err(|_| PlatformError::unavailable("notification callback timed out"))?
        .map_err(|_| PlatformError::unavailable("notification callback was unavailable"))
}

async fn read_settings() -> Result<NotificationPermission, PlatformError> {
    let receiver = autoreleasepool(|_| {
        let (sender, receiver) = oneshot::channel();
        let sender = Mutex::new(Some(sender));
        let completion = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // SAFETY: the SDK supplies a non-null settings object valid for this callback.
            // Only copied enum/bool values leave the callback; the object is never retained here.
            let settings = unsafe { settings.as_ref() };
            send_once(
                &sender,
                map_settings(
                    settings.authorizationStatus(),
                    settings.alertSetting(),
                    settings.alertStyle(),
                ),
            );
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .getNotificationSettingsWithCompletionHandler(&completion);
        receiver
    });
    receive(receiver, CALLBACK_TIMEOUT).await
}

pub(super) async fn permission(
    expected: &str,
    request: bool,
) -> Result<NotificationPermission, PlatformError> {
    // currentNotificationCenter can raise an Objective-C exception in an unbundled process.
    if !is_application(expected)? {
        return Ok(NotificationPermission {
            state: NotificationPermissionState::Unbundled,
            alerts_enabled: None,
        });
    }
    let _request_guard = if request {
        Some(AUTHORIZATION_REQUEST.try_lock().map_err(|_| {
            PlatformError::unavailable("a notification authorization request is already pending")
        })?)
    } else {
        None
    };
    let settings = read_settings().await?;
    if !request || settings.state != NotificationPermissionState::NotDetermined {
        return Ok(settings);
    }
    let receiver = autoreleasepool(|_| {
        let (sender, receiver) = oneshot::channel();
        let sender = Mutex::new(Some(sender));
        let completion = RcBlock::new(move |_granted: Bool, error: *mut NSError| {
            // A false granted value can be a normal denial. Re-read actual settings on success.
            // SAFETY: the optional NSError is owned by the SDK for this callback's duration.
            let result = unsafe { error.as_ref() }.map_or(Ok(()), |error| {
                Err(native_error(error, "notification authorization failed"))
            });
            send_once(&sender, result);
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert,
                &completion,
            );
        receiver
    });
    receive(receiver, AUTHORIZATION_TIMEOUT).await??;
    read_settings().await
}

/// Queues a notification synchronously so the caller can order submission with its opt-in lock.
/// Does not request permission. Await the returned receipt after releasing business locks.
/// # Errors
/// Rejects unbundled processes and mismatched application identities.
pub fn submit_native_notification(
    expected: &str,
    title: &str,
    body: &str,
) -> Result<NotificationSubmission, PlatformError> {
    submit_with_identifier(expected, title, body, None)
}

pub(super) fn submit_with_identifier(
    expected: &str,
    title: &str,
    body: &str,
    id: Option<&str>,
) -> Result<NotificationSubmission, PlatformError> {
    if !is_application(expected)? {
        return Err(PlatformError::unavailable(
            "notifications require an application bundle",
        ));
    }
    let receiver = autoreleasepool(|_| {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        let identifier =
            NSString::from_str(&id.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &identifier,
            &content,
            None,
        );
        let (sender, receiver) = oneshot::channel();
        let sender = Mutex::new(Some(sender));
        let completion = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: the optional NSError is owned by the SDK for this callback's duration.
            let result = unsafe { error.as_ref() }.map_or(Ok(()), |error| {
                Err(native_error(
                    error,
                    "system rejected notification submission",
                ))
            });
            send_once(&sender, result);
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .addNotificationRequest_withCompletionHandler(&request, Some(&completion));
        receiver
    });
    Ok(NotificationSubmission { receiver })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_authorization_and_banner_settings_are_not_assumed_granted() {
        for (native, state) in [
            (
                UNAuthorizationStatus::NotDetermined,
                NotificationPermissionState::NotDetermined,
            ),
            (
                UNAuthorizationStatus::Denied,
                NotificationPermissionState::Denied,
            ),
            (
                UNAuthorizationStatus::Authorized,
                NotificationPermissionState::Authorized,
            ),
            (
                UNAuthorizationStatus::Provisional,
                NotificationPermissionState::Provisional,
            ),
            (
                UNAuthorizationStatus(99),
                NotificationPermissionState::Unknown,
            ),
        ] {
            assert_eq!(
                map_settings(native, UNNotificationSetting::Disabled, UNAlertStyle::None).state,
                state
            );
        }
        let allowed = UNAuthorizationStatus::Authorized;
        assert_eq!(
            map_settings(
                allowed,
                UNNotificationSetting::Enabled,
                UNAlertStyle::Banner
            )
            .alerts_enabled,
            Some(true)
        );
        assert_eq!(
            map_settings(allowed, UNNotificationSetting::Enabled, UNAlertStyle::None)
                .alerts_enabled,
            Some(false)
        );
        assert_eq!(
            map_settings(allowed, UNNotificationSetting(99), UNAlertStyle::Banner).alerts_enabled,
            None
        );
    }

    #[tokio::test]
    async fn unbundled_queries_requests_and_delivery_never_call_notification_center() {
        for request in [false, true] {
            assert_eq!(
                permission("local.vibe-keeper.desktop", request)
                    .await
                    .unwrap()
                    .state,
                NotificationPermissionState::Unbundled
            );
        }
        assert!(submit_native_notification("local.vibe-keeper.desktop", "test", "test").is_err());
    }

    #[tokio::test]
    async fn callbacks_are_single_use_and_missing_results_are_errors() {
        let (sender, receiver) = oneshot::channel();
        let sender = Mutex::new(Some(sender));
        send_once(&sender, 1);
        send_once(&sender, 2);
        assert_eq!(
            receive(receiver, Duration::from_millis(20)).await.unwrap(),
            1
        );

        let (sender, receiver) = oneshot::channel::<()>();
        drop(sender);
        assert!(receive(receiver, Duration::from_millis(20)).await.is_err());
        let (_sender, receiver) = oneshot::channel::<()>();
        assert!(receive(receiver, Duration::from_millis(1)).await.is_err());
    }
}
