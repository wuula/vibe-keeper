//! The original Hook process owns the response channel; reconnecting never replays an answer.
use serde_json::{Value, json};
use vibe_platform::ProcessIdentity;
use vibe_service::ServiceClient;

pub(super) async fn connect(args: &[String]) -> Result<ServiceClient, super::CliError> {
    let Some(endpoint) = private_endpoint(args)? else {
        return super::connect().await;
    };
    #[cfg(target_os = "macos")]
    let path = endpoint.as_str();
    #[cfg(target_os = "macos")]
    let transport = vibe_platform::macos::MacOsLocalTransport::new(
        std::path::Path::new(path)
            .parent()
            .ok_or_else(|| super::CliError::Usage("invalid service endpoint".into()))?,
    )
    .map_err(|_| super::CliError::Usage("invalid private IPC directory".into()))?;
    #[cfg(target_os = "windows")]
    let transport = vibe_platform::windows::WindowsLocalTransport::for_current_user()
        .map_err(|_| super::CliError::Usage("private IPC unavailable".into()))?;
    Ok(ServiceClient::connect(&transport, &endpoint, vibe_protocol::ComponentKind::Cli).await?)
}

/// Decode only an explicit endpoint; malformed or conflicting flags never fall back.
pub(super) fn private_endpoint(
    args: &[String],
) -> Result<Option<vibe_platform::LocalEndpoint>, super::CliError> {
    let mut flags = args.iter().enumerate().filter(|(_, arg)| {
        matches!(
            arg.as_str(),
            "--service-endpoint" | "--service-endpoint-hex"
        )
    });
    let Some((index, flag)) = flags.next() else {
        return Ok(None);
    };
    if flags.next().is_some() {
        return Err(super::CliError::Usage(
            "conflicting private endpoints".into(),
        ));
    }
    let value = args
        .get(index + 1)
        .ok_or_else(|| super::CliError::Usage("missing private service endpoint".into()))?;
    let path = if flag == "--service-endpoint-hex" {
        if value.is_empty()
            || value.len() > 1024
            || !value.len().is_multiple_of(2)
            || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(super::CliError::Usage(
                "invalid encoded private endpoint".into(),
            ));
        }
        let bytes = (0..value.len())
            .step_by(2)
            .map(|offset| u8::from_str_radix(&value[offset..offset + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| super::CliError::Usage("invalid encoded private endpoint".into()))?;
        String::from_utf8(bytes)
            .map_err(|_| super::CliError::Usage("invalid encoded private endpoint".into()))?
    } else {
        value.clone()
    };
    if path.chars().any(char::is_control) {
        return Err(super::CliError::Usage("invalid service endpoint".into()));
    }
    vibe_platform::LocalEndpoint::parse(&path)
        .map(Some)
        .map_err(|_| super::CliError::Usage("invalid service endpoint".into()))
}

pub(super) fn payload(value: &Value) -> Option<Value> {
    let event = value["hook_event_name"].as_str()?;
    let tool = value["tool_name"].as_str()?;
    if matches!(event, "PostToolUse" | "PostToolUseFailure") {
        return Some(
            json!({"tool_name": tool, "tool_use_id": value["tool_use_id"], "tool_input": null}),
        );
    }
    if !matches!(event, "PreToolUse" | "PermissionRequest") {
        return None;
    }
    vibe_integrations::NativeInteraction::claude(
        uuid::Uuid::nil(),
        tool,
        &value["tool_input"],
        vibe_protocol::Locale::ZhCn,
    )
    .ok()?;
    let mut projected = json!({"tool_name":tool, "tool_use_id":value["tool_use_id"], "tool_input":value["tool_input"]});
    if event == "PermissionRequest"
        && value.get("permission_suggestions").is_some()
        && rule_policy_clear()
    {
        projected["permission_suggestions"] = value["permission_suggestions"].clone();
    }
    Some(projected)
}

fn rule_policy_clear() -> bool {
    super::claude_hook_home().is_ok_and(|home| vibe_platform::claude_rule_policy_clear(&home))
}

fn restrict_rule_response(value: &mut Value, policy_clear: bool) {
    if !policy_clear
        && let Some(decision) = value["response"]["hookSpecificOutput"]["decision"].as_object_mut()
    {
        decision.remove("updatedPermissions");
    }
}

pub(super) async fn wait(
    client: ServiceClient,
    args: &[String],
    envelope: Value,
    id: uuid::Uuid,
    hook: ProcessIdentity,
) {
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(590),
        wait_loop(client, args, envelope, id, hook),
    )
    .await;
}

