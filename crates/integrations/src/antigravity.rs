//! Antigravity CLI (agy, ADR0401): transcript identity, bounded transcript parsing and the
//! per-launch private Hook directory. No filesystem writes except that private directory.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::SystemTime,
};
use uuid::Uuid;
use vibe_protocol::{
    ConversationDiagnostic, ConversationDiagnosticKind, ConversationHistory, ConversationMessage,
    ConversationRole,
};

pub(crate) use crate::pi::bounded_text;
use crate::pi::{bound_history, resolve_prefix};

/// Lifecycle events the Vibe Hook reports; message text is never sent.
pub const AGY_HOOK_EVENTS: [&str; 3] = ["SessionStart", "PreInvocation", "Stop"];
/// CLI arguments the Hook command passes to the bundled helper before the endpoint.
pub const AGY_HOOK_COMMAND: [&str; 2] = ["agy-hook", "event"];
/// Name of the private directory added to a Vibe-started agy with `--add-dir`.
pub const AGY_HOOKS_DIRECTORY: &str = "vibe-keeper-agy-hooks";
/// ADR0425: per-Service-instance parent of the private Hook directory in a shared root.
const AGY_INSTANCE_PREFIX: &str = "vibe-keeper-";

/// ADR0425: `<root>/vibe-keeper-<instance digest>/vibe-keeper-agy-hooks`, so Services of the same
/// user never share one `hooks.json`; the last component keeps the recognised shared name.
#[must_use]
pub fn agy_instance_hooks_directory(root: &Path, instance: &Path) -> PathBuf {
    root.join(format!(
        "{AGY_INSTANCE_PREFIX}{}",
        crate::session_home_digest(instance)
    ))
    .join(AGY_HOOKS_DIRECTORY)
}

/// Name of the one Hook entry inside the private `hooks.json`.
pub const AGY_HOOK_NAME: &str = "vibe-keeper";

const MAX_TRANSCRIPT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_PREVIEW_CHARACTERS: usize = 80;
const MAX_ERROR_TEXT: usize = 8192;
const HOOK_TIMEOUT_SECONDS: u64 = 5;
/// ADR0405: a failed Stop may wait up to 30 seconds for a guard continuation.
const STOP_HOOK_TIMEOUT_SECONDS: u64 = 45;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AgyError {
    #[error("agy transcript is outside the configured home or has an invalid name")]
    InvalidPath,
    #[error("agy transcript is too large to read safely")]
    TooLarge,
    #[error("agy transcript is unreadable")]
    Unreadable,
    #[error("agy launch hooks could not be written")]
    WriteHooks,
}

/// A transcript proven to be `<home>/brain/<id>/.system_generated/logs/transcript_full.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyTranscriptFile {
    pub conversation_id: Uuid,
    pub path: PathBuf,
}

/// Bounded, display-only projection of one agy transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyTranscript {
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub preview: String,
    pub latest_message_id: Option<String>,
    pub history: ConversationHistory,
    /// The newest error of the current turn (after its user input), if any.
    pub error_detail: Option<String>,
}

fn expected_transcript(home: &Path, conversation_id: Uuid) -> Option<PathBuf> {
    Some(
        home.canonicalize()
            .ok()?
            .join("brain")
            .join(conversation_id.hyphenated().to_string())
            .join(".system_generated")
            .join("logs")
            .join("transcript_full.jsonl"),
    )
}

/// Validates a transcript path reported by the Hook against the agy `home`. The file may not
/// exist yet; anything other than a regular file at that exact location is rejected.
#[must_use]
pub fn agy_transcript_file(
    home: &Path,
    conversation_id: Uuid,
    reported: &Path,
) -> Option<AgyTranscriptFile> {
    let expected = expected_transcript(home, conversation_id)?;
    if resolve_prefix(reported)? != expected {
        return None;
    }
    match fs::symlink_metadata(&expected) {
        Ok(metadata) if !metadata.is_file() => None,
        Ok(_) | Err(_) => Some(AgyTranscriptFile {
            conversation_id,
            path: expected,
        }),
    }
}

