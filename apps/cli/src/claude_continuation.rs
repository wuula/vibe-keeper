//! Only the original authenticated `StopFailure` Hook may emit its exact feedback (ADR0144).
//! A normal Stop no longer waits for an idle heartbeat (ADR0506) and exits right away.
use serde_json::{Value, json};
use std::{io::Write, time::Duration};
use vibe_platform::ProcessIdentity;
use vibe_protocol::ErrorCode;
use vibe_service::{ServiceClient, ServiceClientError};

pub(super) async fn wait(
    client: &ServiceClient,
    session: &Value,
    event: uuid::Uuid,
    hook: ProcessIdentity,
) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                client.call::<_, Value>(
                    "claude.hook.poll",
                    json!({"session_id":session,"event_id":event,"hook_process":hook}),
                ),
            )
            .await;
            match result {
                Ok(Ok(value)) => return continuation(&value),
                Ok(Err(ServiceClientError::Remote(error))) if error.code == ErrorCode::NotFound => {
                }
                _ => return None, // No reconnect: a lost claim response must never replay input.
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .ok()
    .flatten()
}

fn continuation(value: &Value) -> Option<String> {
    let client = value["client_id"].as_str()?;
    let text = value["text"].as_str()?;
    (!client.is_empty()
        && client.len() <= 128
        && !text.trim().is_empty()
        && text.len() <= 8192
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t')))
    .then(|| text.to_owned())
}

pub(super) fn write_feedback(writer: &mut impl Write, text: &str) -> u8 {
    // No heading/prefix/newline, no shell interpretation. Failed output must not wake
    // Claude with partial instructions, and must not be retried by this process.
    if writer
        .write_all(text.as_bytes())
        .and_then(|()| writer.flush())
        .is_ok()
    {
        2
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_is_exact_multiline_utf8_and_exit_two() {
        let text = "继续任务。\n保留中文、' \" $() ; ` 和\t制表符";
        let claimed = continuation(&json!({"client_id":"guard-1","text":text})).unwrap();
        let mut output = Vec::new();
        assert_eq!(write_feedback(&mut output, &claimed), 2);
        assert_eq!(output, text.as_bytes());
    }

    #[test]
    fn invalid_or_unclaimed_text_is_not_emitted() {
        for value in [
            json!({}),
            json!({"client_id":"","text":"继续"}),
            json!({"client_id":"guard","text":"  "}),
            json!({"client_id":"guard","text":"\u{1b}[A"}),
            json!({"client_id":"guard","text":"x".repeat(8193)}),
        ] {
            assert!(continuation(&value).is_none());
        }
    }

    #[test]
    fn broken_output_exits_zero_without_replay() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert_eq!(write_feedback(&mut Broken, "继续"), 0);
    }
}
