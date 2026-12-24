//! Native presentation envelopes only. Never remove ordinary prose by keyword.
use serde_json::Value;

pub(crate) fn internal_message(message: &Value) -> bool {
    // Codex commentary is user-visible progress, not private reasoning. Suppressing it makes
    // a running conversation appear frozen until the final answer has been written.
    ["channel", "phase"]
        .iter()
        .any(|key| matches!(message[*key].as_str(), Some("analysis" | "reasoning")))
        || message["recipient"].as_str().is_some_and(|to| to != "all")
}

pub(crate) fn claude_internal(record: &Value) -> bool {
    // Native peer input is marked isMeta, but its verified envelope contains the
    // actual submitted message. Keep every other internal classification intact.
    (record["isMeta"] == true && crate::claude_native::received_input(record).is_none())
        || ["isCompactSummary", "isApiErrorMessage"]
            .iter()
            .any(|key| record[*key] == true)
        || internal_message(&record["message"])
        || ["channel", "phase"]
            .iter()
            .any(|key| record["message"][*key] == "commentary")
}

pub(crate) fn input_text(mut text: &str) -> &str {
    loop {
        let start = text.trim_start();
        // Codex emits these as separate user records or before the actual request.
        if let Some((heading, rest)) = start.split_once('\n')
            && (heading == "# AGENTS.md instructions"
                || heading.starts_with("# AGENTS.md instructions for "))
            && let Some(rest) = rest
                .strip_prefix("\n<INSTRUCTIONS>")
                .or_else(|| rest.strip_prefix("<INSTRUCTIONS>"))
        {
            text = rest
                .split_once("</INSTRUCTIONS>")
                .map_or("", |(_, rest)| rest);
            continue;
        }
        let wrapper = [
            ("<environment_context>", "</environment_context>"),
            ("<user_instructions>", "</user_instructions>"),
            ("<system-reminder>", "</system-reminder>"),
            ("<local-command-caveat>", "</local-command-caveat>"),
            ("<local-command-stdout>", "</local-command-stdout>"),
            ("<local-command-stderr>", "</local-command-stderr>"),
        ]
        .into_iter()
        .find(|(open, _)| start.starts_with(open));
        if let Some((open, close)) = wrapper {
            // Incomplete native envelopes must not expose their private remainder.
            text = start[open.len()..]
                .split_once(close)
                .map_or("", |(_, rest)| rest);
            continue;
        }
        return text;
    }
}

pub(crate) fn text_content(value: &Value, kinds: &[&str], user: bool) -> String {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| {
            if !kinds.contains(&part["type"].as_str()?) {
                return None;
            }
            let text = part["text"].as_str()?;
            let text = if user { input_text(text) } else { text };
            (!text.trim().is_empty()).then_some(text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn claude_text(record: &Value) -> Option<String> {
    if claude_internal(record) {
        return None;
    }
    let user = record["type"] == "user";
    let content = &record["message"]["content"];
    let text = if let Some((_, text)) = crate::claude_native::received_input(record) {
        // This is the actual submitted text, not a native context envelope.
        text.to_owned()
    } else if let Some(text) = content.as_str() {
        if user { input_text(text) } else { text }.to_owned()
    } else {
        text_content(content, &["text"], user)
    };
    (!text.trim().is_empty()).then_some(text)
}

pub(crate) fn codex_user_text(record: &Value) -> Option<String> {
    let payload = &record["payload"];
    if internal_message(payload) {
        return None;
    }
    let text = match (record["type"].as_str()?, payload["type"].as_str()?) {
        ("event_msg", "user_message") => input_text(payload["message"].as_str()?).to_owned(),
        ("response_item", "message") if payload["role"] == "user" => {
            text_content(&payload["content"], &["input_text", "output_text"], true)
        }
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_native_prefixes_and_preserves_actual_questions_and_code() {
        let wrapped = "# AGENTS.md instructions for /project\n\n<INSTRUCTIONS>\nPRIVATE\n</INSTRUCTIONS>\n<environment_context>PRIVATE</environment_context>\n请解释这条规则";
        assert_eq!(input_text(wrapped).trim(), "请解释这条规则");
        let current_wrapped = "# AGENTS.md instructions\n\n<INSTRUCTIONS>\nPRIVATE\n</INSTRUCTIONS>\n<environment_context>PRIVATE</environment_context>\n继续";
        assert_eq!(input_text(current_wrapped).trim(), "继续");
        assert_eq!(
            input_text("<user_instructions>PRIVATE</user_instructions>\n继续").trim(),
            "继续"
        );
        assert_eq!(input_text("<system-reminder>PRIVATE"), "");
        for text in [
            "请解释思考过程和规则",
            "```xml\n<environment_context>example</environment_context>\n```",
            "请保留 <system-reminder> 标签",
            "# AGENTS.md instructions for 示例，如何编写？",
        ] {
            assert_eq!(input_text(text), text);
        }
    }
}
