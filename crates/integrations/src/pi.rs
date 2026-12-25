//! pi coding agent (ADR0389): session file identity, bounded transcript parsing and the
//! per-launch Vibe extension. No filesystem writes except the private extension file.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};
use uuid::Uuid;
use vibe_platform::ProcessIdentity;
use vibe_protocol::{
    ConversationDiagnostic, ConversationDiagnosticKind, ConversationHistory, ConversationMessage,
    ConversationRole,
};

/// Lifecycle events the Vibe extension reports; message text is never sent.
pub const PI_HOOK_EVENTS: [&str; 4] = [
    "session_start",
    "agent_start",
    "agent_end",
    "session_shutdown",
];
/// CLI arguments the extension passes to the bundled helper before the endpoint.
pub const PI_HOOK_COMMAND: [&str; 2] = ["pi-hook", "event"];
/// CLI arguments of the per-session control helper (ADR0390).
pub const PI_CONTROL_COMMAND: [&str; 2] = ["pi-hook", "control"];
/// Private subdirectory under `state_root` holding live pi presence lock files (ADR0420).
pub const PI_PRESENCE_DIRECTORY: &str = "pi-presence";

const MAX_PRESENCE_RECORD_BYTES: u64 = 8 * 1024;
const MAX_HEADER_LINE_BYTES: u64 = 16 * 1024;
const MAX_SESSION_CACHE_ENTRIES: usize = 256;

/// Metadata written by `vibe-keeper pi-hook control` inside its held presence lock file (ADR0420).
/// Never holds message text, prompts, or secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiPresenceRecord {
    pub session_file: PathBuf,
    pub working_directory: PathBuf,
    pub pi_process: ProcessIdentity,
    pub hook_process: ProcessIdentity,
    #[serde(default)]
    pub model_config: Option<Uuid>,
}

/// Reads and validates one bounded pi presence lock file; rejects symlinks and oversized files.
#[must_use]
pub fn read_pi_presence_record(path: &Path) -> Option<PiPresenceRecord> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if crate::is_unsafe_link(&metadata)
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_PRESENCE_RECORD_BYTES
    {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let record: PiPresenceRecord = serde_json::from_slice(&bytes).ok()?;
    if !record.session_file.is_absolute() || !record.working_directory.is_absolute() {
        return None;
    }
    Some(record)
}