/// The existing transcript of one conversation in `home`, for read-only lookups after exit.
#[must_use]
pub fn find_agy_transcript_file(home: &Path, conversation_id: Uuid) -> Option<AgyTranscriptFile> {
    let path = expected_transcript(home, conversation_id)?;
    // Every component below the canonical home must be a real directory or file, never a link.
    if resolve_prefix(&path)? != path || !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    Some(AgyTranscriptFile {
        conversation_id,
        path,
    })
}

/// ADR0488: whether `directory` is exactly one of agy's trusted workspaces
/// (`<home>/settings.json` `trustedWorkspaces`). Reopening an untrusted directory stops at a
/// trust prompt, so anything unreadable or ambiguous answers false.
#[must_use]
pub fn agy_workspace_trusted(home: &Path, directory: &Path) -> bool {
    const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
    let path = home.join("settings.json");
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() > MAX_SETTINGS_BYTES {
        return false;
    }
    let Ok(document) = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .ok_or(())
    else {
        return false;
    };
    let Ok(target) = directory.canonicalize() else {
        return false;
    };
    document
        .get("trustedWorkspaces")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries.iter().filter_map(Value::as_str).any(|entry| {
                let entry = Path::new(entry);
                entry == target || entry.canonicalize().is_ok_and(|entry| entry == target)
            })
        })
}

/// ADR0401 rule 2: agy sorts its workspace paths byte-wise and uses the first one as the
/// agent's working directory. The private Hook directory may only be added when every spelling
/// of it sorts after every spelling of the launch directory and it is not inside that directory
/// (Windows may nest, ADR0575).
#[must_use]
pub fn agy_hooks_directory_sorts_after(hooks: &Path, launch_directory: &Path) -> bool {
    let spellings = vibe_platform::agy_workspace_spellings;
    let hooks = spellings(hooks);
    let directories = spellings(launch_directory);
    hooks.iter().all(|hook| {
        hook.is_absolute()
            && directories.iter().all(|directory| {
                hook.as_os_str().as_encoded_bytes() > directory.as_os_str().as_encoded_bytes()
                    && (vibe_platform::agy_hooks_may_nest() || !hook.starts_with(directory))
            })
    })
}

/// The private `hooks.json` document: one named Hook, three lifecycle events, one command,
/// plus `PreToolUse`/`PostToolUse` for `ask_question` only, with the question flag (ADR0410).
/// # Errors
/// Rejects an empty command or one containing control characters.
pub fn agy_launch_hooks(command: &str) -> Result<Value, AgyError> {
    if command.trim().is_empty() || command.chars().any(char::is_control) {
        return Err(AgyError::WriteHooks);
    }
    let mut events = serde_json::Map::new();
    for event in AGY_HOOK_EVENTS {
        let timeout = if event == "Stop" {
            STOP_HOOK_TIMEOUT_SECONDS
        } else {
            HOOK_TIMEOUT_SECONDS
        };
        events.insert(
            event.to_owned(),
            json!([{ "type": "command", "command": command, "timeout": timeout }]),
        );
    }
    let question = format!("{command} {AGY_QUESTION_FLAG}");
    for event in AGY_QUESTION_EVENTS {
        events.insert(
            event.to_owned(),
            json!([{
                "matcher": format!("^{AGY_QUESTION_TOOL}$"),
                "hooks": [{ "type": "command", "command": question, "timeout": HOOK_TIMEOUT_SECONDS }],
            }]),
        );
    }
    Ok(json!({ AGY_HOOK_NAME: Value::Object(events) }))
}

/// Hex form of the Service endpoint, as passed after `--service-endpoint-hex`.
#[must_use]
pub fn agy_endpoint_hex(endpoint: &str) -> String {
    use std::fmt::Write as _;
    endpoint.bytes().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn private_directory(path: &Path) -> Result<(), AgyError> {
    fs::create_dir_all(path).map_err(|_| AgyError::WriteHooks)?;
    let metadata = fs::symlink_metadata(path).map_err(|_| AgyError::WriteHooks)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AgyError::WriteHooks);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|_| AgyError::WriteHooks)?;
    }
    Ok(())
}

