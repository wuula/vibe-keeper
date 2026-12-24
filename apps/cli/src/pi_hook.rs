//! `vibe-keeper pi-hook event`: one lifecycle event from the Vibe pi extension (ADR0389).
//! Reads a small JSON object on stdin, adds verified process identities and forwards it to
//! the Service. It never blocks pi: every failure exits quietly.
//!
//! `vibe-keeper pi-hook control` (ADR0390): one long-lived helper per pi session. It relays
//! Service commands to the extension as JSON lines on stdout and the extension's receipts
//! from stdin back to the Service. It exits with pi (stdin EOF) or when the Service rejects it.
use std::{
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;

const MAX_INPUT: u64 = 64 * 1024;
const MAX_PRESENCE_HEX: usize = 8192;

fn decode_presence_dir(rest: &[String]) -> Option<PathBuf> {
    let mut flags = rest
        .iter()
        .enumerate()
        .filter(|(_, arg)| arg.as_str() == "--presence-dir-hex");
    let (index, _) = flags.next()?;
    if flags.next().is_some() {
        return None;
    }
    let value = rest.get(index + 1)?;
    if value.is_empty()
        || value.len() > MAX_PRESENCE_HEX
        || !value.len().is_multiple_of(2)
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    let bytes = (0..value.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&value[offset..offset + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    if decoded.is_empty() || decoded.chars().any(char::is_control) {
        return None;
    }
    let path = PathBuf::from(decoded);
    path.is_absolute().then_some(path)
}

fn session_id_from_file(path: &Path) -> Option<Uuid> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".jsonl")?;
    let (_, id) = stem.rsplit_once('_')?;
    let parsed = Uuid::parse_str(id).ok()?;
    (id == parsed.hyphenated().to_string()).then_some(parsed)
}

fn acquire_control_presence(
    rest: &[String],
    session_file: &str,
    working_directory: Option<&str>,
    model_config: Option<Uuid>,
    pi_process: vibe_platform::ProcessIdentity,
    hook_process: vibe_platform::ProcessIdentity,
) -> Option<vibe_platform::PresenceLock> {
    let presence_dir = decode_presence_dir(rest)?;
    let session_path = PathBuf::from(session_file);
    let session_id = session_id_from_file(&session_path)?;
    let cwd = working_directory
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::current_dir().ok())?;
    let record = vibe_integrations::PiPresenceRecord {
        session_file: session_path,
        working_directory: cwd,
        pi_process,
        hook_process,
        model_config,
    };
    let payload = serde_json::to_vec(&record).ok()?;
    vibe_platform::acquire_presence_lock(
        &presence_dir,
        &session_id.hyphenated().to_string(),
        &payload,
    )
    .ok()
}

pub(super) async fn run(rest: &[String]) {
    match rest.first().map(String::as_str) {
        Some("event") => event(rest).await,
        Some("control") => {
            let _ = control(rest).await;
        }
        _ => {}
    }
}

async fn event(rest: &[String]) {
    let mut input = Vec::new();
    if std::io::stdin()
        .take(MAX_INPUT + 1)
        .read_to_end(&mut input)
        .is_err()
        || input.len() as u64 > MAX_INPUT
    {
        return;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&input) else {
        return;
    };
    let _ = timeout(Duration::from_secs(5), forward(rest, &value)).await;
}

