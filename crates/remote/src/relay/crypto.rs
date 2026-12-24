//! `vk-relay-1` end-to-end encryption (ADR0385).
//!
//! The phone pins the desktop's static P-256 public key `S_d` from the copied access address.
//! Each phone WebSocket runs one handshake: the phone sends an ephemeral key `e_p`, the desktop
//! answers with an ephemeral key `e_d`, and both derive two AES-256-GCM keys from
//! `ECDH(e_p, e_d) ‖ ECDH(e_p, S_d)` with HKDF-SHA256. Only the holder of the `S_d` private key can
//! complete the handshake, so the relay in between only ever forwards ciphertext. Every primitive
//! matches browser `WebCrypto` (`ECDH` P-256 `deriveBits`, `HKDF`, `AES-GCM` with a 128-bit tag).

use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use p256::{PublicKey, SecretKey, elliptic_curve::sec1::ToEncodedPoint};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub const PROTOCOL: &str = "vk-relay-1";
const INFO: &[u8] = b"vk-relay-1 keys";
const AAD_PHONE_TO_DESKTOP: &[u8] = b"vk-relay-1 p2d";
const AAD_DESKTOP_TO_PHONE: &[u8] = b"vk-relay-1 d2p";
/// Uncompressed SEC1 P-256 point length.
pub const PUBLIC_KEY_LEN: usize = 65;
/// Truncated SHA-256 of `S_d` that lets the desktop reject a phone pinned to an older identity.
pub const KEY_ID_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RelayCryptoError {
    #[error("relay key material is invalid")]
    InvalidKey,
    #[error("relay frame failed authentication")]
    Decrypt,
    #[error("relay frame counter exhausted")]
    CounterExhausted,
    #[error("system randomness unavailable")]
    Random,
}

/// The desktop's long-lived relay identity `S_d`. The private scalar never leaves the Service.
#[derive(Clone)]
pub struct RelayIdentity {
    secret: SecretKey,
}

impl std::fmt::Debug for RelayIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RelayIdentity")
            .field("key_id", &self.key_id())
            .finish_non_exhaustive()
    }
}

impl RelayIdentity {
    /// Generates a fresh identity from system randomness.
    ///
    /// # Errors
    /// Returns [`RelayCryptoError::Random`] when system randomness is unavailable.
    pub fn generate() -> Result<Self, RelayCryptoError> {
        Ok(Self {
            secret: random_secret()?,
        })
    }

    /// Restores an identity from its 32-byte private scalar (as stored by the Service).
    ///
    /// # Errors
    /// Rejects a scalar that is zero or not below the curve order.
    pub fn from_secret_bytes(bytes: &[u8]) -> Result<Self, RelayCryptoError> {
        SecretKey::from_slice(bytes)
            .map(|secret| Self { secret })
            .map_err(|_| RelayCryptoError::InvalidKey)
    }

    /// The 32-byte private scalar for the platform credential store.
    #[must_use]
    pub fn secret_bytes(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.secret.to_bytes().to_vec())
    }

    #[must_use]
    pub fn public_bytes(&self) -> [u8; PUBLIC_KEY_LEN] {
        encode_public(&self.secret.public_key())
    }

    #[must_use]
    pub fn key_id(&self) -> [u8; KEY_ID_LEN] {
        key_id(&self.public_bytes())
    }
}

#[must_use]
pub fn key_id(public: &[u8; PUBLIC_KEY_LEN]) -> [u8; KEY_ID_LEN] {
    let digest = Sha256::digest(public);
    let mut id = [0u8; KEY_ID_LEN];
    id.copy_from_slice(&digest[..KEY_ID_LEN]);
    id
}

fn random_secret() -> Result<SecretKey, RelayCryptoError> {
    // A random 32-byte value is a valid scalar with overwhelming probability; retry otherwise.
    for _ in 0..8 {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(bytes.as_mut()).map_err(|_| RelayCryptoError::Random)?;
        if let Ok(secret) = SecretKey::from_slice(bytes.as_ref()) {
            return Ok(secret);
        }
    }
    Err(RelayCryptoError::Random)
}

fn encode_public(public: &PublicKey) -> [u8; PUBLIC_KEY_LEN] {
    let point = public.to_encoded_point(false);
    let mut bytes = [0u8; PUBLIC_KEY_LEN];
    bytes.copy_from_slice(point.as_bytes());
    bytes
}

