//! Normalize only known native requests; answers never contain client-supplied native payloads.
use std::collections::HashSet;

use serde_json::{Value, json};
use uuid::Uuid;
use vibe_i18n::interaction as text;
use vibe_protocol::{
    InteractionDelivery, InteractionKind, InteractionOption, InteractionPhase, InteractionQuestion,
    InteractionRequest, InteractionRespondRequest, Locale,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InteractionError {
    #[error("native interaction is unsupported or invalid")]
    Unsupported,
    #[error("interaction answer is invalid")]
    InvalidAnswer,
    #[error("interaction is no longer pending")]
    Stale,
}

/// Private original payload. Intentionally no Debug or Serialize implementation.
#[derive(Clone)]
pub struct NativeInteraction {
    pub request: InteractionRequest,
    response: ResponseFormat,
}

#[derive(Clone)]
enum ResponseFormat {
    CodexQuestions(Vec<String>),
    ClaudeQuestions(Value),
    Decisions(Vec<Value>),
    /// ADR0410: answered by keys in agy's own dialog, never by a native payload.
    Agy,
}

/// ADR0410: one validated answer to an agy question: option positions (ascending) or the
/// single-line write-in text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyChoice {
    Options(Vec<usize>),
    Text(String),
}

/// Longest agy write-in answer; it is typed into a single-line field.
pub const AGY_MAX_WRITE_IN: usize = 4096;

