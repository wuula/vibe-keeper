//! Native asynchronous questions are replies to messages, never approval callbacks.
use std::collections::HashSet;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::codex_live::{LiveCodexError, NativePendingRequest};

pub(crate) const ASYNC_METHOD: &str = "vibe/asyncUserInput";
const OPEN: &str = "<send_user_message_question_reply>\n";
const CLOSE: &str = "\n</send_user_message_question_reply>";

#[derive(Default)]
pub(super) struct AsyncQuestions {
    pub revision: u64,
    retired: HashSet<(String, String)>,
    closed: HashSet<(String, String)>,
}

impl AsyncQuestions {
    pub fn receive(
        &mut self,
        pending: &mut Vec<NativePendingRequest>,
        message: &Value,
    ) -> Result<(), LiveCodexError> {
        let params = &message["params"];
        let Some(thread) = params["threadId"].as_str() else {
            return Ok(());
        };
        match message["method"].as_str().unwrap_or_default() {
            "turn/completed" | "turn/started" | "thread/reverted" | "thread/closed" => {
                self.revision = self.revision.wrapping_add(1);
                if message["method"] == "turn/completed"
                    && let Some(turn) = params["turn"]["id"].as_str()
                {
                    self.closed.insert((thread.into(), turn.into()));
                }
                pending.retain(|p| p.thread_id != thread || p.method != ASYNC_METHOD);
            }
            "item/completed" => {
                let item = &params["item"];
                if is_question(item) || item["type"] == "userMessage" {
                    self.revision = self.revision.wrapping_add(1);
                    if let Some(turn) = params["turnId"].as_str() {
                        self.ingest(pending, thread, turn, item)?;
                    }
                }
            }
            _ => {}
        }
        if self.retired.len() + self.closed.len() > 4096 {
            return Err(LiveCodexError::Incompatible);
        }
        Ok(())
    }

    pub fn hydrate(
        &mut self,
        pending: &mut Vec<NativePendingRequest>,
        thread: &str,
        turn: Option<&str>,
        entries: &[Value],
    ) -> Result<(), LiveCodexError> {
        let mut projected = Vec::new();
        if let Some(turn) = turn {
            for entry in entries {
                if entry["turnId"].as_str() != Some(turn) {
                    return Err(LiveCodexError::Incompatible);
                }
                self.ingest(&mut projected, thread, turn, &entry["item"])?;
            }
        }
        // Preserve submitted state and phone identities across identical pagination reads.
        for request in &mut projected {
            if let Some(old) = pending.iter().find(|p| same(p, request)) {
                if old.params != request.params {
                    return Err(LiveCodexError::Incompatible);
                }
                request.id = old.id;
                request.submitted = old.submitted;
            }
        }
        pending.retain(|p| p.thread_id != thread || p.method != ASYNC_METHOD);
        if pending.len() + projected.len() > 64 {
            return Err(LiveCodexError::Incompatible);
        }
        pending.extend(projected);
        Ok(())
    }

    fn ingest(
        &mut self,
        pending: &mut Vec<NativePendingRequest>,
        thread: &str,
        turn: &str,
        item: &Value,
    ) -> Result<(), LiveCodexError> {
        if item["type"] == "userMessage" {
            for key in replied_questions(item) {
                if self.retired.len() + self.closed.len() >= 4096
                    && !self.retired.contains(&(thread.into(), key.clone()))
                {
                    return Err(LiveCodexError::Incompatible);
                }
                self.retired.insert((thread.into(), key.clone()));
                pending.retain(|p| {
                    p.thread_id != thread
                        || p.method != ASYNC_METHOD
                        || p.params["questionItemId"] != key
                });
            }
        } else if is_question(item) && !self.closed.contains(&(thread.into(), turn.into())) {
            for request in project(thread, turn, item)? {
                let key = request.params["questionItemId"]
                    .as_str()
                    .ok_or(LiveCodexError::Incompatible)?;
                if self.retired.contains(&(thread.into(), key.into())) {
                    continue;
                }
                if let Some(old) = pending.iter().find(|p| same(p, &request)) {
                    if old.params != request.params {
                        return Err(LiveCodexError::Incompatible);
                    }
                } else {
                    if pending.len() >= 64 {
                        return Err(LiveCodexError::Incompatible);
                    }
                    pending.push(request);
                }
            }
        }
        Ok(())
    }
}

