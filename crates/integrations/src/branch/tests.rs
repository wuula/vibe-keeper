use super::*;
use serde_json::json;
use std::fmt::Write as _;

fn claude(records: &[Value]) -> (Vec<u8>, Vec<String>) {
    let mut text = String::new();
    let mut ids = Vec::new();
    let mut identity = HistoryCollector::default();
    for record in records {
        let raw = format!("{record}\n");
        identity.set_record_identity("claude:home:id", text.len() as u64, raw.as_bytes());
        ids.push(identity.record_id().unwrap().to_owned());
        text.push_str(&raw);
    }
    (text.into_bytes(), ids)
}

fn user(content: &Value) -> Value {
    json!({"type":"user","sessionId":"original","message":{"role":"user","content":content}})
}

fn reply(content: &Value, stop: &str) -> Value {
    json!({"type":"assistant","sessionId":"original","message":{"role":"assistant","content":content,"stop_reason":stop}})
}

fn records(bytes: &[u8]) -> Vec<Value> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}

fn claude_records() -> Vec<Value> {
    let text = |text: &str| json!([{"type":"text","text":text}]);
    vec![
        json!({"type":"mode","sessionId":"original"}),
        user(
            &json!([{"type":"text","text":"question one"},{"type":"image","source":{"type":"base64","data":"QUJD"}}]),
        ),
        reply(&text("looking"), "tool_use"),
        reply(
            &json!([{"type":"tool_use","id":"t1","name":"Read","input":{}}]),
            "tool_use",
        ),
        user(&json!([{"type":"tool_result","tool_use_id":"t1","content":"file"}])),
        reply(&text("answer one"), "end_turn"),
        json!({"type":"system","subtype":"compact_boundary","sessionId":"original"}),
        json!({"type":"user","isCompactSummary":true,"sessionId":"original","message":{"role":"user","content":"summary"}}),
        user(&json!("question two")),
        reply(&text("answer two"), "end_turn"),
    ]
}

#[test]
fn a_claude_branch_keeps_the_whole_turn_and_nothing_after_it() {
    let (bytes, ids) = claude(&claude_records());
    let snapshot = Uuid::new_v4();
    // Any reply of the turn, also one before its tool call, keeps the same records.
    for chosen in [2, 5] {
        let branch = claude_branch(&bytes, "claude:home:id", &ids[chosen], snapshot).unwrap();
        assert!(!branch.latest_turn);
        let kept = records(&branch.bytes);
        assert_eq!(kept.len(), 6);
        assert_eq!(kept[5]["message"]["content"][0]["text"], "answer one");
        assert_eq!(kept[1]["message"]["content"][1]["source"]["data"], "QUJD");
        assert!(
            kept.iter()
                .all(|record| record["sessionId"] == snapshot.to_string())
        );
        let shown = claude_branch_history(&branch.bytes);
        assert_eq!(shown.messages.len(), 3);
    }
    // The last turn keeps the compaction before it.
    let last = claude_branch(&bytes, "claude:home:id", &ids[9], snapshot).unwrap();
    assert!(last.latest_turn);
    assert_eq!(records(&last.bytes).len(), 10);
}

#[test]
fn a_claude_branch_refuses_questions_unknown_replies_and_running_turns() {
    let (bytes, ids) = claude(&claude_records()[..4]);
    let branch = |bytes: &[u8], id: &str| {
        claude_branch(bytes, "claude:home:id", id, Uuid::new_v4()).unwrap_err()
    };
    assert_eq!(branch(&bytes, &ids[2]), BranchError::Unfinished);
    assert_eq!(branch(&bytes, &ids[1]), BranchError::ReplyMissing);
    assert_eq!(branch(&bytes, "message-other"), BranchError::ReplyMissing);
    assert_eq!(branch(b"{broken\n", &ids[2]), BranchError::Unavailable);
}

