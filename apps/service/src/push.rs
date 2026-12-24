//! M10-T114 Web Push (ADR0385): VAPID key, per-device subscriptions and delivery straight to the
//! browser vendor's push service. Only phones paired on HTTPS entries can subscribe, and only
//! active (not revoked or expired) devices receive notifications.

use std::{collections::BTreeMap, sync::Weak, time::Duration};

use async_trait::async_trait;
use uuid::Uuid;
use vibe_platform::{CredentialKey, PlatformErrorCode, SecretBytes};
use vibe_protocol::{AccessPushNotifyRequest, AccessPushNotifyResult};
use vibe_remote::{
    RemoteConversationError, RemotePushSource,
    push::{self, PushSubscription, PushSubscriptionKeys, VapidKey},
};
use vibe_storage::{DeviceRepository, PushSubscriptionRecord, RemoteAccessRepository};

use super::{ApiError, ServiceError, ServiceState, internal_error, storage_api_error};

const VAPID_KEY: &str = "push.vapid";
const SUBJECT: &str = "https://vibekeeper.app";
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const TTL_SECS: u64 = 24 * 60 * 60;

pub(super) struct ServicePushSource {
    pub(super) state: Weak<ServiceState>,
}

fn record(subscription: PushSubscription) -> PushSubscriptionRecord {
    PushSubscriptionRecord {
        endpoint: subscription.endpoint,
        p256dh: subscription.keys.p256dh,
        auth: subscription.keys.auth,
    }
}

fn subscription(record: &PushSubscriptionRecord) -> PushSubscription {
    PushSubscription {
        endpoint: record.endpoint.clone(),
        keys: PushSubscriptionKeys {
            p256dh: record.p256dh.clone(),
            auth: record.auth.clone(),
        },
    }
}

impl ServicePushSource {
    fn update(
        &self,
        change: impl FnOnce(&mut BTreeMap<Uuid, PushSubscriptionRecord>),
    ) -> Result<(), RemoteConversationError> {
        let state = self
            .state
            .upgrade()
            .ok_or(RemoteConversationError::Unavailable)?;
        let database = state
            .database
            .lock()
            .map_err(|_| RemoteConversationError::Unavailable)?;
        let repository = RemoteAccessRepository::new(&database);
        let mut subscriptions = repository
            .push_subscriptions()
            .map_err(|_| RemoteConversationError::Unavailable)?;
        change(&mut subscriptions);
        repository
            .save_push_subscriptions(&subscriptions)
            .map_err(|_| RemoteConversationError::Unavailable)
    }
}

#[async_trait]
impl RemotePushSource for ServicePushSource {
    fn public_key(&self) -> Option<String> {
        let state = self.state.upgrade()?;
        let vapid = state.vapid.lock().ok()?;
        vapid.as_ref().map(VapidKey::public_key)
    }

    fn subscribed(&self, device_id: Uuid) -> bool {
        self.state.upgrade().is_some_and(|state| {
            state.database.lock().ok().is_some_and(|database| {
                RemoteAccessRepository::new(&database)
                    .push_subscriptions()
                    .is_ok_and(|subscriptions| subscriptions.contains_key(&device_id))
            })
        })
    }

    async fn subscribe(
        &self,
        device_id: Uuid,
        subscription: PushSubscription,
    ) -> Result<(), RemoteConversationError> {
        self.update(|subscriptions| {
            subscriptions.insert(device_id, record(subscription));
        })
    }

    async fn unsubscribe(&self, device_id: Uuid) -> Result<(), RemoteConversationError> {
        self.update(|subscriptions| {
            subscriptions.remove(&device_id);
        })
    }
}

impl ServiceState {
    /// Loads (or creates and stores) the VAPID key so subscriptions keep working across restarts.
    pub(super) async fn ensure_vapid(&self) -> Result<VapidKey, ServiceError> {
        if let Some(key) = self.vapid.lock().ok().and_then(|vapid| vapid.clone()) {
            return Ok(key);
        }
        let credential = CredentialKey::parse(VAPID_KEY).expect("static credential key");
        let key = match self.credentials.load(&credential).await {
            Ok(secret) => VapidKey::from_secret_bytes(secret.expose_secret())
                .map_err(|_| ServiceError::RemoteConfiguration)?,
            Err(error) if error.code == PlatformErrorCode::NotFound => {
                let key = VapidKey::generate().map_err(|_| ServiceError::RemoteConfiguration)?;
                self.credentials
                    .store(&credential, &SecretBytes::new(key.secret_bytes().to_vec())?)
                    .await?;
                key
            }
            Err(error) => return Err(error.into()),
        };
        if let Ok(mut vapid) = self.vapid.lock() {
            *vapid = Some(key.clone());
        }
        Ok(key)
    }

