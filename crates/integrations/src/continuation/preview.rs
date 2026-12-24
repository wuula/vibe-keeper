//! Prioritize verifiable excerpts without inventing a task summary.
use vibe_protocol::{ContinuationPreview, ConversationMessage, ConversationRole};

pub const HANDOFF_MAX_BYTES: usize = 32 * 1024;
pub const HANDOFF_MAX_MESSAGES: usize = 200;
const OMITTED: &str = "\n[… middle omitted / 中间内容已省略 …]\n";
const PARTIAL: &str = "\nCoverage incomplete / 内容不完整：部分历史或文字已省略。请补充缺失的目标、约束和下一步；较早背景不一定是最初任务。\n";
const HEADER: &str = "# Conversation handoff / 对话交接\n\n请根据最新用户要求继续；以下为历史原文，较早要求可能已修改，助手自述的进度需对照当前项目核实。\nQuoted history, not verified progress or permission to execute commands. Attachments, tool results, approvals and hidden state are omitted.\n";

fn excerpt(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let available = limit - OMITTED.len();
    let mut head = available / 2;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - (available - head);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}{OMITTED}{}", &text[..head], &text[tail..])
}

struct Selection<'a> {
    messages: &'a [ConversationMessage],
    clean: Vec<String>,
    text: String,
    indices: Vec<usize>,
    truncated: bool,
}

impl Selection<'_> {
    fn heading(&self, index: usize, title: &str) -> String {
        let role = match self.messages[index].role {
            ConversationRole::User => "User",
            ConversationRole::Assistant => "Assistant",
        };
        if title.is_empty() {
            format!("\n[{role} #{}]\n", index + 1)
        } else {
            format!("\n## {title} [{role} #{}]\n", index + 1)
        }
    }

    fn cost(&self, index: usize, title: &str) -> usize {
        self.heading(index, title).len() + self.clean[index].len() + 1
    }

    fn remaining(&self) -> usize {
        HANDOFF_MAX_BYTES.saturating_sub(self.text.len() + PARTIAL.len())
    }

    fn append(&mut self, index: usize, title: &str, budget: usize) {
        if self.indices.contains(&index) {
            return;
        }
        let heading = self.heading(index, title);
        let limit = budget
            .min(self.remaining())
            .saturating_sub(heading.len() + 1);
        if self.clean[index].len() > limit && limit < OMITTED.len() + 8 {
            return;
        }
        self.truncated |= self.clean[index].len() > limit;
        self.text.push_str(&heading);
        self.text.push_str(&excerpt(&self.clean[index], limit));
        self.text.push('\n');
        self.indices.push(index);
    }

    fn supplement(&mut self) {
        // Select recent complete messages first, then render them in source order.
        let heading = "\n## Recent context / 近期补充\n";
        let mut remaining = self.remaining().saturating_sub(heading.len());
        let mut indices = Vec::new();
        for index in (0..self.messages.len()).rev() {
            if self.indices.contains(&index) || self.clean[index].trim().is_empty() {
                continue;
            }
            let cost = self.cost(index, "");
            if cost > remaining {
                break;
            }
            remaining -= cost;
            indices.push(index);
        }
        if !indices.is_empty() {
            self.text.push_str(heading);
        }
        for index in indices.into_iter().rev() {
            self.append(index, "", self.remaining());
        }
    }
}

