//! Only a genuine `SessionStart` descendant holds Claude's child credential.
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;
use vibe_integrations::ClaudeAdapter;
use vibe_platform::{ProcessIdentity, SecretBytes, configure_detached_background_command};
use vibe_protocol::ToolSessionId;

#[derive(Deserialize)]
struct Bootstrap {
    home: PathBuf,
    session_id: Uuid,
    hook_process: ProcessIdentity,
    child_token: String,
    claude_process: ProcessIdentity,
}

pub(super) async fn spawn(client: &vibe_service::ServiceClient, args: &[String], envelope: &Value) {
    let proof = json!({"home":envelope["home"],"session_id":envelope["session_id"],
        "hook_process":envelope["hook_process"]});
    let owner = tokio::time::timeout(
        Duration::from_secs(5),
        client.call::<_, Value>("claude.hook.bridge.bootstrap", proof),
    )
    .await;
    let Ok(Ok(owner)) = owner else {
        return;
    };
    let Ok(token) = std::env::var("CLAUDE_CODE_MESSAGING_TOKEN") else {
        return;
    };
    if token.is_empty() || token.len() > 512 {
        return;
    }
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    let mut command = Command::new(executable);
    command.args(["claude-hook", "bridge"]);
    match super::claude_interactions::private_endpoint(args) {
        Ok(Some(endpoint)) => {
            command.args(["--service-endpoint", endpoint.as_str()]);
        }
        Ok(None) => {}
        Err(_) => return,
    }
    // Inherit the credential through our private pipe, never argv or descendants' environments.
    command
        .env_remove("CLAUDE_CODE_MESSAGING_TOKEN")
        .env_remove("CLAUDE_CODE_MESSAGING_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_detached_background_command(&mut command);
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(false);
    let bootstrap = json!({"home":envelope["home"],"session_id":envelope["session_id"],
        "hook_process":envelope["hook_process"],"child_token":token,"claude_process":owner["claude_process"]});
    let Ok(bytes) = SecretBytes::new(bootstrap.to_string().into_bytes()) else {
        return;
    };
    let Ok(mut child) = command.spawn() else {
        return;
    };
    let ready = tokio::time::timeout(Duration::from_secs(4), async {
        child
            .stdin
            .take()?
            .write_all(bytes.expose_secret())
            .await
            .ok()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take()?)
            .take(64)
            .read_line(&mut line)
            .await
            .ok()?;
        (line == "ready\n").then_some(())
    })
    .await;
    if !matches!(ready, Ok(Some(()))) {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}

pub(super) async fn run(args: &[String]) {
    let _ = run_inner(args).await;
}

async fn run_inner(args: &[String]) -> Option<()> {
    vibe_platform::detach_hook_bridge_process().ok()?;
    let mut bytes = Vec::new();
    std::io::stdin().take(16385).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 16384 {
        return None;
    }
    let bytes = SecretBytes::new(bytes).ok()?;
    let bootstrap: Bootstrap = serde_json::from_slice(bytes.expose_secret()).ok()?;
    let token = SecretBytes::new(bootstrap.child_token.into_bytes()).ok()?;
    let adapter = ClaudeAdapter::new(std::env::current_exe().ok()?, &bootstrap.home).ok()?;
    let session = ToolSessionId::parse(format!(
        "claude:{}:{}",
        vibe_integrations::session_home_digest(adapter.home()),
        bootstrap.session_id
    ))
    .ok()?;
    let owner = bootstrap.claude_process;
    adapter
        .hook_native_input(&session, owner, false)
        .await
        .ok()?;
    let identity = json!({"home":adapter.home(),"session_id":bootstrap.session_id,
        "claude_process":owner,"hook_process":bootstrap.hook_process,
        "bridge_process":vibe_platform::process_identity(std::process::id()).await.ok()?});
    let lease = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let authentication = json!({"identity":identity,"lease":lease});
    let mut client = super::claude_interactions::connect(args).await.ok()?;
    let _: Value = client
        .call("claude.hook.bridge.register", authentication.clone())
        .await
        .ok()?;
    println!("ready");
    std::io::stdout().flush().ok()?;
    loop {
        // Recheck the native session even when Service is offline: clear/crash retires this child.
        adapter
            .hook_native_input(&session, owner, false)
            .await
            .ok()?;
        match tokio::time::timeout(
            Duration::from_secs(4),
            client.call::<_, Value>("claude.hook.bridge.poll", authentication.clone()),
        )
        .await
        {
            Ok(Ok(command)) if command.is_object() => {
                let operation = command["operation"].as_str()?.parse().ok()?;
                let text = command["text"].as_str()?;
                // No retry, even on a partial write or a lost response. Service confirms separately.
                if let Ok(input) = adapter.hook_native_input(&session, owner, true).await {
                    let _ = input.submit_from_hook(operation, text, &token, owner).await;
                }
            }
            Ok(Ok(_)) => {}
            _ => {
                tokio::time::sleep(Duration::from_millis(350)).await;
                let Ok(reconnected) = super::claude_interactions::connect(args).await else {
                    continue;
                };
                match tokio::time::timeout(
                    Duration::from_secs(3),
                    reconnected
                        .call::<_, Value>("claude.hook.bridge.register", authentication.clone()),
                )
                .await
                {
                    Ok(Ok(_)) => client = reconnected,
                    Ok(Err(super::ServiceClientError::Remote(_))) => return None,
                    _ => {}
                }
            }
        }
    }
}