/// Reads only the first session header line of `file` to recover its recorded absolute `cwd`.
#[must_use]
pub fn read_pi_session_cwd(file: &PiSessionFile) -> Option<PathBuf> {
    let metadata = fs::symlink_metadata(&file.path).ok()?;
    if crate::is_unsafe_link(&metadata) || !metadata.is_file() {
        return None;
    }
    let opened = fs::File::open(&file.path).ok()?;
    let mut reader = BufReader::new(opened.take(MAX_HEADER_LINE_BYTES));
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let header: Value = serde_json::from_str(&line).ok()?;
    if header["type"] != "session"
        || header["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            != Some(file.session_id)
    {
        return None;
    }
    let cwd = PathBuf::from(header["cwd"].as_str()?);
    cwd.is_absolute().then_some(cwd)
}

/// Bounded in-memory `(len, modified)` cache for pi session discovery reads (ADR0420).
#[derive(Debug, Default)]
pub struct PiSessionCache {
    entries: HashMap<PathBuf, ((u64, Option<SystemTime>), PiTranscript)>,
}

/// Reads one pi session file, reusing the cached projection while the regular file stamp is unchanged.
/// # Errors
/// Same error semantics as [`read_pi_session`].
pub fn read_pi_session_cached(
    file: &PiSessionFile,
    cache: &mut PiSessionCache,
) -> Result<PiTranscript, PiError> {
    let metadata = fs::symlink_metadata(&file.path).map_err(|_| {
        cache.entries.remove(&file.path);
        PiError::Unreadable
    })?;
    if !metadata.is_file() {
        cache.entries.remove(&file.path);
        return Err(PiError::Unreadable);
    }
    if metadata.len() > MAX_SESSION_BYTES {
        cache.entries.remove(&file.path);
        return Err(PiError::TooLarge);
    }
    let stamp = (metadata.len(), metadata.modified().ok());
    if let Some((cached_stamp, transcript)) = cache.entries.get(&file.path)
        && *cached_stamp == stamp
    {
        return Ok(transcript.clone());
    }
    match read_pi_session(file) {
        Ok(transcript) => {
            if !cache.entries.contains_key(&file.path)
                && cache.entries.len() >= MAX_SESSION_CACHE_ENTRIES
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

const MAX_SESSION_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MESSAGES: usize = 512;
const MAX_HISTORY_BYTES: usize = 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_PREVIEW_CHARACTERS: usize = 80;
const MAX_ERROR_TEXT: usize = 8192;
const MAX_ENTRY_ID: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PiError {
    #[error("pi session file is outside the configured home or has an invalid name")]
    InvalidPath,
    #[error("pi session file is too large to read safely")]
    TooLarge,
    #[error("pi session file is unreadable")]
    Unreadable,
    #[error("pi session header does not match its file name")]
    InvalidHeader,
    #[error("pi extension could not be written")]
    WriteExtension,
}

/// A session file proven to sit at `<home>/sessions/<directory>/<timestamp>_<uuid>.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiSessionFile {
    pub session_id: Uuid,
    pub path: PathBuf,
}

/// Bounded, display-only projection of one session file's current branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiTranscript {
    pub working_directory: Option<PathBuf>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub name: Option<String>,
    pub preview: String,
    pub latest_message_id: Option<String>,
    pub history: ConversationHistory,
    /// Error text of the newest assistant message when it ended with `stopReason: "error"`.
    pub error_detail: Option<String>,
}

/// Resolves `path` through its longest existing ancestor without following a final link.
/// `..` components are rejected so a reported path cannot climb out after resolution.
pub(crate) fn resolve_prefix(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while fs::symlink_metadata(&existing).is_err() {
        rest.push(existing.file_name()?.to_os_string());
        existing = existing.parent()?.to_path_buf();
    }
    let mut resolved = existing.canonicalize().ok()?;
    for part in rest.into_iter().rev() {
        resolved.push(part);
    }
    Some(resolved)
}

/// Validates a session file reported by the extension against the pi agent `home`.
/// The file may not exist yet: pi writes it only after the first message.
#[must_use]
pub fn pi_session_file(home: &Path, reported: &Path) -> Option<PiSessionFile> {
    let sessions = home.canonicalize().ok()?.join("sessions");
    let path = resolve_prefix(reported)?;
    if path.parent()?.parent()? != sessions {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".jsonl")?;
    let (_, id) = stem.rsplit_once('_')?;
    let session_id = Uuid::parse_str(id).ok()?;
    if id != session_id.hyphenated().to_string() {
        return None;
    }
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() => None,
        Ok(_) | Err(_) => Some(PiSessionFile { session_id, path }),
    }
}

/// ADR0399: the pi agent directory a reported `<home>/sessions/<dir>/<file>` belongs to. The
/// home must already exist and hold a `sessions` directory; the file is validated as usual.
#[must_use]
pub fn pi_session_home(reported: &Path) -> Option<(PathBuf, PiSessionFile)> {
    let path = resolve_prefix(reported)?;
    let sessions = path.parent()?.parent()?;
    if sessions.file_name()? != "sessions" || !fs::metadata(sessions).ok()?.is_dir() {
        return None;
    }
    let home = sessions.parent()?.canonicalize().ok()?;
    let file = pi_session_file(&home, reported)?;
    Some((home, file))
}

/// Finds the one session file for `session_id` under `<home>/sessions/*/`, bounded.
#[must_use]
pub fn find_pi_session_file(home: &Path, session_id: Uuid) -> Option<PiSessionFile> {
    let sessions = home.canonicalize().ok()?.join("sessions");
    let suffix = format!("_{}.jsonl", session_id.hyphenated());
    let mut found = None;
    for directory in fs::read_dir(&sessions).ok()?.take(4096).flatten() {
        if !directory.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        for file in fs::read_dir(directory.path()).ok()?.take(65_536).flatten() {
            let name = file.file_name();
            if name.to_str().is_some_and(|name| name.ends_with(&suffix)) {
                if found.is_some() {
                    return None;
                }
                found = pi_session_file(home, &file.path());
            }
        }
    }
    found
}

pub(crate) fn bounded_text(text: &str, limit: usize) -> String {
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// User text is a string or text blocks; assistant text is its text blocks only.
pub(crate) fn message_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn entry_id(entry: &Value) -> Option<&str> {
    entry["id"].as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= MAX_ENTRY_ID
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Records of one session file: header, entries by ID, newest entry, name and last time.
struct Records {
    header: Value,
    entries: HashMap<String, Value>,
    leaf: Option<String>,
    name: Option<String>,
    updated_at: Option<String>,
}

fn parse_records(bytes: &[u8]) -> Result<Records, PiError> {
    let mut header: Option<Value> = None;
    let mut records = Records {
        header: Value::Null,
        entries: HashMap::new(),
        leaf: None,
        name: None,
        updated_at: None,
    };
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        // A partially written final line or a foreign record never breaks the rest.
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if header.is_none() {
            if record["type"] != "session" {
                return Err(PiError::InvalidHeader);
            }
            header = Some(record);
            continue;
        }
        let Some(id) = entry_id(&record).map(str::to_owned) else {
            continue;
        };
        if let Some(stamp) = record["timestamp"].as_str() {
            records.updated_at = Some(stamp.to_owned());
        }
        if record["type"] == "session_info" {
            records.name = record["name"]
                .as_str()
                .map(|n| bounded_text(n, 160))
                .filter(|n| !n.trim().is_empty());
        }
        records.leaf = Some(id.clone());
        records.entries.insert(id, record);
    }
    records.header = header.ok_or(PiError::InvalidHeader)?;
    Ok(records)
}

/// The current branch in chronological order: from the newest entry back along `parentId`.
fn current_branch(records: &Records) -> Vec<&Value> {
    let mut path = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = records.leaf.clone();
    while let Some(id) = cursor {
        if !seen.insert(id.clone()) {
            break;
        }
        let Some(entry) = records.entries.get(&id) else {
            break;
        };
        path.push(entry);
        cursor = entry["parentId"].as_str().map(str::to_owned);
    }
    path.reverse();
    path
}

/// Visible user/assistant text with error diagnostics; tool results and thinking are hidden.
fn branch_history(path: &[&Value]) -> (ConversationHistory, Option<String>, String) {
    let mut history = ConversationHistory {
        messages: Vec::new(),
        diagnostics: Vec::new(),
        truncated: false,
    };
    let mut error_detail = None;
    let mut preview = String::new();
    for entry in path.iter().filter(|entry| entry["type"] == "message") {
        let message = &entry["message"];
        let role = match message["role"].as_str() {
            Some("user") => ConversationRole::User,
            Some("assistant") => ConversationRole::Assistant,
            _ => continue,
        };
        let id = format!("pi-{}", entry_id(entry).unwrap_or_default());
        let recorded_at = entry["timestamp"].as_str().map(str::to_owned);
        let text = bounded_text(message_text(message).trim(), MAX_MESSAGE_BYTES);
        if role == ConversationRole::Assistant {
            error_detail = (message["stopReason"] == "error").then(|| {
                bounded_text(
                    message["errorMessage"].as_str().unwrap_or_default(),
                    MAX_ERROR_TEXT,
                )
            });
            if let Some(error) = error_detail.as_ref().filter(|e| !e.trim().is_empty()) {
                history.diagnostics.push(ConversationDiagnostic {
                    id: format!("diagnostic-{id}"),
                    kind: ConversationDiagnosticKind::Error,
                    text: error.clone(),
                    recorded_at: recorded_at.clone(),
                    native_turn_id: None,
                    after_message_id: history.messages.last().map(|m| m.id.clone()),
                });
            }
        }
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
    (
        history,
        error_detail.filter(|e| !e.trim().is_empty()),
        preview,
    )
}

/// Keeps the newest messages within the count and byte bounds.
pub(crate) fn bound_history(history: &mut ConversationHistory) {
    let excess = history.messages.len().saturating_sub(MAX_MESSAGES);
    if excess > 0 {
        history.messages.drain(..excess);
        history.truncated = true;
    }
    let mut total = history.messages.iter().map(|m| m.text.len()).sum::<usize>();
    let mut drop = 0;
    while total > MAX_HISTORY_BYTES && drop < history.messages.len() {
        total -= history.messages[drop].text.len();
        drop += 1;
    }
    if drop > 0 {
        history.messages.drain(..drop);
        history.truncated = true;
    }
    if history.truncated {
        // Diagnostics stay only next to a message that is still shown.
        let kept: HashSet<&str> = history.messages.iter().map(|m| m.id.as_str()).collect();
        history.diagnostics.retain(|d| {
            d.after_message_id
                .as_deref()
                .is_some_and(|id| kept.contains(id))
        });
    }
    history.diagnostics.truncate(64);
}

/// Reads the current branch of one session file, bounded and display-only.
/// # Errors
/// Fails closed on oversize, unreadable or mismatched files; malformed lines are skipped.
pub fn read_pi_session(file: &PiSessionFile) -> Result<PiTranscript, PiError> {
    let metadata = fs::symlink_metadata(&file.path).map_err(|_| PiError::Unreadable)?;
    if !metadata.is_file() {
        return Err(PiError::Unreadable);
    }
    if metadata.len() > MAX_SESSION_BYTES {
        return Err(PiError::TooLarge);
    }
    let bytes = fs::read(&file.path).map_err(|_| PiError::Unreadable)?;
    transcript(file, &bytes, false)
}

/// Like [`read_pi_session`], but only parses the newest records (ADR0574). The branch is walked
/// back from the newest entry until its parent lies outside them, and entry IDs do not depend on
/// the window, so a caller that needs older messages can fall back to the full read.
/// # Errors
/// Fails closed on unreadable or mismatched files; malformed lines are skipped.
pub fn read_recent_pi_session(file: &PiSessionFile) -> Result<PiTranscript, PiError> {
    let metadata = fs::symlink_metadata(&file.path).map_err(|_| PiError::Unreadable)?;
    if !metadata.is_file() {
        return Err(PiError::Unreadable);
    }
    let window = crate::jsonl::window(&file.path, crate::jsonl::RECENT_BUDGET)
        .map_err(|_| PiError::Unreadable)?;
    transcript(file, &window.bytes, window.truncated)
}

fn transcript(
    file: &PiSessionFile,
    bytes: &[u8],
    truncated: bool,
) -> Result<PiTranscript, PiError> {
    let records = parse_records(bytes)?;
    if records.header["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        != Some(file.session_id)
    {
        return Err(PiError::InvalidHeader);
    }
    let (mut history, error_detail, preview) = branch_history(&current_branch(&records));
    history.truncated = truncated;
    bound_history(&mut history);
    Ok(PiTranscript {
        working_directory: records.header["cwd"].as_str().map(PathBuf::from),
        created_at: records.header["timestamp"].as_str().map(str::to_owned),
        updated_at: records.updated_at,
        name: records.name,
        preview,
        latest_message_id: history.messages.last().map(|m| m.id.clone()),
        history,
        error_detail,
    })
}

/// ADR0582: a private copy of the current branch that ends with the turn of the reply `message`.
/// # Errors
/// Rejects unreadable or mismatched files, unknown replies and unfinished turns.
pub fn pi_branch_record(
    file: &PiSessionFile,
    message: &str,
    snapshot: Uuid,
) -> Result<crate::BranchRecord, crate::BranchError> {
    use crate::BranchError as E;
    let metadata = fs::symlink_metadata(&file.path).map_err(|_| E::Unavailable)?;
    if !metadata.is_file() || metadata.len() > MAX_SESSION_BYTES {
        return Err(E::Unavailable);
    }
    let bytes = fs::read(&file.path).map_err(|_| E::Unavailable)?;
    let records = parse_records(&bytes).map_err(|_| E::Unavailable)?;
    if records.header["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        != Some(file.session_id)
    {
        return Err(E::Unavailable);
    }
    crate::branch::pi_branch(
        &records.header,
        &current_branch(&records),
        message,
        snapshot,
    )
}

/// Visible messages of a private pi copy, shown until pi has written its own record (ADR0582).
#[must_use]
pub fn pi_branch_history(bytes: &[u8]) -> ConversationHistory {
    parse_records(bytes).map_or_else(
        |_| ConversationHistory::default(),
        |records| {
            let (mut history, _, _) = branch_history(&current_branch(&records));
            bound_history(&mut history);
            history
        },
    )
}

/// One page of the current branch, newest last (ADR0396). `before` is the id of the oldest
/// message already shown; the page holds up to `limit` messages before it, and `next_cursor`
/// names its own oldest message while older ones remain.
/// # Errors
/// `Unavailable` for unreadable, oversize or mismatched files; `StaleCursor` when `before` is no
/// longer on the current branch.
pub fn read_pi_history_page(
    file: &PiSessionFile,
    before: Option<&str>,
    limit: usize,
) -> Result<vibe_protocol::ConversationHistoryPage, crate::HistoryPageError> {
    use crate::HistoryPageError as E;
    let metadata = fs::symlink_metadata(&file.path).map_err(|_| E::Unavailable)?;
    if !metadata.is_file() || metadata.len() > MAX_SESSION_BYTES {
        return Err(E::Unavailable);
    }
    let bytes = fs::read(&file.path).map_err(|_| E::Unavailable)?;
    let records = parse_records(&bytes).map_err(|_| E::Unavailable)?;
    if records.header["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        != Some(file.session_id)
    {
        return Err(E::Unavailable);
    }
    let (full, _, _) = branch_history(&current_branch(&records));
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

fn hex(text: &str) -> String {
    use std::fmt::Write as _;
    text.bytes().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// The generated extension; placeholders are replaced with JSON-encoded values only.
const PI_EXTENSION_TEMPLATE: &str = r#"// Generated by Vibe Keeper (ADR0389, ADR0390, ADR0392). Reports pi lifecycle events, never message
// text, and runs only stop/continue commands from its own verified control helper.
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { readFileSync } from "node:fs";
const HELPER: string = __HELPER__;
const EVENT_ARGS: string[] = __EVENT_ARGS__;
const CONTROL_ARGS: string[] = __CONTROL_ARGS__;
const ROLE: string = __ROLE__;
const LAUNCH_EXTENSION: string = __LAUNCH_EXTENSION__;
let sequence = 0;
// ADR0398: the saved model configuration this pi was launched with (display only).
const MODEL_CONFIG: string | null = (() => {
  const args = process.argv;
  for (let index = 0; index + 1 < args.length; index += 1) {
    const match = (args[index] === "-e" || args[index] === "--extension") && /[\\/]pi-model-configs[\\/]([0-9a-f]{32})\.ts$/.exec(args[index + 1]);
    if (match) return match[1];
  }
  return null;
})();
export default function vibeKeeper(pi: any) {
  // ADR0392: a pi started by Vibe already loads the launch copy, so the global copy steps aside.
  if (ROLE === "global" && LAUNCH_EXTENSION.length > 0 && process.argv.includes(LAUNCH_EXTENSION)) return;
  let control: any;
  // Only interactive sessions report; `pi -p`, JSON mode and sub-agents are left alone.
  let interactive = false;
  const sessionFile = (ctx: any): string | undefined => {
    try {
      const file = ctx?.sessionManager?.getSessionFile?.();
      return typeof file === "string" && file.length > 0 ? file : undefined;
    } catch {
      return undefined;
    }
  };
  const send = (event: string, ctx: any, extra: Record<string, unknown> = {}) => {
    if (!interactive) return;
    try {
      const file = sessionFile(ctx);
      if (!file) return;
      sequence += 1;
      const payload = JSON.stringify({ event, seq: sequence, pid: process.pid, session_file: file, cwd: typeof ctx?.cwd === "string" ? ctx.cwd : process.cwd(), model_config: MODEL_CONFIG, ...extra });
      const child = spawn(HELPER, EVENT_ARGS, { stdio: ["pipe", "ignore", "ignore"], windowsHide: true });
      child.on("error", () => undefined);
      child.stdin?.on("error", () => undefined);
      child.stdin?.end(payload);
      child.unref();
    } catch {
      // Vibe Keeper is optional for pi.
    }
  };
  const stopControl = () => {
    const child = control;
    control = undefined;
    try {
      child?.stdin?.end();
      child?.kill();
    } catch {
      // Already gone.
    }
  };
  // One helper per session instance; a command runs only while this session is still current.
  const run = (ctx: any, file: string, command: any): string => {
    try {
      if (sessionFile(ctx) !== file) return "refused";
      if (command.kind === "abort" && !ctx.isIdle()) {
        ctx.abort();
        return "done";
      }
      if (command.kind === "message" && typeof command.text === "string" && ctx.isIdle() && !ctx.hasPendingMessages()) {
        // ADR0397: phone images arrive as private files; read them before anything is sent.
        const images: any[] = Array.isArray(command.images) ? command.images : [];
        const content = images.length === 0 ? command.text : [
          ...(command.text ? [{ type: "text", text: command.text }] : []),
          ...images.map((image: any) => ({ type: "image", data: readFileSync(String(image.path)).toString("base64"), mimeType: String(image.mime) })),
        ];
        const result = pi.sendUserMessage(content);
        if (result && typeof result.catch === "function") result.catch(() => undefined);
        return "done";
      }
    } catch {
      // Never retried; the Service treats this as not run.
    }
    return "refused";
  };
  // ADR0577: pi rejects an impossible compaction at once, so a short wait turns that into a refusal.
  const compact = (ctx: any, file: string, reply: (outcome: string) => void) => {
    let settled = false;
    const settle = (outcome: string) => {
      if (settled) return;
      settled = true;
      reply(outcome);
    };
    try {
      if (sessionFile(ctx) !== file || !ctx.isIdle() || ctx.hasPendingMessages()) return settle("refused");
      ctx.compact({ onComplete: () => settle("done"), onError: () => settle("refused") });
      setTimeout(() => settle("done"), 1000);
    } catch {
      settle("refused");
    }
  };
  const startControl = (ctx: any) => {
    stopControl();
    if (!interactive) return;
    const file = sessionFile(ctx);
    if (!file) return;
    try {
      const child = spawn(HELPER, CONTROL_ARGS, { stdio: ["pipe", "pipe", "ignore"], windowsHide: true });
      control = child;
      child.on("error", () => undefined);
      child.stdin?.on("error", () => undefined);
      child.stdin?.write(JSON.stringify({ pid: process.pid, session_file: file, cwd: typeof ctx?.cwd === "string" ? ctx.cwd : process.cwd(), model_config: MODEL_CONFIG }) + "\n");
      child.unref();
      child.stdin?.unref?.();
      child.stdout?.unref?.();
      createInterface({ input: child.stdout }).on("line", (line: string) => {
        let command: any;
        try {
          command = JSON.parse(line);
        } catch {
          return;
        }
        if (typeof command?.id !== "string") return;
        const reply = (outcome: string) => {
          try {
            child.stdin?.write(JSON.stringify({ ack: command.id, outcome }) + "\n");
          } catch {
            // The Service reports an unknown outcome.
          }
        };
        if (command.kind === "compact") compact(ctx, file, reply);
        else reply(run(ctx, file, command));
      });
    } catch {
      control = undefined;
    }
  };
  pi.on("session_start", (_event: any, ctx: any) => {
    interactive = ctx?.hasUI !== false;
    send("session_start", ctx);
    startControl(ctx);
  });
  pi.on("agent_start", (_event: any, ctx: any) => send("agent_start", ctx));
  pi.on("agent_end", (event: any, ctx: any) => {
    const messages: any[] = Array.isArray(event?.messages) ? event.messages : [];
    const last = [...messages].reverse().find((message) => message?.role === "assistant");
    send("agent_end", ctx, { stop_reason: typeof last?.stopReason === "string" ? last.stopReason : null });
  });
  pi.on("session_shutdown", (_event: any, ctx: any) => {
    stopControl();
    send("session_shutdown", ctx);
  });
}
"#;

/// TypeScript source of the per-launch Vibe extension loaded with `pi -e <file>` (ADR0389).
///
/// It spawns the bundled helper with fixed arguments (no shell) on four lifecycle events and
/// pipes a small JSON object: event, pi pid, session file, cwd, sequence and stop reason.
/// Message text, prompts and tool output are never read or sent. ADR0390 adds one control
/// helper per session that relays stop/continue commands and their receipts. Only sessions
/// with a UI report (ADR0392). Failures are ignored so pi never depends on Vibe Keeper.
/// # Errors
/// Rejects helper paths or endpoints that cannot be embedded safely.
pub fn pi_launch_extension(helper: &Path, endpoint: &str) -> Result<String, PiError> {
    extension_source(helper, endpoint, "launch", "", None)
}

/// Same as [`pi_launch_extension`], additionally passing the private presence-lock directory
/// to the control helper so Service restart discovers live pi sessions immediately (ADR0420).
/// # Errors
/// Rejects helper, endpoint, or presence-directory paths that cannot be embedded safely.
pub fn pi_launch_extension_with_presence(
    helper: &Path,
    endpoint: &str,
    presence_dir: &Path,
) -> Result<String, PiError> {
    extension_source(helper, endpoint, "launch", "", Some(presence_dir))
}

/// The global copy for `<agent>/extensions/` (ADR0392): identical, except that it registers
/// nothing in a pi whose arguments already load `launch_extension`.
/// # Errors
/// Rejects helper, endpoint or launch-extension paths that cannot be embedded safely.
pub fn pi_global_extension(
    helper: &Path,
    endpoint: &str,
    launch_extension: &Path,
) -> Result<String, PiError> {
    let launch = launch_extension.to_str().ok_or(PiError::InvalidPath)?;
    if !launch_extension.is_absolute() || launch.chars().any(char::is_control) {
        return Err(PiError::InvalidPath);
    }
    extension_source(helper, endpoint, "global", launch, None)
}

/// Same as [`pi_global_extension`], additionally passing the private presence-lock directory
/// to the control helper (ADR0420).
/// # Errors
/// Rejects helper, endpoint, launch-extension, or presence-directory paths that cannot be embedded.
pub fn pi_global_extension_with_presence(
    helper: &Path,
    endpoint: &str,
    launch_extension: &Path,
    presence_dir: &Path,
) -> Result<String, PiError> {
    let launch = launch_extension.to_str().ok_or(PiError::InvalidPath)?;
    if !launch_extension.is_absolute() || launch.chars().any(char::is_control) {
        return Err(PiError::InvalidPath);
    }
    extension_source(helper, endpoint, "global", launch, Some(presence_dir))
}

fn extension_source(
    helper: &Path,
    endpoint: &str,
    role: &str,
    launch_extension: &str,
    presence_dir: Option<&Path>,
) -> Result<String, PiError> {
    let helper = helper.to_str().ok_or(PiError::InvalidPath)?;
    if !Path::new(helper).is_absolute()
        || helper.chars().any(char::is_control)
        || endpoint.is_empty()
        || endpoint.chars().any(char::is_control)
    {
        return Err(PiError::InvalidPath);
    }
    let presence_hex = match presence_dir {
        Some(dir) => {
            let text = dir.to_str().ok_or(PiError::InvalidPath)?;
            if !dir.is_absolute() || text.is_empty() || text.chars().any(char::is_control) {
                return Err(PiError::InvalidPath);
            }
            Some(hex(text))
        }
        None => None,
    };
    let json = |value: &str| serde_json::to_string(value).map_err(|_| PiError::InvalidPath);
    let endpoint = hex(endpoint);
    let event_args = serde_json::to_string(&[
        PI_HOOK_COMMAND[0],
        PI_HOOK_COMMAND[1],
        "--service-endpoint-hex",
        &endpoint,
    ])
    .map_err(|_| PiError::InvalidPath)?;
    let mut control_list = vec![
        PI_CONTROL_COMMAND[0],
        PI_CONTROL_COMMAND[1],
        "--service-endpoint-hex",
        &endpoint,
    ];
    if let Some(dir_hex) = &presence_hex {
        control_list.push("--presence-dir-hex");
        control_list.push(dir_hex);
    }
    let control_args = serde_json::to_string(&control_list).map_err(|_| PiError::InvalidPath)?;
    Ok(fill(
        PI_EXTENSION_TEMPLATE,
        &[
            ("__EVENT_ARGS__", &event_args),
            ("__CONTROL_ARGS__", &control_args),
            ("__HELPER__", &json(helper)?),
            ("__ROLE__", &json(role)?),
            ("__LAUNCH_EXTENSION__", &json(launch_extension)?),
        ],
    ))
}

/// Replaces each placeholder of the template in one pass, so a value that happens to contain a
/// placeholder name (e.g. a path) is embedded verbatim and never expanded.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 512);
    let mut rest = template;
    while let Some((index, name, value)) = values
        .iter()
        .filter_map(|(name, value)| rest.find(name).map(|index| (index, *name, *value)))
        .min_by_key(|(index, ..)| *index)
    {
        out.push_str(&rest[..index]);
        out.push_str(value);
        rest = &rest[index + name.len()..];
    }
    out.push_str(rest);
    out
}

/// Writes the extension privately and atomically; unchanged content is left untouched.
/// # Errors
/// Rejects links or non-files at the target and reports I/O failures.
pub fn write_pi_launch_extension(path: &Path, source: &str) -> Result<(), PiError> {
    let parent = path.parent().ok_or(PiError::WriteExtension)?;
    fs::create_dir_all(parent).map_err(|_| PiError::WriteExtension)?;
    let directory = fs::symlink_metadata(parent).map_err(|_| PiError::WriteExtension)?;
    if directory.file_type().is_symlink() || !directory.is_dir() {
        return Err(PiError::WriteExtension);
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => return Err(PiError::WriteExtension),
        Ok(_) if fs::read_to_string(path).is_ok_and(|current| current == source) => return Ok(()),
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
        let mut file = options
            .open(&temporary)
            .map_err(|_| PiError::WriteExtension)?;
        file.write_all(source.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|_| PiError::WriteExtension)?;
        fs::rename(&temporary, path).map_err(|_| PiError::WriteExtension)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

mod global;
pub use global::{
    PI_GLOBAL_EXTENSION_FILE, PiGlobalError, PiGlobalExtensionState, install_pi_global_extension,
    pi_global_extension_path, pi_global_extension_state, remove_pi_global_extension,
};
mod continuation;
pub use continuation::{
    pi_continuation_fingerprint, pi_continuation_record, pi_fork_evidence, pi_version,
};

#[cfg(test)]
mod tests;