#[test]
fn a_pi_branch_follows_the_current_path_and_keeps_tool_results() {
    let directory = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let entry = |id: &str, parent: Value, message: Value| json!({"type":"message","id":id,"parentId":parent,"timestamp":"2026-12-24T00:00:00Z","message":message});
    let text = |role: &str, text: &str| json!({"role":role,"content":[{"type":"text","text":text}],"stopReason":"stop"});
    let mut file = String::new();
    for record in [
        json!({"type":"session","version":3,"id":id,"cwd":"/work"}),
        entry("a1", Value::Null, text("user", "one")),
        entry(
            "a2",
            json!("a1"),
            json!({"role":"assistant","content":[{"type":"text","text":"checking"},{"type":"toolCall","id":"t"}],"stopReason":"toolUse"}),
        ),
        entry(
            "a3",
            json!("a2"),
            json!({"role":"toolResult","toolCallId":"t","content":[]}),
        ),
        // An abandoned path of the same session.
        entry("b1", json!("a3"), text("assistant", "abandoned")),
        entry("a4", json!("a3"), text("assistant", "answer one")),
        json!({"type":"compaction","id":"c1","parentId":"a4"}),
        entry("a5", json!("c1"), text("user", "two")),
        entry("a6", json!("a5"), text("assistant", "answer two")),
    ] {
        writeln!(file, "{record}").unwrap();
    }
    let path = directory.path().join("session.jsonl");
    std::fs::write(&path, &file).unwrap();
    let source = crate::PiSessionFile {
        session_id: id,
        path: path.clone(),
    };
    let snapshot = Uuid::new_v4();
    let branch = crate::pi_branch_record(&source, "pi-a2", snapshot).unwrap();
    assert!(!branch.latest_turn);
    let kept = records(&branch.bytes);
    assert_eq!(kept[0]["id"], snapshot.to_string());
    let ids: Vec<_> = kept[1..]
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["a1", "a2", "a3", "a4"]);
    assert_eq!(crate::pi_branch_history(&branch.bytes).messages.len(), 3);
    assert!(
        crate::pi_branch_record(&source, "pi-a6", snapshot)
            .unwrap()
            .latest_turn
    );
    for missing in ["pi-b1", "pi-a1", "a6"] {
        assert_eq!(
            crate::pi_branch_record(&source, missing, snapshot).unwrap_err(),
            BranchError::ReplyMissing
        );
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), file);
}

#[test]
fn a_codex_branch_names_the_finished_turn_of_the_reply() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rollout.jsonl");
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let message = |role: &str, text: &str| json!({"type":"response_item","payload":{"type":"message","role":role,"content":[{"type":"output_text","text":text}]}});
    let mut lines = vec![
        json!({"type":"session_meta","payload":{"id":Uuid::nil()}}),
        event(json!({"type":"task_started","turn_id":"turn-1"})),
        message("user", "one"),
        message("assistant", "answer one"),
        event(json!({"type":"task_complete","turn_id":"turn-1"})),
        message("assistant", "without a turn"),
        event(json!({"type":"task_started","turn_id":"turn-2"})),
        message("assistant", "answer two"),
    ];
    let turn = |lines: &[Value], chosen: usize| {
        let mut text = String::new();
        let mut identity = HistoryCollector::default();
        let mut id = String::new();
        for (index, record) in lines.iter().enumerate() {
            let raw = format!("{record}\n");
            if index == chosen {
                identity.set_record_identity("codex", text.len() as u64, raw.as_bytes());
                id = identity.record_id().unwrap().to_owned();
            }
            text.push_str(&raw);
        }
        std::fs::write(&path, text).unwrap();
        crate::history_page::codex_turn(
            vec![crate::history_page::HistoryFile {
                path: path.clone(),
                record_namespace: "codex".into(),
                budget: 1024 * 1024,
            }],
            &id,
        )
    };
    assert_eq!(
        turn(&lines, 3).unwrap(),
        crate::BranchPoint {
            id: "turn-1".into(),
            latest_turn: false
        }
    );
    assert_eq!(turn(&lines, 2).unwrap_err(), BranchError::ReplyMissing);
    assert_eq!(turn(&lines, 5).unwrap_err(), BranchError::Unavailable);
    assert_eq!(turn(&lines, 7).unwrap_err(), BranchError::Unfinished);
    lines.push(event(json!({"type":"task_complete","turn_id":"turn-2"})));
    assert!(turn(&lines, 7).unwrap().latest_turn);
}

