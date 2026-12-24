//! `vibe-keeper agy-hook event`: one lifecycle Hook of a Vibe-started agy (ADR0401); with
//! `--question`, the `ask_question` tool Hooks (ADR0410).
//! Reads bounded Hook JSON, forwards only lifecycle identities or the current question, never
//! `lastUserInput`. Question `PreToolUse` is silent so agy keeps its native dialog; lifecycle
//! output follows the stop/guard decisions. All failure paths exit quickly without interference.
use std::{io::Read, time::Duration};

use serde_json::{Value, json};
use tokio::time::timeout;

const MAX_INPUT: u64 = 1024 * 1024;
/// Below the 5 second Hook timeout written into `hooks.json`.
const BUDGET: Duration = Duration::from_secs(3);
/// Below the 45 second `Stop` Hook timeout; the Service itself waits at most 30 seconds.
const GUARD_BUDGET: Duration = Duration::from_secs(40);

pub(super) async fn run(rest: &[String]) {
    // ADR0410: `ask_question` tool Hooks. agy reads `{}` from `PreToolUse` as "deny", so this
    // mode prints nothing there (agy then shows its own dialog unchanged), whatever happens.
    if rest.first().map(String::as_str) == Some("event")
        && rest
            .iter()
            .any(|arg| arg == vibe_integrations::AGY_QUESTION_FLAG)
    {
        let mut input = Vec::new();
        let read = std::io::stdin().take(MAX_INPUT + 1).read_to_end(&mut input);
        let value = (read.is_ok() && input.len() as u64 <= MAX_INPUT)
            .then(|| serde_json::from_slice::<Value>(&input).ok())
            .flatten();
        drop(input);
        if let Some(value) = value {
            let _ = timeout(BUDGET, forward_question(rest, &value)).await;
            if value["hookEventName"] == "PostToolUse" {
                println!("{{}}");
            }
        }
        return;
    }
    if rest.first().map(String::as_str) == Some("event") {
        let mut input = Vec::new();
        let read = std::io::stdin().take(MAX_INPUT + 1).read_to_end(&mut input);
        if read.is_ok()
            && input.len() as u64 <= MAX_INPUT
            && let Ok(value) = serde_json::from_slice::<Value>(&input)
        {
            drop(input);
            // ADR0403: only a PreInvocation the Service claimed for a stop ends the turn.
            let response = timeout(BUDGET, forward(rest, &value)).await.ok().flatten();
            if let Some(response) = &response
                && value["hookEventName"] == "PreInvocation"
                && response["terminate"] == true
            {
                println!("{TERMINATE}");
                return;
            }
            // ADR0405: a failed Stop with an armed guard waits (bounded) for its continuation.
            if let Some(response) = &response
                && value["hookEventName"] == "Stop"
                && response["await_guard"] == true
                && let Ok(Some(text)) = timeout(GUARD_BUDGET, guard_wait(rest, &value)).await
            {
                println!("{}", json!({ "decision": "continue", "reason": text }));
                return;
            }
        }
    }
    // agy expects one JSON object on stdout; an empty one changes nothing.
    println!("{{}}");
}

/// Ends the turn before the model call, with a short note shown to the user only.
const TERMINATE: &str = r#"{"injectSteps":[{"errorMessage":{"userMessage":"Stopped from Vibe Keeper."}}],"terminationBehavior":"terminate"}"#;

/// Asks the Service for the guard continuation of this failed turn.
async fn guard_wait(rest: &[String], value: &Value) -> Option<String> {
    let conversation_id = value["conversationId"]
        .as_str()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())?;
    let transcript_path = bounded_path(&value["transcriptPath"])?;
    let agy_pid = vibe_platform::hook_parent_process_id()?;
    let hook_process = vibe_platform::process_identity(std::process::id())
        .await
        .ok()?;
    let agy_process = vibe_platform::process_identity(agy_pid).await.ok()?;
    let client = super::claude_interactions::connect(rest).await.ok()?;
    let response: Value = client
        .call(
            "agy.hook.guard",
            json!({
                "conversation_id": conversation_id,
                "transcript_path": transcript_path,
                "agy_process": agy_process,
                "hook_process": hook_process,
            }),
        )
        .await
        .ok()?;
    response["continue"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

/// ADR0410: one `ask_question` call starting or finishing. Only the call's own arguments
/// (the questions and their options) are forwarded, never `lastUserInput`.
async fn forward_question(rest: &[String], value: &Value) -> Option<Value> {
    if shadowed_by_launch_hooks(rest, value)
        || value["toolCall"]["name"] != vibe_integrations::AGY_QUESTION_TOOL
    {
        return None;
    }
    let event = value["hookEventName"]
        .as_str()
        .filter(|event| vibe_integrations::AGY_QUESTION_EVENTS.contains(event))?;
    let conversation_id = value["conversationId"]
        .as_str()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())?;
    let transcript_path = bounded_path(&value["transcriptPath"])?;
    let working_directory = bounded_path(&value["cwd"])?;
    let tool_call_id = value["toolCall"]["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))?;
    let step_index = value["stepIdx"].as_u64()?;
    let arguments = if event == "PreToolUse" {
        let arguments = &value["toolCall"]["args"];
        (arguments.is_object() && arguments.to_string().len() <= 64 * 1024)
            .then(|| arguments.clone())?
    } else {
        Value::Null
    };
    let agy_pid = vibe_platform::hook_parent_process_id()?;
    let hook_process = vibe_platform::process_identity(std::process::id())
        .await
        .ok()?;
    let agy_process = vibe_platform::process_identity(agy_pid).await.ok()?;
    let client = super::claude_interactions::connect(rest).await.ok()?;
    client
        .call(
            "agy.hook.question",
            json!({
                "event": event,
                "conversation_id": conversation_id,
                "transcript_path": transcript_path,
                "working_directory": working_directory,
                "agy_process": agy_process,
                "hook_process": hook_process,
                "tool_call_id": tool_call_id,
                "step_index": step_index,
                "arguments": arguments,
            }),
        )
        .await
        .ok()
}

fn bounded_path(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= 4096)
}

