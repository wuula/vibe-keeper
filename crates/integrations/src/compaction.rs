//! ADR0577: native context compaction. The result is read only from records the tool appends
//! after the request; no message text is kept.
use crate::{LiveCodex, LiveCodexError};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use vibe_protocol::ToolKind;

/// Bytes a session may append while one compaction is watched.
const MAX_APPENDED: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionProgress {
    Running,
    Completed,
    /// The tool recorded that this compaction ended without compacting.
    Failed,
    /// The records can no longer prove what happened.
    Unknown,
}

/// Follows the records one session appends after this value was created.
#[derive(Debug)]
pub struct CompactionWatch {
    tool: ToolKind,
    files: Vec<(PathBuf, u64)>,
    /// The compaction's own start record was seen, so a following end record belongs to it.
    started: bool,
}

impl CompactionWatch {
    /// Pins the current end of every record file of `native` below the tool home.
    /// # Errors
    /// Fails when the session has no readable record file yet.
    pub fn in_home(tool: ToolKind, home: &Path, native: Uuid) -> io::Result<Self> {
        let (root, depth) = match tool {
            ToolKind::Claude => (home.join("projects"), 1),
            ToolKind::Codex => (home.join("sessions"), 3),
            ToolKind::Pi | ToolKind::Antigravity => {
                return Err(io::ErrorKind::Unsupported.into());
            }
        };
        let suffix = format!("{native}.jsonl");
        let mut files = Vec::new();
        let mut visited = 0;
        collect(&root, depth, &suffix, &mut visited, &mut files)?;
        Self::new(tool, files)
    }

    /// Pins the current end of one known record file.
    /// # Errors
    /// Fails when the file is missing or not a regular file.
    pub fn in_file(tool: ToolKind, file: PathBuf) -> io::Result<Self> {
        Self::new(tool, vec![file])
    }

    fn new(tool: ToolKind, paths: Vec<PathBuf>) -> io::Result<Self> {
        let files = paths
            .into_iter()
            .map(|path| {
                let metadata = fs::symlink_metadata(&path)?;
                if metadata.is_file() {
                    Ok((path, metadata.len()))
                } else {
                    Err(io::ErrorKind::InvalidData.into())
                }
            })
            .collect::<io::Result<Vec<_>>>()?;
        if files.is_empty() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(Self {
            tool,
            files,
            started: false,
        })
    }

    /// Reads newly completed records.
    pub fn poll(&mut self) -> CompactionProgress {
        for index in 0..self.files.len() {
            let (path, offset) = &self.files[index];
            let Ok(bytes) = appended(path, *offset) else {
                return CompactionProgress::Unknown;
            };
            // A partly written last line is read again next time.
            let complete = bytes
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |end| end + 1);
            self.files[index].1 += complete as u64;
            for line in bytes[..complete].split(|byte| *byte == b'\n') {
                let Ok(record) = serde_json::from_slice::<Value>(line) else {
                    continue;
                };
                let progress = self.classify(&record);
                if progress != CompactionProgress::Running {
                    return progress;
                }
            }
        }
        CompactionProgress::Running
    }

    fn classify(&mut self, record: &Value) -> CompactionProgress {
        use CompactionProgress::{Completed, Failed, Running, Unknown};
        let kind = record["type"].as_str().unwrap_or_default();
        match self.tool {
            ToolKind::Codex => match (kind, record["payload"]["type"].as_str()) {
                ("compacted", _) => Completed,
                ("event_msg", Some("task_started")) => {
                    self.started = true;
                    Running
                }
                ("event_msg", Some("task_complete" | "turn_aborted")) if self.started => Failed,
                _ => Running,
            },
            ToolKind::Pi if kind == "compaction" => Completed,
            ToolKind::Claude => {
                if kind == "system" && record["subtype"] == "compact_boundary" {
                    return Completed;
                }
                let text = record["message"]["content"]
                    .as_str()
                    .or_else(|| record["content"].as_str())
                    .unwrap_or_default()
                    .trim();
                if text.starts_with("<command-name>/compact</command-name>") {
                    self.started = true;
                } else if self.started && text.starts_with("<local-command-std") {
                    // A successful compaction writes its boundary before any command output.
                    return Failed;
                } else if kind == "user" && !text.starts_with('<') && text.ends_with("/compact") {
                    // An unsent draft was in the input box, so this went out as a message.
                    return Unknown;
                }
                Running
            }
            ToolKind::Pi | ToolKind::Antigravity => Running,
        }
    }
}

fn collect(
    directory: &Path,
    depth: usize,
    suffix: &str,
    visited: &mut usize,
    files: &mut Vec<PathBuf>,
) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        *visited += 1;
        if *visited > MAX_ENTRIES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // `file_type` does not follow links, so linked directories and files are skipped.
        let kind = entry.file_type()?;
        if kind.is_dir() && depth > 0 {
            collect(&entry.path(), depth - 1, suffix, visited, files)?;
        } else if kind.is_file() && entry.file_name().to_string_lossy().ends_with(suffix) {
            files.push(entry.path());
        }
    }
    Ok(())
}

