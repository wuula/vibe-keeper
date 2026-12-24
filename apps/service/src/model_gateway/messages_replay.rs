//! Bounded semantic Messages history witnesses; no transcripts are retained between exchanges.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MAX_ITEMS: u32 = 8192;
const MAX_EVENT: usize = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Witness {
    chain: [u8; 32],
    count: u32,
    contract: [u8; 32],
}
impl std::fmt::Debug for Witness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MessagesWitness([REDACTED])")
    }
}
impl Witness {
    fn append(&mut self, role: &str, block: &Value) -> Result<(), ()> {
        if self.count >= MAX_ITEMS {
            return Err(());
        }
        validate_block(role, block)?;
        let mut hash = Sha256::new();
        hash.update(self.chain);
        hash.update(role.as_bytes());
        hash.update(serde_json::to_vec(block).map_err(|_| ())?);
        self.chain = hash.finalize().into();
        self.count += 1;
        Ok(())
    }
}

fn without_cache(value: &Value) -> Result<Value, ()> {
    fn block(value: &Value) -> Result<Value, ()> {
        let mut value = value.clone();
        if let Some(fields) = value.as_object_mut() {
            fields.remove("cache_control");
            if fields.get("type").is_some_and(|v| v == "tool_result")
                && let Some(content) = fields.get_mut("content")
                && content.is_array()
            {
                *content = without_cache(content)?;
            }
        }
        Ok(value)
    }
    match value {
        Value::Array(values) => values.iter().map(block).collect(),
        value => Ok(value.clone()),
    }
}
fn validate_block(role: &str, block: &Value) -> Result<(), ()> {
    let fields = block.as_object().ok_or(())?;
    let valid = match block["type"].as_str() {
        Some("text") => fields.len() == 2 && block["text"].is_string(),
        Some("tool_use") if role == "assistant" => {
            fields.len() == 4
                && block["id"].as_str().is_some_and(|s| !s.is_empty())
                && block["name"].as_str().is_some_and(|s| !s.is_empty())
                && block["input"].is_object()
        }
        Some("tool_result") if role == "user" => {
            fields
                .keys()
                .all(|key| ["type", "tool_use_id", "content", "is_error"].contains(&key.as_str()))
                && block["tool_use_id"].as_str().is_some_and(|s| !s.is_empty())
                && (block["content"].is_string()
                    || block["content"].as_array().is_some_and(|blocks| {
                        blocks
                            .iter()
                            .all(|b| validate_block("user_text", b).is_ok())
                    }))
                && fields.get("is_error").is_none_or(Value::is_boolean)
        }
        _ => false,
    };
    valid.then_some(()).ok_or(())
}

pub(super) fn input(value: &Value, expected: Option<Witness>) -> Result<Witness, ()> {
    // Opaque instructions, provider-specific reasoning and undeclared modalities never certify.
    for field in [
        "thinking",
        "context_management",
        "container",
        "conversation",
        "previous_response_id",
    ] {
        if value.get(field).is_some_and(|v| !v.is_null()) {
            return Err(());
        }
    }
    let system = without_cache(value.get("system").unwrap_or(&Value::Null))?;
    if !(system.is_null()
        || system.is_string()
        || system
            .as_array()
            .is_some_and(|blocks| blocks.iter().all(|b| validate_block("system", b).is_ok())))
    {
        return Err(());
    }
    let tools = without_cache(value.get("tools").unwrap_or(&json!([])))?;
    if !tools.as_array().is_some_and(|tools| {
        tools.iter().all(|t| {
            t.as_object().is_some_and(|fields| {
                fields.keys().all(|key| {
                    ["name", "description", "input_schema", "strict"].contains(&key.as_str())
                })
            }) && t["name"].is_string()
                && t["input_schema"].is_object()
        })
    }) {
        return Err(());
    }
    let contract: [u8; 32] =
        Sha256::digest(serde_json::to_vec(&(system, tools)).map_err(|_| ())?).into();
    if expected.is_some_and(|old| old.contract != contract) {
        return Err(());
    }
    let mut witness = Witness {
        chain: Sha256::digest(b"vk-messages-replay-v1").into(),
        count: 0,
        contract,
    };
    let mut prefix_seen = expected.is_none();
    let messages = value["messages"].as_array().ok_or(())?;
    if messages.is_empty() || messages.len() > MAX_ITEMS as usize {
        return Err(());
    }
    for message in messages {
        if message.as_object().is_none_or(|fields| fields.len() != 2) {
            return Err(());
        }
        let role = message["role"].as_str().ok_or(())?;
        if !["user", "assistant"].contains(&role) {
            return Err(());
        }
        let content = without_cache(&message["content"])?;
        let blocks = if let Some(text) = content.as_str() {
            vec![json!({"type":"text", "text":text})]
        } else {
            content.as_array().ok_or(())?.clone()
        };
        for block in blocks {
            witness.append(role, &block)?;
            if let Some(old) = expected
                && witness.count == old.count
            {
                if witness.chain != old.chain {
                    return Err(());
                }
                prefix_seen = true;
            }
        }
    }
    prefix_seen.then_some(witness).ok_or(())
}

