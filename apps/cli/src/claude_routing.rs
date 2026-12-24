//! Lightweight text console for Service-owned Claude turns; no original TUI is enrolled.
use std::io::{BufRead, Write};
use std::time::Duration;
use vibe_protocol::{
    OperationId, RoutingClaudeAttach, RoutingClaudeQuery, RoutingClaudeSend, RoutingClaudeTurn,
    RoutingClaudeTurnState, RoutingTerminalStatus,
};

pub(super) async fn run(args: Vec<String>) -> u8 {
    if console(&args).await.is_ok() {
        0
    } else {
        eprintln!("Vibe Keeper: routing stopped. Unconfirmed input is never resent automatically.");
        5
    }
}
async fn console(args: &[String]) -> Result<(), ()> {
    if args.len() != 3 || args[1] != "--service-endpoint" {
        return Err(());
    }
    let session_id = args[0].parse().map_err(|_| ())?;
    let connect = || super::claude_interactions::connect(args);
    let mut client = connect().await.map_err(|_| ())?;
    // Host registration follows its authenticated startup handshake. No inference is sent here.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut status: RoutingTerminalStatus = loop {
        if let Ok(status) = client
            .call(
                "model_routing.claude.attach",
                RoutingClaudeAttach { session_id },
            )
            .await
        {
            break status;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    println!(
        "Claude · Vibe Keeper routing console\nUses the same Claude session across turns. Select models in the terminal's Model routing menu.\nText input only; original TUI commands and interactive permission prompts are unavailable.\nEnter /quit to close.\n"
    );
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    loop {
        print!("You > ");
        std::io::stdout().flush().map_err(|_| ())?;
        let Some(prompt) = read_prompt(&mut input)? else {
            return Ok(());
        };
        if prompt == "/quit" {
            return Ok(());
        }
        if prompt.trim().is_empty() {
            continue;
        }
        status = client
            .call::<_, Option<RoutingTerminalStatus>>(
                "model_routing.terminal.status",
                &status.terminal,
            )
            .await
            .map_err(|_| ())?
            .ok_or(())?;
        if status.closed || status.busy {
            return Err(());
        }
        let operation_id = OperationId::new();
        let query = RoutingClaudeQuery {
            operation_id,
            terminal: status.terminal.clone(),
            wait_ms: 25_000,
        };
        let request = RoutingClaudeSend {
            operation_id,
            terminal: status.terminal.clone(),
            expected_policy_generation: status.policy_generation,
            prompt,
        };
        // Exactly one send attempt. Reconnection below only queries the original operation.
        let sent: Result<RoutingClaudeTurn, _> =
            client.call("model_routing.claude.send", request).await;
        let result = if let Ok(result) = sent {
            Some(result)
        } else {
            client = connect().await.map_err(|_| ())?;
            None
        };
        let result = wait_result(args, &mut client, &query, result).await?;
        println!(
            "\nClaude > {}",
            safe_text(result.text.as_deref().ok_or(())?)
        );
        if result.truncated {
            println!("[Display truncated at 64 KiB. The native session retains its own history.]");
        }
        println!();
    }
}
async fn wait_result(
    args: &[String],
    client: &mut vibe_service::ServiceClient,
    query: &RoutingClaudeQuery,
    mut result: Option<RoutingClaudeTurn>,
) -> Result<RoutingClaudeTurn, ()> {
    let operation_id = query.operation_id;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    let mut read_failures = 0;
    loop {
        if let Some(value) = result.take() {
            if value.operation_id != operation_id {
                return Err(());
            }
            match value.state {
                RoutingClaudeTurnState::Completed => return Ok(value),
                RoutingClaudeTurnState::Pending => {}
                _ => {
                    eprintln!(
                        "Operation {operation_id}: completion or result text is unavailable; input was not resent."
                    );
                    return Err(());
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            eprintln!("Operation {operation_id}: completion remains unconfirmed.");
            return Err(());
        }
        if let Ok(value) = client.call("model_routing.claude.query", query).await {
            result = Some(value);
            read_failures = 0;
        } else {
            read_failures += 1;
            if read_failures >= 3 {
                eprintln!("Operation {operation_id}: connection lost; input was not resent.");
                return Err(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            *client = super::claude_interactions::connect(args)
                .await
                .map_err(|_| ())?;
        }
    }
}

fn read_prompt(reader: &mut impl BufRead) -> Result<Option<String>, ()> {
    let mut bytes = vec![];
    // Never allocate an unbounded pasted line, and never send the remainder as another prompt.
    let size = std::io::Read::take(reader, 64 * 1024 + 2)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| ())?;
    if size == 0 {
        return Ok(None);
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    if bytes.len() > 64 * 1024 || bytes.contains(&0) {
        return Err(());
    }
    String::from_utf8(bytes).map(Some).map_err(|_| ())
}
fn safe_text(value: &str) -> String {
    let mut shown = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_control() && !['\n', '\t'].contains(&c) {
            shown.extend(c.escape_default());
        } else {
            shown.push(c);
        }
    }
    shown
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn console_input_is_bounded_and_does_not_split_an_oversized_paste_into_turns() {
        assert_eq!(
            read_prompt(&mut &b"hello\r\n"[..]).unwrap().as_deref(),
            Some("hello")
        );
        assert!(read_prompt(&mut &vec![b'a'; 64 * 1024 + 1][..]).is_err());
        assert!(read_prompt(&mut &b"unsafe\0input\n"[..]).is_err());
        assert!(read_prompt(&mut &b""[..]).unwrap().is_none());
        assert_eq!(
            read_prompt(&mut "中文\n".as_bytes()).unwrap().as_deref(),
            Some("中文")
        );
    }
    #[test]
    fn model_text_cannot_emit_terminal_control_sequences_or_overwrite_the_prompt() {
        let shown = safe_text("hello\n\t中文\x1b[2J\r\x07");
        assert!(!shown.contains('\x1b') && !shown.contains('\r') && !shown.contains('\x07'));
        assert!(shown.starts_with("hello\n\t中文"));
    }
}
