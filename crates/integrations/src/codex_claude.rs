//! One-time visible context import. The target remains the stock interactive Claude CLI.
use crate::pi_import::Selected;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use uuid::Uuid;
use vibe_protocol::ContinuationFailure as ImportFailure;

mod input;

const MAX_BYTES: usize = 16 * 1024 * 1024;
fn unavailable() -> ImportFailure {
    ImportFailure::HistoryIncomplete
}

/// Largest native source record read for a cross-tool import; the snapshot keeps `MAX_BYTES`.
pub(crate) const MAX_SOURCE_BYTES: usize = 64 * 1024 * 1024;

/// ADR0563: attachments are named where they appeared, never copied and never silently lost.
pub(crate) fn attachment_note(kind: &str) -> String {
    format!("Historical attachment (reference only, not imported): {kind}")
}

/// Converts a complete, resolved Codex record to a private Claude resume snapshot.
/// Historical tools are text, never executable Claude tool blocks or permissions.
/// ADR0563: the selection is the context Codex itself still uses, so a compaction replaces what
/// it summarised and rolled-back turns are dropped.
/// # Errors
/// Rejects incomplete or unknown records and unresolved ancestry.
pub fn codex_claude_snapshot(
    raw: &[u8],
    source: Uuid,
    directory: &Path,
    version: &str,
) -> Result<Vec<u8>, ImportFailure> {
    if raw.len() > MAX_SOURCE_BYTES {
        return Err(ImportFailure::HistoryTooLarge);
    }
    if source.is_nil() || !raw.ends_with(b"\n") {
        return Err(unavailable());
    }
    let mut records = raw.split(|b| *b == b'\n').filter(|l| !l.is_empty());
    let header: Value = serde_json::from_slice(records.next().ok_or_else(unavailable)?)
        .map_err(|_| unavailable())?;
    if header["type"] != "session_meta"
        || header["payload"]["id"].as_str() != Some(source.to_string().as_str())
        || !header["payload"]["history_base"].is_null()
    {
        return Err(unavailable());
    }
    let mut context = CodexContext {
        user_ids: input::user_message_ids(records.clone())?,
        ..CodexContext::default()
    };
    for line in records {
        let record: Value = serde_json::from_slice(line).map_err(|_| unavailable())?;
        let payload = &record["payload"];
        let timestamp = || record["timestamp"].as_str().ok_or_else(unavailable);
        match record["type"].as_str() {
            Some("response_item") => context.push(payload, timestamp()?)?,
            Some("compacted") => context.compact(payload, timestamp()?)?,
            Some("event_msg") if payload["type"] == "thread_rolled_back" => {
                context.roll_back(payload)?;
            }
            _ => {}
        }
    }
    if !context.visible {
        return Err(unavailable());
    }
    let mut writer = SnapshotWriter::new(source, directory, version, "codex");
    for message in context.selected {
        writer.write(
            message.role,
            &message.text,
            &json!(message.timestamp),
            message.background,
        )?;
    }
    if writer.output.is_empty() {
        return Err(unavailable());
    }
    Ok(writer.output)
}

/// The context Codex would send next, as visible text.
#[derive(Default)]
struct CodexContext {
    selected: Vec<Selected>,
    /// Where each user turn starts in `selected`.
    turns: Vec<usize>,
    calls: HashMap<String, String>,
    user_ids: HashSet<String>,
    visible: bool,
}

impl CodexContext {
    fn add(&mut self, role: &'static str, text: String, timestamp: &str, background: bool) {
        if !text.trim().is_empty() {
            self.selected.push(Selected {
                role,
                text,
                timestamp: timestamp.to_owned(),
                background,
            });
        }
    }

