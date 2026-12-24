//! Fixed-size, in-memory witnesses. These are never an authorization or a transcript cache.
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

mod items;
mod stream;
pub(super) mod unique;
pub(super) use stream::ReplayStream;

pub(super) const MAX_ITEMS: u32 = 8192;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Chain {
    hash: [u8; 32],
    count: u32,
}
impl Default for Chain {
    fn default() -> Self {
        Self {
            hash: Sha256::digest(b"vk-native-replay-v1").into(),
            count: 0,
        }
    }
}
impl Chain {
    fn push(&mut self, hash: [u8; 32]) -> Result<(), ()> {
        if self.count >= MAX_ITEMS {
            return Err(());
        }
        let mut digest = Sha256::new();
        digest.update(self.hash);
        digest.update(hash);
        self.hash = digest.finalize().into();
        self.count += 1;
        Ok(())
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ReplayProof {
    chain: Chain,
    tools: [u8; 32],
}
impl std::fmt::Debug for ReplayProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReplayProof([REDACTED])")
    }
}

pub(super) fn input(
    raw: &RawValue,
    tools: &RawValue,
    expected: Option<ReplayProof>,
) -> Result<ReplayProof, ()> {
    let encoded_tools = tools.get();
    let tools = unique::parse(encoded_tools)?;
    if !tools.as_array().is_some_and(|tools| {
        tools.iter().all(|tool| {
            tool["type"] == "function"
                && tool["name"].as_str().is_some_and(|name| !name.is_empty())
                && tool["parameters"].is_object()
                && tool.as_object().is_some_and(|tool| {
                    tool.keys().all(|key| {
                        [
                            "type",
                            "name",
                            "description",
                            "parameters",
                            "strict",
                            "defer_loading",
                        ]
                        .contains(&key.as_str())
                    })
                })
        })
    }) {
        return Err(());
    }
    let tools: [u8; 32] = Sha256::digest(encoded_tools.as_bytes()).into();
    if expected.is_some_and(|expected| expected.tools != tools) {
        return Err(());
    }
    let chain = items::input(raw, expected.map(|proof| proof.chain))?;
    Ok(ReplayProof { chain, tools })
}

#[cfg(test)]
mod tests;