/// One current content block and one event, each bounded to 64 KiB; never a response cache.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    AwaitStart,
    Blocks,
    Stopping,
    Done,
    Failed,
}
pub(super) struct Stream {
    witness: Witness,
    event: Vec<u8>,
    block: Option<Value>,
    argument: String,
    index: u64,
    phase: Phase,
}
impl Stream {
    pub(super) fn new(witness: Witness) -> Self {
        Self {
            witness,
            event: Vec::new(),
            block: None,
            argument: String::new(),
            index: 0,
            phase: Phase::AwaitStart,
        }
    }
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        if self.phase == Phase::Failed {
            return;
        }
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            if self.event.len().saturating_add(part.len()) > MAX_EVENT {
                self.phase = Phase::Failed;
                self.event.clear();
                return;
            }
            self.event.extend_from_slice(part);
            if self.event.ends_with(b"\n\n") || self.event.ends_with(b"\r\n\r\n") {
                let event = std::mem::take(&mut self.event);
                if self.consume(&event).is_err() {
                    self.phase = Phase::Failed;
                    return;
                }
            }
        }
    }
    fn consume(&mut self, event: &[u8]) -> Result<(), ()> {
        let text = std::str::from_utf8(event).map_err(|_| ())?;
        let data = text
            .lines()
            .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() {
            return Ok(());
        }
        let value: Value = super::replay::unique::parse(&data)?;
        if matches!(self.phase, Phase::Done | Phase::Failed) {
            return Err(());
        }
        match value["type"].as_str() {
            Some("ping") => {}
            Some("message_start") if self.phase == Phase::AwaitStart => {
                if value["message"]["role"] != "assistant"
                    || value["message"]["content"] != json!([])
                {
                    return Err(());
                }
                self.phase = Phase::Blocks;
            }
            Some("content_block_start") if self.phase == Phase::Blocks && self.block.is_none() => {
                if value["index"].as_u64() != Some(self.index) {
                    return Err(());
                }
                let block = &value["content_block"];
                validate_block("assistant", block)?;
                self.block = Some(block.clone());
                self.argument.clear();
            }
            Some("content_block_delta") if self.block.is_some() => {
                if value["index"].as_u64() != Some(self.index) {
                    return Err(());
                }
                let block = self.block.as_mut().ok_or(())?;
                match (block["type"].as_str(), value["delta"]["type"].as_str()) {
                    (Some("text"), Some("text_delta")) => {
                        let Value::String(text) = &mut block["text"] else {
                            return Err(());
                        };
                        let delta = value["delta"]["text"].as_str().ok_or(())?;
                        if text.len().saturating_add(delta.len()) > MAX_EVENT {
                            return Err(());
                        }
                        text.push_str(delta);
                    }
                    (Some("tool_use"), Some("input_json_delta")) => {
                        let delta = value["delta"]["partial_json"].as_str().ok_or(())?;
                        if self.argument.len().saturating_add(delta.len()) > MAX_EVENT {
                            return Err(());
                        }
                        self.argument.push_str(delta);
                    }
                    _ => return Err(()),
                }
            }
            Some("content_block_stop") if self.block.is_some() => {
                if value["index"].as_u64() != Some(self.index) {
                    return Err(());
                }
                let mut block = self.block.take().ok_or(())?;
                if block["type"] == "tool_use" && !self.argument.is_empty() {
                    block["input"] = super::replay::unique::parse(&self.argument)?;
                }
                self.witness.append("assistant", &block)?;
                self.index += 1;
            }
            Some("message_delta") if self.phase == Phase::Blocks && self.block.is_none() => {
                if ![Some("end_turn"), Some("tool_use"), Some("max_tokens")]
                    .contains(&value["delta"]["stop_reason"].as_str())
                {
                    return Err(());
                }
                self.phase = Phase::Stopping;
            }
            Some("message_stop")
                if self.phase == Phase::Stopping && self.index > 0 && self.block.is_none() =>
            {
                self.phase = Phase::Done;
            }
            _ => return Err(()),
        }
        Ok(())
    }
    pub(super) fn finish(self) -> Option<Witness> {
        (self.phase == Phase::Done && self.event.is_empty()).then_some(self.witness)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Value {
        json!({"system":[{"type":"text","text":"shared","cache_control":{"type":"ephemeral"}}],"tools":[],"messages":[{"role":"user","content":"hello"}]})
    }
    fn feed(stream: &mut Stream, event: &Value) {
        stream.feed(
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
            .as_bytes(),
        );
    }
    fn complete() -> Witness {
        let mut stream = Stream::new(input(&request(), None).unwrap());
        for event in [
            json!({"type":"message_start","message":{"role":"assistant","content":[]}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"reply"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ] {
            feed(&mut stream, &event);
        }
        stream.finish().unwrap()
    }
    #[test]
    fn messages_prefix_preserves_semantic_text_and_rejects_deleted_edited_or_changed_contract() {
        let proof = complete();
        let mut next = request();
        next["messages"].as_array_mut().unwrap().extend([
            json!({"role":"assistant","content":[{"type":"text","text":"reply"}]}),
            json!({"role":"user","content":"next"}),
        ]);
        next["system"][0]
            .as_object_mut()
            .unwrap()
            .remove("cache_control");
        assert!(input(&next, Some(proof)).is_ok());
        let mut changed = next.clone();
        changed["messages"][0]["content"] = json!("edited");
        assert!(input(&changed, Some(proof)).is_err());
        let mut changed = next.clone();
        changed["messages"].as_array_mut().unwrap().remove(0);
        assert!(input(&changed, Some(proof)).is_err());
        let mut changed = next.clone();
        changed["system"][0]["text"] = json!("changed");
        assert!(input(&changed, Some(proof)).is_err());
        for kind in ["thinking", "redacted_thinking", "image", "unknown"] {
            let mut changed = next.clone();
            changed["messages"][1]["content"][0] = json!({"type":kind,"text":"reply"});
            assert!(input(&changed, Some(proof)).is_err());
        }
    }
    #[test]
    fn truncated_invalid_unknown_and_oversized_streams_never_certify_history() {
        let mut stream = Stream::new(input(&request(), None).unwrap());
        feed(
            &mut stream,
            &json!({"type":"message_start","message":{"role":"assistant","content":[]}}),
        );
        assert!(stream.finish().is_none());
        let mut stream = Stream::new(input(&request(), None).unwrap());
        stream.feed(&vec![b'x'; MAX_EVENT + 1]);
        assert!(stream.finish().is_none());
        let mut stream = Stream::new(input(&request(), None).unwrap());
        feed(&mut stream, &json!({"type":"error"}));
        assert!(stream.finish().is_none());
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    #[test]
    fn protocol_cache_hints_do_not_erase_cache_named_tool_arguments_or_schema_properties() {
        let mut value = json!({"tools":[{"name":"probe","input_schema":{"type":"object","properties":{"cache_control":{"type":"string"}}}}],"messages":[{"role":"user","content":"hello"}]});
        let tool = json!({"type":"tool_use","id":"call","name":"probe","input":{"cache_control":"original"}});
        let mut proof = input(&value, None).unwrap();
        proof.append("assistant", &tool).unwrap();
        value["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"assistant","content":[tool]}));
        assert!(input(&value, Some(proof)).is_ok());
        let mut changed = value.clone();
        changed["messages"][1]["content"][0]["input"]["cache_control"] = json!("changed");
        assert!(input(&changed, Some(proof)).is_err());
        let mut changed = value.clone();
        changed["tools"][0]["input_schema"]["properties"]["cache_control"]["type"] =
            json!("boolean");
        assert!(input(&changed, Some(proof)).is_err());
    }
}