fn same(left: &NativePendingRequest, right: &NativePendingRequest) -> bool {
    left.thread_id == right.thread_id
        && left.method == right.method
        && left.native_id == right.native_id
}

fn is_question(item: &Value) -> bool {
    item["type"] == "agentMessage"
        && item["delivery"] == "async"
        && item["questions"].as_array().is_some_and(|q| !q.is_empty())
}

fn project(
    thread: &str,
    turn: &str,
    item: &Value,
) -> Result<Vec<NativePendingRequest>, LiveCodexError> {
    let invalid = || LiveCodexError::Incompatible;
    if item.to_string().len() > 65536 {
        return Err(invalid());
    }
    let id = item["id"]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .ok_or_else(invalid)?;
    let questions = item["questions"]
        .as_array()
        .filter(|q| q.len() <= 8)
        .ok_or_else(invalid)?;
    questions
        .iter()
        .enumerate()
        .map(|(index, q)| {
            let title = q["title"]
                .as_str()
                .filter(|t| !t.trim().is_empty() && t.len() <= 8192)
                .ok_or_else(invalid)?;
            let key = json!(["request_user_input_async", id, index]).to_string();
            let options = if q["options"].is_null() {
                Vec::new()
            } else {
                q["options"]
                    .as_array()
                    .filter(|v| v.len() <= 32)
                    .ok_or_else(invalid)?
                    .iter()
                    .map(|v| {
                        let label = v.as_str().filter(|s| !s.is_empty()).ok_or_else(invalid)?;
                        Ok(json!({"label":label,"description":""}))
                    })
                    .collect::<Result<Vec<_>, LiveCodexError>>()?
            };
            Ok(NativePendingRequest {
                id: Uuid::new_v4(),
                thread_id: thread.into(),
                method: ASYNC_METHOD.into(),
                submitted: false,
                native_id: json!({"asyncQuestion":key}),
                params: json!({"threadId":thread,"turnId":turn,"itemId":id,"questionItemId":key,
                "questions":[{"id":key,"question":title,"options":options,"isOther":true}]}),
            })
        })
        .collect()
}