async fn wait_loop(
    mut client: ServiceClient,
    args: &[String],
    envelope: Value,
    id: uuid::Uuid,
    hook: ProcessIdentity,
) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(590);
    while tokio::time::Instant::now() < deadline {
        let result: Result<Value, _> = client
            .call(
                "claude.hook.interaction.poll",
                json!({"request_id":id, "hook_process":hook}),
            )
            .await;
        match result {
            Ok(value) if value["state"] == "waiting" => {}
            Ok(mut value) if value["state"] == "answer" => {
                restrict_rule_response(&mut value, rule_policy_clear());
                if value["response"].is_object() {
                    println!("{}", value["response"]);
                }
                return;
            }
            Ok(_) => return,
            Err(_) => {
                // Re-register only the pending request. Never replay a submitted answer.
                loop {
                    if tokio::time::Instant::now() >= deadline {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    if let Ok(connection) = connect(args).await {
                        let restored: Result<Value, _> = connection
                            .call("claude.hook.interaction.restore", envelope.clone())
                            .await;
                        match restored {
                            Ok(value) if value["state"] == "waiting" => {
                                client = connection;
                                break;
                            }
                            _ => return,
                        }
                    }
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_endpoint_preserves_windows_pipes_and_utf8_without_shell_interpretation() {
        for path in [
            r"\\.\pipe\vibe-keeper-service-v1",
            "/tmp/测试 '$()`/service.sock",
        ] {
            let digits = b"0123456789abcdef";
            let hex = path
                .bytes()
                .flat_map(|byte| {
                    [
                        char::from(digits[usize::from(byte >> 4)]),
                        char::from(digits[usize::from(byte & 15)]),
                    ]
                })
                .collect::<String>();
            for (flag, value) in [
                ("--service-endpoint", path.to_owned()),
                ("--service-endpoint-hex", hex),
            ] {
                assert_eq!(
                    private_endpoint(&[flag.into(), value])
                        .unwrap()
                        .unwrap()
                        .as_str(),
                    path
                );
            }
        }
        assert!(private_endpoint(&[]).unwrap().is_none());
    }

    #[test]
    fn malformed_or_conflicting_endpoint_never_uses_the_default_service() {
        for value in ["", "0", "gg", "ff", "00", "测试"] {
            assert!(private_endpoint(&["--service-endpoint-hex".into(), value.into()]).is_err());
        }
        assert!(private_endpoint(&["--service-endpoint-hex".into(), "41".repeat(4097)]).is_err());
        for args in [
            vec!["--service-endpoint"],
            vec!["--service-endpoint-hex"],
            vec!["--service-endpoint", "a", "--service-endpoint-hex", "62"],
            vec![
                "--service-endpoint-hex",
                "61",
                "--service-endpoint-hex",
                "62",
            ],
        ] {
            assert!(
                private_endpoint(&args.into_iter().map(String::from).collect::<Vec<_>>()).is_err()
            );
        }
    }

    #[test]
    fn policy_change_before_native_delivery_removes_saved_rules() {
        let mut answer = json!({"response":{"hookSpecificOutput":{"decision":{
            "behavior":"allow", "updatedPermissions":[{"type":"addRules"}]
        }}}});
        let original = answer.clone();
        restrict_rule_response(&mut answer, true);
        assert_eq!(answer, original);
        restrict_rule_response(&mut answer, false);
        assert_eq!(
            answer["response"]["hookSpecificOutput"]["decision"],
            json!({"behavior":"allow"})
        );
        let mut denied =
            json!({"response":{"hookSpecificOutput":{"decision":{"behavior":"deny"}}}});
        let original = denied.clone();
        restrict_rule_response(&mut denied, false);
        assert_eq!(denied, original);
    }

    #[test]
    fn hook_payload_excludes_transcript_credentials_and_post_tool_output() {
        let event = json!({"hook_event_name":"PermissionRequest", "tool_name":"Bash",
            "tool_input":{"command":"echo probe"}, "tool_use_id":"call-1",
            "transcript_path":"private transcript", "prompt":"private prompt", "environment":{"TOKEN":"private key"}});
        let projected = payload(&event).unwrap();
        assert_eq!(projected.as_object().unwrap().len(), 3);
        assert!(!projected.to_string().contains("private"));
        let mut post = event.clone();
        post["hook_event_name"] = json!("PostToolUse");
        post["tool_response"] = json!("private output");
        assert_eq!(payload(&post).unwrap()["tool_input"], Value::Null);
        post["hook_event_name"] = json!("UserPromptSubmit");
        assert!(payload(&post).is_none());
        post["hook_event_name"] = json!("PermissionRequest");
        post["tool_name"] = json!("UnrecognizedTool");
        assert!(payload(&post).is_none());
    }
}
