use super::{Chain, MAX_ITEMS};
use serde::{
    Deserialize,
    de::{DeserializeSeed, SeqAccess, Visitor},
};
use serde_json::{json, value::RawValue};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fmt};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
    content: Option<Text>,
    name: Option<String>,
    call_id: Option<String>,
    arguments: Option<String>,
    output: Option<Text>,
    #[serde(rename = "id")]
    _transport_id: Option<String>,
    status: Option<String>,
    phase: Option<String>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Text {
    String(String),
    Parts(Vec<Part>),
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    #[serde(rename = "type")]
    kind: String,
    text: String,
    #[serde(default)]
    annotations: Vec<serde_json::Value>,
}
impl Text {
    fn parts(self) -> Result<Vec<String>, ()> {
        match self {
            Self::String(text) => Ok(vec![text]),
            Self::Parts(parts) => parts
                .into_iter()
                .map(|part| {
                    if ["input_text", "output_text"].contains(&part.kind.as_str())
                        && part.annotations.is_empty()
                    {
                        Ok(part.text)
                    } else {
                        Err(())
                    }
                })
                .collect(),
        }
    }
}

enum Edge {
    None,
    Call(String),
    Result(String),
}
fn item(raw: &RawValue) -> Result<([u8; 32], Edge), ()> {
    let item: Item = serde_json::from_str(raw.get()).map_err(|_| ())?;
    // IDs/status are transport representation, never provider state or conversation semantics.
    if item
        .status
        .as_deref()
        .is_some_and(|status| !["completed", "in_progress"].contains(&status))
    {
        return Err(());
    }
    let (canonical, edge) = match item.kind.as_deref().unwrap_or("message") {
        "message"
            if item.name.is_none()
                && item.call_id.is_none()
                && item.arguments.is_none()
                && item.output.is_none() =>
        {
            let role = item.role.ok_or(())?;
            if !["system", "developer", "user", "assistant"].contains(&role.as_str()) {
                return Err(());
            }
            (
                json!([
                    "message",
                    role,
                    item.content.ok_or(())?.parts()?,
                    item.phase
                ]),
                Edge::None,
            )
        }
        "function_call"
            if item.role.is_none()
                && item.content.is_none()
                && item.output.is_none()
                && item.phase.is_none() =>
        {
            let call = item.call_id.ok_or(())?;
            let name = item.name.ok_or(())?;
            if call.is_empty() || call.len() > 256 || name.is_empty() || name.len() > 256 {
                return Err(());
            }
            (
                json!(["function_call", call, name, item.arguments.ok_or(())?]),
                Edge::Call(call),
            )
        }
        "function_call_output"
            if item.role.is_none()
                && item.content.is_none()
                && item.name.is_none()
                && item.arguments.is_none()
                && item.phase.is_none() =>
        {
            let call = item.call_id.ok_or(())?;
            (
                json!([
                    "function_call_output",
                    call,
                    item.output.ok_or(())?.parts()?
                ]),
                Edge::Result(call),
            )
        }
        _ => return Err(()),
    };
    Ok((
        Sha256::digest(serde_json::to_vec(&canonical).map_err(|_| ())?).into(),
        edge,
    ))
}

pub(super) fn append(chain: &mut Chain, raw: &RawValue) -> Result<(), ()> {
    chain.push(item(raw)?.0)
}

pub(super) fn input(raw: &RawValue, expected: Option<Chain>) -> Result<Chain, ()> {
    struct Scan {
        expected: Option<Chain>,
    }
    impl<'de> Visitor<'de> for Scan {
        type Value = Chain;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("portable native input items")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Chain, A::Error> {
            let invalid = || serde::de::Error::custom("native history unavailable");
            let mut chain = Chain::default();
            let mut matched = self.expected.is_none();
            let mut calls = HashSet::new();
            let mut completed = HashSet::new();
            while let Some(raw) = seq.next_element::<&RawValue>()? {
                let (hash, edge) = item(raw).map_err(|()| invalid())?;
                match edge {
                    Edge::Call(id) => {
                        if calls.len() >= MAX_ITEMS as usize || !calls.insert(id) {
                            return Err(invalid());
                        }
                    }
                    Edge::Result(id) => {
                        if !calls.contains(&id) || !completed.insert(id) {
                            return Err(invalid());
                        }
                    }
                    Edge::None => {}
                }
                chain.push(hash).map_err(|()| invalid())?;
                if let Some(expected) = self.expected
                    && chain.count == expected.count
                {
                    if chain != expected {
                        return Err(invalid());
                    }
                    matched = true;
                }
            }
            if !matched
                || chain.count == 0
                || self
                    .expected
                    .is_some_and(|expected| chain.count <= expected.count)
                || calls != completed
            {
                return Err(invalid());
            }
            Ok(chain)
        }
    }
    struct Seed(Option<Chain>);
    impl<'de> DeserializeSeed<'de> for Seed {
        type Value = Chain;
        fn deserialize<D: serde::Deserializer<'de>>(self, de: D) -> Result<Chain, D::Error> {
            de.deserialize_seq(Scan { expected: self.0 })
        }
    }
    let mut de = serde_json::Deserializer::from_str(raw.get());
    Seed(expected).deserialize(&mut de).map_err(|_| ())
}