fn replied_questions(item: &Value) -> Vec<String> {
    let mut keys = Vec::new();
    for text in item["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["text"].as_str())
    {
        let Some(json) = text.strip_prefix(OPEN).and_then(|s| s.strip_suffix(CLOSE)) else {
            continue;
        };
        if json.len() > 65536 {
            continue;
        }
        let Ok(Value::Array(replies)) = serde_json::from_str::<Value>(json) else {
            continue;
        };
        for reply in replies.into_iter().take(8) {
            let Some(key) = reply["questionItemId"].as_str() else {
                continue;
            };
            if key.len() <= 1024 && reply["question"].is_string() && reply["answer"].is_string() {
                keys.push(key.into());
            }
        }
    }
    keys
}

pub(super) fn steer(
    request: &NativePendingRequest,
    result: &Value,
) -> Result<Value, LiveCodexError> {
    let key = request.params["questionItemId"]
        .as_str()
        .ok_or(LiveCodexError::Incompatible)?;
    let answers = result["answers"][key]["answers"]
        .as_array()
        .filter(|v| v.len() == 1)
        .ok_or(LiveCodexError::Incompatible)?;
    let answer = answers[0]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 8192)
        .ok_or(LiveCodexError::Incompatible)?;
    let replies = json!([{"questionItemId":key,"question":request.params["questions"][0]["question"],"answer":answer}]);
    Ok(
        json!({"threadId":request.thread_id,"expectedTurnId":request.params["turnId"],
        "clientUserMessageId":Uuid::new_v4().to_string(),"input":[{"type":"text","text":format!("{OPEN}{replies}{CLOSE}"),"text_elements":[]}]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeInteraction;
    use vibe_protocol::{
        InteractionAnswer, InteractionDelivery, InteractionRespondRequest, Locale,
    };

    fn item() -> Value {
        json!({"type":"agentMessage","id":"native-call","delivery":"async","questions":[
            {"title":"Color?","options":["Blue","Green"]},{"title":"Explain?"}]})
    }
    fn page() -> Vec<Value> {
        vec![json!({"turnId":"turn-a","item":item()})]
    }
    fn answer(request: &NativePendingRequest) -> Value {
        let native =
            NativeInteraction::codex(request.id, &request.method, &request.params, Locale::ZhCn)
                .unwrap();
        assert_eq!(native.request.delivery, InteractionDelivery::Asynchronous);
        native
            .answer(&InteractionRespondRequest {
                operation_id: vibe_protocol::OperationId::new(),
                request_id: request.id,
                expected_revision: 1,
                decision_id: None,
                answers: vec![InteractionAnswer {
                    question_id: "0".into(),
                    option_ids: vec!["1".into()],
                    text: None,
                }],
            })
            .unwrap()
    }
    #[test]
    fn stable_ids_separate_questions_and_preserve_submitted_state() {
        let mut state = AsyncQuestions::default();
        let mut pending = Vec::new();
        state
            .hydrate(&mut pending, "thread-a", Some("turn-a"), &page())
            .unwrap();
        assert_eq!(pending.len(), 2);
        let id = pending[0].id;
        pending[0].submitted = true;
        state
            .hydrate(&mut pending, "thread-a", Some("turn-a"), &page())
            .unwrap();
        assert_eq!(pending[0].id, id);
        assert!(pending[0].submitted);
        assert_ne!(pending[0].id, pending[1].id);
        let params = steer(&pending[0], &answer(&pending[0])).unwrap();
        assert_eq!(params["expectedTurnId"], "turn-a");
        let text = params["input"][0]["text"].as_str().unwrap();
        let replies: Value = serde_json::from_str(
            text.strip_prefix(OPEN)
                .unwrap()
                .strip_suffix(CLOSE)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            replies[0],
            json!({"answer":"Green","question":"Color?","questionItemId":"[\"request_user_input_async\",\"native-call\",0]"})
        );
    }
    #[test]
    fn desktop_reply_retires_only_its_question_and_cannot_be_replayed() {
        let mut state = AsyncQuestions::default();
        let mut pending = Vec::new();
        state
            .hydrate(&mut pending, "thread-a", Some("turn-a"), &page())
            .unwrap();
        let second = pending[1].id;
        let params = steer(&pending[0], &answer(&pending[0])).unwrap();
        let reply = json!({"type":"userMessage","content":params["input"]});
        state.receive(&mut pending,&json!({"method":"item/completed","params":{"threadId":"thread-b","turnId":"turn-a","item":reply}})).unwrap();
        assert_eq!(pending.len(), 2);
        state.receive(&mut pending,&json!({"method":"item/completed","params":{"threadId":"thread-a","turnId":"turn-a","item":reply}})).unwrap();
        state
            .hydrate(&mut pending, "thread-a", Some("turn-a"), &page())
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, second);
    }
    #[test]
    fn completed_turn_does_not_resurrect_from_an_older_page() {
        let mut state = AsyncQuestions::default();
        let mut pending = Vec::new();
        state
            .hydrate(&mut pending, "thread-a", Some("turn-a"), &page())
            .unwrap();
        state.receive(&mut pending,&json!({"method":"turn/completed","params":{"threadId":"thread-a","turn":{"id":"turn-a"}}})).unwrap();
        state
            .hydrate(&mut pending, "thread-a", Some("turn-a"), &page())
            .unwrap();
        assert!(pending.is_empty());
    }
    #[test]
    fn changed_payload_and_wrong_turn_are_rejected() {
        let mut state = AsyncQuestions::default();
        let mut pending = Vec::new();
        state
            .hydrate(&mut pending, "thread-a", Some("turn-a"), &page())
            .unwrap();
        let mut changed = page();
        changed[0]["item"]["questions"][0]["title"] = json!("Changed?");
        assert!(
            state
                .hydrate(&mut pending, "thread-a", Some("turn-a"), &changed)
                .is_err()
        );
        assert!(
            state
                .hydrate(&mut pending, "thread-a", Some("turn-b"), &page())
                .is_err()
        );
        let mut ordinary = item();
        ordinary["delivery"] = Value::Null;
        assert!(!is_question(&ordinary));
    }
}
