use super::*;
use crate::{SessionSnapshot, desktop_session};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use vibe_protocol::{
    ConversationActions, ConversationMessage, ConversationRuntimeStatus, ConversationSourceStatus,
    ConversationSummary, ConversationTerminalReplyResult, TerminalReplyReason, ToolKind,
    ToolSessionId,
};

fn summary(tool: ToolKind, number: u32, project: &str) -> ConversationSummary {
    ConversationSummary {
        completion_pending: false,
        not_started: false,
        embedded_terminal: false,
        guard_enabled: false,
        session_id: ToolSessionId::parse(format!(
            "{}:012345abcdef:00000000-0000-4000-8000-{number:012}",
            crate::tool_value(tool)
        ))
        .unwrap(),
        tool,
        working_directory: project.into(),
        display_name: None,
        latest_message_id: Some(format!("reply-{number}")),
        native_turn_id: Some("current-turn".into()),
        status: ConversationRuntimeStatus::Completed,
        created_at: None,
        updated_at: None,
        preview: "PRIVATE USER PROMPT: must never become a reply excerpt".into(),
        actions: ConversationActions {
            send: false,
            stop: false,
            fork: false,
            guard: false,
            send_unavailable_reason: None,
        },
        launch_config: None,
        config_file_state: None,
        session_config: None,
    }
}

fn snapshot(summaries: &[ConversationSummary]) -> SessionSnapshot {
    let mut sources: Vec<ConversationSourceStatus> = Vec::new();
    for summary in summaries {
        if !sources.iter().any(|source| source.tool == summary.tool) {
            sources.push(ConversationSourceStatus {
                tool: summary.tool,
                source_id: format!("{}:012345abcdef", crate::tool_value(summary.tool)),
                available: true,
                error_code: None,
            });
        }
    }
    SessionSnapshot {
        sources,
        sessions: summaries
            .iter()
            .map(|row| desktop_session(row.clone(), None, None))
            .collect(),
        last_updated_at_ms: Some(1),
        discovery_duration_ms: 0,
        read_duration_ms: 0,
    }
}

fn event(summary: &ConversationSummary, kind: AttentionKind) -> AttentionEvent {
    AttentionEvent {
        id: 1,
        session_id: summary.session_id.to_string(),
        kind,
        at_ms: 2,
        read: false,
    }
}

fn reply_message(id: &str, text: &str) -> ConversationMessage {
    ConversationMessage {
        id: id.into(),
        role: ConversationRole::Assistant,
        text: text.into(),
        recorded_at: None,
        native_turn_id: Some("current-turn".into()),
    }
}

fn confirmed(id: &str, text: &str) -> ConversationTerminalReplyResult {
    ConversationTerminalReplyResult::Confirmed {
        message: reply_message(id, text),
    }
}

fn terminal_reader(
    read: impl Fn() -> ConversationTerminalReplyResult + Send + Sync + 'static,
) -> ReplyReader {
    Arc::new(move |_| {
        let result = read();
        Box::pin(async move { ReplyRead::terminal(result) })
    })
}

fn counting_terminal_reader(
    calls: Arc<AtomicUsize>,
    read: impl Fn(usize) -> ConversationTerminalReplyResult + Send + Sync + 'static,
) -> ReplyReader {
    Arc::new(move |_| {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        let result = read(call);
        Box::pin(async move { ReplyRead::terminal(result) })
    })
}

fn never_cancelled() -> CancelCheck {
    Arc::new(|| false)
}
fn pending(summary: &ConversationSummary) -> PendingNotifications {
    observe_pending(
        &[event(summary, AttentionKind::Completed)],
        Some(&snapshot(std::slice::from_ref(summary))),
    )
}

#[tokio::test(start_paused = true)]
async fn verified_reply_uses_its_project_and_session_name_without_exporting_private_context() {
    let conversation = summary(ToolKind::Codex, 1, "/work/team-a/vibe-keeper");
    let mut snapshot = snapshot(std::slice::from_ref(&conversation));
    snapshot.sessions[0].name = "通知修复".into();
    let serialized = serde_json::to_value(&snapshot).unwrap();
    assert!(serialized["sessions"][0].get("latestMessageId").is_none());
    assert!(serialized["sessions"][0].get("latest_message_id").is_none());
    let batch = observe_pending(
        &[event(&conversation, AttentionKind::Completed)],
        Some(&snapshot),
    )
    .prepare(
        terminal_reader(|| confirmed("reply-1", "已修复通知显示，验证通过。")),
        never_cancelled(),
        Locale::ZhCn,
    )
    .await;
    assert_eq!(batch.notifications.len(), 1);
    assert_eq!(batch.notifications[0].title, "[Codex] 通知修复 · 回复完成");
    assert_eq!(
        batch.notifications[0].body,
        "/work/team-a/vibe-keeper\n已修复通知显示，验证通过。"
    );
    assert!(!batch.notifications[0].body.contains("PRIVATE"));
}

