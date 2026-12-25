//! ADR0582: agy conversations branched from another one, by agy itself (`/fork`) or for the phone.
//!
//! agy writes only the new steps to such a conversation's transcript; its own database names the
//! source conversation and the last step taken from it. The database is only read.
use super::{AgyTranscriptFile, expected_transcript, read_own_steps, title::decode_varint};
use crate::branch::{BranchError, BranchPoint};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// A branch of a branch of a branch … is followed this far back.
const MAX_LINEAGE: usize = 16;
const MAX_REFERENCE_BYTES: usize = 64 * 1024;
const LAST_STEP_FIELD: u64 = 2;
const SOURCE_FIELD: u64 = 6;
const MAX_ACP_LINE: u64 = 16 * 1024 * 1024;
/// A signed-in agy needed 8 seconds for its first answer about a conversation.
const ACP_TIMEOUT: Duration = Duration::from_secs(30);

/// `<home>/brain/<id>/.system_generated/logs/transcript_full.jsonl` → `<home>`.
fn home_of(file: &AgyTranscriptFile) -> Option<&Path> {
    file.path.ancestors().nth(5)
}

/// The transcript location of a conversation that has steps, even when all of them were taken
/// from the conversation it was branched from and nothing is written yet.
#[must_use]
pub fn find_agy_history_file(home: &Path, conversation_id: Uuid) -> Option<AgyTranscriptFile> {
    super::find_agy_transcript_file(home, conversation_id).or_else(|| {
        let file = AgyTranscriptFile {
            conversation_id,
            path: expected_transcript(home, conversation_id)?,
        };
        (std::fs::symlink_metadata(&file.path).is_err()
            && inherited_from(home, conversation_id).is_some())
        .then_some(file)
    })
}

/// The steps agy currently shows, without the ones a rewind replaced (ADR0560 rule 3).
pub(super) fn current_steps(steps: Vec<Value>) -> Vec<Value> {
    let mut current: Vec<Value> = Vec::with_capacity(steps.len());
    for step in steps {
        let Some(index) = step["step_index"].as_u64() else {
            continue;
        };
        while current
            .last()
            .is_some_and(|last| last["step_index"].as_u64() >= Some(index))
        {
            current.pop();
        }
        current.push(step);
    }
    current
}

/// Puts the steps taken from the source conversation in front of the written ones.
pub(super) fn with_inherited(file: &AgyTranscriptFile, own: Vec<Value>) -> Vec<Value> {
    if own
        .iter()
        .any(|step| step["step_index"].as_u64() == Some(0))
    {
        return own;
    }
    let Some(home) = home_of(file) else {
        return own;
    };
    let mut steps = inherited_steps(home, file.conversation_id, own.first(), MAX_LINEAGE);
    steps.extend(own);
    steps
}

/// The steps a branched conversation took from its source, as transcript lines; empty for any
/// other conversation. `own` is the transcript at `path`.
pub(super) fn inherited_lines(path: &Path, own: &[u8]) -> Vec<u8> {
    let steps = super::parse_steps(own);
    let written = steps.len();
    let Some(conversation_id) = path
        .ancestors()
        .nth(3)
        .and_then(|directory| directory.file_name()?.to_str())
        .and_then(|name| Uuid::parse_str(name).ok())
    else {
        return Vec::new();
    };
    let file = AgyTranscriptFile {
        conversation_id,
        path: path.to_path_buf(),
    };
    let all = with_inherited(&file, steps);
    all[..all.len() - written]
        .iter()
        .flat_map(|step| format!("{step}\n").into_bytes())
        .collect()
}

fn inherited_steps(
    home: &Path,
    conversation: Uuid,
    first_own: Option<&Value>,
    depth: usize,
) -> Vec<Value> {
    let Some((source, last_step)) = inherited_from(home, conversation).filter(|_| depth > 0) else {
        return Vec::new();
    };
    let written = super::find_agy_transcript_file(home, source)
        .and_then(|file| read_own_steps(&file).ok())
        .unwrap_or_default();
    let mut steps = if written
        .iter()
        .any(|step| step["step_index"].as_u64() == Some(0))
    {
        Vec::new()
    } else {
        inherited_steps(home, source, written.first(), depth - 1)
    };
    // What the source rewrote after the branch began is not part of the branch.
    let began = first_own.and_then(|step| step["created_at"].as_str());
    steps.extend(
        written
            .into_iter()
            .filter(|step| match (step["created_at"].as_str(), began) {
                (Some(at), Some(began)) => at <= began,
                _ => true,
            }),
    );
    let mut steps = current_steps(steps);
    steps.retain(|step| step["step_index"].as_u64() <= Some(last_step));
    steps
}

