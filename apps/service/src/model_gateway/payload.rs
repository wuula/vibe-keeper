use serde::{
    Deserialize,
    de::{DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use serde_json::value::RawValue;
use std::{collections::BTreeMap, fmt};

mod codex;

/// Only top-level values are owned; large histories/tools retain raw JSON instead of a DOM.
pub(super) struct Payload(BTreeMap<String, Box<RawValue>>);

impl<'de> Deserialize<'de> for Payload {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Payload;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a bounded request object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if key.len() > 256 || fields.len() >= 64 || fields.contains_key(&key) {
                        return Err(serde::de::Error::custom("invalid request fields"));
                    }
                    fields.insert(key, map.next_value::<Box<RawValue>>()?);
                }
                Ok(Payload(fields))
            }
        }
        deserializer.deserialize_map(Object)
    }
}

#[derive(Default)]
pub(super) struct Features {
    pub opaque: bool,
    pub tools: bool,
    pub images: bool,
}

impl Payload {
    pub(super) fn messages_input(
        &self,
        expected: Option<super::messages_replay::Witness>,
    ) -> Result<super::messages_replay::Witness, ()> {
        let mut value = serde_json::Map::new();
        for key in [
            "system",
            "tools",
            "messages",
            "thinking",
            "context_management",
            "container",
            "conversation",
            "previous_response_id",
        ] {
            if let Some(raw) = self.0.get(key) {
                value.insert(key.to_owned(), super::replay::unique::parse(raw.get())?);
            }
        }
        super::messages_replay::input(&value.into(), expected)
    }
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, ()> {
        let result: Self = serde_json::from_slice(bytes).map_err(|_| ())?;
        let model: String =
            serde_json::from_str(result.0.get("model").ok_or(())?.get()).map_err(|_| ())?;
        if model.trim().is_empty() || model.len() > 160 || model.chars().any(char::is_control) {
            return Err(());
        }
        if let Some(stream) = result.0.get("stream") {
            let _: bool = serde_json::from_str(stream.get()).map_err(|_| ())?;
        }
        Ok(result)
    }

    pub(super) fn features(&self) -> Result<Features, ()> {
        let mut features = Features::default();
        for key in ["previous_response_id", "conversation", "container"] {
            if self.0.get(key).is_some_and(|value| value.get() != "null") {
                features.opaque = true;
            }
        }
        if let Some(tools) = self.0.get("tools")
            && tools.get() != "null"
        {
            let tools: Vec<serde::de::IgnoredAny> =
                serde_json::from_str(tools.get()).map_err(|_| ())?;
            features.tools = !tools.is_empty();
        }
        for key in ["input", "messages"] {
            if let Some(value) = self.0.get(key) {
                let mut de = serde_json::Deserializer::from_str(value.get());
                Probe(&mut features).deserialize(&mut de).map_err(|_| ())?;
            }
        }
        Ok(features)
    }

    pub(super) fn encode(&mut self, model: &str) -> Result<Vec<u8>, ()> {
        self.0.insert(
            "model".into(),
            serde_json::value::to_raw_value(model).map_err(|_| ())?,
        );
        serde_json::to_vec(&self.0).map_err(|_| ())
    }
}

struct Probe<'a>(&'a mut Features);

impl<'de> DeserializeSeed<'de> for Probe<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, de: D) -> Result<(), D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Probe<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("native request history")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            if ["encrypted_content", "signature"].contains(&key.as_str()) {
                self.0.opaque = true;
            }
            if key == "type" {
                let value: Box<RawValue> = map.next_value()?;
                if let Ok(kind) = serde_json::from_str::<String>(value.get()) {
                    match kind.as_str() {
                        "compaction" | "redacted_thinking" | "item_reference" => {
                            self.0.opaque = true;
                        }
                        "input_image" | "image" => self.0.images = true,
                        "tool_use" | "tool_result" | "function_call" | "function_call_output" => {
                            self.0.tools = true;
                        }
                        _ => {}
                    }
                }
            } else {
                map.next_value_seed(Probe(self.0))?;
            }
        }
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(Probe(self.0))?.is_some() {}
        Ok(())
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_history_unknown_fields_and_rejects_duplicate_top_level_keys() {
        let raw = br#"{"model":"a","input":[ {"role":"user", "content":"signature is just text"} ],"extension":{"untouched":true}}"#;
        let mut payload = Payload::parse(raw).unwrap();
        let features = payload.features().unwrap();
        assert!(!features.opaque);
        let result = String::from_utf8(payload.encode("b").unwrap()).unwrap();
        assert!(result.contains(r#"[ {"role":"user", "content":"signature is just text"} ]"#));
        assert!(result.contains(r#""extension":{"untouched":true}"#));
        assert!(Payload::parse(br#"{"model":"a","model":"b"}"#).is_err());
    }
    #[test]
    fn finds_opaque_state_and_images_without_interpreting_strings_as_json() {
        for raw in [
            r#"{"model":"a","previous_response_id":"remote"}"#,
            r#"{"model":"a","conversation":{"id":"remote"}}"#,
            r#"{"model":"a","input":[{"type":"reasoning","encrypted_content":"sealed"}]}"#,
            r#"{"model":"a","messages":[{"content":[{"type":"redacted_thinking","data":"sealed"}]}]}"#,
        ] {
            assert!(
                Payload::parse(raw.as_bytes())
                    .unwrap()
                    .features()
                    .unwrap()
                    .opaque
            );
        }
        let raw = br#"{"model":"a","input":[{"type":"input_image","image_url":"fake"}]}"#;
        assert!(Payload::parse(raw).unwrap().features().unwrap().images);
    }
}
