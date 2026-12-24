//! Web Push for installed phone pages on HTTPS entries (ADR0385, M10-T114).
//!
//! Messages are encrypted for the browser with RFC 8291 (`aes128gcm`) and authorized with a
//! VAPID (RFC 8292) ES256 token, then posted by the Service straight to the browser vendor's push
//! service. No relay or developer server is involved. Only well-known push service hosts are
//! accepted as endpoints so a phone cannot make the Service post to arbitrary URLs.

use aes_gcm::{
    Aes128Gcm, KeyInit,
    aead::{Aead, Payload},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hkdf::Hkdf;
use p256::{
    PublicKey, SecretKey,
    ecdsa::{Signature, SigningKey, signature::Signer},
    elliptic_curve::sec1::ToEncodedPoint,
};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

/// One record is enough for notification payloads; RFC 8291's example uses the same size.
const RECORD_SIZE: u32 = 4096;
/// Payload bound below the 4 KiB most push services accept after encryption overhead.
pub const MAX_PUSH_PAYLOAD: usize = 3000;
const MAX_ENDPOINT_LEN: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PushError {
    #[error("push key material is invalid")]
    InvalidKey,
    #[error("push payload is too large")]
    TooLarge,
    #[error("system randomness unavailable")]
    Random,
}

/// A browser subscription as produced by `PushSubscription.toJSON()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PushSubscription {
    pub endpoint: String,
    pub keys: PushSubscriptionKeys,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PushSubscriptionKeys {
    /// Browser P-256 public key, base64url.
    pub p256dh: String,
    /// 16-byte authentication secret, base64url.
    pub auth: String,
}

/// Push services operated by browser vendors. Endpoints elsewhere are refused.
fn known_push_host(host: &str) -> bool {
    matches!(
        host,
        "fcm.googleapis.com" | "updates.push.services.mozilla.com" | "web.push.apple.com"
    ) || host.ends_with(".push.apple.com")
        || host.ends_with(".notify.windows.com")
        || host.ends_with(".push.services.mozilla.com")
}

impl PushSubscription {
    /// Accepts an HTTPS endpoint on a known push service and well-formed browser keys.
    #[must_use]
    pub fn valid(&self) -> bool {
        let Some(rest) = self.endpoint.strip_prefix("https://") else {
            return false;
        };
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        self.endpoint.len() <= MAX_ENDPOINT_LEN
            && !host.contains(['@', ':'])
            && known_push_host(host)
            && self.endpoint.bytes().all(|byte| byte.is_ascii_graphic())
            && URL_SAFE_NO_PAD
                .decode(&self.keys.p256dh)
                .ok()
                .and_then(|key| {
                    PublicKey::from_sec1_bytes(&key)
                        .ok()
                        .filter(|_| key.len() == 65)
                })
                .is_some()
            && URL_SAFE_NO_PAD
                .decode(&self.keys.auth)
                .is_ok_and(|auth| auth.len() == 16)
    }

    /// `scheme://host` of the endpoint, the VAPID audience.
    #[must_use]
    pub fn audience(&self) -> Option<String> {
        let rest = self.endpoint.strip_prefix("https://")?;
        let host = rest.split(['/', '?', '#']).next()?;
        Some(format!("https://{host}"))
    }
}

/// The Service's VAPID signing key (stored in the platform credential store).
#[derive(Clone)]
pub struct VapidKey {
    signing: SigningKey,
}

impl std::fmt::Debug for VapidKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("VapidKey([REDACTED])")
    }
}

fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, PushError> {
    let mut bytes = Zeroizing::new([0u8; N]);
    getrandom::fill(bytes.as_mut()).map_err(|_| PushError::Random)?;
    Ok(bytes)
}

fn random_secret() -> Result<SecretKey, PushError> {
    for _ in 0..8 {
        if let Ok(secret) = SecretKey::from_slice(random::<32>()?.as_ref()) {
            return Ok(secret);
        }
    }
    Err(PushError::Random)
}