async fn forward(rest: &[String], value: &Value) -> Option<()> {
    let event = value["event"]
        .as_str()
        .filter(|event| vibe_integrations::PI_HOOK_EVENTS.contains(event))?;
    let pid = value["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())?;
    let session_file = value["session_file"].as_str().filter(|f| f.len() <= 4096)?;
    let working_directory = value["cwd"].as_str().filter(|d| d.len() <= 4096)?;
    let sequence = value["seq"].as_u64()?;
    // ADR0398: a 32-hex saved configuration id, display only.
    let model_config = value["model_config"]
        .as_str()
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    let stop_reason = value["stop_reason"]
        .as_str()
        .filter(|reason| reason.len() <= 32 && reason.bytes().all(|b| b.is_ascii_alphabetic()));
    let hook_process = vibe_platform::process_identity(std::process::id())
        .await
        .ok()?;
    // pi may already be gone after `session_shutdown`; the Service treats that as closed.
    let pi_process = vibe_platform::process_identity(pid).await.ok();
    let client = super::claude_interactions::connect(rest).await.ok()?;
    let _: Value = client
        .call(
            "pi.hook.event",
            json!({
                "event": event,
                "sequence": sequence,
                "session_file": session_file,
                "working_directory": working_directory,
                "pi_process_id": pid,
                "pi_process": pi_process,
                "hook_process": hook_process,
                "stop_reason": stop_reason,
                "model_config": model_config,
            }),
        )
        .await
        .ok()?;
    Some(())
}

/// One newline-terminated line of at most `MAX_INPUT` bytes; `None` at EOF or on overflow.
fn bounded_line(reader: &mut impl BufRead) -> Option<String> {
    let mut line = String::new();
    let read = reader.take(MAX_INPUT + 1).read_line(&mut line).ok()?;
    (read > 0 && line.len() as u64 <= MAX_INPUT).then_some(line)
}

#[allow(clippy::too_many_lines)]
async fn control(rest: &[String]) -> Option<()> {
    // The terminal's job-control signals belong to pi; stdin EOF is this helper's exit signal.
    vibe_platform::detach_hook_bridge_process().ok()?;
    let (first, receipts) = {
        let (first_sender, first) = tokio::sync::oneshot::channel::<String>();
        let (sender, receipts) = tokio::sync::mpsc::channel::<String>(8);
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let Some(line) = bounded_line(&mut stdin) else {
                std::process::exit(0);
            };
            let _ = first_sender.send(line);
            while let Some(line) = bounded_line(&mut stdin) {
                if sender.blocking_send(line).is_err() {
                    break;
                }
            }
            // pi closed its end (exit or session switch): nothing may run after this.
            std::process::exit(0);
        });
        (first.await.ok()?, receipts)
    };
    let first: Value = serde_json::from_str(&first).ok()?;
    let pid = first["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())?;
    let session_file = first["session_file"].as_str().filter(|f| f.len() <= 4096)?;
    let working_directory = first["cwd"]
        .as_str()
        .filter(|d| !d.is_empty() && d.len() <= 4096);
    let model_config = first["model_config"]
        .as_str()
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|id| Uuid::parse_str(id).ok());
    let hook_process = vibe_platform::process_identity(std::process::id())
        .await
        .ok()?;
    let pi_process = vibe_platform::process_identity(pid).await.ok()?;
    // ADR0420: hold a private presence lock before connecting so Service startup discovers
    // this pi immediately even when Vibe Keeper was closed when pi launched.
    let _presence_lock = acquire_control_presence(
        rest,
        session_file,
        working_directory,
        model_config,
        pi_process,
        hook_process,
    );
    let identity = json!({
        "session_file": session_file,
        "pi_process": pi_process,
        "hook_process": hook_process,
    });
    let mut poll_params = identity.clone();
    if let Some(cwd) = working_directory {
        poll_params["working_directory"] = json!(cwd);
    }
    if let Some(config) = model_config {
        poll_params["model_config"] = json!(config);
    }
    tokio::spawn(forward_receipts(rest.to_vec(), identity.clone(), receipts));
    let mut client = None;
    // ADR0392: while the Service is unreachable, retry from 2 s up to every 30 s.
    let mut backoff = Duration::from_secs(2);
    loop {
        if vibe_platform::process_identity(pid).await.ok() != Some(pi_process) {
            return None;
        }
        let Some(connected) = &client else {
            if let Ok(Ok(connected)) = timeout(
                Duration::from_secs(3),
                super::claude_interactions::connect(rest),
            )
            .await
            {
                client = Some(connected);
            } else {
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
            continue;
        };
        match timeout(
            Duration::from_secs(4),
            connected.call::<_, Value>("pi.hook.poll", poll_params.clone()),
        )
        .await
        {
            Ok(Ok(command)) if command.is_object() => {
                backoff = Duration::from_secs(2);
                // Claimed commands are never re-requested; a failed write is the Service's unknown.
                let mut stdout = std::io::stdout().lock();
                writeln!(stdout, "{command}").ok()?;
                stdout.flush().ok()?;
            }
            Ok(Ok(_)) => backoff = Duration::from_secs(2),
            Ok(Err(super::ServiceClientError::Remote(error)))
                if error.code == vibe_protocol::ErrorCode::StaleTarget =>
            {
                return None;
            }
            // e.g. the session_start event has not arrived yet.
            Ok(Err(super::ServiceClientError::Remote(_))) => {
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            _ => {
                client = None;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
}

/// Relays the extension's `{ack, outcome}` receipts on a separate connection, so a pending
/// long poll never delays them. A receipt is idempotent on the Service side.
async fn forward_receipts(
    rest: Vec<String>,
    identity: Value,
    mut receipts: tokio::sync::mpsc::Receiver<String>,
) {
    let mut client = None;
    while let Some(line) = receipts.recv().await {
        let Ok(receipt) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (Some(command_id), Some(outcome)) = (
            receipt["ack"]
                .as_str()
                .and_then(|id| uuid::Uuid::parse_str(id).ok()),
            receipt["outcome"]
                .as_str()
                .filter(|outcome| matches!(*outcome, "done" | "refused")),
        ) else {
            continue;
        };
        let mut params = identity.clone();
        params["command_id"] = json!(command_id);
        params["outcome"] = json!(outcome);
        for _ in 0..2 {
            if client.is_none() {
                client = timeout(
                    Duration::from_secs(3),
                    super::claude_interactions::connect(&rest),
                )
                .await
                .ok()
                .and_then(Result::ok);
            }
            let Some(connected) = &client else {
                continue;
            };
            match timeout(
                Duration::from_secs(3),
                connected.call::<_, Value>("pi.hook.ack", params.clone()),
            )
            .await
            {
                Ok(Ok(_) | Err(super::ServiceClientError::Remote(_))) => break,
                _ => client = None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_dir_hex_and_session_id_decode_strictly() {
        let dir = if cfg!(windows) {
            "C:/tmp/state/pi-presence"
        } else {
            "/tmp/state/pi-presence"
        };
        let hex = dir.bytes().fold(String::new(), |mut out, b| {
            use std::fmt::Write as _;
            let _ = write!(out, "{b:02x}");
            out
        });
        let args = vec![
            "control".to_owned(),
            "--presence-dir-hex".to_owned(),
            hex.clone(),
        ];
        assert_eq!(decode_presence_dir(&args), Some(PathBuf::from(dir)));
        // Duplicate flags or relative paths are rejected.
        let dup = vec![
            "--presence-dir-hex".to_owned(),
            hex.clone(),
            "--presence-dir-hex".to_owned(),
            hex,
        ];
        assert_eq!(decode_presence_dir(&dup), None);
        assert_eq!(
            decode_presence_dir(&["--presence-dir-hex".to_owned(), "72656c".to_owned()]),
            None
        );

        let id = "01a1f6fa-496c-76d9-8478-576bcf870fc7";
        assert_eq!(
            session_id_from_file(Path::new(&format!(
                "/home/sessions/--w--/2026-11-25T00-00-00Z_{id}.jsonl"
            ))),
            Some(Uuid::parse_str(id).unwrap())
        );
        assert_eq!(
            session_id_from_file(Path::new("/home/not-uuid.jsonl")),
            None
        );
    }

    #[test]
    fn control_presence_writes_valid_record_and_releases_on_drop() {
        let root = std::env::temp_dir().join(format!("vk-pi-hook-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let presence_dir = root.canonicalize().unwrap().join("pi-presence");
        let hex = presence_dir
            .to_str()
            .unwrap()
            .bytes()
            .fold(String::new(), |mut out, b| {
                use std::fmt::Write as _;
                let _ = write!(out, "{b:02x}");
                out
            });
        let args = vec!["--presence-dir-hex".to_owned(), hex];
        let id = "01a1f6fa-496c-76d9-8478-576bcf870fc7";
        let drive = if cfg!(windows) { "C:" } else { "" };
        let work = format!("{drive}/tmp/work");
        let session_file =
            format!("{drive}/tmp/agent/sessions/--w--/2026-11-25T00-00-00Z_{id}.jsonl");
        let pi = vibe_platform::ProcessIdentity {
            process_id: 100,
            started_at: 200,
        };
        let hook = vibe_platform::ProcessIdentity {
            process_id: 101,
            started_at: 201,
        };
        let lock = acquire_control_presence(&args, &session_file, Some(&work), None, pi, hook)
            .expect("presence lock");
        let lock_file = presence_dir.join(format!("{id}.lock"));
        let parsed = vibe_integrations::read_pi_presence_record(&lock_file).expect("valid record");
        assert_eq!(parsed.session_file, PathBuf::from(&session_file));
        assert_eq!(parsed.working_directory, PathBuf::from(&work));
        assert_eq!(parsed.pi_process, pi);
        assert_eq!(parsed.hook_process, hook);
        drop(lock);
        let _ = std::fs::remove_dir_all(&root);
    }
}