fn decode_public(bytes: &[u8]) -> Result<PublicKey, RelayCryptoError> {
    if bytes.len() != PUBLIC_KEY_LEN || bytes[0] != 0x04 {
        return Err(RelayCryptoError::InvalidKey);
    }
    PublicKey::from_sec1_bytes(bytes).map_err(|_| RelayCryptoError::InvalidKey)
}

fn shared(secret: &SecretKey, public: &PublicKey) -> Zeroizing<[u8; 32]> {
    let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), public.as_affine());
    let mut bytes = Zeroizing::new([0u8; 32]);
    bytes.copy_from_slice(shared.raw_secret_bytes());
    bytes
}

/// Derives `(phone→desktop, desktop→phone)` keys from both shared secrets and the transcript.
fn derive(
    ephemeral_ephemeral: &[u8; 32],
    ephemeral_static: &[u8; 32],
    phone_ephemeral: &[u8; PUBLIC_KEY_LEN],
    desktop_ephemeral: &[u8; PUBLIC_KEY_LEN],
    desktop_static: &[u8; PUBLIC_KEY_LEN],
) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
    let mut salt = Sha256::new();
    salt.update(PROTOCOL.as_bytes());
    salt.update(phone_ephemeral);
    salt.update(desktop_ephemeral);
    salt.update(desktop_static);
    let salt = salt.finalize();
    let mut ikm = Zeroizing::new([0u8; 64]);
    ikm[..32].copy_from_slice(ephemeral_ephemeral);
    ikm[32..].copy_from_slice(ephemeral_static);
    let mut okm = Zeroizing::new([0u8; 64]);
    Hkdf::<Sha256>::new(Some(&salt), ikm.as_ref())
        .expand(INFO, okm.as_mut())
        .expect("64 bytes is a valid HKDF-SHA256 output length");
    let mut phone_to_desktop = Zeroizing::new([0u8; 32]);
    let mut desktop_to_phone = Zeroizing::new([0u8; 32]);
    phone_to_desktop.copy_from_slice(&okm[..32]);
    desktop_to_phone.copy_from_slice(&okm[32..]);
    (phone_to_desktop, desktop_to_phone)
}

/// Desktop side: answers a phone `hello` and returns `(e_d public key, session cipher)`.
///
/// # Errors
/// Rejects an invalid phone key or unavailable randomness.
pub fn accept(
    identity: &RelayIdentity,
    phone_ephemeral: &[u8],
) -> Result<([u8; PUBLIC_KEY_LEN], SessionCipher), RelayCryptoError> {
    accept_with(identity, phone_ephemeral, &random_secret()?)
}

fn accept_with(
    identity: &RelayIdentity,
    phone_ephemeral: &[u8],
    desktop_ephemeral: &SecretKey,
) -> Result<([u8; PUBLIC_KEY_LEN], SessionCipher), RelayCryptoError> {
    let phone = decode_public(phone_ephemeral)?;
    let phone_bytes = encode_public(&phone);
    let desktop_bytes = encode_public(&desktop_ephemeral.public_key());
    let (phone_to_desktop, desktop_to_phone) = derive(
        &shared(desktop_ephemeral, &phone),
        &shared(&identity.secret, &phone),
        &phone_bytes,
        &desktop_bytes,
        &identity.public_bytes(),
    );
    Ok((
        desktop_bytes,
        SessionCipher::new(
            &desktop_to_phone,
            AAD_DESKTOP_TO_PHONE,
            &phone_to_desktop,
            AAD_PHONE_TO_DESKTOP,
        ),
    ))
}

/// Phone side of the handshake (used by tests and non-browser clients).
pub struct PhoneHandshake {
    ephemeral: SecretKey,
    desktop_static: PublicKey,
}

impl PhoneHandshake {
    /// Starts a handshake against a pinned desktop public key.
    ///
    /// # Errors
    /// Rejects an invalid pinned key or unavailable randomness.
    pub fn start(desktop_static: &[u8]) -> Result<Self, RelayCryptoError> {
        Self::start_with(desktop_static, random_secret()?)
    }

    fn start_with(desktop_static: &[u8], ephemeral: SecretKey) -> Result<Self, RelayCryptoError> {
        Ok(Self {
            ephemeral,
            desktop_static: decode_public(desktop_static)?,
        })
    }

