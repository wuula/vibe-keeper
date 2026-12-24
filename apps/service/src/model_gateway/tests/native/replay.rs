use super::*;
use serde_json::json;

fn body() -> serde_json::Value {
    json!({"model":SYNTHETIC_NATIVE_MODEL,"store":false,"stream":true,"tools":[],"input":[{"role":"user","content":"synthetic-first"}]})
}
fn continued() -> serde_json::Value {
    let mut body = body();
    body["input"] = json!([{"role":"user","content":"synthetic-first"},{"role":"assistant","content":"native-reply-model-1"},{"role":"user","content":"synthetic-next"}]);
    body
}
#[tokio::test]
async fn authenticated_replay_rejects_lost_history_or_changed_tools_before_any_upstream() {
    let upstream = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway
        .grant_codex_client_with_catalog(CODEX_ROUTING_VERSION, Some(synthetic_catalog(&gateway)))
        .unwrap();
    let id = identity();
    let native = lease.begin_turn(id, &turn(WireApi::Responses)).unwrap();
    let client = client();
    let response = request(&client, &gateway, &lease, id)
        .body(body().to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    let proof = native.replay_proof().unwrap();
    native.finish(id, TurnOutcome::Completed).unwrap();
    for patch in [
        json!({"input":[{"role":"user","content":"synthetic-next"}]}),
        json!({"input":[{"role":"assistant","content":"native-reply-model-1"},{"role":"user","content":"synthetic-first"},{"role":"user","content":"synthetic-next"}]}),
        json!({"input":[{"role":"user","content":"changed"},{"role":"assistant","content":"native-reply-model-1"},{"role":"user","content":"synthetic-next"}]}),
        json!({"tools":[{"type":"function","name":"changed","parameters":{}}]}),
        json!({"previous_response_id":"remote-state"}),
        json!({"input":[{"type":"unknown_future_item"}]}),
    ] {
        let id = identity();
        let intent = lease
            .arm_replay(id.thread, &turn(WireApi::Responses), Some(proof))
            .unwrap();
        let native = intent.confirm(id).unwrap();
        let mut body = continued();
        body.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let response = request(&client, &gateway, &lease, id)
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 409);
        assert!(
            response
                .text()
                .await
                .unwrap()
                .contains("native_history_mismatch")
        );
        native.finish(id, TurnOutcome::Failed).unwrap();
        assert_eq!(upstream.count(), 1);
    }
    let id = identity();
    let native = lease
        .arm_replay(id.thread, &turn(WireApi::Responses), Some(proof))
        .unwrap()
        .confirm(id)
        .unwrap();
    let response = request(&client, &gateway, &lease, id)
        .body(continued().to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    native.finish(id, TurnOutcome::Completed).unwrap();
    assert_eq!(upstream.count(), 2);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn a_later_unprovable_exchange_cannot_reuse_an_earlier_successful_witness() {
    let upstream = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway
        .grant_codex_client_with_catalog(CODEX_ROUTING_VERSION, Some(synthetic_catalog(&gateway)))
        .unwrap();
    let id = identity();
    let native = lease.begin_turn(id, &turn(WireApi::Responses)).unwrap();
    let client = client();
    drain(
        request(&client, &gateway, &lease, id)
            .body(body().to_string())
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(native.replay_proof().is_some());
    // A successful HTTP exchange without the understood SSE completion contract is
    // usable by the ordinary transport, but is insufficient to migrate its history.
    upstream.mode(Mode::Json);
    let response = request(&client, &gateway, &lease, id)
        .body(continued().to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    assert!(native.replay_proof().is_none());
    native.finish(id, TurnOutcome::Completed).unwrap();
    assert_eq!(upstream.count(), 2);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}