    fn push(&mut self, item: &Value, timestamp: &str) -> Result<(), ImportFailure> {
        let (role, text) = match item["type"].as_str() {
            Some("message") => return self.message(item, timestamp),
            Some("function_call" | "custom_tool_call") => {
                let id = item["call_id"].as_str().ok_or_else(unavailable)?;
                let name = item["name"].as_str().ok_or_else(unavailable)?;
                self.calls.insert(id.to_owned(), name.to_owned());
                let input = item
                    .get("arguments")
                    .or_else(|| item.get("input"))
                    .ok_or_else(unavailable)?;
                (
                    "assistant",
                    format!(
                        "Historical Codex tool call (reference only): {name}\n{}",
                        display(input)
                    ),
                )
            }
            Some("function_call_output" | "custom_tool_call_output") => {
                let id = item["call_id"].as_str().ok_or_else(unavailable)?;
                // Compaction or a rollback may have removed the call itself.
                let name = self.calls.remove(id).unwrap_or_else(|| "unknown".into());
                let result = item.get("output").ok_or_else(unavailable)?;
                (
                    "user",
                    format!(
                        "Historical Codex tool result (reference only): {name}\n{}",
                        tool_result(result)?
                    ),
                )
            }
            Some(kind @ ("web_search_call" | "local_shell_call")) => (
                "assistant",
                format!(
                    "Historical Codex {} (reference only):\n{}",
                    if kind == "web_search_call" {
                        "web search"
                    } else {
                        "shell call"
                    },
                    display(&item["action"])
                ),
            ),
            Some("tool_search_call") => (
                "assistant",
                format!(
                    "Historical Codex tool search (reference only):\n{}",
                    display(&item["arguments"])
                ),
            ),
            Some("image_generation_call") => ("assistant", attachment_note("generated image")),
            Some("agent_message") => ("user", agent_message(item)?),
            // Hidden reasoning, opaque compaction state and tool definitions never move.
            Some(
                "reasoning" | "compaction" | "compaction_summary" | "context_compaction"
                | "additional_tools" | "tool_search_output",
            ) => return Ok(()),
            _ => return Err(unavailable()),
        };
        self.add(role, text, timestamp, false);
        Ok(())
    }

    fn message(&mut self, item: &Value, timestamp: &str) -> Result<(), ImportFailure> {
        let role = item["role"].as_str().ok_or_else(unavailable)?;
        if !matches!(role, "user" | "assistant") || crate::history_text::internal_message(item) {
            return Ok(());
        }
        let text = block_text(&item["content"])?;
        if role == "assistant" {
            self.visible |= !text.trim().is_empty();
            self.add("assistant", text, timestamp, false);
            return Ok(());
        }
        let actual_input = item["id"]
            .as_str()
            .is_some_and(|id| self.user_ids.contains(id));
        let start = self.selected.len();
        let mut spoken = false;
        for segment in input::segments(&text, actual_input)? {
            spoken |= !segment.background && !segment.text.trim().is_empty();
            self.add(
                "user",
                segment.text.to_owned(),
                timestamp,
                segment.background,
            );
        }
        if spoken {
            self.turns.push(start);
            self.visible = true;
        }
        Ok(())
    }

    /// Codex continues from `replacement_history`, whose last entry carries the summary.
    fn compact(&mut self, payload: &Value, timestamp: &str) -> Result<(), ImportFailure> {
        let summary = payload["message"].as_str().unwrap_or_default().trim();
        if summary.is_empty() {
            // An opaque (provider-side) summary cannot be read; the original turns still can.
            return Ok(());
        }
        if let Some(history) = payload["replacement_history"].as_array() {
            self.selected.clear();
            self.turns.clear();
            self.calls.clear();
            for item in history {
                let kept = (self.selected.len(), self.turns.len());
                // Compaction clips long messages, which can leave a native envelope unclosed.
                if self.push(item, timestamp).is_err() {
                    if item["type"] != "message" {
                        return Err(unavailable());
                    }
                    self.selected.truncate(kept.0);
                    self.turns.truncate(kept.1);
                }
            }
        }
        if !self.selected.iter().any(|m| m.text.contains(summary)) {
            self.add(
                "user",
                format!("Historical Codex context summary (reference only):\n{summary}"),
                timestamp,
                false,
            );
        }
        self.visible = true;
        Ok(())
    }

    fn roll_back(&mut self, payload: &Value) -> Result<(), ImportFailure> {
        let count = payload["num_turns"]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .ok_or_else(unavailable)?;
        let keep = self.turns.len().saturating_sub(count);
        if let Some(start) = self.turns.get(keep).copied() {
            self.selected.truncate(start);
            self.turns.truncate(keep);
        }
        self.visible = self.selected.iter().any(|m| !m.background);
        Ok(())
    }
}

