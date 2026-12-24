//! ADR0426: how the latest Claude turn ended, read only from Claude's own transcript tail.
//!
//! Claude 2.1.331 appends `system/turn_duration` when its internal turn end is `completed` (or
//! it waits on background work, which carries a pending count), writes API failures as
//! assistant records with `isApiErrorMessage`, and records a rejected approval as
//! `[Request interrupted by user…]`. An Escape before any output writes nothing. Anything else
//! leaves the turn open, so callers never invent a completion.
use std::path::{Path, PathBuf};

use serde_json::Value;
use uuid::Uuid;
use vibe_protocol::ToolSessionId;

use super::{ClaudeAdapter, ClaudeError, DiscoveryScope, collect_files, native_id_from_file};

/// Tail budget: the end markers are the last records of a turn.
const TAIL_BUDGET: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeTurnEndKind {
    Completed,
    Failed,
    Interrupted,
}

/// The latest ended turn and the native record that ended it (stable across restarts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeTurnEnd {
    pub kind: ClaudeTurnEndKind,
    pub record_id: String,
}

/// Applies records in order; a new prompt or further output reopens the turn.
#[derive(Default)]
pub(crate) struct TurnEndTracker {
    end: Option<ClaudeTurnEnd>,
}

impl TurnEndTracker {
    pub(crate) fn observe(&mut self, record: &Value) {
        if record["isSidechain"] == true {
            return;
        }
        // The record ID becomes part of a public turn identity: keep it short and plain.
        let id = record["uuid"]
            .as_str()
            .filter(|id| {
                (1..=64).contains(&id.len())
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
            .map(str::to_owned);
        match record["type"].as_str() {
            Some("user") => self.user(record, id),
            Some("assistant") => {
                self.end = if record["isApiErrorMessage"] == true {
                    id.map(|record_id| ClaudeTurnEnd {
                        kind: ClaudeTurnEndKind::Failed,
                        record_id,
                    })
                } else {
                    None
                };
            }
            Some("system") if record["subtype"] == "turn_duration" => {
                let pending = |key: &str| record[key].as_u64().unwrap_or(0) > 0;
                if self.end.is_none()
                    && !pending("pendingBackgroundAgentCount")
                    && !pending("pendingWorkflowCount")
                {
                    self.end = id.map(|record_id| ClaudeTurnEnd {
                        kind: ClaudeTurnEndKind::Completed,
                        record_id,
                    });
                }
            }
            _ => {}
        }
    }

    fn user(&mut self, record: &Value, id: Option<String>) {
        if record["isMeta"] == true || record["isCompactSummary"] == true {
            return;
        }
        let content = &record["message"]["content"];
        let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
        if blocks.iter().any(|block| block["type"] == "tool_result") {
            self.end = None;
            return;
        }
        let text = content.as_str().unwrap_or_else(|| {
            blocks
                .iter()
                .find_map(|block| (block["type"] == "text").then(|| block["text"].as_str()))
                .flatten()
                .unwrap_or_default()
        });
        if text.starts_with("[Request interrupted by user") {
            self.end = id.map(|record_id| ClaudeTurnEnd {
                kind: ClaudeTurnEndKind::Interrupted,
                record_id,
            });
        } else if !text.starts_with("<command-name>") && !text.starts_with("<local-command-") {
            self.end = None;
        }
    }

    pub(crate) fn finish(self) -> Option<ClaudeTurnEnd> {
        self.end
    }
}

impl ClaudeAdapter {
    /// Reads how the latest turn of this exact session ended. `None` means open or unknown.
    /// # Errors
    /// Rejects foreign homes, unsafe trees, ambiguous files and records of another session.
    pub fn native_turn_end(
        &self,
        id: &ToolSessionId,
    ) -> Result<Option<ClaudeTurnEnd>, ClaudeError> {
        if !self.owns_session(id) {
            return Err(ClaudeError::InvalidSession);
        }
        let native: Uuid = id
            .as_str()
            .rsplit(':')
            .next()
            .unwrap_or_default()
            .parse()
            .map_err(|_| ClaudeError::InvalidSession)?;
        let root = self.home.join("projects");
        let metadata = std::fs::symlink_metadata(&root).map_err(|_| ClaudeError::ReadState)?;
        if crate::is_unsafe_link(&metadata) || !metadata.is_dir() {
            return Err(ClaudeError::UnsafePath);
        }
        let (mut files, mut directories, mut visited) = (Vec::<PathBuf>::new(), Vec::new(), 0);
        collect_files(&root, 0, &mut visited, &mut files, &mut directories)?;
        files.retain(|file| {
            DiscoveryScope::History(id).selects(file) && native_id_from_file(file) == Some(native)
        });
        match files.as_slice() {
            [] => Ok(None),
            [file] => turn_end_of(file, native),
            _ => Err(ClaudeError::AmbiguousSession),
        }
    }
}

fn turn_end_of(path: &Path, native: Uuid) -> Result<Option<ClaudeTurnEnd>, ClaudeError> {
    let window = crate::jsonl::window(path, TAIL_BUDGET).map_err(|_| ClaudeError::ReadState)?;
    let mut tracker = TurnEndTracker::default();
    for line in window.bytes.split(|byte| *byte == b'\n') {
        // A partial last line is still being written: the turn is not settled yet.
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        super::validate_record_session(&record, native)?;
        tracker.observe(&record);
    }
    Ok(tracker.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn end(records: &[Value]) -> Option<ClaudeTurnEnd> {
        let mut tracker = TurnEndTracker::default();
        for record in records {
            tracker.observe(record);
        }
        tracker.finish()
    }

    fn prompt(id: &str) -> Value {
        json!({"type":"user","uuid":id,"message":{"role":"user","content":"probe"}})
    }

    fn assistant(id: &str) -> Value {
        json!({"type":"assistant","uuid":id,"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]}})
    }

    fn duration(id: &str) -> Value {
        json!({"type":"system","subtype":"turn_duration","uuid":id,"durationMs":10,"messageCount":2})
    }

    fn kind(records: &[Value]) -> Option<ClaudeTurnEndKind> {
        end(records).map(|end| end.kind)
    }

    #[test]
    fn a_turn_duration_after_a_normal_reply_is_a_completion_identified_by_its_record() {
        let records = [prompt("p1"), assistant("a1"), duration("d1")];
        assert_eq!(
            end(&records),
            Some(ClaudeTurnEnd {
                kind: ClaudeTurnEndKind::Completed,
                record_id: "d1".into()
            })
        );
        let tool = json!({"type":"user","uuid":"t1","message":{"content":[{"type":"tool_result","content":"x"}]}});
        let with_tool = [
            prompt("p1"),
            assistant("a1"),
            tool,
            assistant("a2"),
            duration("d2"),
        ];
        assert_eq!(kind(&with_tool), Some(ClaudeTurnEndKind::Completed));
    }

    #[test]
    fn open_turns_escape_without_output_and_background_waits_are_never_completions() {
        assert_eq!(
            kind(&[prompt("p1")]),
            None,
            "Escape while thinking writes nothing"
        );
        assert_eq!(
            kind(&[prompt("p1"), assistant("a1")]),
            None,
            "reply without end marker"
        );
        let older = [prompt("p1"), assistant("a1"), duration("d1"), prompt("p2")];
        assert_eq!(
            kind(&older),
            None,
            "a previous turn's end never covers a new prompt"
        );
        let mut background = duration("d1");
        background["pendingBackgroundAgentCount"] = json!(1);
        assert_eq!(kind(&[prompt("p1"), assistant("a1"), background]), None);
        let mut workflow = duration("d1");
        workflow["pendingWorkflowCount"] = json!(2);
        assert_eq!(kind(&[prompt("p1"), assistant("a1"), workflow]), None);
        let mut nameless = duration("d1");
        nameless.as_object_mut().unwrap().remove("uuid");
        assert_eq!(kind(&[prompt("p1"), nameless]), None);
        let unsafe_id = duration("d1:x");
        assert_eq!(
            kind(&[prompt("p1"), unsafe_id]),
            None,
            "IDs are bounded and plain"
        );
    }

    #[test]
    fn api_errors_fail_and_interrupts_stay_ended_even_if_a_duration_follows() {
        let error = json!({"type":"assistant","uuid":"e1","isApiErrorMessage":true,"error":"rate_limit",
            "message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error"}]}});
        assert_eq!(
            kind(&[prompt("p1"), error.clone()]),
            Some(ClaudeTurnEndKind::Failed)
        );
        assert_eq!(
            kind(&[prompt("p1"), error, duration("d1")]),
            Some(ClaudeTurnEndKind::Failed)
        );
        let rejected = json!({"type":"user","uuid":"i1","message":{"content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}});
        let tool = json!({"type":"user","uuid":"t1","message":{"content":[{"type":"tool_result","is_error":true,"content":"x"}]}});
        let records = [prompt("p1"), tool, rejected, duration("d1")];
        assert_eq!(kind(&records), Some(ClaudeTurnEndKind::Interrupted));
        let plain = json!({"type":"user","uuid":"i2","message":{"content":"[Request interrupted by user]"}});
        assert_eq!(
            kind(&[prompt("p1"), plain]),
            Some(ClaudeTurnEndKind::Interrupted)
        );
    }

    #[test]
    fn local_commands_meta_compaction_and_sidechains_never_reopen_an_ended_turn() {
        let base = [prompt("p1"), assistant("a1"), duration("d1")];
        for extra in [
            json!({"type":"user","uuid":"m1","isMeta":true,"message":{"content":"<local-command-caveat>x"}}),
            json!({"type":"user","uuid":"c1","message":{"content":"<command-name>/config</command-name>"}}),
            json!({"type":"user","uuid":"c2","message":{"content":"<local-command-stdout>x</local-command-stdout>"}}),
            json!({"type":"user","uuid":"s1","isCompactSummary":true,"message":{"content":"summary"}}),
            json!({"type":"assistant","uuid":"s2","isSidechain":true,"message":{"content":[]}}),
            json!({"type":"system","subtype":"local_command","uuid":"s3"}),
        ] {
            let mut records = base.to_vec();
            records.push(extra.clone());
            assert_eq!(
                kind(&records),
                Some(ClaudeTurnEndKind::Completed),
                "{extra}"
            );
        }
        let notification = json!({"type":"user","uuid":"n1","origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification>done</task-notification>"}});
        let mut records = base.to_vec();
        records.push(notification);
        assert_eq!(
            kind(&records),
            None,
            "a background notification starts a new turn"
        );
    }

    #[test]
    fn the_adapter_reads_only_the_exact_session_tail_and_rejects_foreign_records() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap();
        let adapter = ClaudeAdapter::new(std::env::current_exe().unwrap(), &home).unwrap();
        let native = Uuid::new_v4();
        let id = ToolSessionId::parse(format!(
            "claude:{}:{native}",
            crate::session_home_digest(&home)
        ))
        .unwrap();
        let projects = home.join("projects").join("work");
        std::fs::create_dir_all(&projects).unwrap();
        assert_eq!(
            adapter.native_turn_end(&id).unwrap(),
            None,
            "no transcript yet"
        );
        let path = projects.join(format!("{native}.jsonl"));
        let line = |mut record: Value| {
            record["sessionId"] = json!(native);
            format!("{record}\n")
        };
        let body = [prompt("p1"), assistant("a1"), duration("d1")]
            .into_iter()
            .map(line)
            .collect::<String>();
        std::fs::write(&path, &body).unwrap();
        assert_eq!(
            adapter
                .native_turn_end(&id)
                .unwrap()
                .map(|end| end.record_id),
            Some("d1".into())
        );
        std::fs::write(&path, format!("{body}{{\"type\":\"user\",\"uuid\":\"p2\"")).unwrap();
        assert_eq!(
            adapter.native_turn_end(&id).unwrap().map(|end| end.kind),
            Some(ClaudeTurnEndKind::Completed),
            "an unfinished trailing write is ignored"
        );
        let mut foreign = prompt("p3");
        foreign["sessionId"] = json!(Uuid::new_v4());
        std::fs::write(&path, format!("{body}{foreign}\n")).unwrap();
        assert_eq!(
            adapter.native_turn_end(&id),
            Err(ClaudeError::InvalidSession)
        );
        let other = ToolSessionId::parse(format!("claude:000000000000:{native}")).unwrap();
        assert_eq!(
            adapter.native_turn_end(&other),
            Err(ClaudeError::InvalidSession)
        );
    }
}
