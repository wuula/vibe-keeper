use super::*;

fn profile(route: u128) -> CodexModelProfile {
    CodexModelProfile {
        source: CodexCatalogSource {
            route,
            config: route + 100,
            revision: 1,
            model: format!("synthetic-{route}"),
        },
        client_version: crate::CODEX_ROUTING_VERSION.to_owned(),
        instructions: "Synthetic shared function-tool instructions".to_owned(),
        context_window: 128_000,
        output_truncation_bytes: 10_000,
        images: true,
        parallel_tools: true,
        function_tools: true,
        reasoning_efforts: Some(vec!["low".to_owned(), "medium".to_owned()]),
    }
}
fn compile(profiles: Vec<CodexModelProfile>) -> Result<CodexRoutingCatalog, CodexCatalogError> {
    CodexRoutingCatalog::compile(
        crate::CODEX_ROUTING_VERSION,
        "vk-routing-synthetic",
        profiles,
    )
}

#[test]
fn takes_smallest_context_and_only_common_modalities_parallel_tools_and_efforts() {
    let mut second = profile(2);
    second.context_window = 32_000;
    second.output_truncation_bytes = 4096;
    second.images = false;
    second.parallel_tools = false;
    second.reasoning_efforts = Some(vec!["medium".to_owned(), "high".to_owned()]);
    let catalog = compile(vec![profile(1), second]).unwrap();
    let encoded: Value = serde_json::from_str(catalog.encoded()).unwrap();
    let model = &encoded["models"][0];
    assert_eq!(catalog.context_window(), 32_000);
    assert_eq!(catalog.compact_limit(), 25_600);
    assert_eq!(catalog.default_effort(), "medium");
    assert_eq!(model["input_modalities"], json!(["text"]));
    assert!(!catalog.parallel_tools());
    assert_eq!(model["truncation_policy"]["limit"], 4096);
    assert!(catalog.native_reasoning());
    assert_eq!(catalog.sources().len(), 2);
    assert!(!catalog.encoded().contains("synthetic-1"));
    assert!(!format!("{catalog:?}").contains("instructions"));
}

#[test]
fn one_source_without_native_reasoning_disables_it_for_the_whole_alias() {
    let mut second = profile(2);
    second.reasoning_efforts = None;
    let catalog = compile(vec![profile(1), second]).unwrap();
    assert!(!catalog.native_reasoning());
    assert_eq!(catalog.default_effort(), "none");
    catalog
        .validate_params(&json!({"effort":"none","summary":"none"}))
        .unwrap();
    assert!(
        catalog
            .validate_params(&json!({"effort":"medium"}))
            .is_err()
    );
    let entry: Value = serde_json::from_str(catalog.encoded()).unwrap();
    assert_eq!(
        entry["models"][0]["supports_reasoning_effort_updates"],
        false
    );
}

#[test]
fn refuses_incompatible_instructions_empty_effort_intersection_and_unverified_tools() {
    for mode in 0..4 {
        let mut second = profile(2);
        match mode {
            0 => second.instructions = "Different provider-specific instructions".to_owned(),
            1 => second.reasoning_efforts = Some(vec!["high".to_owned()]),
            2 => second.function_tools = false,
            _ => second.reasoning_efforts = Some(vec![]),
        }
        assert!(compile(vec![profile(1), second]).is_err());
    }
}

#[test]
fn bounded_version_and_source_identity_cannot_be_guessed_or_duplicated() {
    assert!(compile(vec![]).is_err());
    assert!(compile(vec![profile(1), profile(1)]).is_err());
    assert!(compile((1..=129).map(profile).collect()).is_err());
    assert!(CodexRoutingCatalog::compile("0.165.1", "vk-routing-a", vec![profile(1)]).is_err());
    assert!(
        CodexRoutingCatalog::compile(
            crate::CODEX_ROUTING_VERSION,
            "gpt-synthetic",
            vec![profile(1)]
        )
        .is_err()
    );
    for mode in 0..7 {
        let mut p = profile(1);
        match mode {
            0 => p.source.route = 0,
            1 => p.source.config = 0,
            2 => p.client_version = "0.165.1".to_owned(),
            3 => p.context_window = 4095,
            4 => p.instructions = "a".repeat(65 * 1024),
            5 => p.output_truncation_bytes = 0,
            _ => p.reasoning_efforts = Some(vec!["low".to_owned(), "low".to_owned()]),
        }
        assert!(compile(vec![p]).is_err());
    }
}

