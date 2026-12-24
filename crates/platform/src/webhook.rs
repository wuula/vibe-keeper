use std::time::Duration;

use base64::Engine as _;
use serde::Serialize;
use sha2::{Digest, Sha256};
use vibe_i18n::platform as text;
use vibe_protocol::Locale;
use vibe_protocol::NotificationChannelKind;

use crate::{PlatformError, PlatformErrorCode};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RESPONSE_BYTES: usize = 8192;

/// Discord rejects longer message content.
const DISCORD_MAX_CHARS: usize = 2000;
/// Telegram rejects longer message text.
const TELEGRAM_MAX_CHARS: usize = 4096;

/// One fully built provider request. The endpoint may embed credentials and is never logged.
#[derive(Debug, PartialEq, Eq)]
struct Outbound {
    endpoint: String,
    body: String,
    bearer: Option<String>,
}

/// Sends one plain-text message to an official notification provider.
///
/// The target is re-validated here; invalid hosts never receive a request. Errors never include
/// the URL, token or secret, and a failed delivery is not retried. ADR0385: Discord, Slack,
/// Telegram and ntfy use the system proxy settings; `DingTalk`/`WeCom` keep a direct connection.
///
/// # Errors
/// Returns [`PlatformErrorCode::InvalidInput`] for a malformed target and
/// [`PlatformErrorCode::Unavailable`] when the request or provider response fails.
pub async fn send_webhook(
    kind: NotificationChannelKind,
    url: &str,
    secret: &str,
    target: &str,
    title: &str,
    text: &str,
    locale: Locale,
) -> Result<(), PlatformError> {
    // Web Push is encrypted and sent by the Service to subscribed phones, never as a webhook.
    if kind == NotificationChannelKind::WebPush
        || !kind.valid_webhook_url(url)
        || !kind.valid_webhook_secret(secret)
        || !kind.valid_target(target)
    {
        return Err(invalid(locale));
    }
    let outbound = outbound(kind, url, secret, target, title, text, timestamp_millis());
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT);
    if !kind.uses_system_proxy() {
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|_| unavailable(locale))?;
    let mut request = client
        .post(outbound.endpoint)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(outbound.body);
    if let Some(token) = outbound.bearer {
        request = request.bearer_auth(token);
    }
    let mut response = request.send().await.map_err(|_| unavailable(locale))?;
    if !response.status().is_success() {
        return Err(unavailable(locale));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable(locale))? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(unavailable(locale));
        }
        body.extend_from_slice(&chunk);
    }
    if provider_accepted(kind, &body) {
        Ok(())
    } else {
        Err(unavailable(locale))
    }
}

fn invalid(locale: Locale) -> PlatformError {
    PlatformError::new(
        PlatformErrorCode::InvalidInput,
        text::webhook_url_invalid(locale),
        false,
    )
}

fn unavailable(locale: Locale) -> PlatformError {
    PlatformError::new(
        PlatformErrorCode::Unavailable,
        text::webhook_send_failed(locale),
        true,
    )
}

#[derive(Serialize)]
struct TextMessage {
    msgtype: &'static str,
    text: TextBody,
}

#[derive(Serialize)]
struct TextBody {
    content: String,
}

fn joined(title: &str, text: &str) -> String {
    if title.is_empty() {
        text.to_owned()
    } else {
        format!("{title}\n{text}")
    }
}

fn truncated(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut kept: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    kept.push('…');
    kept
}

/// Escapes Slack control characters so reply text can never become a mention or link.
fn slack_escaped(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn outbound(
    kind: NotificationChannelKind,
    url: &str,
    secret: &str,
    target: &str,
    title: &str,
    text: &str,
    timestamp_ms: u128,
) -> Outbound {
    let content = joined(title, text);
    let (endpoint, body, bearer) = match kind {
        NotificationChannelKind::DingTalk | NotificationChannelKind::WeCom => (
            signed_url(kind, url, secret, timestamp_ms),
            serde_json::to_string(&TextMessage {
                msgtype: "text",
                text: TextBody { content },
            })
            .expect("text payload is always serializable"),
            None,
        ),
        // Mentions are disabled so AI reply text cannot ping @everyone or roles.
        NotificationChannelKind::Discord => (
            url.to_owned(),
            serde_json::json!({
                "content": truncated(&content, DISCORD_MAX_CHARS),
                "allowed_mentions": { "parse": [] },
            })
            .to_string(),
            None,
        ),
        NotificationChannelKind::Slack => (
            url.to_owned(),
            serde_json::json!({ "text": slack_escaped(&content) }).to_string(),
            None,
        ),
        NotificationChannelKind::Telegram => (
            format!("https://api.telegram.org/bot{secret}/sendMessage"),
            serde_json::json!({
                "chat_id": target,
                "text": truncated(&content, TELEGRAM_MAX_CHARS),
                "disable_web_page_preview": true,
            })
            .to_string(),
            None,
        ),
        NotificationChannelKind::Ntfy => (
            format!("{url}/"),
            serde_json::json!({ "topic": target, "title": title, "message": text }).to_string(),
            (!secret.is_empty()).then(|| secret.to_owned()),
        ),
        NotificationChannelKind::WebPush => (String::new(), String::new(), None),
    };
    Outbound {
        endpoint,
        body,
        bearer,
    }
}

fn provider_accepted(kind: NotificationChannelKind, body: &[u8]) -> bool {
    let value = || serde_json::from_slice::<serde_json::Value>(body).ok();
    match kind {
        NotificationChannelKind::DingTalk | NotificationChannelKind::WeCom => {
            value().and_then(|value| value.get("errcode").and_then(serde_json::Value::as_i64))
                == Some(0)
        }
        NotificationChannelKind::Telegram => {
            value().and_then(|value| value.get("ok").and_then(serde_json::Value::as_bool))
                == Some(true)
        }
        // Discord answers 204, Slack "ok", ntfy the stored message; the 2xx status suffices.
        NotificationChannelKind::Discord
        | NotificationChannelKind::Slack
        | NotificationChannelKind::Ntfy => true,
        NotificationChannelKind::WebPush => false,
    }
}

fn signed_url(
    kind: NotificationChannelKind,
    url: &str,
    secret: &str,
    timestamp_ms: u128,
) -> String {
    if kind != NotificationChannelKind::DingTalk || secret.is_empty() {
        return url.to_owned();
    }
    let sign = sign_dingtalk(secret, timestamp_ms);
    format!("{url}&timestamp={timestamp_ms}&sign={sign}")
}

fn sign_dingtalk(secret: &str, timestamp_ms: u128) -> String {
    let string_to_sign = format!("{timestamp_ms}\n{secret}");
    base64::engine::general_purpose::STANDARD
        .encode(hmac_sha256(secret.as_bytes(), string_to_sign.as_bytes()))
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut key_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        key_block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; BLOCK];
    let mut outer_pad = [0x5cu8; BLOCK];
    for (index, byte) in key_block.iter().enumerate() {
        inner_pad[index] ^= byte;
        outer_pad[index] ^= byte;
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn timestamp_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

#[cfg(test)]
mod tests;
