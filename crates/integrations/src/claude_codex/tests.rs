use super::*;
fn fixture() -> (Uuid, Vec<Value>) {
    let source = Uuid::new_v4();
    let mut parent = None;
    let records = [
        ("user", json!([{"type":"text","text":"visible user 中文 thinking"}])),
        ("assistant", json!([{"type":"thinking","thinking":"PRIVATE_THINKING","signature":"PRIVATE_SIGNATURE"},{"type":"text","text":"visible answer"},{"type":"tool_use","id":"read-1","name":"Read","input":{"file_path":"owned.txt"}}])),
        ("user", json!([{"type":"tool_result","tool_use_id":"read-1","content":[{"type":"text","text":"visible result"}]}])),
        ("assistant", json!([{"type":"text","text":"done"}]))
    ].into_iter().map(|(role, content)| {
        let id = Uuid::new_v4();
        let record = json!({"uuid":id,"parentUuid":parent,"type":role,"sessionId":source,
            "timestamp":"2026-11-09T00:00:00Z","message":{"role":role,"content":content}});
        parent=Some(id);record
    }).collect();
    (source, records)
}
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
#[test]
fn visible_messages_and_completed_tools_survive_without_hidden_state_or_live_tools() {
    let (source, rows) = fixture();
    let raw = encode(&rows);
    let output = claude_codex_snapshot(&raw, source, Path::new("/target"), "0.167.0").unwrap();
    let text = String::from_utf8(output.clone()).unwrap();
    assert!(
        text.contains("visible user 中文 thinking")
            && text.contains("Historical Claude tool call")
            && text.contains("visible result")
    );
    assert!(
        !text.contains("PRIVATE_THINKING")
            && !text.contains("PRIVATE_SIGNATURE")
            && !text.contains("\"tool_use\"")
    );
    assert_eq!(records(&output).unwrap().len(), 4);
    for version in ["0.166.0", "0.167.1", "0.999.0", "0.168.0-beta", ""] {
        assert_eq!(
            claude_codex_snapshot(&raw, source, Path::new("/target"), version).unwrap(),
            output
        );
    }
    assert!(claude_codex_snapshot(&raw, Uuid::new_v4(), Path::new("/target"), "0.167.0").is_err());
}
#[test]
fn follows_the_resumed_branch_through_rewinds_parallel_tools_and_compaction() {
    let source = Uuid::new_v4();
    let ids: Vec<_> = (0..12).map(|_| Uuid::new_v4()).collect();
    let row = |at: usize, parent: Option<usize>, role: &str, content: Value| {
        json!({"uuid":ids[at],"parentUuid":parent.map(|p| ids[p]),"type":role,"sessionId":source,
            "timestamp":"2026-11-09T00:00:00Z","message":{"role":role,"content":content}})
    };
    let convert = |rows: &[Value]| {
        claude_codex_snapshot(&encode(rows), source, Path::new("/t"), "")
            .map(|bytes| String::from_utf8(bytes).unwrap())
    };
    let call = |at: usize, parent: usize, id: &str| {
        let mut row = row(
            at,
            Some(parent),
            "assistant",
            json!([{"type":"tool_use","id":id,"name":id,"input":{}}]),
        );
        row["message"]["id"] = json!("msg_parallel");
        row
    };
    let result = |at: usize, parent: usize, id: &str| {
        row(
            at,
            Some(parent),
            "user",
            json!([{"type":"tool_result","tool_use_id":id,"content":[{"type":"text","text":format!("RESULT_{id}")},{"type":"image","source":{"data":"PRIVATE"}},{"type":"tool_reference","tool_name":"Found"}]}]),
        )
    };
    let mut rows = vec![
        row(
            0,
            None,
            "user",
            json!([{"type":"text","text":"QUESTION"},{"type":"image","source":{"data":"PRIVATE"}}]),
        ),
        row(1, Some(0), "assistant", json!("REWOUND")),
        call(2, 0, "one"),
        call(3, 2, "two"),
        result(4, 2, "one"),
        result(5, 3, "two"),
        row(6, Some(5), "assistant", json!("ANSWER")),
    ];
    let text = convert(&rows).unwrap();
    assert!(
        [
            "QUESTION",
            "RESULT_one",
            "RESULT_two",
            "ANSWER",
            "Tool found: Found"
        ]
        .iter()
        .all(|t| text.contains(t))
    );
    assert!(text.contains("(reference only, not imported): image"));
    assert!(!text.contains("REWOUND") && !text.contains("PRIVATE") && !text.contains("unknown"));

    // The compaction keeps ANSWER; later messages continue from the summary.
    let mut boundary = json!({"type":"system","subtype":"compact_boundary","uuid":ids[7],"parentUuid":null,"sessionId":source});
    boundary["compactMetadata"]["preservedMessages"]["uuids"] = json!([ids[6]]);
    let mut summary = row(8, Some(7), "user", json!("SUMMARY"));
    summary["isCompactSummary"] = json!(true);
    rows.extend([boundary, summary, row(9, Some(8), "user", json!("NEXT"))]);
    for parent in [8, 6] {
        // ... or from the kept message itself.
        rows[9]["parentUuid"] = json!(ids[parent]);
        let text = convert(&rows).unwrap();
        let at = ["SUMMARY", "ANSWER", "NEXT"].map(|t| text.find(t).unwrap());
        assert!(at.is_sorted() && !text.contains("QUESTION") && !text.contains("RESULT_"));
    }
    // Rewinding to before the compaction resumes the original branch.
    rows[9]["parentUuid"] = json!(ids[5]);
    let text = convert(&rows).unwrap();
    assert!(text.contains("QUESTION") && text.contains("NEXT") && !text.contains("SUMMARY"));
    // A compaction without its summary cannot be represented.
    rows.remove(8);
    rows[8]["parentUuid"] = json!(ids[7]);
    assert_eq!(convert(&rows), Err(ImportFailure::HistoryCompacted));
}
#[test]
fn rejects_lost_parent_sidechain_foreign_duplicate_and_unknown_content() {
    let (source, original) = fixture();
    for kind in [
        "parent",
        "sidechain",
        "unknown",
        "duplicate",
        "wrong_session",
    ] {
        let mut records = original.clone();
        match kind {
            "parent" => records[0]["parentUuid"] = json!(Uuid::new_v4()),
            "sidechain" => records[1]["isSidechain"] = json!(true),
            "unknown" => records[0]["message"]["content"] = json!([{"type":"future_content"}]),
            "duplicate" => records[1]["uuid"] = records[0]["uuid"].clone(),
            _ => records[1]["sessionId"] = json!(Uuid::new_v4()),
        }
        assert_eq!(
            claude_codex_snapshot(&encode(&records), source, Path::new("/target"), "0.167.0"),
            Err(ImportFailure::HistoryIncomplete),
            "{kind}"
        );
    }
}
#[test]
fn keeps_interrupted_tools_and_rejects_partial_and_oversized_records_without_clipping() {
    let (source, mut rows) = fixture();
    let raw = encode(&rows);
    assert!(
        claude_codex_snapshot(&raw[..raw.len() - 1], source, Path::new("/t"), "0.167.0").is_err()
    );
    rows[2]["message"]["content"] = json!("no tool result");
    assert!(claude_codex_snapshot(&encode(&rows), source, Path::new("/t"), "0.167.0").is_ok());
    rows[0]["message"]["content"] = json!("x".repeat(MAX_BYTES));
    assert_eq!(
        claude_codex_snapshot(&encode(&rows), source, Path::new("/t"), "0.167.0"),
        Err(ImportFailure::HistoryTooLarge)
    );
}
#[test]
fn excludes_meta_and_diagnostic_messages_but_keeps_literal_user_text() {
    let (source, mut rows) = fixture();
    rows[0]["isMeta"] = json!(true);
    let output = claude_codex_snapshot(&encode(&rows), source, Path::new("/t"), "0.167.0").unwrap();
    assert!(!String::from_utf8(output).unwrap().contains("visible user"));
    rows[0]["isMeta"] = json!(false);
    rows[3]["isApiErrorMessage"] = json!(true);
    let output = claude_codex_snapshot(&encode(&rows), source, Path::new("/t"), "0.167.0").unwrap();
    let text = String::from_utf8(output).unwrap();
    assert!(text.contains("visible user 中文 thinking"));
    assert!(!text.contains("done"));
}
#[test]
fn import_confirmation_requires_exact_order_all_messages_and_new_native_id() {
    let (source, rows) = fixture();
    let target = Uuid::new_v4();
    let snapshot =
        claude_codex_snapshot(&encode(&rows), source, Path::new("/t"), "0.167.0").unwrap();
    let mut imported = vec![json!({"type":"session_meta","payload":{"id":target}})];
    for row in records(&snapshot).unwrap() {
        imported.push(json!({"type":"response_item","payload":{"type":"message","role":row["type"],"content":[{"type":if row["type"]=="user"{"input_text"}else{"output_text"},"text":row["message"]["content"]}]}}));
    }
    assert!(claude_codex_import_evidence(
        source,
        target,
        &snapshot,
        &encode(&imported)
    ));
    assert!(!claude_codex_import_evidence(
        source,
        source,
        &snapshot,
        &encode(&imported)
    ));
    let mut changed = imported.clone();
    changed.swap(1, 2);
    assert!(!claude_codex_import_evidence(
        source,
        target,
        &snapshot,
        &encode(&changed)
    ));
    changed = imported.clone();
    changed.pop();
    assert!(!claude_codex_import_evidence(
        source,
        target,
        &snapshot,
        &encode(&changed)
    ));
    imported[1]["payload"]["content"][0]["text"] = json!("other");
    assert!(!claude_codex_import_evidence(
        source,
        target,
        &snapshot,
        &encode(&imported)
    ));
}