#[tokio::test(start_paused = true)]
async fn same_named_mac_and_windows_projects_keep_their_own_path_and_reply() {
    let conversations = [
        summary(ToolKind::Codex, 1, "/work/team-a/vibe-keeper"),
        summary(ToolKind::Codex, 2, "/work/team-b/vibe-keeper"),
        summary(ToolKind::Codex, 3, r"C:\work\team-a\vibe-keeper"),
        summary(ToolKind::Codex, 4, r"D:\work\team-b\vibe-keeper"),
    ];
    let events: Vec<_> = conversations
        .iter()
        .map(|row| event(row, AttentionKind::Completed))
        .collect();
    let mut snapshot = snapshot(&conversations);
    for row in &mut snapshot.sessions {
        row.name = "相同名称".into();
    }
    let replies: HashMap<_, _> = conversations
        .iter()
        .enumerate()
        .map(|(index, row)| (row.session_id.to_string(), format!("项目 {index} 的回复")))
        .collect();
    let reader: ReplyReader = Arc::new(move |target| {
        let text = replies.get(&target.session_id).cloned().unwrap_or_default();
        Box::pin(async move { ReplyRead::terminal(confirmed("reply-1", &text)) })
    });
    let batch = observe_pending(&events, Some(&snapshot))
        .prepare(reader, never_cancelled(), Locale::ZhCn)
        .await;
    for (index, notification) in batch.notifications.iter().enumerate() {
        assert_eq!(notification.title, "[Codex] 相同名称 · 回复完成");
        assert_eq!(
            notification.body,
            format!(
                "{}\n项目 {index} 的回复",
                conversations[index].working_directory.display()
            )
        );
    }
}

#[tokio::test(start_paused = true)]
async fn text_limits_preserve_unicode_and_clean_line_breaks_and_controls() {
    let path = format!("/Users/{}/项目/vibe-keeper", "长目录🙂".repeat(50));
    let conversation = summary(ToolKind::Codex, 1, &path);
    let mut snapshot = snapshot(std::slice::from_ref(&conversation));
    snapshot.sessions[0].name = "名称🙂".repeat(60);
    let reply = "回复🙂".repeat(60);
    let batch = observe_pending(
        &[event(&conversation, AttentionKind::Completed)],
        Some(&snapshot),
    )
    .prepare(
        terminal_reader(move || confirmed("reply-1", &reply)),
        never_cancelled(),
        Locale::ZhCn,
    )
    .await;
    assert_eq!(batch.notifications[0].title.chars().count(), 80);
    assert!(batch.notifications[0].title.starts_with("[Codex] 名称🙂"));
    assert!(batch.notifications[0].title.ends_with("… · 回复完成"));
    let (path, excerpt) = batch.notifications[0].body.split_once('\n').unwrap();
    assert_eq!(path.chars().count(), 160);
    assert!(path.starts_with("/Users/"));
    assert!(path.contains('…'));
    assert!(path.ends_with("/项目/vibe-keeper"));
    assert_eq!(excerpt.chars().count(), 100);
    assert!(excerpt.ends_with('…'));
    assert_eq!(
        body(
            "\t /work/\0project \r\n",
            Some("\t已完成\0修复。\r\n 下一步\u{7}验证🙂。 \n"),
            false,
            Locale::ZhCn
        ),
        "/work/project\n已完成修复。 下一步验证🙂。"
    );
    assert_eq!(
        body(" \t\n", None, false, Locale::ZhCn),
        format!("项目路径未知\n{}", text::no_reply_snippet(Locale::ZhCn))
    );
    let exact_limit = "字".repeat(100);
    assert_eq!(
        body(
            "/work",
            Some(&format!("{exact_limit}\t\n\0")),
            false,
            Locale::ZhCn
        ),
        format!("/work\n{exact_limit}")
    );
    let test = test_notification(Locale::ZhCn);
    assert_eq!(test.title, "Vibe Keeper · 测试通知");
    assert!(test.body.starts_with("/示例项目/vibe-keeper\n"));
}

