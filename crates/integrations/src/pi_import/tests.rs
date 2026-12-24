use super::*;

fn encode(records: &[Value]) -> Vec<u8> {
    records
        .iter()
        .flat_map(|r| {
            let mut line = serde_json::to_vec(r).unwrap();
            line.push(b'\n');
            line
        })
        .collect()
}

fn decode(bytes: &[u8]) -> Vec<Value> {
    rows(bytes).unwrap()
}

/// A pi session: header plus entries chained by `parentId` in the given order.
fn pi_session(entries: &[Value]) -> (Uuid, Vec<u8>) {
    let id = Uuid::new_v4();
    let mut lines = vec![json!({"type":"session","version":3,"id":id,
        "timestamp":"2026-11-20T00:00:00.000Z","cwd":"/project"})];
    let mut parent = Value::Null;
    for (index, entry) in entries.iter().enumerate() {
        let mut entry = entry.clone();
        let entry_id = format!("e{index:07}");
        entry["id"] = json!(entry_id);
        entry["parentId"] = parent;
        entry["timestamp"] = json!("2026-11-20T00:00:01.250+08:00");
        parent = json!(entry_id);
        lines.push(entry);
    }
    (id, encode(&lines))
}

#[allow(clippy::needless_pass_by_value)]
fn message(message: Value) -> Value {
    json!({"type":"message","message":message})
}

fn tool_session() -> (Uuid, Vec<u8>) {
    pi_session(&[
        json!({"type":"model_change","provider":"x","modelId":"y"}),
        message(json!({"role":"user","content":"fix the build 中文","timestamp":1})),
        message(json!({"role":"assistant","content":[
            {"type":"thinking","thinking":"PRIVATE_THINKING"},
            {"type":"text","text":"Looking."},
            {"type":"toolCall","id":"call-1","name":"bash","arguments":{"command":"make"}}],
            "stopReason":"toolUse"})),
        message(
            json!({"role":"toolResult","toolCallId":"call-1","toolName":"bash",
            "content":[{"type":"text","text":"built"}],"isError":false}),
        ),
        message(json!({"role":"bashExecution","command":"ls","output":"a b","exitCode":0})),
        message(
            json!({"role":"bashExecution","command":"secret-ls","output":"x",
            "excludeFromContext":true}),
        ),
        json!({"type":"custom_message","customType":"ext","content":"EXTENSION_NOTE","display":true}),
        message(json!({"role":"assistant","content":[{"type":"text","text":"Done."}]})),
    ])
}