impl NativeInteraction {
    /// Project a known Codex callback without exposing arbitrary JSON-RPC to the browser.
    /// # Errors
    /// Rejects unknown, oversized or ambiguous native requests.
    pub fn codex(
        id: Uuid,
        method: &str,
        params: &Value,
        locale: Locale,
    ) -> Result<Self, InteractionError> {
        bounded(params)?;
        let mut request = base(id);
        let response = match method {
            "item/tool/requestUserInput" | super::codex_async::ASYNC_METHOD => {
                request.kind = InteractionKind::Question;
                if method == super::codex_async::ASYNC_METHOD {
                    request.delivery = InteractionDelivery::Asynchronous;
                }
                request.title = text::question_title(locale).into();
                let (questions, keys) = questions(&params["questions"], false)?;
                request.questions = questions;
                ResponseFormat::CodexQuestions(keys)
            }
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                request.title = if method.contains("commandExecution") {
                    text::command_approval(locale)
                } else {
                    text::file_change_approval(locale)
                }
                .into();
                if params
                    .get("networkApprovalContext")
                    .is_some_and(|v| !v.is_null())
                {
                    request.title = text::network_approval(locale).into();
                }
                request.detail = detail(
                    params,
                    &[
                        "command",
                        "changes",
                        "cwd",
                        "reason",
                        "grantRoot",
                        "networkApprovalContext",
                        "additionalPermissions",
                    ],
                );
                let choices = match params.get("availableDecisions").filter(|v| !v.is_null()) {
                    Some(value) => value
                        .as_array()
                        .ok_or(InteractionError::Unsupported)?
                        .clone(),
                    None => vec![
                        json!("accept"),
                        json!("acceptForSession"),
                        json!("decline"),
                        json!("cancel"),
                    ],
                };
                if choices.is_empty() || choices.len() > 16 {
                    return Err(InteractionError::Unsupported);
                }
                let mut responses = Vec::new();
                for choice in choices {
                    let (label, description) = decision_label(&choice, locale)?;
                    request
                        .decisions
                        .push(option(request.decisions.len(), label, &description));
                    responses.push(json!({"decision": choice}));
                }
                ResponseFormat::Decisions(responses)
            }
            "item/permissions/requestApproval" => {
                let permissions = params
                    .get("permissions")
                    .filter(|p| p.is_object())
                    .ok_or(InteractionError::Unsupported)?;
                request.title = text::permission_approval(locale).into();
                request.detail = detail(params, &["reason", "cwd", "permissions"]);
                request.decisions = vec![
                    option(
                        0,
                        text::permission_turn(locale),
                        text::permission_turn_detail(locale),
                    ),
                    option(
                        1,
                        text::permission_session(locale),
                        text::permission_session_detail(locale),
                    ),
                    option(2, text::permission_deny(locale), ""),
                ];
                ResponseFormat::Decisions(vec![
                    json!({"permissions": permissions, "scope": "turn"}),
                    json!({"permissions": permissions, "scope": "session"}),
                    json!({"permissions": {}, "scope": "turn"}),
                ])
            }
            _ => return Err(InteractionError::Unsupported),
        };
        Ok(Self { request, response })
    }

    /// Project the current `PermissionRequest` hook. Never treat a historical event as pending.
    /// # Errors
    /// Rejects missing structure or tools whose permission semantics are not implemented.
    pub fn claude(
        id: Uuid,
        tool: &str,
        input: &Value,
        locale: Locale,
    ) -> Result<Self, InteractionError> {
        bounded(input)?;
        let mut request = base(id);
        let response = if tool == "AskUserQuestion" {
            if input
                .get("answers")
                .is_some_and(|v| v.as_object().is_none_or(|a| !a.is_empty()))
            {
                return Err(InteractionError::Unsupported);
            }
            request.kind = InteractionKind::Question;
            request.title = text::question_title(locale).into();
            request.questions = questions(&input["questions"], true)?.0;
            ResponseFormat::ClaudeQuestions(input.clone())
        } else {
            let fields: &[&str] = match tool {
                "Bash" | "PowerShell" => &["command", "description"],
                "Write" => &["file_path", "content"],
                "Edit" => &["file_path", "old_string", "new_string", "replace_all"],
                "Read" => &["file_path", "offset", "limit"],
                "WebFetch" => &["url", "prompt"],
                _ => return Err(InteractionError::Unsupported),
            };
            request.title = text::tool_approval(locale).replace("{}", tool);
            request.detail = detail(input, fields);
            if request.detail.is_empty() {
                return Err(InteractionError::Unsupported);
            }
            request.decisions = vec![
                option(0, text::allow_once(locale), ""),
                option(1, text::deny(locale), ""),
            ];
            ResponseFormat::Decisions(vec![
                claude_decision(json!({"behavior": "allow"})),
                claude_decision(
                    json!({"behavior": "deny", "message": "User declined this request."}),
                ),
            ])
        };
        Ok(Self { request, response })
    }

    /// Adds only native add-rule suggestions; never invents rules or permission modes.
    /// # Errors
    /// Rejects unsupported base requests or oversized native data.
    pub fn claude_with_suggestions(
        id: Uuid,
        tool: &str,
        input: &Value,
        suggestions: &Value,
        locale: Locale,
    ) -> Result<Self, InteractionError> {
        let mut native = Self::claude(id, tool, input, locale)?;
        if input.to_string().len() + suggestions.to_string().len() > 65536 {
            return Err(InteractionError::Unsupported);
        }
        let ResponseFormat::Decisions(responses) = &mut native.response else {
            return Ok(native);
        };
        let Some(items) = suggestions.as_array().filter(|items| items.len() <= 16) else {
            return Ok(native);
        };
        let mut accepted = Vec::new();
        for suggestion in items {
            let Some((label, description)) = claude_rule_description(tool, suggestion, locale)
            else {
                continue;
            };
            if accepted.contains(suggestion) {
                continue;
            }
            accepted.push(suggestion.clone());
            native
                .request
                .decisions
                .push(option(responses.len(), label, &description));
            responses.push(claude_decision(
                json!({"behavior":"allow", "updatedPermissions":[suggestion]}),
            ));
        }
        Ok(native)
    }

    /// Project agy's `ask_question` arguments (ADR0410). Only the fields whose dialog layout
    /// was verified are accepted, so the typed keys always match what agy shows.
    /// # Errors
    /// Rejects unknown fields, empty or oversized questions and multi-line options.
    pub fn agy(id: Uuid, args: &Value, locale: Locale) -> Result<Self, InteractionError> {
        bounded(args)?;
        if args
            .as_object()
            .is_some_and(|a| a.keys().any(|k| k != "questions"))
        {
            return Err(InteractionError::Unsupported);
        }
        let items = args["questions"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 8)
            .ok_or(InteractionError::Unsupported)?;
        let mut request = base(id);
        request.kind = InteractionKind::Question;
        request.title = text::question_title(locale).into();
        for (index, q) in items.iter().enumerate() {
            let object = q.as_object().ok_or(InteractionError::Unsupported)?;
            if object
                .keys()
                .any(|k| !matches!(k.as_str(), "question" | "options" | "is_multi_select"))
            {
                return Err(InteractionError::Unsupported);
            }
            let question = q["question"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 4096)
                .ok_or(InteractionError::Unsupported)?;
            let multiple = match q.get("is_multi_select") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(multiple)) => *multiple,
                Some(_) => return Err(InteractionError::Unsupported),
            };
            let labels = q
                .get("options")
                .ok_or(InteractionError::Unsupported)?
                .as_array()
                .filter(|a| (2..=32).contains(&a.len()))
                .ok_or(InteractionError::Unsupported)?
                .iter()
                .map(|o| {
                    o.as_str()
                        .filter(|l| {
                            !l.trim().is_empty()
                                && l.len() <= 1024
                                && !l.chars().any(char::is_control)
                        })
                        .ok_or(InteractionError::Unsupported)
                })
                .collect::<Result<Vec<_>, _>>()?;
            request.questions.push(InteractionQuestion {
                id: index.to_string(),
                title: String::new(),
                text: question.to_owned(),
                options: labels
                    .iter()
                    .enumerate()
                    .map(|(i, label)| option(i, label, ""))
                    .collect(),
                multiple,
                // agy always offers "Write-in..." after the options.
                allow_text: true,
                secret: false,
            });
        }
        Ok(Self {
            request,
            response: ResponseFormat::Agy,
        })
    }

    /// Validate an answer to an agy question (ADR0410): per question either options or one
    /// single-line write-in, never both.
    /// # Errors
    /// Rejects stale requests and every answer the agy dialog cannot take as typed.
    pub fn agy_choices(
        &self,
        answer: &InteractionRespondRequest,
    ) -> Result<Vec<AgyChoice>, InteractionError> {
        self.check_answer(answer)?;
        if !matches!(self.response, ResponseFormat::Agy)
            || answer.decision_id.is_some()
            || answer.answers.len() != self.request.questions.len()
        {
            return Err(InteractionError::InvalidAnswer);
        }
        let mut choices = Vec::new();
        for question in &self.request.questions {
            let mut matching = answer
                .answers
                .iter()
                .filter(|a| a.question_id == question.id);
            let (Some(a), None) = (matching.next(), matching.next()) else {
                return Err(InteractionError::InvalidAnswer);
            };
            if let Some(text) = &a.text {
                let text = text.trim();
                if !a.option_ids.is_empty()
                    || text.is_empty()
                    || text.len() > AGY_MAX_WRITE_IN
                    || text.chars().any(char::is_control)
                {
                    return Err(InteractionError::InvalidAnswer);
                }
                choices.push(AgyChoice::Text(text.to_owned()));
                continue;
            }
            let mut indices = Vec::new();
            for id in &a.option_ids {
                let index = question
                    .options
                    .iter()
                    .position(|o| o.id == *id)
                    .ok_or(InteractionError::InvalidAnswer)?;
                if indices.contains(&index) {
                    return Err(InteractionError::InvalidAnswer);
                }
                indices.push(index);
            }
            if indices.is_empty() || (!question.multiple && indices.len() != 1) {
                return Err(InteractionError::InvalidAnswer);
            }
            indices.sort_unstable();
            choices.push(AgyChoice::Options(indices));
        }
        Ok(choices)
    }

    fn check_answer(&self, answer: &InteractionRespondRequest) -> Result<(), InteractionError> {
        if self.request.id != answer.request_id
            || self.request.revision != answer.expected_revision
            || self.request.phase != InteractionPhase::Waiting
        {
            return Err(InteractionError::Stale);
        }
        if serde_json::to_vec(answer)
            .map_err(|_| InteractionError::InvalidAnswer)?
            .len()
            > 16384
        {
            return Err(InteractionError::InvalidAnswer);
        }
        Ok(())
    }

    /// Build a native answer from choices actually offered by this immutable request.
    /// # Errors
    /// Rejects stale IDs, illegal choices, duplicate questions and oversized/free-form answers.
    pub fn answer(&self, answer: &InteractionRespondRequest) -> Result<Value, InteractionError> {
        self.check_answer(answer)?;
        match &self.response {
            // agy questions are answered by keys (`agy_choices`), never by a payload.
            ResponseFormat::Agy => Err(InteractionError::InvalidAnswer),
            ResponseFormat::Decisions(responses) => {
                if !answer.answers.is_empty() {
                    return Err(InteractionError::InvalidAnswer);
                }
                let index = self
                    .request
                    .decisions
                    .iter()
                    .position(|d| Some(&d.id) == answer.decision_id.as_ref())
                    .ok_or(InteractionError::InvalidAnswer)?;
                Ok(responses[index].clone())
            }
            ResponseFormat::CodexQuestions(keys) => {
                let values = self.question_answers(answer)?;
                let answers: serde_json::Map<_, _> = keys
                    .iter()
                    .zip(values)
                    .map(|(key, values)| (key.clone(), json!({"answers": values})))
                    .collect();
                Ok(json!({"answers": answers}))
            }
            ResponseFormat::ClaudeQuestions(input) => {
                let values = self.question_answers(answer)?;
                let mut updated = input.clone();
                let answers: serde_json::Map<_, _> = self
                    .request
                    .questions
                    .iter()
                    .zip(values)
                    .map(|(q, values)| (q.text.clone(), json!(values.join(", "))))
                    .collect();
                updated["answers"] = json!(answers);
                Ok(claude_decision(
                    json!({"behavior": "allow", "updatedInput": updated}),
                ))
            }
        }
    }

    fn question_answers(
        &self,
        answer: &InteractionRespondRequest,
    ) -> Result<Vec<Vec<String>>, InteractionError> {
        if answer.decision_id.is_some() || answer.answers.len() != self.request.questions.len() {
            return Err(InteractionError::InvalidAnswer);
        }
        let mut output = Vec::new();
        for question in &self.request.questions {
            let answers: Vec<_> = answer
                .answers
                .iter()
                .filter(|a| a.question_id == question.id)
                .collect();
            if answers.len() != 1 {
                return Err(InteractionError::InvalidAnswer);
            }
            let a = answers[0];
            let mut values = Vec::new();
            let mut seen = HashSet::new();
            for id in &a.option_ids {
                if !seen.insert(id) {
                    return Err(InteractionError::InvalidAnswer);
                }
                values.push(
                    question
                        .options
                        .iter()
                        .find(|o| o.id == *id)
                        .ok_or(InteractionError::InvalidAnswer)?
                        .label
                        .clone(),
                );
            }
            if let Some(text) = &a.text {
                if !question.allow_text
                    || text.trim().is_empty()
                    || text.len() > 8192
                    || text.contains('\0')
                {
                    return Err(InteractionError::InvalidAnswer);
                }
                values.push(text.clone());
            }
            if values.is_empty() || (!question.multiple && values.len() != 1) {
                return Err(InteractionError::InvalidAnswer);
            }
            output.push(values);
        }
        Ok(output)
    }
}