/// ADR0402 rule 3: the global plugin copy steps aside when the per-launch private Hook
/// directory is one of agy's workspaces, so one agy reports once.
fn shadowed_by_launch_hooks(rest: &[String], value: &Value) -> bool {
    rest.windows(2)
        .any(|pair| pair[0] == "--role" && pair[1] == "global")
        && value["workspacePaths"].as_array().is_some_and(|paths| {
            paths.iter().filter_map(Value::as_str).any(|path| {
                std::path::Path::new(path)
                    .file_name()
                    .is_some_and(|name| name == vibe_integrations::AGY_HOOKS_DIRECTORY)
            })
        })
}

async fn forward(rest: &[String], value: &Value) -> Option<Value> {
    if shadowed_by_launch_hooks(rest, value) {
        return None;
    }
    let event = value["hookEventName"]
        .as_str()
        .filter(|event| vibe_integrations::AGY_HOOK_EVENTS.contains(event))?;
    let conversation_id = value["conversationId"]
        .as_str()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())?;
    let transcript_path = bounded_path(&value["transcriptPath"])?;
    let working_directory = bounded_path(&value["cwd"])?;
    let termination_reason = value["terminationReason"].as_str().filter(|reason| {
        !reason.is_empty()
            && reason.len() <= 64
            && reason.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
    });
    // Only whether the stop carried an error; the text itself stays in agy's transcript.
    let failed = value["error"]
        .as_str()
        .is_some_and(|error| !error.trim().is_empty());
    // ADR0419: agy sets `fullyIdle: false` on Stop while background tasks or subagents still run.
    let fully_idle = event_fully_idle(value);
    // ADR0404: the saved configuration a private launcher started agy with (display only).
    let model_config = std::env::var(vibe_platform::AGY_MODEL_CONFIG_ENV)
        .ok()
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    let agy_pid = vibe_platform::hook_parent_process_id()?;
    let hook_process = vibe_platform::process_identity(std::process::id())
        .await
        .ok()?;
    let agy_process = vibe_platform::process_identity(agy_pid).await.ok()?;
    let client = super::claude_interactions::connect(rest).await.ok()?;
    client
        .call(
            "agy.hook.event",
            json!({
                "event": event,
                "conversation_id": conversation_id,
                "transcript_path": transcript_path,
                "working_directory": working_directory,
                "agy_process": agy_process,
                "hook_process": hook_process,
                "termination_reason": termination_reason,
                "failed": failed,
                "fully_idle": fully_idle,
                "model_config": model_config,
            }),
        )
        .await
        .ok()
}

fn event_fully_idle(value: &Value) -> Option<bool> {
    value["fullyIdle"].as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_global_copy_steps_aside_for_launch_hooks() {
        let global = ["event", "--role", "global"].map(String::from);
        let launch = ["event"].map(String::from);
        let with = json!({"workspacePaths": ["/w", "/var/folders/x/T/vibe-keeper-agy-hooks"]});
        let without = json!({"workspacePaths": ["/w"]});
        assert!(shadowed_by_launch_hooks(&global, &with));
        assert!(!shadowed_by_launch_hooks(&global, &without));
        assert!(!shadowed_by_launch_hooks(&launch, &with));
    }

    #[test]
    fn stop_fully_idle_extracts_exact_boolean_and_preserves_missing_for_compatibility() {
        assert_eq!(event_fully_idle(&json!({"fullyIdle": false})), Some(false));
        assert_eq!(event_fully_idle(&json!({"fullyIdle": true})), Some(true));
        assert_eq!(event_fully_idle(&json!({})), None);
        assert_eq!(event_fully_idle(&json!({"fullyIdle": "false"})), None);
    }
}