impl VapidKey {
    /// # Errors
    /// Fails only when system randomness is unavailable.
    pub fn generate() -> Result<Self, PushError> {
        Ok(Self {
            signing: SigningKey::from(random_secret()?),
        })
    }

    /// # Errors
    /// Rejects an invalid private scalar.
    pub fn from_secret_bytes(bytes: &[u8]) -> Result<Self, PushError> {
        SigningKey::from_slice(bytes)
            .map(|signing| Self { signing })
            .map_err(|_| PushError::InvalidKey)
    }

    #[must_use]
    pub fn secret_bytes(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.signing.to_bytes().to_vec())
    }

    /// Uncompressed public key, base64url: the browser's `applicationServerKey`.
    #[must_use]
    pub fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(
            self.signing
                .verifying_key()
                .to_encoded_point(false)
                .as_bytes(),
        )
    }

    /// `Authorization` header value for one push request (RFC 8292).
    #[must_use]
    pub fn authorization(&self, audience: &str, expires_at_secs: u64, subject: &str) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = URL_SAFE_NO_PAD.encode(
            serde_json::json!({ "aud": audience, "exp": expires_at_secs, "sub": subject })
                .to_string(),
        );
        let signing_input = format!("{header}.{claims}");
        let signature: Signature = self.signing.sign(signing_input.as_bytes());
        format!(
            "vapid t={signing_input}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            self.public_key()
        )
    }
}

/// Encrypts one payload for a subscription (RFC 8291, single `aes128gcm` record).
///
/// # Errors
/// Rejects invalid browser keys, an oversized payload or unavailable randomness.
pub fn encrypt(subscription: &PushSubscription, plaintext: &[u8]) -> Result<Vec<u8>, PushError> {
    let user_agent = URL_SAFE_NO_PAD
        .decode(&subscription.keys.p256dh)
        .map_err(|_| PushError::InvalidKey)?;
    let auth = URL_SAFE_NO_PAD
        .decode(&subscription.keys.auth)
        .map_err(|_| PushError::InvalidKey)?;
    let salt = random::<16>()?;
    encrypt_with(&user_agent, &auth, plaintext, &random_secret()?, &salt)
}