fn claude_rule_description(
    tool: &str,
    suggestion: &Value,
    locale: Locale,
) -> Option<(&'static str, String)> {
    let object = suggestion.as_object()?;
    if object.len() != 4 || suggestion["type"] != "addRules" || suggestion["behavior"] != "allow" {
        return None;
    }
    let (label, scope) = match suggestion["destination"].as_str()? {
        "session" => (
            text::rule_session(locale),
            text::rule_session_detail(locale),
        ),
        "localSettings" => (text::rule_local(locale), text::rule_local_detail(locale)),
        "projectSettings" => (
            text::rule_project(locale),
            text::rule_project_detail(locale),
        ),
        "userSettings" => (text::rule_user(locale), text::rule_user_detail(locale)),
        _ => return None,
    };
    let rules = suggestion["rules"]
        .as_array()
        .filter(|rules| !rules.is_empty() && rules.len() <= 16)?;
    let mut descriptions = Vec::new();
    for rule in rules {
        let fields = rule.as_object()?;
        if rule["toolName"] != tool || fields.keys().any(|k| k != "toolName" && k != "ruleContent")
        {
            return None;
        }
        let description = match fields.get("ruleContent") {
            Some(value) => {
                let pattern = value
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 4096)?;
                format!("{tool}({pattern})")
            }
            None => text::whole_tool(locale).replace("{}", tool),
        };
        descriptions.push(description);
    }
    let joined = descriptions.join(if locale == Locale::ZhCn { "；" } else { "; " });
    Some((
        label,
        text::scope_rules(locale)
            .replacen("{}", scope, 1)
            .replacen("{}", &joined, 1),
    ))
}

