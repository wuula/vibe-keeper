use crate::{
    history::HistoryCollector,
    history_text::{claude_text, codex_user_text},
};
use serde_json::json;

#[test]
fn codex_visible_progress_updates_history_and_summary_without_internal_messages() {
    for field in ["phase", "channel"] {
        let mut history = HistoryCollector::default();
        let mut summary = HistoryCollector::default();
        let records = [
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-live"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"检查同步"}]}}),
            json!({"type":"event_msg","payload":{"type":"agent_message",field:"commentary","message":"正在检查原生记录"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant",field:"commentary","content":[{"type":"output_text","text":"正在检查原生记录"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","channel":"analysis","phase":"commentary","content":[{"type":"output_text","text":"PRIVATE thought"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant",field:"commentary","recipient":"functions.exec","content":[{"type":"output_text","text":"PRIVATE tool"}]}}),
            json!({"type":"response_item","payload":{"type":"agent_message","author":"/root/child","recipient":"/root","content":[{"type":"input_text","text":"PRIVATE agent"}]}}),
        ];
        for (index, record) in records.iter().enumerate() {
            for collector in [&mut history, &mut summary] {
                collector.set_record_identity(
                    "session",
                    index as u64,
                    &serde_json::to_vec(record).unwrap(),
                );
                collector.codex(record);
            }
            summary.retain_latest_identity();
        }
        let history = history.finish();
        let summary = summary.finish();
        assert_eq!(history.messages.len(), 2);
        let progress = &history.messages[1];
        assert_eq!(progress.text, "正在检查原生记录");
        assert_eq!(progress.native_turn_id.as_deref(), Some("turn-live"));
        assert_eq!(summary.messages[0].id, progress.id);
        assert!(summary.messages[0].text.is_empty());

        let mut fallback = HistoryCollector::default();
        fallback.codex(&records[2]);
        assert_eq!(fallback.finish().messages[0].text, progress.text);
    }
}

#[test]
fn codex_hides_internal_channels_rules_and_mirrors_without_losing_the_request() {
    let mut history = HistoryCollector::default();
    let records = [
        json!({"type":"event_msg","payload":{"type":"agent_message","message":"PRIVATE mirror"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"PRIVATE developer"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /repo\n<INSTRUCTIONS>PRIVATE rules</INSTRUCTIONS>"},{"type":"input_text","text":"<environment_context>PRIVATE environment</environment_context>\n实际问题：请解释规则"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","channel":"analysis","content":[{"type":"output_text","text":"PRIVATE thought"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"reasoning","content":[{"type":"output_text","text":"PRIVATE process"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","recipient":"functions.exec","content":[{"type":"output_text","text":"PRIVATE tool"}]}}),
        json!({"type":"response_item","payload":{"type":"reasoning","summary":[{"text":"PRIVATE reasoning"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","channel":"final","phase":"final_answer","content":[{"type":"output_text","text":"实际回答\n```xml\n<system-reminder>example</system-reminder>\n```"}]}}),
    ];
    assert_eq!(
        codex_user_text(&records[2]).unwrap().trim(),
        "实际问题：请解释规则"
    );
    for (index, record) in records.iter().enumerate() {
        history.set_record_identity(
            "session",
            index as u64,
            &serde_json::to_vec(record).unwrap(),
        );
        history.codex(record);
    }
    let result = history.finish();
    assert_eq!(result.messages.len(), 2);
    assert_eq!(result.messages[0].text.trim(), "实际问题：请解释规则");
    assert!(result.messages[1].text.starts_with("实际回答"));
    assert!(result.messages[1].text.contains("<system-reminder>example"));
    assert!(
        result
            .messages
            .iter()
            .all(|message| !message.text.contains("PRIVATE"))
    );
}

#[test]
fn codex_event_only_history_filters_context_and_process_but_keeps_visible_text() {
    let mut history = HistoryCollector::default();
    for payload in [
        json!({"type":"user_message","message":"<environment_context>PRIVATE</environment_context>"}),
        json!({"type":"user_message","message":"继续"}),
        json!({"type":"agent_reasoning","text":"PRIVATE"}),
        json!({"type":"agent_message","phase":"reasoning","message":"PRIVATE"}),
        json!({"type":"agent_message","channel":"analysis","message":"PRIVATE"}),
        json!({"type":"agent_message","phase":"final_answer","message":"回答"}),
    ] {
        history.codex(&json!({"type":"event_msg","payload":payload}));
    }
    assert_eq!(
        history
            .finish()
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        vec!["继续", "回答"]
    );

    let mut mirrored = HistoryCollector::default();
    mirrored
        .codex(&json!({"type":"event_msg","payload":{"type":"agent_message","message":"PRIVATE"}}));
    mirrored.codex(&json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"reasoning","content":[{"type":"output_text","text":"PRIVATE"}]}}));
    assert!(mirrored.finish().messages.is_empty());
}

#[test]
fn claude_hides_meta_compaction_thinking_and_tools_in_history_and_preview() {
    let mut history = HistoryCollector::default();
    for flag in ["isMeta", "isCompactSummary", "isApiErrorMessage"] {
        let record = json!({"type":"user",flag:true,"message":{"content":"PRIVATE"}});
        assert!(claude_text(&record).is_none());
        history.claude(&record);
    }
    history.claude(&json!({"type":"system","message":{"content":"PRIVATE"}}));
    history
        .claude(&json!({"type":"assistant","message":{"phase":"commentary","content":"PRIVATE"}}));
    history.claude(
        &json!({"type":"assistant","message":{"channel":"commentary","content":"PRIVATE"}}),
    );
    history.claude(
        &json!({"type":"user","message":{"content":[{"type":"tool_result","content":"PRIVATE"}]}}),
    );
    let request = json!({"type":"user","message":{"content":[{"type":"text","text":"<system-reminder>PRIVATE</system-reminder>"},{"type":"text","text":"问题正文"}]}});
    assert_eq!(claude_text(&request).as_deref(), Some("问题正文"));
    history.claude(&request);
    history.claude(&json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"PRIVATE"},{"type":"redacted_thinking","data":"PRIVATE"},{"type":"tool_use","input":"PRIVATE"},{"type":"text","text":"回答正文"}]}}));
    assert_eq!(
        history
            .finish()
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        vec!["问题正文", "回答正文"]
    );
}

#[test]
fn claude_api_errors_survive_later_messages_without_becoming_answers_or_summary_text() {
    let error = json!({"type":"assistant","uuid":"native-error","isApiErrorMessage":true,
        "timestamp":"2026-10-18T08:33:48.830Z","message":{"content":[
            {"type":"thinking","thinking":"PRIVATE"},
            {"type":"text","text":"API Error: 400 isolated failure\u{1b}"}]}});
    let mut history = HistoryCollector::default();
    let mut summary = HistoryCollector::default();
    for (index, record) in [
        json!({"type":"user","message":{"content":"hi"}}),
        error.clone(),
        json!({"type":"user","message":{"content":"continue"}}),
        json!({"type":"assistant","message":{"content":"recovered"}}),
    ]
    .iter()
    .enumerate()
    {
        for collector in [&mut history, &mut summary] {
            collector.set_record_identity(
                "session",
                index as u64,
                &serde_json::to_vec(record).unwrap(),
            );
            collector.claude(record);
        }
        summary.retain_latest_identity();
    }
    let result = history.finish();
    assert_eq!(result.messages.len(), 3);
    assert_eq!(result.diagnostics.len(), 1);
    let diagnostic = &result.diagnostics[0];
    assert_eq!(diagnostic.text, "API Error: 400 isolated failure");
    assert_eq!(
        diagnostic.recorded_at.as_deref(),
        Some("2026-10-18T08:33:48.830Z")
    );
    assert!(diagnostic.native_turn_id.is_none());
    assert_eq!(
        diagnostic.after_message_id.as_ref(),
        Some(&result.messages[0].id)
    );
    assert!(!format!("{diagnostic:?}").contains("isolated failure"));
    let summary = summary.finish();
    assert_eq!(summary.messages[0].id, result.messages[2].id);
    assert!(summary.messages[0].text.is_empty());
    assert!(summary.diagnostics.is_empty());
    let mut only_error = HistoryCollector::default();
    only_error.claude(&error);
    let only_error = only_error.finish();
    assert!(only_error.messages.is_empty());
    assert_eq!(only_error.diagnostics.len(), 1);
    assert!(only_error.diagnostics[0].after_message_id.is_none());
}

#[test]
fn claude_diagnostics_are_bounded_and_never_promote_private_or_ordinary_text() {
    let mut history = HistoryCollector::default();
    for record in [
        json!({"type":"assistant","message":{"content":"API Error: ordinary answer"}}),
        json!({"type":"user","isApiErrorMessage":true,"message":{"content":"PRIVATE"}}),
        json!({"type":"system","subtype":"warning","message":{"content":"PRIVATE"}}),
        json!({"type":"assistant","isApiErrorMessage":true,"isMeta":true,"message":{"content":"PRIVATE"}}),
        json!({"type":"assistant","isApiErrorMessage":true,"message":{"channel":"analysis","content":"PRIVATE"}}),
    ] {
        history.claude(&record);
    }
    assert!(history.finish().diagnostics.is_empty());
    let mut history = HistoryCollector::default();
    for _ in 0..70 {
        history.claude(&json!({"type":"assistant","isApiErrorMessage":true,
            "message":{"content":"中".repeat(4000)}}));
    }
    let result = history.finish();
    assert!(result.truncated);
    assert!(result.messages.is_empty());
    assert!(result.diagnostics.len() <= 64);
    assert!(
        result
            .diagnostics
            .iter()
            .map(|item| item.text.len())
            .sum::<usize>()
            <= 64 * 1024
    );
    assert!(
        result
            .diagnostics
            .iter()
            .all(|item| item.text.len() <= 8192 && item.text.chars().all(|ch| ch == '中'))
    );
}

#[test]
fn hidden_records_do_not_advance_the_latest_visible_message_identity() {
    for tool in ["codex", "claude"] {
        let visible = if tool == "codex" {
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"回答"}]}})
        } else {
            json!({"type":"assistant","message":{"content":"回答"}})
        };
        let hidden = if tool == "codex" {
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>PRIVATE</environment_context>"}]}})
        } else {
            json!({"type":"user","isMeta":true,"message":{"content":"PRIVATE"}})
        };
        let mut full = HistoryCollector::default();
        let mut summary = HistoryCollector::default();
        for (index, record) in [visible, hidden].iter().enumerate() {
            for collector in [&mut full, &mut summary] {
                collector.set_record_identity(
                    "session",
                    index as u64,
                    &serde_json::to_vec(record).unwrap(),
                );
                if tool == "codex" {
                    collector.codex(record);
                } else {
                    collector.claude(record);
                }
            }
            summary.retain_latest_identity();
        }
        let full = full.finish();
        let summary = summary.finish();
        assert_eq!(full.messages.len(), 1);
        assert_eq!(summary.messages.len(), 1);
        assert_eq!(full.messages[0].id, summary.messages[0].id);
        assert_eq!(full.messages[0].text, "回答");
        assert!(summary.messages[0].text.is_empty());
    }
}

#[test]
fn claude_errors_anchor_to_the_preceding_visible_message_in_native_order() {
    let mut history = HistoryCollector::default();
    for record in [
        json!({"type":"user","message":{"content":"hi"}}),
        json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"PRIVATE"}]}}),
        json!({"type":"assistant","isApiErrorMessage":true,"message":{"content":"error one"}}),
        json!({"type":"assistant","isApiErrorMessage":true,"message":{"content":"error one retry"}}),
        json!({"type":"user","message":{"content":"hi"}}),
        json!({"type":"assistant","isApiErrorMessage":true,"message":{"content":"error two"}}),
        json!({"type":"assistant","message":{"content":"recovered"}}),
    ] {
        history.claude(&record);
    }
    let result = serde_json::to_value(history.finish()).unwrap();
    assert_eq!(
        result["diagnostics"][0]["after_message_id"],
        result["messages"][0]["id"]
    );
    assert_eq!(
        result["diagnostics"][1]["after_message_id"],
        result["messages"][0]["id"]
    );
    assert_eq!(
        result["diagnostics"][2]["after_message_id"],
        result["messages"][1]["id"]
    );
    assert!(result["diagnostics"][0].get("native_turn_id").is_none());
}