    #[must_use]
    pub fn public_bytes(&self) -> [u8; PUBLIC_KEY_LEN] {
        encode_public(&self.ephemeral.public_key())
    }

    #[must_use]
    pub fn pinned_key_id(&self) -> [u8; KEY_ID_LEN] {
        key_id(&encode_public(&self.desktop_static))
    }

    /// Completes the handshake with the desktop `welcome` key.
    ///
    /// # Errors
    /// Rejects an invalid desktop ephemeral key.
    pub fn finish(self, desktop_ephemeral: &[u8]) -> Result<SessionCipher, RelayCryptoError> {
        let desktop = decode_public(desktop_ephemeral)?;
        let (phone_to_desktop, desktop_to_phone) = derive(
            &shared(&self.ephemeral, &desktop),
            &shared(&self.ephemeral, &self.desktop_static),
            &self.public_bytes(),
            &encode_public(&desktop),
            &encode_public(&self.desktop_static),
        );
        Ok(SessionCipher::new(
            &phone_to_desktop,
            AAD_PHONE_TO_DESKTOP,
            &desktop_to_phone,
            AAD_DESKTOP_TO_PHONE,
        ))
    }
}

/// One direction-separated AES-256-GCM session with implicit, strictly increasing counters.
/// WebSocket delivery is ordered, so any drop, replay or reorder fails authentication.
pub struct SessionCipher {
    send: Aes256Gcm,
    send_aad: &'static [u8],
    send_counter: u64,
    receive: Aes256Gcm,
    receive_aad: &'static [u8],
    receive_counter: u64,
}

impl SessionCipher {
    fn new(
        send_key: &[u8; 32],
        send_aad: &'static [u8],
        receive_key: &[u8; 32],
        receive_aad: &'static [u8],
    ) -> Self {
        Self {
            send: Aes256Gcm::new(send_key.into()),
            send_aad,
            send_counter: 0,
            receive: Aes256Gcm::new(receive_key.into()),
            receive_aad,
            receive_counter: 0,
        }
    }