#[test]
fn timestamps_parse_utc_offsets_and_fractions() {
    assert_eq!(epoch_millis("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        epoch_millis("2026-11-20T00:00:01.250+08:00"),
        Some(1_795_104_001_250)
    );
    assert_eq!(
        epoch_millis("2026-11-19T16:00:01.25Z"),
        Some(1_795_104_001_250)
    );
    assert_eq!(
        epoch_millis("2000-02-29T12:00:00.123456Z"),
        Some(951_825_600_123)
    );
    for invalid in [
        "",
        "2026-11-20",
        "2026-13-01T00:00:00Z",
        "2026-11-20T00:00:00",
        "x",
    ] {
        assert_eq!(epoch_millis(invalid), None, "{invalid}");
    }
}

#[test]
fn pi_branch_becomes_claude_text_with_tools_as_reference_and_no_thinking() {
    let (source, raw) = tool_session();
    let snapshot = pi_claude_snapshot(&raw, source, Path::new("/target"), "2.1.0").unwrap();
    let rows = decode(&snapshot);
    let texts: Vec<_> = rows
        .iter()
        .map(|r| {
            r["message"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(texts[0], "fix the build 中文");
    assert_eq!(texts[1], "Looking.");
    assert!(texts[2].starts_with("Historical pi tool call (reference only): bash\n"));
    assert!(texts[2].contains("make"));
    assert_eq!(
        texts[3],
        "Historical pi tool result (reference only): bash\nbuilt"
    );
    assert_eq!(
        texts[4],
        "Historical pi shell command (reference only): ls\na b"
    );
    assert_eq!(texts[5], "EXTENSION_NOTE");
    assert_eq!(texts[6], "Done.");
    assert_eq!(rows.len(), 7);
    assert_eq!(
        rows[5]["isMeta"], true,
        "extension context stays hidden background"
    );
    let text = String::from_utf8(snapshot.clone()).unwrap();
    assert!(!text.contains("PRIVATE_THINKING") && !text.contains("secret-ls"));
    for row in &rows {
        assert_eq!(row["vibeContextImport"]["sourceTool"], "pi");
        assert_eq!(row["sessionId"], source.to_string());
        assert_eq!(row["version"], "2.1.0");
    }
    assert_eq!(rows[1]["message"]["model"], "imported-pi-context");

    // Claude's own --fork-session keeps the UUIDs and messages under the new session ID.
    let target = Uuid::new_v4();
    let fork: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut r = r.clone();
            r["sessionId"] = json!(target);
            r
        })
        .collect();
    assert!(pi_claude_import_evidence(
        source,
        target,
        &snapshot,
        &encode(&fork)
    ));
    assert!(!pi_claude_import_evidence(
        source,
        target,
        &snapshot,
        &encode(&fork[1..])
    ));
    assert!(
        !crate::codex_claude_import_evidence(source, target, &snapshot, &encode(&fork)),
        "a pi import is never mistaken for a Codex import"
    );
}

#[test]
fn only_the_current_pi_branch_is_carried() {
    let id = Uuid::new_v4();
    let entry = |id: &str, parent: Value, text: &str| {
        json!({"type":"message","id":id,"parentId":parent,"timestamp":"2026-11-20T00:00:00Z",
            "message":{"role":"user","content":text}})
    };
    let raw = encode(&[
        json!({"type":"session","version":3,"id":id,"timestamp":"2026-11-20T00:00:00Z","cwd":"/p"}),
        entry("a", Value::Null, "ROOT"),
        entry("b", json!("a"), "ABANDONED"),
        entry("c", json!("a"), "CURRENT"),
    ]);
    let text =
        String::from_utf8(pi_claude_snapshot(&raw, id, Path::new("/p"), "").unwrap()).unwrap();
    assert!(text.contains("ROOT") && text.contains("CURRENT") && !text.contains("ABANDONED"));
}

#[test]
fn the_context_pi_still_uses_survives_compaction_edits_images_and_interruptions() {
    let convert = |entries: &[Value]| {
        let (id, raw) = pi_session(entries);
        String::from_utf8(pi_claude_snapshot(&raw, id, Path::new("/p"), "").unwrap()).unwrap()
    };
    let user = |text: &str| message(json!({"role":"user","content":text}));
    // Entry IDs are e0000000, e0000001, … in order.
    let text = convert(&[
        user("SUMMARISED"),
        json!({"type":"compaction","summary":"OLDER_SUMMARY","firstKeptEntryId":"e0000000"}),
        user("KEPT"),
        user("OMITTED"),
        user("BEFORE_EDIT"),
        json!({"type":"compaction","summary":"LATEST_SUMMARY","firstKeptEntryId":"e0000002"}),
        json!({"type":"context_edit","targetId":"e0000003","replacement":null}),
        json!({"type":"context_edit","targetId":"e0000004","replacement":{"content":"AFTER_EDIT"}}),
        json!({"type":"branch_summary","summary":"SIDE_BRANCH"}),
        message(json!({"role":"system","content":"SYSTEM_PROMPT"})),
        message(
            json!({"role":"user","content":[{"type":"image","data":"PRIVATE","mimeType":"image/png"}]}),
        ),
        message(json!({"role":"toolResult","toolCallId":"older","content":"ORPHAN"})),
        message(
            json!({"role":"assistant","content":[{"type":"toolCall","id":"c","name":"bash","arguments":{"command":"INTERRUPTED"}}]}),
        ),
    ]);
    let order = [
        "LATEST_SUMMARY",
        "KEPT",
        "AFTER_EDIT",
        "SIDE_BRANCH",
        "not imported): image",
        "ORPHAN",
        "INTERRUPTED",
    ]
    .map(|t| text.find(t).unwrap_or_else(|| panic!("{t}")));
    assert!(order.is_sorted());
    for gone in [
        "SUMMARISED",
        "OLDER_SUMMARY",
        "OMITTED",
        "BEFORE_EDIT",
        "SYSTEM_PROMPT",
        "PRIVATE",
    ] {
        assert!(!text.contains(gone), "{gone}");
    }
}

#[test]
fn incomplete_unknown_or_foreign_pi_sessions_are_rejected() {
    let cases = [
        (
            vec![
                message(json!({"role":"user","content":"x"})),
                json!({"type":"compaction"}),
            ],
            ImportFailure::HistoryCompacted,
        ),
        (
            vec![
                message(json!({"role":"user","content":"x"})),
                json!({"type":"unknown_entry"}),
            ],
            ImportFailure::HistoryIncomplete,
        ),
        (
            vec![json!({"type":"model_change"})],
            ImportFailure::HistoryIncomplete,
        ),
    ];
    for (entries, expected) in cases {
        let (id, raw) = pi_session(&entries);
        assert_eq!(
            pi_claude_snapshot(&raw, id, Path::new("/p"), "").unwrap_err(),
            expected,
            "{entries:?}"
        );
    }
    let (id, raw) = tool_session();
    assert!(pi_claude_snapshot(&raw, Uuid::new_v4(), Path::new("/p"), "").is_err());
    assert!(pi_claude_snapshot(&raw[..raw.len() - 1], id, Path::new("/p"), "").is_err());
}

#[test]
fn pi_to_codex_uses_the_claude_shaped_selection_with_a_pi_marker() {
    let (source, raw) = tool_session();
    let snapshot = pi_codex_snapshot(&raw, source, Path::new("/target")).unwrap();
    let rows = decode(&snapshot);
    // The hidden extension note is background, which the Codex import never carries.
    assert_eq!(rows.len(), 6);
    assert!(
        rows.iter()
            .all(|r| r["vibeContextImport"]["sourceTool"] == "pi")
    );
    assert_eq!(rows[0]["message"]["content"], "fix the build 中文");
    let target = Uuid::new_v4();
    let mut imported = vec![json!({"type":"session_meta","payload":{"id":target}})];
    imported.extend(rows.iter().map(|r| {
        let kind = if r["type"] == "user" {
            "input_text"
        } else {
            "output_text"
        };
        json!({"type":"response_item","payload":{"type":"message","role":r["type"],
            "content":[{"type":kind,"text":r["message"]["content"]}]}})
    }));
    assert!(pi_codex_import_evidence(
        source,
        target,
        &snapshot,
        &encode(&imported)
    ));
    assert!(!crate::claude_codex_import_evidence(
        source,
        target,
        &snapshot,
        &encode(&imported)
    ));
}

fn codex_source() -> (Uuid, Vec<u8>) {
    let id = Uuid::new_v4();
    let item = |payload: Value| json!({"type":"response_item","timestamp":"2026-11-08T00:00:00.500Z","payload":payload});
    let raw = encode(&[
        json!({"type":"session_meta","payload":{"id":id}}),
        item(
            json!({"type":"message","role":"user","content":[{"type":"input_text",
            "text":"# AGENTS.md instructions for /project\n\n<INSTRUCTIONS>\nPROJECT_RULE\n</INSTRUCTIONS>\nhello pi"}]}),
        ),
        item(
            json!({"type":"function_call","call_id":"c1","name":"shell","arguments":"{\"cmd\":\"ls\"}"}),
        ),
        item(json!({"type":"function_call_output","call_id":"c1","output":"files"})),
        item(
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}),
        ),
    ]);
    (id, raw)
}