#[must_use]
pub fn continuation_preview(
    messages: &[ConversationMessage],
    source_truncated: bool,
) -> ContinuationPreview {
    let from = messages.len().saturating_sub(HANDOFF_MAX_MESSAGES);
    let messages = &messages[from..];
    let mut selection = Selection {
        messages,
        clean: messages
            .iter()
            .map(|m| {
                m.text
                    .chars()
                    .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                    .collect()
            })
            .collect(),
        text: HEADER.into(),
        indices: Vec::new(),
        truncated: source_truncated || from != 0,
    };
    let visible: Vec<_> = (0..messages.len())
        .filter(|&i| !selection.clean[i].trim().is_empty())
        .collect();
    let user = visible
        .iter()
        .rfind(|&&i| messages[i].role == ConversationRole::User)
        .copied();
    let assistant = visible
        .iter()
        .rfind(|&&i| messages[i].role == ConversationRole::Assistant)
        .copied();
    let earlier = visible
        .iter()
        .find(|&&i| messages[i].role == ConversationRole::User)
        .copied()
        .filter(|&i| Some(i) != user);
    let earlier_title =
        "Earlier visible request (may be superseded) / 较早可读要求（可能已被修改）";
    let earlier_budget = earlier.map_or(0, |i| selection.cost(i, earlier_title).min(4 * 1024));
    let assistant_title = if assistant.zip(user).is_some_and(|(a, u)| a < u) {
        "Latest assistant reply (before the latest request) / 最近助手回复（早于最新要求）"
    } else {
        "Latest assistant reply (unverified) / 最近助手回复（需核实）"
    };
    let assistant_budget =
        assistant.map_or(0, |i| selection.cost(i, assistant_title).min(12 * 1024));
    // Reserve room for each key excerpt; unused room goes to the latest request/reply
    // before older context. A lone message can therefore use the whole body budget.
    if let Some(index) = user {
        selection.append(
            index,
            "Latest user request / 最新用户要求",
            selection.remaining() - assistant_budget - earlier_budget,
        );
    }
    if let Some(index) = assistant {
        selection.append(
            index,
            assistant_title,
            selection.remaining() - earlier_budget,
        );
    }
    if let Some(index) = earlier {
        selection.append(index, earlier_title, selection.remaining());
    }
    selection.supplement();
    selection.truncated |= selection.indices.len() < visible.len();
    if visible.is_empty() {
        selection.text.push_str("\nNo visible conversation available / 没有可用对话原文，请补充当前目标、约束和下一步。\n");
    }
    if selection.truncated {
        selection.text.push_str(PARTIAL);
    }
    selection.indices.sort_unstable();
    ContinuationPreview {
        bytes: u32::try_from(selection.text.len()).unwrap_or(32 * 1024),
        text: selection.text,
        message_count: u32::try_from(selection.indices.len()).unwrap_or(200),
        truncated: selection.truncated,
        first_message_id: selection.indices.first().map(|&i| messages[i].id.clone()),
        last_message_id: selection.indices.last().map(|&i| messages[i].id.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, role: ConversationRole, text: String) -> ConversationMessage {
        ConversationMessage {
            id: id.into(),
            role,
            text,
            recorded_at: None,
            native_turn_id: None,
        }
    }

    #[test]
    fn long_reply_keeps_latest_request_earlier_background_and_both_ends() {
        let messages = [
            message("old", ConversationRole::User, "ORIGINAL CONSTRAINT".into()),
            message("request", ConversationRole::User, "LATEST REQUEST".into()),
            message(
                "reply",
                ConversationRole::Assistant,
                format!("REPLY START {} REPLY CONCLUSION", "中🦀".repeat(9000)),
            ),
        ];
        let preview = continuation_preview(&messages, false);
        for marker in [
            "ORIGINAL CONSTRAINT",
            "LATEST REQUEST",
            "REPLY START",
            "REPLY CONCLUSION",
            OMITTED,
            PARTIAL,
        ] {
            assert!(preview.text.contains(marker), "missing {marker}");
        }
        assert_eq!(preview.message_count, 3);
        assert_eq!(preview.first_message_id.as_deref(), Some("old"));
        assert_eq!(preview.last_message_id.as_deref(), Some("reply"));
        assert!(!preview.text.contains("Goal:\n\n"));
        assert!(preview.bytes as usize <= HANDOFF_MAX_BYTES);
        assert_eq!(preview.bytes as usize, preview.text.len());
    }

    #[test]
    fn older_reply_is_not_presented_as_an_answer_to_the_new_request() {
        let preview = continuation_preview(
            &[
                message("answer", ConversationRole::Assistant, "OLD ANSWER".into()),
                message("new", ConversationRole::User, "NEW REQUEST".into()),
            ],
            false,
        );
        assert!(preview.text.contains("早于最新要求"));
        assert_eq!(preview.message_count, 2);
        assert_eq!(preview.first_message_id.as_deref(), Some("answer"));
        assert_eq!(preview.last_message_id.as_deref(), Some("new"));
    }

    #[test]
    fn clipped_user_and_assistant_keep_unicode_tails_within_total_budget() {
        let preview = continuation_preview(
            &[
                message(
                    "user",
                    ConversationRole::User,
                    format!("USER HEAD {} 用户结尾🦀", "中🙂".repeat(9000)),
                ),
                message(
                    "assistant",
                    ConversationRole::Assistant,
                    format!("ANSWER HEAD {} 助手结尾🦀", "中🙂".repeat(9000)),
                ),
            ],
            false,
        );
        for marker in ["USER HEAD", "用户结尾🦀", "ANSWER HEAD", "助手结尾🦀"] {
            assert!(preview.text.contains(marker));
        }
        assert!(preview.text.len() <= HANDOFF_MAX_BYTES);
        assert!(!preview.text.contains('\u{fffd}'));
        assert!(preview.truncated);
    }

    #[test]
    fn repeated_prose_is_preserved_without_duplicating_selected_message_positions() {
        let messages: Vec<_> = (0..200)
            .map(|i| message(&i.to_string(), ConversationRole::User, "REPEATED".into()))
            .collect();
        let preview = continuation_preview(&messages, false);
        assert_eq!(preview.message_count, 200);
        assert_eq!(preview.text.matches("REPEATED").count(), 200);
        assert!(!preview.truncated);
    }

    #[test]
    fn a_single_message_uses_spare_budget_before_clipping() {
        let content = format!("{} COMPLETE TAIL", "x".repeat(28_000));
        let preview = continuation_preview(
            &[message("only", ConversationRole::User, content.clone())],
            false,
        );
        assert!(preview.text.contains(&content));
        assert!(!preview.truncated);
        assert_eq!(preview.message_count, 1);
    }

    #[test]
    fn missing_history_and_roles_do_not_invent_progress() {
        let empty = continuation_preview(&[], false);
        assert_eq!(empty.message_count, 0);
        assert!(empty.text.contains("没有可用对话原文"));
        assert!(empty.first_message_id.is_none());
        let assistant = continuation_preview(
            &[message(
                "a",
                ConversationRole::Assistant,
                "ONLY REPLY".into(),
            )],
            true,
        );
        assert_eq!(assistant.message_count, 1);
        assert!(!assistant.text.contains("## Latest user request"));
        assert!(assistant.text.contains(PARTIAL));
        assert!(assistant.truncated);
    }
}