fn encrypt_with(
    user_agent_public: &[u8],
    auth_secret: &[u8],
    plaintext: &[u8],
    server_secret: &SecretKey,
    salt: &[u8; 16],
) -> Result<Vec<u8>, PushError> {
    if plaintext.len() > MAX_PUSH_PAYLOAD {
        return Err(PushError::TooLarge);
    }
    let user_agent =
        PublicKey::from_sec1_bytes(user_agent_public).map_err(|_| PushError::InvalidKey)?;
    if user_agent_public.len() != 65 || auth_secret.len() != 16 {
        return Err(PushError::InvalidKey);
    }
    let server_public = server_secret.public_key().to_encoded_point(false);
    let shared =
        p256::ecdh::diffie_hellman(server_secret.to_nonzero_scalar(), user_agent.as_affine());
    let mut key_info = Vec::with_capacity(144);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(user_agent_public);
    key_info.extend_from_slice(server_public.as_bytes());
    let mut ikm = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(auth_secret), shared.raw_secret_bytes())
        .expand(&key_info, ikm.as_mut())
        .map_err(|_| PushError::InvalidKey)?;
    let content = Hkdf::<Sha256>::new(Some(salt), ikm.as_ref());
    let mut key = Zeroizing::new([0u8; 16]);
    let mut nonce = [0u8; 12];
    content
        .expand(b"Content-Encoding: aes128gcm\0", key.as_mut())
        .map_err(|_| PushError::InvalidKey)?;
    content
        .expand(b"Content-Encoding: nonce\0", &mut nonce)
        .map_err(|_| PushError::InvalidKey)?;
    let mut record = Zeroizing::new(Vec::with_capacity(plaintext.len() + 1));
    record.extend_from_slice(plaintext);
    // Padding delimiter for the last (only) record.
    record.push(2);
    let ciphertext = Aes128Gcm::new(key.as_ref().into())
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: &record,
                aad: b"",
            },
        )
        .map_err(|_| PushError::InvalidKey)?;
    let mut body = Vec::with_capacity(86 + ciphertext.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(65);
    body.extend_from_slice(server_public.as_bytes());
    body.extend_from_slice(&ciphertext);
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{VerifyingKey, signature::Verifier};

    fn b64(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).expect("base64url")
    }

    /// RFC 8291 Appendix A.
    #[test]
    fn encryption_matches_rfc_8291_appendix_a() {
        let server =
            SecretKey::from_slice(&b64("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let salt: [u8; 16] = b64("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = encrypt_with(
            &b64("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4"),
            &b64("BTBZMqHH6r4Tts7J_aSIgg"),
            &b64("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24"),
            &server,
            &salt,
        )
        .unwrap();
        let header = b64(
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
        );
        let ciphertext =
            b64("8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEsbI_0LpXMuGvnzQ");
        assert_eq!(&body[..86], header.as_slice());
        assert_eq!(&body[86..], ciphertext.as_slice());
    }

    #[test]
    fn vapid_tokens_verify_with_the_published_key() {
        let key = VapidKey::generate().unwrap();
        let header = key.authorization(
            "https://fcm.googleapis.com",
            1_900_000_000,
            "https://vibekeeper.app",
        );
        let (token, public) = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(public, key.public_key());
        let (signing_input, signature) = token.rsplit_once('.').unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&b64(signing_input.split_once('.').unwrap().1)).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["exp"], 1_900_000_000_u64);
        let verifying = VerifyingKey::from_sec1_bytes(&b64(public)).unwrap();
        let signature = Signature::from_slice(&b64(signature)).unwrap();
        assert!(
            verifying
                .verify(signing_input.as_bytes(), &signature)
                .is_ok()
        );
        let restored = VapidKey::from_secret_bytes(&key.secret_bytes()).unwrap();
        assert_eq!(restored.public_key(), key.public_key());
    }

    #[test]
    fn only_vendor_push_endpoints_with_valid_keys_are_accepted() {
        let keys = PushSubscriptionKeys {
            p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
            auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
        };
        let subscription = |endpoint: &str| PushSubscription {
            endpoint: endpoint.into(),
            keys: keys.clone(),
        };
        for valid in [
            "https://fcm.googleapis.com/fcm/send/abc",
            "https://web.push.apple.com/QOabc",
            "https://updates.push.services.mozilla.com/wpush/v2/abc",
            "https://wns2-bn3p.notify.windows.com/w/?token=abc",
        ] {
            assert!(subscription(valid).valid(), "{valid}");
        }
        for invalid in [
            "http://fcm.googleapis.com/fcm/send/abc",
            "https://evil.example.com/push",
            "https://fcm.googleapis.com.evil.com/x",
            "https://user@fcm.googleapis.com/x",
            "https://fcm.googleapis.com:8443/x",
            "https://127.0.0.1/x",
        ] {
            assert!(!subscription(invalid).valid(), "{invalid}");
        }
        let mut bad = subscription("https://fcm.googleapis.com/x");
        bad.keys.auth = "short".into();
        assert!(!bad.valid());
        assert_eq!(
            subscription("https://web.push.apple.com/QOabc")
                .audience()
                .as_deref(),
            Some("https://web.push.apple.com")
        );
        assert!(
            encrypt(
                &subscription("https://fcm.googleapis.com/x"),
                &[0u8; MAX_PUSH_PAYLOAD + 1]
            )
            .is_err()
        );
        assert!(
            encrypt(&subscription("https://fcm.googleapis.com/x"), b"{}")
                .unwrap()
                .len()
                > 86
        );
    }
}