#[tokio::test(start_paused = true)]
async fn failed_and_paused_events_for_one_session_merge_into_one_notification() {
    let mut conversation = summary(ToolKind::Codex, 1, "/work/project");
    conversation.status = ConversationRuntimeStatus::Failed;
    let events = [
        event(&conversation, AttentionKind::Failed),
        event(&conversation, AttentionKind::GuardPaused),
        event(&conversation, AttentionKind::Failed),
    ];
    let calls = Arc::new(AtomicUsize::new(0));
    let batch = observe_pending(&events, Some(&snapshot(&[conversation])))
        .prepare(
            counting_terminal_reader(calls.clone(), |_| confirmed("reply-1", "本轮已报告失败。")),
            never_cancelled(),
            Locale::ZhCn,
        )
        .await;
    assert_eq!(batch.notifications.len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        batch.notifications[0]
            .title
            .ends_with(" · 回复失败 · 守护暂停")
    );
    assert_eq!(
        batch.notifications[0].body,
        "/work/project\n本轮已报告失败。"
    );
    let (filtered_title, filtered_body) = batch.notifications[0]
        .content(false)
        .expect("guard pause remains deliverable");
    assert!(filtered_title.ends_with(" · 守护暂停"));
    assert!(!filtered_title.contains("回复失败"));
    assert_eq!(
        filtered_body,
        "/work/project\n暂无可确认的回复片段，请打开应用查看。"
    );
}

#[tokio::test(start_paused = true)]
async fn failed_event_without_a_confirmed_reply_explicitly_reports_the_error() {
    let mut conversation = summary(ToolKind::Codex, 1, "/work/project");
    conversation.status = ConversationRuntimeStatus::Failed;
    let batch = observe_pending(
        &[event(&conversation, AttentionKind::Failed)],
        Some(&snapshot(std::slice::from_ref(&conversation))),
    )
    .prepare(
        terminal_reader(|| ConversationTerminalReplyResult::Rejected {
            reason: TerminalReplyReason::IdentityMismatch,
        }),
        never_cancelled(),
        Locale::ZhCn,
    )
    .await;
    // ADR0366: the default `Codex · <dir>` name is not repeated after the tool tag.
    assert_eq!(batch.notifications[0].title, "[Codex] project · 回复失败");
    assert_eq!(
        batch.notifications[0].body,
        "/work/project\n本轮回复发生错误，请打开应用查看错误详情。"
    );
    assert!(batch.notifications[0].content(false).is_none());
    assert!(!batch.notifications[0].body.contains("暂无可确认"));
}

