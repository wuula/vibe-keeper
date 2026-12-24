//! A short-lived helper owns `AttachConsole`; Service never detaches its own console.
use crate::{PlatformError, PlatformErrorCode, ProcessIdentity};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::{process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};

const SCRIPT: &str = include_str!("console_interrupt.ps1");

pub(super) async fn inspect(process: ProcessIdentity) -> Result<String, PlatformError> {
    run(process, None).await
}

pub(super) async fn interrupt(
    process: ProcessIdentity,
    binding: &str,
) -> Result<(), PlatformError> {
    if binding.is_empty()
        || binding.len() > 4096
        || !binding
            .bytes()
            .all(|b| b.is_ascii_digit() || b":,-".contains(&b))
    {
        return Err(PlatformError::new(
            PlatformErrorCode::IdentityMismatch,
            "invalid terminal binding",
            false,
        ));
    }
    let actual = run(process, Some(binding)).await?;
    if actual != binding {
        return Err(PlatformError::new(
            PlatformErrorCode::IdentityMismatch,
            "terminal binding changed",
            false,
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct Reply {
    ok: bool,
    target: Option<String>,
}

async fn run(process: ProcessIdentity, expected: Option<&str>) -> Result<String, PlatformError> {
    if process.process_id == 0 || process.started_at == 0 {
        return Err(unavailable());
    }
    // Numeric identity and base64 are the only interpolated data. The script is shipped code;
    // neither shell commands nor text from the remote client enter this boundary.
    let action = if expected.is_some() {
        "escape"
    } else {
        "inspect"
    };
    let expected = STANDARD.encode(expected.unwrap_or_default().as_bytes());
    let script = format!(
        "$vkProcessId=[uint32]{};$vkStartedAt=[long]{};$vkAction='{action}';\n\
         $vkExpected=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{expected}'));\n{SCRIPT}",
        process.process_id, process.started_at
    );
    let encoded = STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    let mut command = Command::new(super::POWERSHELL);
    command
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    crate::configure_background_tokio_command(&mut command);
    let output = timeout(Duration::from_secs(5), command.output())
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    if output.stdout.len() > 8192 || !output.status.success() {
        return Err(unavailable());
    }
    let reply: Reply = serde_json::from_slice(&output.stdout).map_err(|_| unavailable())?;
    reply
        .target
        .filter(|_| reply.ok)
        .filter(|value| !value.is_empty() && value.len() <= 4096)
        .ok_or_else(unavailable)
}

fn unavailable() -> PlatformError {
    PlatformError::unavailable("the exact raw terminal console is unavailable")
}
