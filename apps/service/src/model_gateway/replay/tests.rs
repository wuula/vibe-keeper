use super::*;
use serde_json::{json, value::to_raw_value};

fn seed() -> ReplayProof {
    input(
        &to_raw_value(&json!([{"role":"user","content":"synthetic-first"}])).unwrap(),
        &to_raw_value(&json!([])).unwrap(),
        None,
    )
    .unwrap()
}
fn output() -> serde_json::Value {
    json!({"type":"message","id":"transport-id","status":"completed","role":"assistant","content":[{"type":"output_text","text":"synthetic-answer","annotations":[]}]})
}
fn events(output: &serde_json::Value) -> String {
    format!(
        "event: response.output_item.done\ndata: {}\n\nevent: response.completed\ndata: {}\n\n",
        json!({"type":"response.output_item.done","item":output}),
        json!({"type":"response.completed","response":{"status":"completed","output":[output]}})
    )
}
fn proof() -> ReplayProof {
    let mut stream = ReplayStream::new(seed());
    stream.feed(events(&output()).as_bytes());
    stream.finish().unwrap()
}
#[test]
fn exact_semantic_prefix_survives_transport_id_and_text_representation_changes() {
    let proof = proof();
    let history = json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"synthetic-first"}]},
        {"role":"assistant","content":"synthetic-answer"},{"role":"user","content":"synthetic-next"}]);
    assert!(
        input(
            &to_raw_value(&history).unwrap(),
            &to_raw_value(&json!([])).unwrap(),
            Some(proof)
        )
        .is_ok()
    );
    assert!(!format!("{proof:?}").contains("synthetic-answer"));
}
#[test]
fn missing_reordered_changed_or_unextended_history_and_tools_cannot_migrate() {
    for history in [
        json!([{"role":"user","content":"synthetic-next"}]),
        json!([{"role":"assistant","content":"synthetic-answer"},{"role":"user","content":"synthetic-first"},{"role":"user","content":"next"}]),
        json!([{"role":"user","content":"changed"},{"role":"assistant","content":"synthetic-answer"},{"role":"user","content":"next"}]),
        json!([{"role":"user","content":"synthetic-first"},{"role":"assistant","content":"synthetic-answer"}]),
    ] {
        assert!(
            input(
                &to_raw_value(&history).unwrap(),
                &to_raw_value(&json!([])).unwrap(),
                Some(proof())
            )
            .is_err()
        );
    }
    let tools = json!([{"type":"function","name":"new-tool","parameters":{}}]);
    assert!(
        input(
            &to_raw_value(&json!([])).unwrap(),
            &to_raw_value(&tools).unwrap(),
            Some(proof())
        )
        .is_err()
    );
}
#[test]
fn only_closed_function_tools_and_known_text_items_are_portable() {
    let call = json!({"type":"function_call","call_id":"call-1","name":"read","arguments":"{}"});
    let result =
        json!({"type":"function_call_output","call_id":"call-1","output":"synthetic-result"});
    assert!(
        input(
            &to_raw_value(&json!([call, result])).unwrap(),
            &to_raw_value(&json!([])).unwrap(),
            None
        )
        .is_ok()
    );
    for history in [
        json!([call]),
        json!([result]),
        json!([call, call, result]),
        json!([{"type":"reasoning","encrypted_content":"sealed"}]),
        json!([{"type":"compaction","summary":"opaque"}]),
        json!([{"type":"message","role":"user","content":[{"type":"input_image","image_url":"synthetic"}]}]),
        json!([{"role":"user","content":"synthetic","unknown_state":"opaque"}]),
        json!([{"type":"unknown_future_item"}]),
    ] {
        assert!(
            input(
                &to_raw_value(&history).unwrap(),
                &to_raw_value(&json!([])).unwrap(),
                None
            )
            .is_err()
        );
    }
    let duplicate: Box<RawValue> =
        serde_json::from_str(r#"[{"role":"user","role":"assistant","content":"synthetic"}]"#)
            .unwrap();
    assert!(input(&duplicate, &to_raw_value(&json!([])).unwrap(), None).is_err());
}
#[test]
fn chunk_boundaries_crlf_and_multiline_data_preserve_stream_proof() {
    for separator in ["\n", "\r\n"] {
        for multiline in [false, true] {
            // A JSON whitespace boundary may legitimately span multiple SSE data lines.
            let events = if multiline {
                events(&output()).replace(',', ",\ndata: ")
            } else {
                events(&output())
            }
            .replace('\n', separator);
            let mut stream = ReplayStream::new(seed());
            for chunk in events.as_bytes().chunks(1) {
                stream.feed(chunk);
            }
            assert!(stream.finish() == Some(proof()));
        }
    }
}

#[test]
fn item_capacity_and_duplicate_tool_results_cannot_create_a_witness() {
    let message = json!({"role":"user","content":"synthetic"});
    let tools = to_raw_value(&json!([])).unwrap();
    let history = to_raw_value(&vec![message.clone(); MAX_ITEMS as usize]).unwrap();
    assert!(input(&history, &tools, None).is_ok());
    let history = to_raw_value(&vec![message; MAX_ITEMS as usize + 1]).unwrap();
    assert!(input(&history, &tools, None).is_err());
    let call = json!({"type":"function_call","call_id":"call-1","name":"read","arguments":"{}"});
    let result =
        json!({"type":"function_call_output","call_id":"call-1","output":"synthetic-result"});
    let history = to_raw_value(&json!([call, result, result])).unwrap();
    assert!(input(&history, &tools, None).is_err());
}
#[test]
fn truncated_mismatched_duplicate_unknown_and_oversized_streams_have_no_proof() {
    let valid = events(&output());
    let mismatch = valid.replace("\"output\":[", "\"output\":[{\"type\":\"unknown\"},");
    for events in [
        valid[..valid.len() - 2].to_owned(),
        mismatch,
        format!("{valid}{valid}"),
        format!("{valid}data: {{\"type\":\"future-state\"}}\n\n"),
        "x".repeat(65537),
    ] {
        let mut stream = ReplayStream::new(seed());
        stream.feed(events.as_bytes());
        assert!(stream.finish().is_none());
    }
    let mut stream = ReplayStream::new(seed());
    stream.feed(b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"reasoning\",\"encrypted_content\":\"sealed\"}}\n\n");
    assert!(stream.finish().is_none());
}

#[test]
fn duplicate_or_unknown_tool_metadata_and_unknown_payload_state_do_not_get_proof() {
    for tools in [
        r#"[{"type":"function","name":"f","parameters":{},"name":"g"}]"#,
        r#"[{"type":"function","name":"f","parameters":{"properties":{"x":{"type":"string","type":"number"}}}}]"#,
        r#"[{"type":"function","name":"f","parameters":{},"remote_state":"sealed"}]"#,
    ] {
        let tools: Box<RawValue> = serde_json::from_str(tools).unwrap();
        assert!(
            input(
                &to_raw_value(&json!([{"role":"user","content":"synthetic"}])).unwrap(),
                &tools,
                None
            )
            .is_err()
        );
    }
    for patch in [
        json!({"previous_response_id":"remote"}),
        json!({"store":true}),
        json!({"new_provider_state":"opaque"}),
    ] {
        let mut body = json!({"model":"synthetic","store":false,"stream":true,"tools":[],"input":[{"role":"user","content":"synthetic"}]});
        body.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            crate::model_gateway::payload::Payload::parse(body.to_string().as_bytes())
                .unwrap()
                .replay_input(None)
                .is_err()
        );
    }
}
