use super::*;

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut output, byte| {
        let _ = write!(output, "{byte:02x}");
        output
    })
}

#[test]
fn hmac_sha256_matches_rfc4231_vectors() {
    let long_key = [0xaa_u8; 131];
    let cases: Vec<(Vec<u8>, Vec<u8>, &str)> = vec![
        (
            vec![0x0b; 20],
            b"Hi There".to_vec(),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
        ),
        (
            b"Jefe".to_vec(),
            b"what do ya want for nothing?".to_vec(),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
        ),
        (
            vec![0xaa; 20],
            vec![0xdd; 50],
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
        ),
        (
            (1u8..=25).collect(),
            vec![0xcd; 50],
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
        ),
        (
            long_key.to_vec(),
            b"Test Using Larger Than Block-Size Key - Hash Key First".to_vec(),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
        ),
        (
            long_key.to_vec(),
            b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.".to_vec(),
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
        ),
    ];
    for (key, data, expected) in cases {
        assert_eq!(hex(&hmac_sha256(&key, &data)), expected, "key {key:?}");
    }
}

#[test]
fn dingtalk_signature_matches_documented_construction() {
    let secret = "SECtest";
    let timestamp = 1_700_000_000_000u128;
    let expected = base64::engine::general_purpose::STANDARD.encode(hmac_sha256(
        secret.as_bytes(),
        format!("{timestamp}\n{secret}").as_bytes(),
    ));
    assert_eq!(sign_dingtalk(secret, timestamp), expected);
    let signed = signed_url(
        NotificationChannelKind::DingTalk,
        "https://oapi.dingtalk.com/robot/send?access_token=abc",
        secret,
        timestamp,
    );
    assert_eq!(
        signed,
        format!(
            "https://oapi.dingtalk.com/robot/send?access_token=abc&timestamp={timestamp}&sign={expected}"
        )
    );
    let unsigned = "https://oapi.dingtalk.com/robot/send?access_token=abc";
    assert_eq!(
        signed_url(NotificationChannelKind::DingTalk, unsigned, "", timestamp),
        unsigned
    );
    assert_eq!(
        signed_url(NotificationChannelKind::WeCom, unsigned, secret, timestamp),
        unsigned
    );
}

fn payload(title: &str, text: &str) -> String {
    outbound(
        NotificationChannelKind::WeCom,
        "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc",
        "",
        "",
        title,
        text,
        0,
    )
    .body
}

#[test]
fn payload_uses_plain_text_and_provider_errcode_gates_success() {
    let rendered = payload("会话 · 回复完成", "/项目\n最新回复");
    let value: serde_json::Value = serde_json::from_str(&rendered).expect("json");
    assert_eq!(value["msgtype"], "text");
    assert_eq!(value["text"]["content"], "会话 · 回复完成\n/项目\n最新回复");
    assert_eq!(
        payload("", "only body"),
        "{\"msgtype\":\"text\",\"text\":{\"content\":\"only body\"}}"
    );
    let dingtalk = NotificationChannelKind::DingTalk;
    assert!(provider_accepted(
        dingtalk,
        br#"{"errcode":0,"errmsg":"ok"}"#
    ));
    assert!(!provider_accepted(
        dingtalk,
        br#"{"errcode":310000,"errmsg":"keywords not in content"}"#
    ));
    assert!(!provider_accepted(dingtalk, b"not json"));
}

/// ADR0385: each new provider gets its documented request shape, with mentions disabled.
#[test]
fn new_providers_build_official_requests_without_mentions() {
    let discord = outbound(
        NotificationChannelKind::Discord,
        "https://discord.com/api/webhooks/1/abc",
        "",
        "",
        "Title",
        &"x".repeat(3000),
        0,
    );
    assert_eq!(discord.endpoint, "https://discord.com/api/webhooks/1/abc");
    let value: serde_json::Value = serde_json::from_str(&discord.body).expect("json");
    assert_eq!(value["allowed_mentions"]["parse"], serde_json::json!([]));
    assert_eq!(value["content"].as_str().unwrap().chars().count(), 2000);
    assert!(discord.bearer.is_none());

    let slack = outbound(
        NotificationChannelKind::Slack,
        "https://hooks.slack.com/services/T/B/X",
        "",
        "",
        "Done",
        "<!channel> a & b",
        0,
    );
    let value: serde_json::Value = serde_json::from_str(&slack.body).expect("json");
    assert_eq!(value["text"], "Done\n&lt;!channel&gt; a &amp; b");

    let token = format!("123456789:{}", "A".repeat(35));
    let telegram = outbound(
        NotificationChannelKind::Telegram,
        "",
        &token,
        "-100123",
        "T",
        "body",
        0,
    );
    assert_eq!(
        telegram.endpoint,
        format!("https://api.telegram.org/bot{token}/sendMessage")
    );
    let value: serde_json::Value = serde_json::from_str(&telegram.body).expect("json");
    assert_eq!(value["chat_id"], "-100123");
    assert_eq!(value["text"], "T\nbody");
    assert!(provider_accepted(
        NotificationChannelKind::Telegram,
        br#"{"ok":true,"result":{}}"#
    ));
    assert!(!provider_accepted(
        NotificationChannelKind::Telegram,
        br#"{"ok":false}"#
    ));

    let ntfy = outbound(
        NotificationChannelKind::Ntfy,
        "https://ntfy.sh",
        "tk_secret",
        "vibe",
        "T",
        "body",
        0,
    );
    assert_eq!(ntfy.endpoint, "https://ntfy.sh/");
    assert_eq!(ntfy.bearer.as_deref(), Some("tk_secret"));
    let value: serde_json::Value = serde_json::from_str(&ntfy.body).expect("json");
    assert_eq!(value["topic"], "vibe");
    assert_eq!(value["title"], "T");
    assert_eq!(value["message"], "body");
    let anonymous = outbound(
        NotificationChannelKind::Ntfy,
        "https://ntfy.sh",
        "",
        "vibe",
        "T",
        "b",
        0,
    );
    assert!(anonymous.bearer.is_none());
}

#[tokio::test]
async fn invalid_targets_never_reach_the_network() {
    for url in [
        "",
        "http://oapi.dingtalk.com/robot/send?access_token=abc",
        "https://evil.example.com/robot/send?access_token=abc",
        "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc",
    ] {
        let error = send_webhook(
            NotificationChannelKind::DingTalk,
            url,
            "",
            "",
            "t",
            "b",
            Locale::ZhCn,
        )
        .await
        .expect_err("invalid target");
        assert_eq!(error.code, PlatformErrorCode::InvalidInput);
    }
    let error = send_webhook(
        NotificationChannelKind::DingTalk,
        "https://oapi.dingtalk.com/robot/send?access_token=abc",
        "bad\nsecret",
        "",
        "t",
        "b",
        Locale::ZhCn,
    )
    .await
    .expect_err("invalid secret");
    assert_eq!(error.code, PlatformErrorCode::InvalidInput);
    // A Telegram channel without a chat id never reaches the network.
    let error = send_webhook(
        NotificationChannelKind::Telegram,
        "",
        &format!("123456789:{}", "A".repeat(35)),
        "",
        "t",
        "b",
        Locale::ZhCn,
    )
    .await
    .expect_err("missing chat id");
    assert_eq!(error.code, PlatformErrorCode::InvalidInput);
}