/// The conversation `conversation` was branched from and the last step it took from there.
fn inherited_from(home: &Path, conversation: Uuid) -> Option<(Uuid, u64)> {
    let path = home
        .canonicalize()
        .ok()?
        .join("conversations")
        .join(format!("{}.db", conversation.hyphenated()));
    if !std::fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let connection = open_read_only(&path)?;
    let mut statement = connection
        .prepare("SELECT data FROM parent_references WHERE length(data) <= ?1 ORDER BY idx DESC")
        .ok()?;
    let rows = statement
        .query_map([i64::try_from(MAX_REFERENCE_BYTES).ok()?], |row| {
            row.get::<_, Vec<u8>>(0)
        })
        .ok()?;
    // Rewinds of the conversation itself are listed too; they name the conversation as source.
    rows.filter_map(|row| decode_reference(&row.ok()?))
        .find(|(source, _)| *source != conversation)
}

/// Reading a closed WAL database normally would leave empty `-wal`/`-shm` files next to it.
fn open_read_only(path: &Path) -> Option<Connection> {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let connection = if Path::new(&wal).exists() {
        Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    } else {
        let mut uri = url::Url::from_file_path(path).ok()?;
        uri.set_query(Some("immutable=1"));
        Connection::open_with_flags(
            uri.as_str(),
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )
    }
    .ok()?;
    connection.busy_timeout(Duration::from_millis(200)).ok()?;
    Some(connection)
}

fn decode_reference(bytes: &[u8]) -> Option<(Uuid, u64)> {
    let mut cursor = 0;
    // A zero step is omitted on the wire.
    let mut last_step = 0;
    let mut source = None;
    while cursor < bytes.len() {
        let tag = decode_varint(bytes, &mut cursor)?;
        match tag & 7 {
            0 => {
                let value = decode_varint(bytes, &mut cursor)?;
                if tag >> 3 == LAST_STEP_FIELD {
                    last_step = value;
                }
            }
            2 => {
                let length = usize::try_from(decode_varint(bytes, &mut cursor)?).ok()?;
                let end = cursor.checked_add(length)?;
                let value = bytes.get(cursor..end)?;
                if tag >> 3 == SOURCE_FIELD {
                    source = Uuid::parse_str(std::str::from_utf8(value).ok()?).ok();
                }
                cursor = end;
            }
            _ => return None,
        }
    }
    Some((source?, last_step))
}

/// The last reply of the turn that contains `message`, as agy's own branch target.
///
/// # Errors
/// `ReplyMissing` when `message` is not a current visible reply.
pub fn agy_branch_point(
    file: &AgyTranscriptFile,
    message: &str,
) -> Result<BranchPoint, BranchError> {
    let steps = super::read_steps(file).map_err(|_| BranchError::Unavailable)?;
    let index = |step: &Value| step["step_index"].as_u64();
    let chosen = steps
        .iter()
        .position(|step| {
            step["type"] == "PLANNER_RESPONSE"
                && index(step).is_some_and(|index| message == format!("agy-{index}"))
        })
        .ok_or(BranchError::ReplyMissing)?;
    let next = steps[chosen..]
        .iter()
        .position(|step| step["type"] == "USER_INPUT")
        .map(|position| chosen + position);
    let last = steps[chosen..next.unwrap_or(steps.len())]
        .iter()
        .rfind(|step| step["type"] == "PLANNER_RESPONSE")
        .and_then(index)
        .ok_or(BranchError::ReplyMissing)?;
    Ok(BranchPoint {
        id: format!("step-{last}"),
        latest_turn: next.is_none(),
    })
}

