//! Split only native leading envelopes; never classify by words inside a question.
use super::{ImportFailure, unavailable};
use serde_json::Value;
use std::collections::HashSet;

pub(super) struct Segment<'a> {
    pub text: &'a str,
    pub background: bool,
}

pub(super) fn user_message_ids<'a>(
    records: impl Iterator<Item = &'a [u8]>,
) -> Result<HashSet<String>, ImportFailure> {
    let mut ids = HashSet::new();
    for line in records {
        let record: Value = serde_json::from_slice(line).map_err(|_| unavailable())?;
        let payload = &record["payload"];
        if record["type"] == "event_msg"
            && payload["type"] == "item_completed"
            && payload["item"]["type"] == "UserMessage"
            && let Some(id) = payload["item"]["id"].as_str()
        {
            ids.insert(id.to_owned());
        }
    }
    Ok(ids)
}

pub(super) fn segments(
    mut text: &str,
    actual_input: bool,
) -> Result<Vec<Segment<'_>>, ImportFailure> {
    let mut result = Vec::new();
    while !text.is_empty() {
        let start = text.trim_start();
        if !actual_input && let Some(rest) = agent_instructions(start) {
            let (body, tail) = rest.split_once("</INSTRUCTIONS>").ok_or_else(unavailable)?;
            let end = start.len() - rest.len() + body.len() + "</INSTRUCTIONS>".len();
            result.push(Segment {
                text: &start[..end],
                background: true,
            });
            text = tail;
            continue;
        }
        let wrapper = (!actual_input)
            .then(|| {
                [
                    ("<user_instructions>", "</user_instructions>", true),
                    ("<environment_context>", "</environment_context>", false),
                    ("<recommended_plugins>", "</recommended_plugins>", false),
                ]
                .into_iter()
                .find(|(open, _, _)| start.starts_with(open))
            })
            .flatten();
        if let Some((open, close, keep)) = wrapper {
            let (body, tail) = start[open.len()..]
                .split_once(close)
                .ok_or_else(unavailable)?;
            if keep {
                result.push(Segment {
                    text: &start[..open.len() + body.len() + close.len()],
                    background: true,
                });
            }
            text = tail;
            continue;
        }
        result.push(Segment {
            text,
            background: false,
        });
        break;
    }
    Ok(result)
}

fn agent_instructions(text: &str) -> Option<&str> {
    let (heading, rest) = text.split_once('\n')?;
    if heading != "# AGENTS.md instructions"
        && !heading.starts_with("# AGENTS.md instructions for ")
    {
        return None;
    }
    rest.trim_start().strip_prefix("<INSTRUCTIONS>")
}