#[test]
fn codex_context_becomes_a_pi_snapshot_that_pi_fork_evidence_accepts() {
    let (source, raw) = codex_source();
    let snapshot_id = Uuid::new_v4();
    let snapshot = codex_pi_snapshot(&raw, source, Path::new("/project"), snapshot_id).unwrap();
    let rows = decode(&snapshot);
    assert_eq!(rows[0]["type"], "session");
    assert_eq!(rows[0]["id"], snapshot_id.to_string());
    assert_eq!(rows[0]["cwd"], "/project");
    assert_eq!(
        rows[1]["type"], "custom_message",
        "project rules stay hidden background"
    );
    assert_eq!(rows[1]["display"], false);
    assert!(
        rows[1]["content"]
            .as_str()
            .unwrap()
            .contains("PROJECT_RULE")
    );
    let messages: Vec<_> = rows[2..].iter().map(|r| &r["message"]).collect();
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(
        messages[0]["content"][0]["text"].as_str().unwrap().trim(),
        "hello pi"
    );
    assert_eq!(messages[0]["timestamp"], 1_794_096_000_500_i64);
    assert!(
        messages[1]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("shell")
    );
    assert_eq!(messages.last().unwrap()["role"], "assistant");
    assert_eq!(messages.last().unwrap()["model"], "imported-codex-context");
    assert_eq!(messages.last().unwrap()["stopReason"], "stop");
    for pair in rows[1..].windows(2) {
        assert_eq!(pair[1]["parentId"], pair[0]["id"], "one linear branch");
    }
    assert!(rows[1]["parentId"].is_null());

    // `pi --fork <snapshot>` writes a fresh header naming the snapshot and copies its entries.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{snapshot_id}.jsonl"));
    std::fs::write(&path, &snapshot).unwrap();
    let fork_id = Uuid::new_v4();
    let mut fork = vec![json!({"type":"session","version":3,"id":fork_id,
        "timestamp":"2026-11-20T00:00:00Z","cwd":"/project","parentSession":path})];
    fork.extend(rows[1..].iter().cloned());
    fork.push(json!({"type":"thinking_level_change","id":"zz000001",
        "parentId":rows.last().unwrap()["id"],"thinkingLevel":"off"}));
    assert!(crate::pi_fork_evidence(
        &path,
        snapshot_id,
        fork_id,
        &snapshot,
        &encode(&fork)
    ));
    assert!(!crate::pi_fork_evidence(
        &path,
        source,
        fork_id,
        &snapshot,
        &encode(&fork)
    ));
}