/// A message between Codex agents; its encrypted part is unreadable and stays behind.
fn agent_message(item: &Value) -> Result<String, ImportFailure> {
    let blocks = item["content"].as_array().ok_or_else(unavailable)?;
    let text: Vec<_> = blocks.iter().filter_map(|b| b["text"].as_str()).collect();
    Ok(format!(
        "Historical Codex agent message (reference only): {} to {}\n{}",
        item["author"].as_str().unwrap_or("unknown"),
        item["recipient"].as_str().unwrap_or("unknown"),
        text.join("\n")
    ))
}

/// Text blocks joined by lines, with a note in place of every image or file.
fn block_text(content: &Value) -> Result<String, ImportFailure> {
    content
        .as_array()
        .ok_or_else(unavailable)?
        .iter()
        .map(|block| match block["type"].as_str() {
            Some("input_text" | "output_text") => block["text"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(unavailable),
            Some("input_image" | "image") => Ok(attachment_note("image")),
            Some("input_file" | "file") => Ok(attachment_note("file")),
            _ => Err(unavailable()),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join("\n"))
}
/// Writes private Claude resume records; `tool` names the source in the import marker.
pub(crate) struct SnapshotWriter<'a> {
    pub(crate) output: Vec<u8>,
    parent: Value,
    source: Uuid,
    directory: &'a Path,
    version: &'a str,
    tool: &'static str,
}

impl<'a> SnapshotWriter<'a> {
    pub(crate) const fn new(
        source: Uuid,
        directory: &'a Path,
        version: &'a str,
        tool: &'static str,
    ) -> Self {
        Self {
            output: Vec::new(),
            parent: Value::Null,
            source,
            directory,
            version,
            tool,
        }
    }

    pub(crate) fn write(
        &mut self,
        role: &str,
        text: &str,
        timestamp: &Value,
        background: bool,
    ) -> Result<(), ImportFailure> {
        if text.trim().is_empty() {
            return Ok(());
        }
        let id = Uuid::new_v4().to_string();
        let mut message = json!({"role":role,"content":[{"type":"text","text":text}]});
        if role == "assistant" {
            message["id"] = json!(format!("msg_{}", id.replace('-', "")));
            message["type"] = json!("message");
            message["model"] = json!(format!("imported-{}-context", self.tool));
            message["stop_reason"] = json!("end_turn");
            message["stop_sequence"] = Value::Null;
            message["usage"] = json!({"input_tokens":0,"output_tokens":0});
        }
        let mut record = json!({"type":role,"uuid":id,"parentUuid":self.parent,"sessionId":self.source,
        "cwd":self.directory,"timestamp":timestamp,"version":self.version,"isSidechain":false,
        "userType":"external","message":message,
        "vibeContextImport":{"sourceTool":self.tool,"sourceSessionId":self.source}});
        if background {
            record["isMeta"] = json!(true);
        }
        serde_json::to_writer(&mut self.output, &record).map_err(|_| unavailable())?;
        self.output.push(b'\n');
        self.parent = json!(id);
        if self.output.len() > MAX_BYTES {
            return Err(ImportFailure::HistoryTooLarge);
        }
        Ok(())
    }
}
fn tool_result(result: &Value) -> Result<String, ImportFailure> {
    if result.is_array() {
        block_text(result)
    } else {
        Ok(display(result))
    }
}
fn display(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// Requires the exact imported UUIDs and message contents in a separately authenticated target.
#[must_use]
pub fn codex_claude_import_evidence(
    source: Uuid,
    target: Uuid,
    snapshot: &[u8],
    fork: &[u8],
) -> bool {
    claude_import_evidence("codex", source, target, snapshot, fork)
}

pub(crate) fn claude_import_evidence(
    tool: &str,
    source: Uuid,
    target: Uuid,
    snapshot: &[u8],
    fork: &[u8],
) -> bool {
    if source.is_nil()
        || target.is_nil()
        || source == target
        || snapshot.len() > MAX_BYTES
        || fork.len() > MAX_BYTES
    {
        return false;
    }
    let parse = |bytes: &[u8]| -> Option<Vec<Value>> {
        if !bytes.ends_with(b"\n") {
            return None;
        }
        bytes
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(serde_json::from_slice)
            .collect::<Result<_, _>>()
            .ok()
    };
    let (Some(original), Some(actual)) = (parse(snapshot), parse(fork)) else {
        return false;
    };
    let mut actual_by_id = HashMap::new();
    for record in &actual {
        if let Some(id) = record["uuid"].as_str()
            && actual_by_id.insert(id, record).is_some()
        {
            return false;
        }
    }
    !original.is_empty()
        && original.iter().all(|r| {
            r["vibeContextImport"]["sourceTool"] == tool
                && r["vibeContextImport"]["sourceSessionId"].as_str()
                    == Some(source.to_string().as_str())
                && matches!(r["type"].as_str(), Some("user" | "assistant"))
                && r["uuid"]
                    .as_str()
                    .and_then(|id| actual_by_id.get(id))
                    .is_some_and(|a| {
                        a["message"] == r["message"]
                            && (a["isMeta"] == true) == (r["isMeta"] == true)
                            && a["sessionId"].as_str() == Some(target.to_string().as_str())
                    })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn encode(lines: &[Value]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for r in lines {
            serde_json::to_writer(&mut bytes, r).unwrap();
            bytes.push(b'\n');
        }
        bytes
    }
    fn source(items: &[Value]) -> (Uuid, Vec<u8>) {
        let id = Uuid::new_v4();
        let mut lines = vec![json!({"type":"session_meta","payload":{"id":id}})];
        lines.extend(items.iter().map(
            |p| json!({"type":"response_item","timestamp":"2026-11-08T00:00:00Z","payload":p}),
        ));
        (id, encode(&lines))
    }
    fn message() -> Value {
        json!({"type":"message","role":"user","content":[{"type":"input_text","text":"任务中文"}]})
    }
    fn user_text(text: &str) -> Value {
        json!({"type":"message","role":"user","content":[{"type":"input_text","text":text}]})
    }

    #[test]
    fn hi_import_hides_project_rules_and_omits_old_environment_and_plugin_catalog() {
        let (id, raw) = source(&[
            user_text(
                "# AGENTS.md instructions for /project\n\n<INSTRUCTIONS>\nPROJECT_RULE\n</INSTRUCTIONS>\n<environment_context>OLD_PERMISSIONS</environment_context>\n<recommended_plugins>OLD_PLUGIN_CATALOG</recommended_plugins>\nhi",
            ),
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"hello"}]}),
            json!({"type":"message","role":"assistant","channel":"analysis","content":[{"type":"output_text","text":"PRIVATE_ANALYSIS"}]}),
        ]);
        for version in ["2.1.316", "2.1.319", "2.1.317", "9.0.0", "2.2.0-beta", ""] {
            let snapshot = codex_claude_snapshot(&raw, id, Path::new("/project"), version).unwrap();
            let rows: Vec<Value> = snapshot
                .split(|b| *b == b'\n')
                .filter(|l| !l.is_empty())
                .map(|line| serde_json::from_slice(line).unwrap())
                .collect();
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().all(|entry| entry["version"] == version));
            assert_eq!(rows[0]["isMeta"], true);
            assert!(
                rows[0]["message"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("PROJECT_RULE")
            );
            assert_eq!(
                rows[1]["message"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .trim(),
                "hi"
            );
            assert_ne!(rows[1]["isMeta"], true);
            assert_eq!(rows[2]["message"]["content"][0]["text"], "hello");
            for pair in rows.windows(2) {
                assert_eq!(pair[1]["parentUuid"], pair[0]["uuid"]);
            }
            let text = String::from_utf8(snapshot).unwrap();
            for excluded in ["OLD_PERMISSIONS", "OLD_PLUGIN_CATALOG", "PRIVATE_ANALYSIS"] {
                assert!(!text.contains(excluded));
            }
        }
    }

    #[test]
    fn preserves_quoted_code_prose_and_native_user_input_even_if_it_looks_like_an_envelope() {
        let literal = "<environment_context>this is my literal question</environment_context>";
        let mut literal_input = user_text(literal);
        literal_input["id"] = json!("human-item-id");
        let quoted = "```xml\n<environment_context>keep this example</environment_context>\n```";
        let prose = "请解释 AGENTS.md 和 <environment_context> 标签";
        let (id, mut raw) = source(&[literal_input, user_text(quoted), user_text(prose)]);
        raw.extend(encode(&[json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","id":"human-item-id"}}})]));
        let snapshot = codex_claude_snapshot(&raw, id, Path::new("/project"), "2.1.316").unwrap();
        let rows: Vec<Value> = snapshot
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        for (row, expected) in rows.iter().zip([literal, quoted, prose]) {
            assert_ne!(row["isMeta"], true);
            assert_eq!(row["message"]["content"][0]["text"], expected);
        }
    }

    #[test]
    fn refuses_malformed_envelopes_background_only_and_tampered_background_classification() {
        for text in [
            "<environment_context>incomplete",
            "# AGENTS.md instructions\n<INSTRUCTIONS>incomplete",
            "<recommended_plugins>incomplete",
            "<user_instructions>incomplete",
            "<user_instructions>only rules</user_instructions>",
            "<environment_context>only environment</environment_context>",
        ] {
            let (id, raw) = source(&[user_text(text)]);
            assert!(codex_claude_snapshot(&raw, id, Path::new("/project"), "2.1.316").is_err());
        }
        let (id, raw) = source(&[user_text(
            "<user_instructions>project rules</user_instructions>\nhi",
        )]);
        let snapshot = codex_claude_snapshot(&raw, id, Path::new("/project"), "2.1.316").unwrap();
        let target = Uuid::new_v4();
        let mut actual: Vec<Value> = snapshot
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|line| {
                let mut entry: Value = serde_json::from_slice(line).unwrap();
                entry["sessionId"] = json!(target);
                entry
            })
            .collect();
        assert!(codex_claude_import_evidence(
            id,
            target,
            &snapshot,
            &encode(&actual)
        ));
        actual[0]["isMeta"] = json!(false);
        assert!(!codex_claude_import_evidence(
            id,
            target,
            &snapshot,
            &encode(&actual)
        ));
    }
    #[test]
    fn imports_visible_context_and_tools_without_native_permissions_or_hidden_state() {
        let (id, raw) = source(&[
            message(),
            json!({"type":"reasoning","encrypted_content":"secret-hidden"}),
            json!({"type":"message","role":"developer","content":[]}),
            json!({"type":"function_call","call_id":"c","name":"shell_command","arguments":"pwd"}),
            json!({"type":"function_call_output","call_id":"c","output":"/project"}),
        ]);
        let snapshot = codex_claude_snapshot(&raw, id, Path::new("/project"), "2.1.316").unwrap();
        let text = String::from_utf8(snapshot.clone()).unwrap();
        assert!(
            text.contains("任务中文")
                && text.contains("shell_command")
                && text.contains("/project")
        );
        assert!(
            !text.contains("secret-hidden")
                && !text.contains("tool_use")
                && !text.contains("allowedTools")
        );
        let target = Uuid::new_v4();
        let actual = encode(
            &text
                .lines()
                .map(|l| {
                    let mut r: Value = serde_json::from_str(l).unwrap();
                    r["sessionId"] = json!(target);
                    r
                })
                .collect::<Vec<_>>(),
        );
        assert!(codex_claude_import_evidence(id, target, &snapshot, &actual));
        assert!(!codex_claude_import_evidence(
            Uuid::new_v4(),
            target,
            &snapshot,
            &actual
        ));
        assert!(!codex_claude_import_evidence(
            id,
            target,
            &snapshot,
            &actual[..actual.len() - 1]
        ));
        let changed = String::from_utf8(actual)
            .unwrap()
            .replace("任务中文", "changed");
        assert!(!codex_claude_import_evidence(
            id,
            target,
            &snapshot,
            changed.as_bytes()
        ));
    }
    #[test]
    fn a_compaction_replaces_what_it_summarised_and_rollbacks_drop_turns() {
        let user =
            |text: &str| json!({"type":"response_item","timestamp":"t","payload":user_text(text)});
        let event =
            |kind: &str, payload: Value| json!({"type":kind,"timestamp":"t","payload":payload});
        let roll_back = |turns: u64| {
            event(
                "event_msg",
                json!({"type":"thread_rolled_back","num_turns":turns}),
            )
        };
        let build = |lines: &[Value]| {
            let id = Uuid::new_v4();
            let mut all = vec![json!({"type":"session_meta","payload":{"id":id}})];
            all.extend_from_slice(lines);
            codex_claude_snapshot(&encode(&all), id, Path::new("/p"), "2")
                .map(|bytes| String::from_utf8(bytes).unwrap())
        };
        let compacted = event(
            "compacted",
            json!({"message":"THE_SUMMARY","replacement_history":[
            {"type":"additional_tools","role":"developer","tools":[]},
            {"type":"message","role":"developer","content":[{"type":"input_text","text":"DEVELOPER"}]},
            user_text("<environment_context>CLIPPED_ENVELOPE"),
            user_text("KEPT_QUESTION"),
            user_text("Another model started this.\nTHE_SUMMARY")]}),
        );
        let text = build(&[user("OLD_DETAIL"), compacted, user("NEW_QUESTION")]).unwrap();
        assert!(
            ["KEPT_QUESTION", "THE_SUMMARY", "NEW_QUESTION"]
                .iter()
                .all(|t| text.contains(t))
        );
        assert!(
            !["OLD_DETAIL", "DEVELOPER", "CLIPPED_ENVELOPE"]
                .iter()
                .any(|t| text.contains(t))
        );
        assert_eq!(text.matches("THE_SUMMARY").count(), 1);

        // Without a replacement, or with a summary only the provider can read, the turns remain.
        let text = build(&[
            user("OLD_DETAIL"),
            event("compacted", json!({"message":"THE_SUMMARY"})),
        ])
        .unwrap();
        assert!(text.contains("OLD_DETAIL") && text.contains("THE_SUMMARY"));
        let opaque = event(
            "compacted",
            json!({"message":"","replacement_history":[{"type":"compaction","encrypted_content":"SECRET"}]}),
        );
        let text = build(&[user("OLD_DETAIL"), opaque]).unwrap();
        assert!(text.contains("OLD_DETAIL") && !text.contains("SECRET"));

        let text = build(&[
            user("FIRST"),
            user("SECOND"),
            user("THIRD"),
            roll_back(2),
            user("RETRY"),
        ])
        .unwrap();
        assert!(text.contains("FIRST") && text.contains("RETRY"));
        assert!(!text.contains("SECOND") && !text.contains("THIRD"));
        assert_eq!(
            build(&[user("ONLY"), roll_back(9)]),
            Err(ImportFailure::HistoryIncomplete)
        );
    }

    #[test]
    fn attachments_and_interrupted_tools_leave_readable_references() {
        let (id, raw) = source(&[
            json!({"type":"message","role":"user","content":[{"type":"input_text","text":"look"},{"type":"input_image","image_url":"data:PRIVATE"}]}),
            json!({"type":"function_call_output","call_id":"older","output":[{"type":"input_text","text":"seen"},{"type":"input_image","image_url":"data:PRIVATE"}]}),
            json!({"type":"agent_message","author":"/root","recipient":"/root/a","content":[{"type":"input_text","text":"handoff"},{"type":"encrypted_content","encrypted_content":"SECRET"}]}),
            json!({"type":"web_search_call","status":"in_progress","action":{"query":"q"}}),
            json!({"type":"function_call","call_id":"c","name":"shell_command","arguments":"sleep 99"}),
        ]);
        let text =
            String::from_utf8(codex_claude_snapshot(&raw, id, Path::new("/p"), "2").unwrap())
                .unwrap();
        assert_eq!(
            text.matches("(reference only, not imported): image")
                .count(),
            2
        );
        assert!(
            [
                "look",
                "seen",
                "handoff",
                "sleep 99",
                "(reference only): unknown"
            ]
            .iter()
            .all(|t| text.contains(t))
        );
        assert!(!text.contains("PRIVATE") && !text.contains("SECRET"));
    }

    #[test]
    fn refuses_unknown_items_and_bad_ancestry() {
        for item in [
            json!({"type":"function_call","name":"shell_command","arguments":"pwd"}),
            json!({"type":"message","role":"user","content":[{"type":"future_block"}]}),
            json!({"type":"unknown"}),
        ] {
            let (id, raw) = source(&[message(), item]);
            assert_eq!(
                codex_claude_snapshot(&raw, id, Path::new("/project"), "2.1.316"),
                Err(ImportFailure::HistoryIncomplete)
            );
        }
        let (id, raw) = source(&[message()]);
        assert!(
            codex_claude_snapshot(&raw[..raw.len() - 1], id, Path::new("/project"), "2.1.316")
                .is_err()
        );
    }
}

#[cfg(test)]
mod ancestry_tests {
    use super::*;
    use crate::{CodexAdapter, session_home_digest};
    #[test]
    fn import_follows_the_newest_segment_through_its_exact_bases() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let sessions = home.join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        let native = Uuid::from_u128(0x01a1_0000_0000_7000_8000_0000_0000_0001);
        let segments =
            [2_u128, 3].map(|n| Uuid::from_u128(0x01a1_0000_0000_7000_8000_0000_0000_0000 + n));
        let line = |ordinal: u64, text: &str| {
            format!(
                "{}\n",
                json!({"type":"response_item","timestamp":"t","ordinal":ordinal,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}})
            )
        };
        let header = |base: Value| {
            format!(
                "{}\n",
                json!({"type":"session_meta","ordinal":0,"payload":{"id":native,"cwd":home,"history_base":base}})
            )
        };
        let base = |id: Uuid, kept: &str, ordinal: u64| json!({"thread_id":id,"end_byte_offset":kept.len(),"end_ordinal_exclusive":ordinal});
        let first = header(Value::Null) + &line(1, "FIRST");
        let second = header(base(native, &first, 2)) + &line(2, "SECOND");
        let third = header(base(segments[0], &second, 3)) + &line(3, "THIRD");
        let write = |name: String, text: String| std::fs::write(sessions.join(name), text).unwrap();
        write(
            format!("rollout-{native}.jsonl"),
            first + &line(2, "UNDONE_A"),
        );
        write(
            format!("rollout-{native}_{}.jsonl", segments[0]),
            second + &line(3, "UNDONE_B"),
        );
        write(format!("rollout-{native}_{}.jsonl", segments[1]), third);
        let adapter = CodexAdapter::new(std::env::current_exe().unwrap(), &home).unwrap();
        let id = format!("codex:{}:{native}", session_home_digest(&home))
            .parse()
            .unwrap();
        let resolved = adapter.continuation_import_record(&id).unwrap();
        let text = String::from_utf8(codex_claude_snapshot(&resolved, native, &home, "2").unwrap())
            .unwrap();
        let at = ["FIRST", "SECOND", "THIRD"].map(|t| text.find(t).unwrap());
        assert!(at.is_sorted() && !text.contains("UNDONE"));
        std::fs::remove_file(sessions.join(format!("rollout-{native}_{}.jsonl", segments[0])))
            .unwrap();
        assert!(adapter.continuation_import_record(&id).is_err());
    }

    #[test]
    fn import_resolves_only_the_selected_parent_prefix_and_refuses_missing_or_cyclic_ancestry() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        std::fs::create_dir(home.join("sessions")).unwrap();
        let adapter = CodexAdapter::new(std::env::current_exe().unwrap(), &home).unwrap();
        let parent = Uuid::new_v4();
        let child = Uuid::new_v4();
        let parent_bytes = format!(
            "{}\n{}\n",
            json!({"type":"session_meta","ordinal":0,"payload":{"id":parent,"cwd":home}}),
            json!({"type":"response_item","timestamp":"t","ordinal":1,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"parent prefix"}]}})
        );
        let parent_path = home
            .join("sessions")
            .join(format!("rollout-{parent}.jsonl"));
        std::fs::write(&parent_path,format!("{parent_bytes}{}\n",json!({"type":"response_item","timestamp":"t","ordinal":2,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"later parent text"}]}}))).unwrap();
        let child_path = home.join("sessions").join(format!("rollout-{child}.jsonl"));
        let header = json!({"type":"session_meta","payload":{"id":child,"cwd":home,"history_base":{"thread_id":parent,"end_byte_offset":parent_bytes.len(),"end_ordinal_exclusive":2}}});
        std::fs::write(&child_path,format!("{header}\n{}\n",json!({"type":"response_item","timestamp":"t","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"child context"}]}}))).unwrap();
        let id = format!("codex:{}:{child}", session_home_digest(&home))
            .parse()
            .unwrap();
        let resolved = adapter.continuation_import_record(&id).unwrap();
        let snapshot =
            String::from_utf8(codex_claude_snapshot(&resolved, child, &home, "2.1.316").unwrap())
                .unwrap();
        assert!(
            snapshot.contains("parent prefix")
                && snapshot.contains("child context")
                && !snapshot.contains("later parent text")
        );
        std::fs::remove_file(parent_path).unwrap();
        assert!(adapter.continuation_import_record(&id).is_err());
        let mut cyclic = header;
        cyclic["payload"]["history_base"]["thread_id"] = json!(child);
        std::fs::write(child_path, format!("{cyclic}\n")).unwrap();
        assert!(adapter.continuation_import_record(&id).is_err());
    }
}