/// A private `agy acp` process, ended when dropped. It opens no conversation and sends no prompt.
pub struct AgyBrancher {
    child: Child,
    input: Option<ChildStdin>,
    messages: mpsc::Receiver<Value>,
    sequence: u64,
}

impl AgyBrancher {
    /// Starts agy for `home` and requires its advertised branch capability.
    ///
    /// # Errors
    /// `Unavailable` when agy cannot start, does not answer or cannot branch.
    pub fn connect(executable: &Path, home: &Path, directory: &Path) -> Result<Self, BranchError> {
        let mut command = Command::new(executable);
        command
            .arg("acp")
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(user) = user_home(home) {
            command.env("HOME", &user).env("USERPROFILE", &user);
        }
        vibe_platform::configure_background_command(&mut command);
        let mut child = command.spawn().map_err(|_| BranchError::Unavailable)?;
        let input = child.stdin.take();
        let output = child.stdout.take();
        let (sender, messages) = mpsc::channel();
        // From here on a failure drops the brancher, which ends the process.
        let mut brancher = Self {
            child,
            input,
            messages,
            sequence: 0,
        };
        let output = output.ok_or(BranchError::Unavailable)?;
        std::thread::Builder::new()
            .name("vibe-agy-acp-output".to_owned())
            .spawn(move || {
                let mut reader = BufReader::new(output);
                loop {
                    let mut line = Vec::new();
                    let read = reader
                        .by_ref()
                        .take(MAX_ACP_LINE)
                        .read_until(b'\n', &mut line);
                    if !matches!(read, Ok(count) if count > 0) || !line.ends_with(b"\n") {
                        return;
                    }
                    if let Ok(message) = serde_json::from_slice(&line)
                        && sender.send(message).is_err()
                    {
                        return;
                    }
                }
            })
            .map_err(|_| BranchError::Unavailable)?;
        let answer = brancher
            .call(
                "initialize",
                &json!({"protocolVersion": 1, "clientCapabilities": {}}),
            )
            .map_err(|_| BranchError::Unavailable)?;
        if answer["result"]["agentCapabilities"]["sessionCapabilities"]["fork"].is_null() {
            return Err(BranchError::Unavailable);
        }
        Ok(brancher)
    }

    /// Creates the branch and returns the new conversation.
    ///
    /// # Errors
    /// `Unavailable` when agy refuses, `OutcomeUnknown` when its answer is missing or unusable.
    pub fn branch(
        &mut self,
        source: Uuid,
        directory: &Path,
        point: &BranchPoint,
    ) -> Result<Uuid, BranchError> {
        let answer = self.call(
            "session/fork",
            &json!({
                "sessionId": source,
                "cwd": directory,
                "mcpServers": [],
                "_meta": {"jetbrains": {"air": {"fork": {"messageId": point.id}}}}
            }),
        )?;
        if answer.get("error").is_some() {
            return Err(BranchError::Unavailable);
        }
        answer["result"]["sessionId"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .filter(|id| *id != source)
            .ok_or(BranchError::OutcomeUnknown)
    }

    fn call(&mut self, method: &str, params: &Value) -> Result<Value, BranchError> {
        self.sequence += 1;
        let id = self.sequence;
        let mut request =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        request.push('\n');
        self.input
            .as_mut()
            .ok_or(BranchError::OutcomeUnknown)?
            .write_all(request.as_bytes())
            .map_err(|_| BranchError::OutcomeUnknown)?;
        let deadline = Instant::now() + ACP_TIMEOUT;
        loop {
            let message = self
                .messages
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| BranchError::OutcomeUnknown)?;
            // Requests and notifications from agy are never answered.
            if message["id"] == id && message.get("method").is_none() {
                return Ok(message);
            }
        }
    }
}

impl Drop for AgyBrancher {
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// agy finds its data below the user's home directory and has no option for another place.
fn user_home(home: &Path) -> Option<PathBuf> {
    home.ends_with(Path::new(".gemini").join("antigravity-cli"))
        .then(|| home.ancestors().nth(2).map(Path::to_path_buf))
        .flatten()
}

#[cfg(test)]
#[path = "branch_tests.rs"]
mod tests;