#[test]
fn claude_context_becomes_a_pi_snapshot_without_thinking() {
    let source = Uuid::new_v4();
    let mut parent = Value::Null;
    let records: Vec<Value> = [
        ("user", json!("claude question")),
        (
            "assistant",
            json!([{"type":"thinking","thinking":"PRIVATE","signature":"S"},
            {"type":"text","text":"claude answer"}]),
        ),
    ]
    .into_iter()
    .map(|(role, content)| {
        let id = Uuid::new_v4();
        let record = json!({"uuid":id,"parentUuid":parent,"type":role,"sessionId":source,
            "timestamp":"2026-11-09T00:00:00Z","message":{"role":role,"content":content}});
        parent = json!(id);
        record
    })
    .collect();
    let snapshot_id = Uuid::new_v4();
    let snapshot =
        claude_pi_snapshot(&encode(&records), source, Path::new("/p"), snapshot_id).unwrap();
    let rows = decode(&snapshot);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1]["message"]["content"][0]["text"], "claude question");
    assert_eq!(rows[2]["message"]["content"][0]["text"], "claude answer");
    assert_eq!(rows[2]["message"]["model"], "imported-claude-context");
    assert!(!String::from_utf8(snapshot).unwrap().contains("PRIVATE"));
    assert!(claude_pi_snapshot(&encode(&records), source, Path::new("/p"), Uuid::nil()).is_err());
}
