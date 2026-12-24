use super::{Chain, ReplayProof, items};
use serde::Deserialize;
use serde_json::value::RawValue;
const EVENT_LIMIT: usize = 64 * 1024;

#[derive(Deserialize)]
struct Event<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    item: Option<&'a RawValue>,
    #[serde(borrow)]
    response: Option<&'a RawValue>,
}
#[derive(Deserialize)]
struct Response<'a> {
    status: &'a str,
    #[serde(borrow)]
    output: Vec<&'a RawValue>,
}

pub(in crate::model_gateway) struct ReplayStream {
    input: ReplayProof,
    output: Chain,
    buffer: Vec<u8>,
    done: bool,
    valid: bool,
}
impl ReplayStream {
    pub(in crate::model_gateway) fn new(input: ReplayProof) -> Self {
        Self {
            input,
            output: input.chain,
            buffer: Vec::with_capacity(EVENT_LIMIT),
            done: false,
            valid: true,
        }
    }
    pub(in crate::model_gateway) fn feed(&mut self, bytes: &[u8]) {
        if !self.valid {
            return;
        }
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.buffer.len().saturating_add(part.len()) > EVENT_LIMIT {
                self.valid = false;
                self.buffer.clear();
                return;
            }
            self.buffer.extend_from_slice(part);
            if self.buffer.ends_with(b"\n\n") || self.buffer.ends_with(b"\r\n\r\n") {
                let mut event = std::mem::take(&mut self.buffer);
                let result = self.event(&event);
                event.clear();
                self.buffer = event;
                if result.is_err() {
                    self.valid = false;
                    return;
                }
            }
        }
    }
    fn event(&mut self, bytes: &[u8]) -> Result<(), ()> {
        let text = std::str::from_utf8(bytes).map_err(|_| ())?;
        let mut data = String::new();
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(value.strip_prefix(' ').unwrap_or(value));
            } else if !line.is_empty() && !line.starts_with(':') && !line.starts_with("event:") {
                return Err(());
            }
        }
        if data.is_empty() || data == "[DONE]" && self.done {
            return Ok(());
        }
        if self.done {
            return Err(());
        }
        let event: Event<'_> = serde_json::from_str(&data).map_err(|_| ())?;
        match event.kind {
            "response.output_item.done" => items::append(&mut self.output, event.item.ok_or(())?)?,
            "response.completed" => {
                let response: Response<'_> =
                    serde_json::from_str(event.response.ok_or(())?.get()).map_err(|_| ())?;
                let mut output = self.input.chain;
                for item in response.output {
                    items::append(&mut output, item)?;
                }
                if response.status != "completed"
                    || output != self.output
                    || output.count == self.input.chain.count
                {
                    return Err(());
                }
                self.done = true;
            }
            "response.created"
            | "response.in_progress"
            | "response.output_item.added"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.output_text.delta"
            | "response.output_text.done"
            | "response.function_call_arguments.delta"
            | "response.function_call_arguments.done" => {}
            _ => return Err(()),
        }
        Ok(())
    }
    pub(in crate::model_gateway) fn finish(self) -> Option<ReplayProof> {
        (self.valid && self.done && self.buffer.is_empty()).then_some(ReplayProof {
            chain: self.output,
            tools: self.input.tools,
        })
    }
}