fn decision_label(
    choice: &Value,
    locale: Locale,
) -> Result<(&'static str, String), InteractionError> {
    let label = match choice.as_str() {
        Some("accept") => text::allow_once(locale),
        Some("acceptForSession") => text::permission_session(locale),
        Some("decline") => text::deny(locale),
        Some("cancel") => text::cancel_action(locale),
        _ => {
            let object = choice
                .as_object()
                .filter(|v| v.len() == 1)
                .ok_or(InteractionError::Unsupported)?;
            if let Some(amendment) = object.get("acceptWithExecpolicyAmendment") {
                let prefix = amendment["execpolicy_amendment"]
                    .as_array()
                    .filter(|p| !p.is_empty() && p.iter().all(Value::is_string))
                    .ok_or(InteractionError::Unsupported)?;
                return Ok((
                    text::allow_command_rule(locale),
                    text::command_prefix(locale).replace("{}", &json!(prefix).to_string()),
                ));
            }
            if let Some(amendment) = object.get("applyNetworkPolicyAmendment") {
                let policy = &amendment["network_policy_amendment"];
                let host = policy["host"]
                    .as_str()
                    .filter(|h| !h.is_empty())
                    .ok_or(InteractionError::Unsupported)?;
                let label = match policy["action"].as_str() {
                    Some("allow") => text::allow_network_rule(locale),
                    Some("deny") => text::deny_network_rule(locale),
                    _ => return Err(InteractionError::Unsupported),
                };
                return Ok((label, text::host_persist(locale).replace("{}", host)));
            }
            return Err(InteractionError::Unsupported);
        }
    };
    Ok((label, String::new()))
}

