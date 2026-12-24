//! Wire frames for the relay (ADR0385). All frames are JSON text messages.
//!
//! Outer frames travel between the Service and the user's Durable Object and carry only
//! connection numbers, opaque inner frames and public web assets. Inner frames travel between
//! the phone and the Service; after the plaintext `hello`/`welcome`, every inner frame is sealed.

use serde::{Deserialize, Serialize};

/// Durable Object → Service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum RelayInbound {
    /// A phone WebSocket was accepted and numbered.
    Open { c: u32 },
    /// One inner frame from phone `c`.
    Data { c: u32, d: String },
    /// Phone `c` disconnected.
    Close { c: u32 },
    /// The Worker needs public web asset `p` to answer request `r`; `g` says the phone accepts
    /// gzip (ADR0520, absent from older Workers).
    Asset {
        r: u32,
        p: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        g: bool,
    },
}

/// Service → Durable Object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum RelayOutbound {
    Data {
        c: u32,
        d: String,
    },
    Close {
        c: u32,
    },
    /// Asset answer: status, content type and base64 body (empty when not found). ADR0520:
    /// `e` names the body encoding (`gzip`, only when asked) and `i` marks a content-hashed file.
    Asset {
        r: u32,
        s: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ct: Option<String>,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        e: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        i: bool,
    },
}

/// Phone ↔ Service frames as forwarded inside [`RelayInbound::Data`]/[`RelayOutbound::Data`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum InnerFrame {
    /// Phone ephemeral key `e` and the pinned desktop key id `k` (both base64url, no padding).
    #[serde(rename = "hello")]
    Hello { v: u8, e: String, k: String },
    /// Desktop ephemeral key.
    #[serde(rename = "welcome")]
    Welcome { e: String },
    /// One sealed message (base64url ciphertext with tag).
    #[serde(rename = "m")]
    Sealed { d: String },
    /// Plaintext refusal before a session exists, e.g. `identity_mismatch`.
    #[serde(rename = "error")]
    Error { code: String },
}

/// Sealed payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum SecureMessage {
    /// First desktop message; proves the desktop holds the pinned identity.
    Ready,
    /// One `/v1/*` request. `tk` is the device token (never a Cookie in relay mode).
    Req {
        id: u32,
        m: String,
        p: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ct: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tk: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        b: Option<String>,
    },
    /// The matching response. `st` is a new device token (empty string = cleared); `h` carries
    /// the allow-listed response headers the web app reads (`x-vibe-device-scope`).
    Res {
        id: u32,
        s: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ct: Option<String>,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        st: Option<String>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        h: std::collections::BTreeMap<String, String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR0520: frames stay compatible with Workers and Services from before compression.
    #[test]
    fn asset_frames_without_compression_fields_keep_the_old_shape() {
        let old: RelayInbound = serde_json::from_str(r#"{"t":"asset","r":1,"p":"/remote"}"#)
            .expect("old Worker request");
        assert_eq!(
            old,
            RelayInbound::Asset {
                r: 1,
                p: "/remote".into(),
                g: false
            }
        );
        let plain = RelayOutbound::Asset {
            r: 1,
            s: 200,
            ct: Some("text/html".into()),
            b: "PGh0bWw+".into(),
            e: None,
            i: false,
        };
        assert_eq!(
            serde_json::to_string(&plain).expect("plain answer"),
            r#"{"t":"asset","r":1,"s":200,"ct":"text/html","b":"PGh0bWw+"}"#
        );
    }
}