#[test]
fn unsupported_parameter_overrides_are_rejected_instead_of_removed() {
    let catalog = compile(vec![profile(1)]).unwrap();
    catalog
        .validate_params(&json!({"effort":"medium","summary":"none","input":[]}))
        .unwrap();
    for params in [
        json!({"effort":"high"}),
        json!({"reasoningEffort":"high"}),
        json!({"effort":7}),
        json!({"summary":"auto"}),
        json!({"reasoningSummary":"detailed"}),
        json!({"serviceTier":"fast"}),
        json!({"serviceTierForTurn":"fast"}),
        json!({"outputSchema":{"type":"object"}}),
        json!({"verbosity":"high"}),
        json!({"baseInstructions":"replace"}),
        json!({"modelCatalogJson":"/other"}),
        json!({"modelContextWindow":900_000}),
    ] {
        assert!(catalog.validate_params(&params).is_err());
    }
}

#[test]
fn effective_model_list_cannot_add_models_or_drift_from_common_capabilities() {
    let catalog = compile(vec![profile(1)]).unwrap();
    let result = json!({"data":[{
        "id":"vk-routing-synthetic","model":"vk-routing-synthetic",
        "displayName":"Vibe Keeper model routing","defaultReasoningEffort":"low",
        "supportedReasoningEfforts":[{"reasoningEffort":"low","description":"low"},{"reasoningEffort":"medium","description":"medium"}],
        "inputModalities":["text","image"],"hidden":false,"isDefault":true,
        "serviceTiers":[],"additionalSpeedTiers":[]
    }],"nextCursor":null});
    catalog.validate_model_list(&result).unwrap();
    for (key, value) in [
        ("id", json!("other-provider-model")),
        ("model", json!("other-provider-model")),
        ("defaultReasoningEffort", json!("high")),
        ("supportedReasoningEfforts", json!([])),
        ("inputModalities", json!(["text"])),
        ("hidden", json!(true)),
        ("isDefault", json!(false)),
        ("upgrade", json!("other-model")),
        ("defaultServiceTier", json!("fast")),
        ("serviceTiers", json!(["fast"])),
    ] {
        let mut changed = result.clone();
        changed["data"][0][key] = value;
        assert!(catalog.validate_model_list(&changed).is_err(), "{key}");
    }
    let mut changed = result.clone();
    changed["data"]
        .as_array_mut()
        .unwrap()
        .push(result["data"][0].clone());
    assert!(catalog.validate_model_list(&changed).is_err());
    let mut changed = result;
    changed["nextCursor"] = json!("unverified-page");
    assert!(catalog.validate_model_list(&changed).is_err());
}

#[test]
fn catalog_serialization_is_bounded_and_instructions_are_escaped() {
    let mut p = profile(1);
    p.instructions = "Literal \"quoted\" instruction\nwith tab\t".to_owned();
    let catalog = compile(vec![p.clone()]).unwrap();
    let entry: Value = serde_json::from_str(catalog.encoded()).unwrap();
    assert_eq!(entry["models"][0]["base_instructions"], p.instructions);
    assert_eq!(entry["models"][0]["upgrade"], Value::Null);
    assert!(catalog.encoded().len() < MAX_CODEX_ROUTING_CATALOG_BYTES);
    p.instructions = "\u{0001}".repeat(64 * 1024);
    assert!(compile(vec![p]).is_err());
}

#[test]
fn saved_configuration_initial_revision_zero_remains_an_exact_source() {
    let mut p = profile(1);
    p.source.revision = 0;
    let catalog = compile(vec![p]).unwrap();
    assert_eq!(catalog.sources()[0].revision, 0);
}