    /// Delivers one notification to every active subscribed phone; gone endpoints are removed.
    pub(super) async fn notify_push(
        &self,
        request: AccessPushNotifyRequest,
    ) -> Result<AccessPushNotifyResult, ApiError> {
        let vapid = self.ensure_vapid().await.map_err(|_| internal_error())?;
        let now_ms = super::unix_time_millis().map_err(|_| internal_error())?;
        let subscriptions = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            let active: Vec<Uuid> = DeviceRepository::new(&database)
                .list(i64::try_from(now_ms).map_err(|_| internal_error())?)
                .map_err(storage_api_error)?
                .into_iter()
                .filter(|device| {
                    device.revoked_at_ms.is_none()
                        && device
                            .expires_at_ms
                            .is_none_or(|expires| u64::try_from(expires).is_ok_and(|e| e > now_ms))
                })
                .map(|device| device.device_id)
                .collect();
            RemoteAccessRepository::new(&database)
                .push_subscriptions()
                .map_err(storage_api_error)?
                .into_iter()
                .partition::<BTreeMap<_, _>, _>(|(device, _)| active.contains(device))
        };
        // Subscriptions of revoked or expired devices are dropped without sending.
        let mut removed: Vec<Uuid> = subscriptions.1.into_keys().collect();
        let subscriptions = subscriptions.0;
        let attempted = subscriptions.len();
        let payload = payload(&request);
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(SEND_TIMEOUT)
            .build()
            .map_err(|_| internal_error())?;
        let expires = now_ms / 1000 + 12 * 60 * 60;
        let mut delivered = 0u32;
        for (device, stored) in &subscriptions {
            let subscription = subscription(stored);
            let (true, Some(audience)) = (subscription.valid(), subscription.audience()) else {
                removed.push(*device);
                continue;
            };
            let Ok(body) = push::encrypt(&subscription, &payload) else {
                removed.push(*device);
                continue;
            };
            let response = client
                .post(&subscription.endpoint)
                .header(
                    "Authorization",
                    vapid.authorization(&audience, expires, SUBJECT),
                )
                .header("Content-Encoding", "aes128gcm")
                .header("Content-Type", "application/octet-stream")
                .header("TTL", TTL_SECS.to_string())
                .header("Urgency", "high")
                .body(body)
                .send()
                .await;
            match response.map(|response| response.status().as_u16()) {
                Ok(200..=299) => delivered += 1,
                // The browser unsubscribed or the subscription expired.
                Ok(404 | 410) => removed.push(*device),
                _ => {}
            }
        }
        if !removed.is_empty() {
            // Re-read so a phone that subscribed while sending is kept.
            let database = self.database.lock().map_err(|_| internal_error())?;
            let repository = RemoteAccessRepository::new(&database);
            let mut current = repository.push_subscriptions().map_err(storage_api_error)?;
            current.retain(|device, _| !removed.contains(device));
            repository
                .save_push_subscriptions(&current)
                .map_err(storage_api_error)?;
        }
        Ok(AccessPushNotifyResult {
            subscriptions: u32::try_from(attempted).unwrap_or(u32::MAX),
            delivered,
        })
    }
}

/// Bounded JSON the service worker shows as a notification.
fn payload(request: &AccessPushNotifyRequest) -> Vec<u8> {
    let clip = |text: &str, max: usize| text.chars().take(max).collect::<String>();
    let mut body = clip(&request.body, 1000);
    loop {
        let bytes = serde_json::json!({ "title": clip(&request.title, 120), "body": body, "url": "/remote" })
            .to_string()
            .into_bytes();
        if bytes.len() <= push::MAX_PUSH_PAYLOAD || body.is_empty() {
            return bytes;
        }
        body = clip(&body, body.chars().count() / 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_stays_within_the_push_limit_for_long_multibyte_replies() {
        let request = AccessPushNotifyRequest {
            title: "会话 · 回复完成".repeat(40),
            body: "很长的回复".repeat(2000),
        };
        let bytes = payload(&request);
        assert!(bytes.len() <= push::MAX_PUSH_PAYLOAD);
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["url"], "/remote");
        assert_eq!(value["title"].as_str().unwrap().chars().count(), 120);
    }
}