/// Writes `<directory>/.agents/hooks.json` privately and atomically; unchanged content is left
/// untouched. The directory holds nothing else.
/// # Errors
/// Rejects links or non-directories on the way and reports I/O failures.
pub fn write_agy_launch_hooks(directory: &Path, document: &Value) -> Result<(), AgyError> {
    // ADR0425: an instance parent in a shared root is as private as the directory itself.
    if let Some(parent) = directory.parent().filter(|parent| {
        parent
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(AGY_INSTANCE_PREFIX))
    }) {
        private_directory(parent)?;
    }
    private_directory(directory)?;
    let agents = directory.join(".agents");
    private_directory(&agents)?;
    write_private_json(&agents.join("hooks.json"), document)
}

/// Writes one JSON document privately (0600) and atomically; unchanged content is untouched.
fn write_private_json(path: &Path, document: &Value) -> Result<(), AgyError> {
    let parent = path.parent().ok_or(AgyError::WriteHooks)?;
    let source = serde_json::to_string_pretty(document).map_err(|_| AgyError::WriteHooks)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => return Err(AgyError::WriteHooks),
        Ok(_) if fs::read_to_string(path).is_ok_and(|current| current == source) => {
            return Ok(());
        }
        _ => {}
    }
    let temporary = parent.join(format!(
        ".vibe-keeper.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&temporary).map_err(|_| AgyError::WriteHooks)?;
        file.write_all(source.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|_| AgyError::WriteHooks)?;
        fs::rename(&temporary, path).map_err(|_| AgyError::WriteHooks)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// The text inside `<USER_REQUEST>` blocks; without one, the input minus its system blocks.
pub(super) fn user_request_text(content: &str) -> String {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    let mut parts = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        if let Some(end) = after.find(CLOSE) {
            parts.push(after[..end].trim());
            rest = &after[end + CLOSE.len()..];
        } else {
            parts.push(after.trim());
            break;
        }
    }
    if !parts.is_empty() {
        return parts.join("\n\n");
    }
    strip_system_blocks(content).trim().to_owned()
}

/// Removes `<UPPER_CASE>…</UPPER_CASE>` blocks the CLI wraps around user input.
fn strip_system_blocks(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        let tag_end = after.find('>');
        let tag = tag_end.map(|end| &after[..end]);
        if let Some(tag) = tag.filter(|tag| {
            !tag.is_empty()
                && tag.len() <= 64
                && tag.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
        }) {
            let close = format!("</{tag}>");
            if let Some(end) = after.find(&close) {
                out.push_str(&rest[..start]);
                rest = &after[end + close.len()..];
                continue;
            }
        }
        out.push_str(&rest[..=start]);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Visible user/assistant text with error diagnostics; tool steps, thinking and system
/// messages are hidden.
fn transcript_history(steps: &[Value]) -> (ConversationHistory, Option<String>, String) {
    let mut history = ConversationHistory {
        messages: Vec::new(),
        diagnostics: Vec::new(),
        truncated: false,
    };
    let mut error_detail = None;
    let mut preview = String::new();
    for step in steps {
        let Some(index) = step["step_index"].as_u64() else {
            continue;
        };
        let id = format!("agy-{index}");
        let recorded_at = step["created_at"].as_str().map(str::to_owned);
        let (role, text) = match step["type"].as_str() {
            Some("USER_INPUT") if step["source"] == "USER_EXPLICIT" => {
                // A new user input starts a new turn; earlier errors no longer describe it.
                error_detail = None;
                (
                    ConversationRole::User,
                    user_request_text(step["content"].as_str().unwrap_or_default()),
                )
            }
            Some("PLANNER_RESPONSE") => (
                ConversationRole::Assistant,
                step["content"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
            ),
            Some("ERROR_MESSAGE") => {
                let error = bounded_text(
                    step["error"].as_str().unwrap_or_default().trim(),
                    MAX_ERROR_TEXT,
                );
                if !error.is_empty() {
                    history.diagnostics.push(ConversationDiagnostic {
                        id: format!("diagnostic-{id}"),
                        kind: ConversationDiagnosticKind::Error,
                        text: error.clone(),
                        recorded_at,
                        native_turn_id: None,
                        after_message_id: history.messages.last().map(|m| m.id.clone()),
                    });
                    error_detail = Some(error);
                }
                continue;
            }
            _ => continue,
        };
        let text = bounded_text(&text, MAX_MESSAGE_BYTES);
        if text.is_empty() {
            continue;
        }
        if role == ConversationRole::User {
            preview = text
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_default()
                .chars()
                .take(MAX_PREVIEW_CHARACTERS)
                .collect();
        }
        history.messages.push(ConversationMessage {
            id,
            role,
            text,
            recorded_at,
            native_turn_id: None,
        });
    }
    (history, error_detail, preview)
}

/// The steps of one conversation as agy shows them: without rewound ones, and including those
/// taken from the conversation it was branched from (ADR0582).
fn read_steps(file: &AgyTranscriptFile) -> Result<Vec<Value>, AgyError> {
    let own = read_own_steps(file);
    if matches!(own, Err(AgyError::TooLarge)) {
        return own;
    }
    let steps =
        branch::with_inherited(file, own.as_ref().map_or_else(|_| Vec::new(), Clone::clone));
    if steps.is_empty() {
        return own;
    }
    Ok(branch::current_steps(steps))
}

/// Parsed steps written to one transcript; malformed lines (e.g. a partially written last line) are
/// skipped, but a non-empty file without any step is unreadable.
fn read_own_steps(file: &AgyTranscriptFile) -> Result<Vec<Value>, AgyError> {
    let metadata = fs::symlink_metadata(&file.path).map_err(|_| AgyError::Unreadable)?;
    if !metadata.is_file() {
        return Err(AgyError::Unreadable);
    }
    if metadata.len() > MAX_TRANSCRIPT_BYTES {
        return Err(AgyError::TooLarge);
    }
    let bytes = fs::read(&file.path).map_err(|_| AgyError::Unreadable)?;
    let steps = parse_steps(&bytes);
    if steps.is_empty() && !bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(AgyError::Unreadable);
    }
    Ok(steps)
}

fn parse_steps(bytes: &[u8]) -> Vec<Value> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(|step| step.is_object() && step["step_index"].is_u64())
        .collect()
}

/// Bounded in-memory `(len, modified)` cache for agy transcript discovery reads (ADR0420).
#[derive(Debug, Default)]
pub struct AgyTranscriptCache {
    entries: HashMap<PathBuf, ((u64, Option<SystemTime>), AgyTranscript)>,
}

const MAX_TRANSCRIPT_CACHE_ENTRIES: usize = 256;

/// Reads one transcript, reusing the cached projection while the regular file stamp is unchanged.
/// # Errors
/// Same error semantics as [`read_agy_transcript`].
pub fn read_agy_transcript_cached(
    file: &AgyTranscriptFile,
    cache: &mut AgyTranscriptCache,
) -> Result<AgyTranscript, AgyError> {
    // A branched conversation has steps before its own transcript exists (ADR0582).
    let stamp = match fs::symlink_metadata(&file.path) {
        Ok(metadata) if !metadata.is_file() => {
            cache.entries.remove(&file.path);
            return Err(AgyError::Unreadable);
        }
        Ok(metadata) if metadata.len() > MAX_TRANSCRIPT_BYTES => {
            cache.entries.remove(&file.path);
            return Err(AgyError::TooLarge);
        }
        Ok(metadata) => (metadata.len(), metadata.modified().ok()),
        Err(_) => (0, None),
    };
    if let Some((cached_stamp, transcript)) = cache.entries.get(&file.path)
        && *cached_stamp == stamp
    {
        return Ok(transcript.clone());
    }
    match read_agy_transcript(file) {
        Ok(transcript) => {
            if !cache.entries.contains_key(&file.path)
                && cache.entries.len() >= MAX_TRANSCRIPT_CACHE_ENTRIES
            {
                cache.entries.clear();
            }
            cache
                .entries
                .insert(file.path.clone(), (stamp, transcript.clone()));
            Ok(transcript)
        }
        Err(error) => {
            cache.entries.remove(&file.path);
            Err(error)
        }
    }
}

/// Reads one transcript, bounded and display-only.
/// # Errors
/// Fails closed on oversize or unreadable files; malformed lines are skipped.
pub fn read_agy_transcript(file: &AgyTranscriptFile) -> Result<AgyTranscript, AgyError> {
    let steps = read_steps(file)?;
    let (mut history, error_detail, preview) = transcript_history(&steps);
    bound_history(&mut history);
    let stamp = |step: Option<&Value>| {
        step.and_then(|step| step["created_at"].as_str())
            .map(str::to_owned)
    };
    Ok(AgyTranscript {
        created_at: stamp(steps.first()),
        updated_at: stamp(steps.last()),
        preview,
        latest_message_id: history.messages.last().map(|m| m.id.clone()),
        history,
        error_detail,
    })
}

/// One page of the transcript, newest last (same contract as ADR0396).
/// # Errors
/// `Unavailable` for unreadable or oversize files; `StaleCursor` when `before` is gone.
pub fn read_agy_history_page(
    file: &AgyTranscriptFile,
    before: Option<&str>,
    limit: usize,
) -> Result<vibe_protocol::ConversationHistoryPage, crate::HistoryPageError> {
    use crate::HistoryPageError as E;
    let steps = read_steps(file).map_err(|_| E::Unavailable)?;
    let (full, _, _) = transcript_history(&steps);
    let end = match before {
        Some(cursor) => full
            .messages
            .iter()
            .position(|message| message.id == cursor)
            .ok_or(E::StaleCursor)?,
        None => full.messages.len(),
    };
    let start = end.saturating_sub(limit.max(1));
    let messages = full.messages[start..end].to_vec();
    let shown: std::collections::HashSet<_> = messages.iter().map(|m| m.id.as_str()).collect();
    let diagnostics = full
        .diagnostics
        .into_iter()
        .filter(|d| {
            d.after_message_id
                .as_deref()
                .map_or(start == 0, |after| shown.contains(after))
        })
        .collect();
    Ok(vibe_protocol::ConversationHistoryPage {
        next_cursor: (start > 0).then(|| messages[0].id.clone()),
        history: ConversationHistory {
            messages,
            diagnostics,
            truncated: start > 0,
        },
        source_truncated: false,
    })
}

mod branch;
pub use branch::{AgyBrancher, agy_branch_point, find_agy_history_file};
mod continuation;
pub use continuation::{agy_continuation_fingerprint, agy_continuation_record, agy_version};
mod import;
pub use import::{
    agy_claude_import_evidence, agy_claude_snapshot, agy_codex_import_evidence, agy_codex_snapshot,
    agy_pi_snapshot,
};
mod model_config;
pub use model_config::agy_model_config_launch;
pub(crate) use model_config::{agy_config, agy_endpoint, agy_model};
mod plugin;
mod question;
pub use question::{
    AGY_QUESTION_EVENTS, AGY_QUESTION_FLAG, AGY_QUESTION_TOOL, AgyAnswerPlan, agy_answer_plan,
    read_agy_question_answers,
};
mod title;
pub use plugin::{
    AGY_PLUGIN_MARKER, AGY_PLUGIN_NAME, AgyPluginState, agy_installed_plugin_path,
    agy_plugin_state, write_agy_plugin_source,
};
pub(crate) use title::workspace_working_directory;
pub use title::{AgyConversationMetadata, agy_conversation_metadata, agy_conversation_title};

#[cfg(test)]
mod tests;
