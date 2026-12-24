use super::*;
use serde_json::json;
use vibe_integrations::{CODEX_ROUTING_VERSION, CodexCatalogSource, CodexModelProfile};

fn catalog(efforts: Option<Vec<String>>, parallel_tools: bool) -> CodexRoutingCatalog {
    CodexRoutingCatalog::compile(
        CODEX_ROUTING_VERSION,
        "vk-routing-synthetic",
        vec![CodexModelProfile {
            source: CodexCatalogSource {
                route: 1,
                config: 101,
                revision: 1,
                model: "synthetic-upstream".to_owned(),
            },
            client_version: CODEX_ROUTING_VERSION.to_owned(),
            instructions: "Synthetic shared tool instructions".to_owned(),
            context_window: 64_000,
            output_truncation_bytes: 10_000,
            images: false,
            function_tools: true,
            parallel_tools,
            reasoning_efforts: efforts,
        }],
    )
    .unwrap()
}

#[test]
fn disabled_native_defaults_are_normalized_without_changing_raw_history_or_tools() {
    let raw = br#"{"model":"vk-routing-synthetic","input":[ {"role":"user", "content":"synthetic marker"} ],"tools":[ {"type":"function", "name":"synthetic"} ],"reasoning":{"effort":"none","summary":"none"},"parallel_tool_calls":true,"include":["reasoning.encrypted_content","synthetic-preserved"],"extension":{"untouched":true}}"#;
    let mut payload = Payload::parse(raw).unwrap();
    payload.prepare_codex(&catalog(None, false)).unwrap();
    let encoded = String::from_utf8(payload.encode("synthetic-upstream").unwrap()).unwrap();
    let result: Value = serde_json::from_str(&encoded).unwrap();
    assert!(result.get("reasoning").is_none());
    assert_eq!(result["parallel_tool_calls"], false);
    assert_eq!(result["include"], json!(["synthetic-preserved"]));
    assert_eq!(result["extension"], json!({"untouched":true}));
    assert!(encoded.contains(r#"[ {"role":"user", "content":"synthetic marker"} ]"#));
    assert!(encoded.contains(r#"[ {"type":"function", "name":"synthetic"} ]"#));
}

#[test]
fn unsupported_explicit_parameters_are_rejected_instead_of_downgraded() {
    let catalog = catalog(None, false);
    for patch in [
        json!({"model":"other-model"}),
        json!({"reasoning":{"effort":"high"}}),
        json!({"reasoning":{"summary":"auto"}}),
        json!({"reasoning":{"budget":200}}),
        json!({"service_tier":"fast"}),
        json!({"parallel_tool_calls":"true"}),
        json!({"include":"reasoning.encrypted_content"}),
        json!({"text":{"verbosity":"high"}}),
        json!({"text":{"format":{"type":"json_schema","schema":{}}}}),
    ] {
        let mut body = json!({"model":"vk-routing-synthetic","input":[]});
        body.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            Payload::parse(&serde_json::to_vec(&body).unwrap())
                .unwrap()
                .prepare_codex(&catalog)
                .is_err()
        );
    }
}

#[test]
fn common_effort_is_preserved_and_parallel_tools_are_never_elevated() {
    let catalog = catalog(Some(vec!["medium".to_owned()]), true);
    for parallel in [false, true] {
        let body = json!({"model":"vk-routing-synthetic","input":[],"reasoning":{"effort":"medium","summary":"none"},"parallel_tool_calls":parallel});
        let mut payload = Payload::parse(&serde_json::to_vec(&body).unwrap()).unwrap();
        payload.prepare_codex(&catalog).unwrap();
        let encoded: Value =
            serde_json::from_slice(&payload.encode("synthetic-upstream").unwrap()).unwrap();
        assert_eq!(encoded["reasoning"], body["reasoning"]);
        assert_eq!(encoded["parallel_tool_calls"], parallel);
    }
    let mut payload =
        Payload::parse(br#"{"model":"vk-routing-synthetic","reasoning":{"effort":"high"}}"#)
            .unwrap();
    assert!(payload.prepare_codex(&catalog).is_err());
}

#[test]
fn authenticated_tui_standard_tier_has_no_upstream_tier_override() {
    let mut payload =
        Payload::parse(br#"{"model":"vk-routing-synthetic","input":[],"service_tier":"default"}"#)
            .unwrap();
    payload.prepare_codex(&catalog(None, false)).unwrap();
    let encoded: Value =
        serde_json::from_slice(&payload.encode("synthetic-upstream").unwrap()).unwrap();
    assert!(encoded.get("service_tier").is_none());
}