    fn nonce(counter: u64) -> [u8; 12] {
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&counter.to_be_bytes());
        nonce
    }

    /// Seals the next outgoing frame.
    ///
    /// # Errors
    /// Fails only when the frame counter is exhausted.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, RelayCryptoError> {
        let nonce = Self::nonce(self.send_counter);
        self.send_counter = self
            .send_counter
            .checked_add(1)
            .ok_or(RelayCryptoError::CounterExhausted)?;
        self.send
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: plaintext,
                    aad: self.send_aad,
                },
            )
            .map_err(|_| RelayCryptoError::Decrypt)
    }

    /// Opens the next incoming frame; the counter only advances on success.
    ///
    /// # Errors
    /// Returns [`RelayCryptoError::Decrypt`] for any tampered, replayed or reordered frame.
    pub fn open(&mut self, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>, RelayCryptoError> {
        let nonce = Self::nonce(self.receive_counter);
        let plaintext = self
            .receive
            .decrypt(
                (&nonce).into(),
                Payload {
                    msg: ciphertext,
                    aad: self.receive_aad,
                },
            )
            .map_err(|_| RelayCryptoError::Decrypt)?;
        self.receive_counter = self
            .receive_counter
            .checked_add(1)
            .ok_or(RelayCryptoError::CounterExhausted)?;
        Ok(Zeroizing::new(plaintext))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(byte: u8) -> SecretKey {
        let mut bytes = [0u8; 32];
        bytes[31] = byte;
        SecretKey::from_slice(&bytes).expect("small scalar")
    }

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut output, byte| {
            let _ = write!(output, "{byte:02x}");
            output
        })
    }

    #[test]
    fn handshake_derives_matching_direction_separated_keys() {
        let identity = RelayIdentity::generate().expect("identity");
        let phone = PhoneHandshake::start(&identity.public_bytes()).expect("phone");
        assert_eq!(phone.pinned_key_id(), identity.key_id());
        let (welcome, mut desktop) = accept(&identity, &phone.public_bytes()).expect("accept");
        let mut phone = phone.finish(&welcome).expect("finish");
        let ready = desktop.seal(br#"{"t":"ready"}"#).expect("seal");
        assert_eq!(
            phone.open(&ready).expect("open").as_slice(),
            br#"{"t":"ready"}"#
        );
        let request = phone.seal(b"request").expect("seal");
        assert_eq!(desktop.open(&request).expect("open").as_slice(), b"request");
        // A phone frame never decrypts as a desktop frame (direction separation).
        let mut reflected = phone.seal(b"x").expect("seal");
        assert_eq!(phone.open(&reflected), Err(RelayCryptoError::Decrypt));
        reflected[0] ^= 1;
        assert_eq!(desktop.open(&reflected), Err(RelayCryptoError::Decrypt));
    }

    #[test]
    fn replay_reorder_tamper_and_wrong_identity_fail() {
        let identity = RelayIdentity::generate().expect("identity");
        let phone = PhoneHandshake::start(&identity.public_bytes()).expect("phone");
        let (welcome, mut desktop) = accept(&identity, &phone.public_bytes()).expect("accept");
        let mut phone = phone.finish(&welcome).expect("finish");
        let first = phone.seal(b"one").expect("seal");
        let second = phone.seal(b"two").expect("seal");
        assert_eq!(desktop.open(&second), Err(RelayCryptoError::Decrypt));
        assert_eq!(desktop.open(&first).expect("first").as_slice(), b"one");
        assert_eq!(desktop.open(&first), Err(RelayCryptoError::Decrypt));
        let mut tampered = second.clone();
        tampered[0] ^= 0x80;
        assert_eq!(desktop.open(&tampered), Err(RelayCryptoError::Decrypt));
        assert_eq!(desktop.open(&second).expect("second").as_slice(), b"two");

        // A relay that substitutes its own identity cannot produce frames the phone accepts.
        let impostor = RelayIdentity::generate().expect("impostor");
        let phone = PhoneHandshake::start(&identity.public_bytes()).expect("phone");
        let (welcome, mut fake) = accept(&impostor, &phone.public_bytes()).expect("accept");
        let mut phone = phone.finish(&welcome).expect("finish");
        let ready = fake.seal(b"ready").expect("seal");
        assert_eq!(phone.open(&ready), Err(RelayCryptoError::Decrypt));
        assert!(accept(&identity, &[4u8; PUBLIC_KEY_LEN]).is_err());
        assert!(accept(&identity, &identity.public_bytes()[..33]).is_err());
    }

    #[test]
    fn identity_round_trips_through_its_private_scalar() {
        let identity = RelayIdentity::generate().expect("identity");
        let restored = RelayIdentity::from_secret_bytes(&identity.secret_bytes()).expect("restore");
        assert_eq!(restored.public_bytes(), identity.public_bytes());
        assert!(RelayIdentity::from_secret_bytes(&[0u8; 32]).is_err());
    }

    /// Fixed vector shared with the browser implementation (M10-T113): scalars 1, 2 and 3 for
    /// `S_d`, `e_p` and `e_d`. The phone's first frame seals `hello` and the desktop's first
    /// frame seals `{"t":"ready"}`.
    #[test]
    fn fixed_vector_matches_the_browser_contract() {
        let identity = RelayIdentity { secret: scalar(1) };
        let phone = PhoneHandshake::start_with(&identity.public_bytes(), scalar(2)).expect("phone");
        let (welcome, mut desktop) =
            accept_with(&identity, &phone.public_bytes(), &scalar(3)).expect("accept");
        let mut phone = phone.finish(&welcome).expect("finish");
        let ready = desktop.seal(br#"{"t":"ready"}"#).expect("seal");
        let hello = phone.seal(b"hello").expect("seal");
        assert_eq!(hex(&identity.key_id()), KEY_ID_VECTOR);
        assert_eq!(hex(&ready), READY_VECTOR);
        assert_eq!(hex(&hello), HELLO_VECTOR);
    }

    // Cross-checked against Node.js WebCrypto (ECDH/HKDF/AES-GCM) when the protocol was fixed.
    const KEY_ID_VECTOR: &str = "698bea63dc44a344663ff1429aea1084";
    const READY_VECTOR: &str = "ced3604d2783e9b3add05bc935391819d07dba45f302fb13f6f1d785ef";
    const HELLO_VECTOR: &str = "9307b85a1f86ca9944b8e1dbf054db702d357153b4";
}