/// Cuts copies of the developer's own records for a real CLI to open; prints counts only.
/// `VK_BRANCH_DIR` holds `claude/<n>.jsonl` and `pi/<n>.jsonl`.
#[test]
#[ignore = "needs record copies prepared by the developer"]
fn probe_real_records() {
    let root = std::path::PathBuf::from(std::env::var("VK_BRANCH_DIR").unwrap());
    let last = |history: &vibe_protocol::ConversationHistory| {
        history.messages.last().unwrap().text.clone()
    };
    for tool in ["claude", "pi"] {
        for file in std::fs::read_dir(root.join(tool)).unwrap() {
            let path = file.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            let started = std::time::Instant::now();
            let replies: Vec<(String, Option<String>)> = if tool == "claude" {
                let mut identity = HistoryCollector::default();
                let mut offset = 0;
                for raw in bytes.split_inclusive(|byte| *byte == b'\n') {
                    identity.set_record_identity("probe", offset, raw);
                    offset += raw.len() as u64;
                    if let Ok(record) = serde_json::from_slice(raw) {
                        identity.claude(&record);
                    }
                }
                pairs(&identity.finish())
            } else {
                pairs(&crate::pi_branch_history(&bytes))
            };
            for (name, index) in [
                ("early", replies.len() / 3),
                ("late", replies.len() * 4 / 5),
            ] {
                let (id, next) = &replies[index];
                let branch = if tool == "claude" {
                    claude_branch(&bytes, "probe", id, Uuid::new_v4())
                } else {
                    let session_id = records(&bytes)[0]["id"].as_str().unwrap().parse().unwrap();
                    let source = crate::PiSessionFile {
                        session_id,
                        path: path.clone(),
                    };
                    crate::pi_branch_record(&source, id, Uuid::new_v4())
                }
                .unwrap();
                let shown = if tool == "claude" {
                    claude_branch_history(&branch.bytes)
                } else {
                    crate::pi_branch_history(&branch.bytes)
                };
                let stem = format!(
                    "{tool}-{}-{name}",
                    path.file_stem().unwrap().to_str().unwrap()
                );
                std::fs::write(root.join(format!("{stem}.cut")), &branch.bytes).unwrap();
                std::fs::write(
                    root.join(format!("{stem}.expect")),
                    json!({"last": last(&shown), "next": next}).to_string(),
                )
                .unwrap();
                println!(
                    "{stem}: replies {} kept {} of {} records, {} KiB, {:?}",
                    replies.len(),
                    records(&branch.bytes).len(),
                    records(&bytes).len(),
                    branch.bytes.len() / 1024,
                    started.elapsed()
                );
            }
        }
    }
}

/// Every reply with the text of the next question.
fn pairs(history: &vibe_protocol::ConversationHistory) -> Vec<(String, Option<String>)> {
    use vibe_protocol::ConversationRole::{Assistant, User};
    let messages = &history.messages;
    (0..messages.len())
        .filter(|index| messages[*index].role == Assistant)
        .map(|index| {
            let next = messages[index..]
                .iter()
                .find(|message| message.role == User);
            (
                messages[index].id.clone(),
                next.map(|message| message.text.clone()),
            )
        })
        .collect()
}

/// Counts only: how many replies of the developer's own Codex records name a finished turn.
#[test]
#[ignore = "reads the developer's own records"]
fn probe_codex_turns() {
    let root = std::path::PathBuf::from(std::env::var("VK_CODEX_LIST").unwrap());
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for path in std::fs::read_to_string(root).unwrap().lines() {
        let file = || crate::history_page::HistoryFile {
            path: path.into(),
            record_namespace: "probe".into(),
            budget: 64 * 1024 * 1024,
        };
        let native = crate::codex::rollout_ids(std::path::Path::new(path))
            .unwrap()
            .0;
        let Ok(page) =
            crate::history_page::page(vec![file()], vibe_protocol::ToolKind::Codex, native, None)
        else {
            *counts.entry("unreadable".into()).or_default() += 1;
            continue;
        };
        let replies = page.history.messages.into_iter().rev();
        for message in replies
            .filter(|message| message.role == vibe_protocol::ConversationRole::Assistant)
            .take(6)
        {
            let result = crate::history_page::codex_turn(vec![file()], &message.id);
            let key = result.map_or_else(|error| format!("{error:?}"), |_| "finished turn".into());
            *counts.entry(key).or_default() += 1;
        }
    }
    println!("COUNTS {counts:?}");
}