#[tokio::test]
async fn four_parallel_reads_keep_event_order_and_overflow_counts_sessions_once() {
    let conversations: Vec<_> = (1..=7)
        .map(|number| summary(ToolKind::Codex, number, &format!("/work/{number}")))
        .collect();
    let mut events: Vec<_> = conversations
        .iter()
        .map(|row| event(row, AttentionKind::Completed))
        .collect();
    events.push(event(&conversations[6], AttentionKind::GuardPaused));
    let pending = observe_pending(&events, Some(&snapshot(&conversations)));
    let (started, mut requests) =
        tokio::sync::mpsc::unbounded_channel::<(String, tokio::sync::oneshot::Sender<String>)>();
    let (completed, mut completions) = tokio::sync::mpsc::unbounded_channel::<String>();
    let reader: ReplyReader = Arc::new(move |target| {
        let id = target.session_id.clone();
        let (send, reply) = tokio::sync::oneshot::channel::<String>();
        started.send((id.clone(), send)).unwrap();
        let completed = completed.clone();
        Box::pin(async move {
            let text = reply.await.ok();
            completed.send(id).unwrap();
            match text {
                Some(text) => ReplyRead::terminal(confirmed("reply-1", &text)),
                None => ReplyRead::Unavailable,
            }
        })
    });
    let task = tokio::spawn(pending.prepare(reader, never_cancelled(), Locale::ZhCn));
    let mut senders = Vec::new();
    for _ in 0..4 {
        senders.push(
            tokio::time::timeout(Duration::from_secs(2), requests.recv())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    assert!(requests.try_recv().is_err(), "no fifth detail may be read");
    for (id, sender) in senders.into_iter().rev() {
        sender.send(format!("对应回复 {id}")).unwrap();
        assert_eq!(completions.recv().await.unwrap(), id);
    }
    let batch = task.await.unwrap();
    assert_eq!(batch.notifications.len(), 5);
    for (notification, row) in batch.notifications.iter().zip(&conversations).take(4) {
        assert_eq!(
            notification.body,
            format!(
                "{}\n对应回复 {}",
                row.working_directory.display(),
                row.session_id
            )
        );
    }
    assert_eq!(
        batch.notifications[4].body,
        "另外 3 个会话状态变化，请打开应用查看 AI 会话。"
    );
}

#[tokio::test(start_paused = true)]
async fn unavailable_or_ambiguous_rows_never_supply_a_path_or_reply() {
    let conversation = summary(ToolKind::Codex, 1, "/private/project");
    for ambiguous in [false, true] {
        let mut rows = snapshot(std::slice::from_ref(&conversation));
        if ambiguous {
            let mut other = conversation.clone();
            other.working_directory = "/private/other-project".into();
            rows.sessions.push(desktop_session(other, None, None));
        } else {
            rows.sources[0].available = false;
        }
        let notifications = observe_pending(
            &[event(&conversation, AttentionKind::Completed)],
            Some(&rows),
        )
        .prepare_without_reply(Locale::ZhCn)
        .await;
        assert_eq!(notifications.len(), 1);
        assert!(!notifications[0].body.contains("/private"));
        assert!(notifications[0].body.contains("1 个会话"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_duplicate_row_beyond_the_retained_capacity_stays_ambiguous() {
    let conversations: Vec<_> = (1..=4096)
        .map(|number| summary(ToolKind::Codex, number, "/work/project"))
        .collect();
    let event = event(&conversations[0], AttentionKind::Completed);
    let mut duplicate = conversations[0].clone();
    duplicate.working_directory = "/other/project".into();
    let mut rows = conversations;
    rows.push(duplicate);
    let notifications = observe_pending(&[event], Some(&snapshot(&rows)))
        .prepare_without_reply(Locale::ZhCn)
        .await;
    assert_eq!(notifications.len(), 1);
    assert!(!notifications[0].body.contains("/project"));
}

#[tokio::test(start_paused = true)]
async fn recoverable_terminal_states_retry_at_the_bounded_schedule() {
    let conversation = summary(ToolKind::Codex, 1, "/work/vibe-keeper");
    let attempts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = attempts.clone();
    let read: ReplyReader = Arc::new(move |_| {
        let recorded = recorded.clone();
        Box::pin(async move {
            recorded.lock().unwrap().push(tokio::time::Instant::now());
            ReplyRead::terminal(ConversationTerminalReplyResult::Pending)
        })
    });
    let started = tokio::time::Instant::now();
    let batch = pending(&conversation)
        .prepare(read, never_cancelled(), Locale::ZhCn)
        .await;
    let offsets: Vec<u128> = attempts
        .lock()
        .unwrap()
        .iter()
        .map(|at| at.duration_since(started).as_millis())
        .collect();
    assert_eq!(offsets, vec![120, 420, 1220]);
    assert_eq!(batch.reasons, vec![TerminalReplyReason::Deadline]);
    assert!(
        batch.notifications[0]
            .body
            .ends_with(text::no_reply_snippet(Locale::ZhCn))
    );
}

#[tokio::test(start_paused = true)]
async fn permanent_rejections_are_never_retried() {
    let conversation = summary(ToolKind::Codex, 1, "/work/vibe-keeper");
    let calls = Arc::new(AtomicUsize::new(0));
    let read = counting_terminal_reader(calls.clone(), |_| {
        ConversationTerminalReplyResult::Rejected {
            reason: TerminalReplyReason::IdentityMismatch,
        }
    });
    let batch = pending(&conversation)
        .prepare(read, never_cancelled(), Locale::ZhCn)
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(batch.reasons, vec![TerminalReplyReason::IdentityMismatch]);
    assert!(
        batch.notifications[0]
            .body
            .ends_with(text::no_reply_snippet(Locale::ZhCn))
    );
}

#[tokio::test(start_paused = true)]
async fn a_confirmed_terminal_reply_is_read_and_delivered_once() {
    let conversation = summary(ToolKind::Codex, 1, "/work/vibe-keeper");
    let calls = Arc::new(AtomicUsize::new(0));
    let read = counting_terminal_reader(calls.clone(), |_| confirmed("reply-1", "最终回复。"));
    let batch = pending(&conversation)
        .prepare(read, never_cancelled(), Locale::ZhCn)
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(batch.reasons.is_empty());
    assert_eq!(batch.notifications.len(), 1);
    assert_eq!(batch.notifications[0].body, "/work/vibe-keeper\n最终回复。");
}

#[tokio::test(start_paused = true)]
async fn cancelled_preparation_drops_every_pending_notification() {
    let conversation = summary(ToolKind::Codex, 1, "/work/vibe-keeper");
    let checks = Arc::new(AtomicUsize::new(0));
    let counter = checks.clone();
    let cancel: CancelCheck = Arc::new(move || counter.fetch_add(1, Ordering::SeqCst) > 0);
    let batch = pending(&conversation)
        .prepare(
            terminal_reader(|| ConversationTerminalReplyResult::Pending),
            cancel,
            Locale::ZhCn,
        )
        .await;
    assert!(batch.notifications.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_slow_reader_stays_inside_the_hard_preparation_budget() {
    let conversation = summary(ToolKind::Codex, 1, "/work/vibe-keeper");
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let read: ReplyReader = Arc::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            ReplyRead::Unavailable
        })
    });
    let started = tokio::time::Instant::now();
    let batch = pending(&conversation)
        .prepare(read, never_cancelled(), Locale::ZhCn)
        .await;
    assert!(started.elapsed() <= PREPARE_BUDGET);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(batch.reasons, vec![TerminalReplyReason::Deadline]);
}

#[tokio::test(start_paused = true)]
async fn a_long_session_read_on_a_busy_computer_still_delivers_the_reply() {
    let conversation = summary(ToolKind::Claude, 1, "/work/vibe-keeper");
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let read: ReplyReader = Arc::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(2500)).await;
            ReplyRead::terminal(confirmed("reply-1", "最终回复。"))
        })
    });
    let batch = pending(&conversation)
        .prepare(read, never_cancelled(), Locale::ZhCn)
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(batch.reasons.is_empty());
    assert_eq!(batch.notifications[0].body, "/work/vibe-keeper\n最终回复。");
}