fn appended(path: &Path, offset: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    if length < offset || length - offset > MAX_APPENDED {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(length - offset).read_to_end(&mut bytes)?;
    Ok(bytes)
}

impl LiveCodex {
    /// Starts one native compaction turn on an idle thread already prepared by `prepare_send`.
    /// # Errors
    /// A lost or malformed confirmation is unknown and must never be replayed.
    pub async fn compact(&self, thread: Uuid) -> Result<(), LiveCodexError> {
        let result = self
            .call("thread/compact/start", json!({"threadId":thread}))
            .await
            .map_err(|error| match error {
                LiveCodexError::Incompatible | LiveCodexError::Disconnected => {
                    LiveCodexError::OutcomeUnknown
                }
                error => error,
            })?;
        result
            .is_object()
            .then_some(())
            .ok_or(LiveCodexError::OutcomeUnknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_live::tests::{pair, read, send};
    use std::io::Write;

    fn follow(tool: ToolKind, records: &[Value]) -> CompactionProgress {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("record.jsonl");
        // An older compaction is before the pinned end and never counts.
        let old = json!([
            {"type":"compacted","payload":{}},
            {"type":"system","subtype":"compact_boundary"},
            {"type":"compaction"}
        ]);
        let mut file = File::create(&path).unwrap();
        for record in old.as_array().unwrap() {
            writeln!(file, "{record}").unwrap();
        }
        let mut watch = CompactionWatch::in_file(tool, path).unwrap();
        assert_eq!(watch.poll(), CompactionProgress::Running);
        for record in records {
            writeln!(file, "{record}").unwrap();
        }
        watch.poll()
    }

    #[test]
    fn codex_result_belongs_to_the_turn_started_after_the_request() {
        let event = |kind: &str| json!({"type":"event_msg","payload":{"type":kind}});
        let compacted = json!({"type":"compacted","payload":{"message":"PRIVATE"}});
        assert_eq!(
            follow(ToolKind::Codex, &[event("task_started"), compacted]),
            CompactionProgress::Completed
        );
        // A late end record of the previous turn proves nothing.
        assert_eq!(
            follow(ToolKind::Codex, &[event("task_complete")]),
            CompactionProgress::Running
        );
        for end in ["task_complete", "turn_aborted"] {
            assert_eq!(
                follow(ToolKind::Codex, &[event("task_started"), event(end)]),
                CompactionProgress::Failed
            );
        }
    }

    #[test]
    fn claude_and_pi_records_decide_the_result() {
        let user = |text: &str| json!({"type":"user","message":{"content":text}});
        let command = user("<command-name>/compact</command-name>\n<command-args></command-args>");
        assert_eq!(
            follow(
                ToolKind::Claude,
                &[
                    json!({"type":"system","subtype":"compact_boundary"}),
                    command.clone()
                ]
            ),
            CompactionProgress::Completed
        );
        let error = json!({"type":"system","subtype":"local_command",
            "content":"<local-command-stderr>Error: No messages to compact</local-command-stderr>"});
        assert_eq!(
            follow(ToolKind::Claude, &[command.clone(), error.clone()]),
            CompactionProgress::Failed
        );
        // Output of another command, or the command alone, proves nothing.
        assert_eq!(
            follow(ToolKind::Claude, &[error]),
            CompactionProgress::Running
        );
        assert_eq!(
            follow(ToolKind::Claude, &[command]),
            CompactionProgress::Running
        );
        assert_eq!(
            follow(ToolKind::Claude, &[user("my draft/compact")]),
            CompactionProgress::Unknown
        );
        assert_eq!(
            follow(ToolKind::Pi, &[json!({"type":"compaction"})]),
            CompactionProgress::Completed
        );
    }

    #[test]
    fn partial_lines_are_read_again_and_a_shortened_file_is_unknown() {
        let directory = tempfile::tempdir().unwrap();
        let native = Uuid::new_v4();
        let project = directory.path().join("projects/one");
        fs::create_dir_all(&project).unwrap();
        assert!(CompactionWatch::in_home(ToolKind::Claude, directory.path(), native).is_err());
        let path = project.join(format!("{native}.jsonl"));
        let mut file = File::create(&path).unwrap();
        writeln!(file, "{{}}").unwrap();
        let mut watch =
            CompactionWatch::in_home(ToolKind::Claude, directory.path(), native).unwrap();
        write!(file, "{{\"type\":\"system\",").unwrap();
        assert_eq!(watch.poll(), CompactionProgress::Running);
        writeln!(file, "\"subtype\":\"compact_boundary\"}}").unwrap();
        assert_eq!(watch.poll(), CompactionProgress::Completed);
        File::create(&path).unwrap();
        assert_eq!(watch.poll(), CompactionProgress::Unknown);
    }

    #[tokio::test]
    async fn codex_compaction_is_requested_once_and_needs_a_native_acknowledgement() {
        let thread = Uuid::new_v4();
        for (reply, expected) in [
            (json!({"result":{}}), Ok(())),
            (json!({"result":null}), Err(LiveCodexError::OutcomeUnknown)),
        ] {
            let (client, mut server) = pair().await;
            let (outcome, ()) = tokio::join!(client.compact(thread), async {
                let request = read(&mut server).await;
                assert_eq!(request["method"], "thread/compact/start");
                assert_eq!(request["params"], json!({"threadId":thread}));
                let mut message = reply;
                message["id"] = request["id"].clone();
                send(&mut server, message).await;
            });
            assert_eq!(outcome, expected);
        }
    }
}