fn base(id: Uuid) -> InteractionRequest {
    InteractionRequest {
        id,
        revision: 1,
        kind: InteractionKind::Approval,
        phase: InteractionPhase::Waiting,
        delivery: InteractionDelivery::Synchronous,
        title: String::new(),
        detail: String::new(),
        questions: Vec::new(),
        decisions: Vec::new(),
    }
}

fn bounded(value: &Value) -> Result<(), InteractionError> {
    if !value.is_object() || value.to_string().len() > 65536 {
        return Err(InteractionError::Unsupported);
    }
    Ok(())
}

fn option(index: usize, label: &str, description: &str) -> InteractionOption {
    InteractionOption {
        id: index.to_string(),
        label: label.into(),
        description: description.into(),
    }
}

fn detail(value: &Value, fields: &[&str]) -> String {
    fields
        .iter()
        .filter_map(|key| {
            value.get(key).filter(|v| !v.is_null()).map(|v| {
                format!(
                    "{key}: {}",
                    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
                )
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn claude_decision(decision: Value) -> Value {
    let mut output = serde_json::Map::new();
    output.insert("hookEventName".into(), json!("PermissionRequest"));
    output.insert("decision".into(), decision);
    let mut result = serde_json::Map::new();
    result.insert("hookSpecificOutput".into(), Value::Object(output));
    Value::Object(result)
}

fn questions(
    value: &Value,
    claude: bool,
) -> Result<(Vec<InteractionQuestion>, Vec<String>), InteractionError> {
    let items = value
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 8)
        .ok_or(InteractionError::Unsupported)?;
    let mut output = Vec::new();
    let mut keys = Vec::new();
    for (index, q) in items.iter().enumerate() {
        let text = q["question"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(InteractionError::Unsupported)?;
        let key = if claude {
            text
        } else {
            q["id"].as_str().ok_or(InteractionError::Unsupported)?
        };
        if keys.iter().any(|k| k == key) {
            return Err(InteractionError::Unsupported);
        }
        keys.push(key.to_owned());
        let mut options = Vec::new();
        if let Some(choices) = q.get("options").filter(|v| !v.is_null()) {
            let choices = choices
                .as_array()
                .filter(|a| a.len() <= 32)
                .ok_or(InteractionError::Unsupported)?;
            for (i, o) in choices.iter().enumerate() {
                let label = o["label"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(InteractionError::Unsupported)?;
                if options.iter().any(|o: &InteractionOption| o.label == label) {
                    return Err(InteractionError::Unsupported);
                }
                options.push(option(
                    i,
                    label,
                    o["description"].as_str().unwrap_or_default(),
                ));
            }
        }
        output.push(InteractionQuestion {
            id: index.to_string(),
            title: q["header"].as_str().unwrap_or_default().into(),
            text: text.into(),
            multiple: claude && q["multiSelect"].as_bool().unwrap_or(false),
            allow_text: claude || options.is_empty() || q["isOther"].as_bool().unwrap_or(false),
            secret: q["isSecret"].as_bool().unwrap_or(false),
            options,
        });
    }
    Ok((output, keys))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_protocol::{InteractionAnswer, OperationId};

    fn reply(request: &NativeInteraction) -> InteractionRespondRequest {
        InteractionRespondRequest {
            operation_id: OperationId::new(),
            request_id: request.request.id,
            expected_revision: 1,
            decision_id: None,
            answers: vec![InteractionAnswer {
                question_id: "0".into(),
                option_ids: vec!["1".into()],
                text: None,
            }],
        }
    }

    fn input() -> Value {
        json!({"questions": [{"id": "q-native", "question": "Choose?", "header": "Choice", "multiSelect": false,
            "isOther": true, "options": [{"label": "Blue", "description": "blue option"}, {"label": "Green"}]}]})
    }

    #[test]
    fn answers_use_each_native_protocol_and_preserve_original_questions() {
        let codex = NativeInteraction::codex(
            Uuid::new_v4(),
            "item/tool/requestUserInput",
            &input(),
            Locale::ZhCn,
        )
        .unwrap();
        assert_eq!(
            codex.answer(&reply(&codex)).unwrap(),
            json!({"answers":{"q-native":{"answers":["Green"]}}})
        );
        let claude =
            NativeInteraction::claude(Uuid::new_v4(), "AskUserQuestion", &input(), Locale::ZhCn)
                .unwrap();
        let value = claude.answer(&reply(&claude)).unwrap();
        assert_eq!(
            value["hookSpecificOutput"]["decision"]["updatedInput"]["questions"],
            input()["questions"]
        );
        assert_eq!(
            value["hookSpecificOutput"]["decision"]["updatedInput"]["answers"],
            json!({"Choose?":"Green"})
        );
        assert!(!format!("{:?}", claude.request).contains("Choose?"));
    }

    #[test]
    fn invalid_answers_and_stale_requests_never_create_native_payloads() {
        let request =
            NativeInteraction::claude(Uuid::new_v4(), "AskUserQuestion", &input(), Locale::ZhCn)
                .unwrap();
        let valid = reply(&request);
        let mut answer = valid.clone();
        answer.answers[0].option_ids.push("1".into());
        assert_eq!(
            request.answer(&answer),
            Err(InteractionError::InvalidAnswer)
        );
        answer = valid.clone();
        answer.answers[0].question_id = "another".into();
        assert_eq!(
            request.answer(&answer),
            Err(InteractionError::InvalidAnswer)
        );
        answer = valid.clone();
        answer.answers[0].option_ids = vec!["999".into()];
        assert_eq!(
            request.answer(&answer),
            Err(InteractionError::InvalidAnswer)
        );
        answer = valid.clone();
        answer.answers[0].text = Some("arbitrary extra".into());
        assert_eq!(
            request.answer(&answer),
            Err(InteractionError::InvalidAnswer)
        );
        answer = valid.clone();
        answer.expected_revision = 2;
        assert_eq!(request.answer(&answer), Err(InteractionError::Stale));
        answer = valid;
        answer.request_id = Uuid::new_v4();
        assert_eq!(request.answer(&answer), Err(InteractionError::Stale));
    }

    #[test]
    fn claude_multiple_answers_and_free_text_match_native_format() {
        let mut params = input();
        params["questions"][0]["multiSelect"] = json!(true);
        let request =
            NativeInteraction::claude(Uuid::new_v4(), "AskUserQuestion", &params, Locale::ZhCn)
                .unwrap();
        let mut answer = reply(&request);
        answer.answers[0].option_ids = vec!["0".into(), "1".into()];
        let value = request.answer(&answer).unwrap();
        assert_eq!(
            value["hookSpecificOutput"]["decision"]["updatedInput"]["answers"]["Choose?"],
            "Blue, Green"
        );
        answer.answers[0].option_ids.clear();
        answer.answers[0].text = Some("Custom answer".into());
        assert!(request.answer(&answer).is_ok());
    }

    #[test]
    fn approval_never_accepts_unoffered_choices_or_edits_the_tool_input() {
        let request = NativeInteraction::codex(
            Uuid::new_v4(),
            "item/commandExecution/requestApproval",
            &json!({"command":"print", "availableDecisions":["accept","decline"]}),
            Locale::ZhCn,
        )
        .unwrap();
        let mut answer = reply(&request);
        answer.answers.clear();
        answer.decision_id = Some("1".into());
        assert_eq!(
            request.answer(&answer).unwrap(),
            json!({"decision":"decline"})
        );
        answer.decision_id = Some("acceptForSession".into());
        assert_eq!(
            request.answer(&answer),
            Err(InteractionError::InvalidAnswer)
        );
        let claude = NativeInteraction::claude(
            Uuid::new_v4(),
            "Bash",
            &json!({"command":"print"}),
            Locale::ZhCn,
        )
        .unwrap();
        answer.request_id = claude.request.id;
        answer.decision_id = Some("0".into());
        assert_eq!(
            claude.answer(&answer).unwrap(),
            claude_decision(json!({"behavior":"allow"}))
        );
    }

    #[test]
    fn native_permission_scopes_and_persistent_rules_are_exact() {
        let rule = json!({"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["npm","test"]}});
        let network = json!({"applyNetworkPolicyAmendment":{"network_policy_amendment":{"host":"probe.invalid","action":"deny"}}});
        let request = NativeInteraction::codex(
            Uuid::new_v4(),
            "item/commandExecution/requestApproval",
            &json!({
                "command":"npm test", "availableDecisions":["accept",rule,network,"cancel"]
            }),
            Locale::ZhCn,
        )
        .unwrap();
        assert!(request.request.decisions[1].description.contains("npm"));
        assert!(
            request.request.decisions[2]
                .description
                .contains("probe.invalid")
        );
        let mut answer = reply(&request);
        answer.answers.clear();
        answer.decision_id = Some("1".into());
        assert_eq!(request.answer(&answer).unwrap(), json!({"decision":rule}));
        answer.decision_id = Some("2".into());
        assert_eq!(
            request.answer(&answer).unwrap(),
            json!({"decision":network})
        );
        let permissions = json!({"network":{"enabled":true}});
        let request = NativeInteraction::codex(
            Uuid::new_v4(),
            "item/permissions/requestApproval",
            &json!({"permissions":permissions}),
            Locale::ZhCn,
        )
        .unwrap();
        let mut answer = reply(&request);
        answer.answers.clear();
        answer.decision_id = Some("0".into());
        assert_eq!(
            request.answer(&answer).unwrap(),
            json!({"permissions":permissions,"scope":"turn"})
        );
        answer.decision_id = Some("2".into());
        assert_eq!(
            request.answer(&answer).unwrap(),
            json!({"permissions":{},"scope":"turn"})
        );
    }

    #[test]
    fn claude_rule_choices_preserve_native_scope_and_skip_mode_changes() {
        let rule = json!({"type":"addRules", "behavior":"allow", "destination":"localSettings",
            "rules":[{"toolName":"Bash", "ruleContent":"npm test"}]});
        let suggestions = json!([rule, {"type":"setMode","mode":"bypassPermissions","destination":"session"},
            {"type":"addRules","behavior":"allow","destination":"userSettings","rules":[{"toolName":"Write"}]}]);
        let native = NativeInteraction::claude_with_suggestions(
            Uuid::new_v4(),
            "Bash",
            &json!({"command":"npm test"}),
            &suggestions,
            Locale::ZhCn,
        )
        .unwrap();
        assert_eq!(native.request.decisions.len(), 3);
        assert!(
            native.request.decisions[2]
                .description
                .contains("Bash(npm test)")
        );
        assert!(native.request.decisions[2].description.contains("后续会话"));
        let mut answer = reply(&native);
        answer.answers.clear();
        answer.decision_id = Some("2".into());
        assert_eq!(
            native.answer(&answer).unwrap(),
            claude_decision(json!({"behavior":"allow","updatedPermissions":[rule]}))
        );
        answer.decision_id = Some("3".into());
        assert!(native.answer(&answer).is_err());
        for destination in ["session", "projectSettings", "userSettings"] {
            let mut offered = rule.clone();
            offered["destination"] = json!(destination);
            let projected = NativeInteraction::claude_with_suggestions(
                Uuid::new_v4(),
                "Bash",
                &json!({"command":"npm test"}),
                &json!([offered]),
                Locale::ZhCn,
            )
            .unwrap();
            assert_eq!(projected.request.decisions.len(), 3);
        }
    }

    #[test]
    fn unknown_shapes_duplicates_and_large_requests_are_rejected() {
        assert!(
            NativeInteraction::claude(Uuid::new_v4(), "UnknownTool", &json!({}), Locale::ZhCn)
                .is_err()
        );
        assert!(
            NativeInteraction::codex(Uuid::new_v4(), "unknown/request", &input(), Locale::ZhCn)
                .is_err()
        );
        let mut params = input();
        params["questions"] = json!([params["questions"][0], params["questions"][0]]);
        assert!(
            NativeInteraction::claude(Uuid::new_v4(), "AskUserQuestion", &params, Locale::ZhCn)
                .is_err()
        );
        assert!(
            NativeInteraction::claude(
                Uuid::new_v4(),
                "Write",
                &json!({"content":"a".repeat(65537)}),
                Locale::ZhCn,
            )
            .is_err()
        );
    }
}