#[tokio::test(start_paused = true)]
async fn a_session_without_a_proven_terminal_turn_is_never_read() {
    for missing in ["turn", "status"] {
        let mut conversation = summary(ToolKind::Codex, 1, "/work/vibe-keeper");
        match missing {
            "turn" => conversation.native_turn_id = None,
            _ => conversation.status = ConversationRuntimeStatus::InProgress,
        }
        let batch = pending(&conversation)
            .prepare(
                terminal_reader(|| panic!("no proven terminal turn may be read")),
                never_cancelled(),
                Locale::ZhCn,
            )
            .await;
        assert!(batch.reasons.is_empty());
        assert!(
            batch.notifications[0]
                .body
                .ends_with(text::no_reply_snippet(Locale::ZhCn)),
            "{missing}"
        );
    }
}

#[tokio::test]
async fn navigation_identity_is_exact_and_ambiguous_summaries_have_no_target() {
    let conversation = summary(ToolKind::Codex, 1, "/work/project");
    let event = event(&conversation, AttentionKind::Completed);
    let notifications = observe_pending(
        std::slice::from_ref(&event),
        Some(&snapshot(std::slice::from_ref(&conversation))),
    )
    .prepare_without_reply(Locale::ZhCn)
    .await;
    let identity = notifications[0].identity.as_ref().unwrap();
    assert_eq!(identity.session_id, conversation.session_id.to_string());
    assert_eq!(identity.turn_id, conversation.native_turn_id);
    assert!(identity.completed_only);
    let notifications = observe_pending(
        &[event],
        Some(&snapshot(&[conversation.clone(), conversation])),
    )
    .prepare_without_reply(Locale::ZhCn)
    .await;
    assert!(notifications[0].identity.is_none());
}

#[tokio::test(start_paused = true)]
async fn titles_tag_the_ai_tool_in_both_locales() {
    let claude = summary(ToolKind::Claude, 1, "/work/api");
    let codex = summary(ToolKind::Codex, 2, "/work/web");
    let mut snapshot = snapshot(&[claude.clone(), codex.clone()]);
    snapshot.sessions[1].name = "整理发布说明".into();
    for (locale, completed) in [
        (Locale::ZhCn, "回复完成"),
        (Locale::EnUs, "Reply completed"),
    ] {
        let batch = observe_pending(
            &[
                event(&claude, AttentionKind::Completed),
                event(&codex, AttentionKind::Completed),
            ],
            Some(&snapshot),
        )
        .prepare(
            terminal_reader(|| confirmed("reply-1", "完成")),
            never_cancelled(),
            locale,
        )
        .await;
        let titles: Vec<_> = batch
            .notifications
            .iter()
            .map(|row| row.title.as_str())
            .collect();
        assert_eq!(
            titles,
            [
                format!("[Claude Code] api · {completed}"),
                format!("[Codex] 整理发布说明 · {completed}"),
            ]
        );
    }
    let test = test_notification(Locale::ZhCn);
    assert!(!test.title.starts_with('['));
}
