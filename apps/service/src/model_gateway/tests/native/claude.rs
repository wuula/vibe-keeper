use super::*;
use serde_json::json;
fn grant(gateway: &RunningGateway, expected: Option<messages_replay::Witness>) -> TurnLease {
    let mut entry = Entry::new(&gateway.shared, &turn(WireApi::Messages), None).unwrap();
    Arc::get_mut(&mut entry).unwrap().messages = Some(MessagesHistory {
        expected,
        failed: watch::channel(false).0,
        proof: Mutex::new(None),
    });
    let (digest, token) = gateway
        .shared
        .insert_access(super::super::super::native::Access::Turn(entry.clone()))
        .unwrap();
    TurnLease {
        owner: Arc::downgrade(&gateway.shared),
        entry,
        digest,
        token,
    }
}
#[tokio::test]
async fn messages_witness_rejects_changed_deleted_unknown_or_ambiguous_history_before_upstream() {
    let fake = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(&[&fake], WireApi::Messages, Limits::default(), vec![]).await;
    let first = grant(&gateway, None);
    drain(
        post(&client(), &gateway, &first, WireApi::Messages)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let proof = first
        .entry
        .messages
        .as_ref()
        .unwrap()
        .proof
        .lock()
        .unwrap()
        .unwrap();
    first.finish(TurnOutcome::Completed).unwrap();
    let next = json!({"model":"alias","messages":[{"role":"user","content":"synthetic"},{"role":"assistant","content":"native-reply-model-1"},{"role":"user","content":"next"}]});
    for patch in [
        json!({"messages":[{"role":"user","content":"next"}]}),
        json!({"messages":[{"role":"user","content":"changed"},{"role":"assistant","content":"native-reply-model-1"}]}),
        json!({"system":"changed"}),
        json!({"thinking":{"type":"enabled","budget_tokens":1024}}),
        json!({"messages":[{"role":"assistant","content":[{"type":"thinking","text":"hidden","signature":"opaque"}]}]}),
    ] {
        let lease = grant(&gateway, Some(proof));
        let mut body = next.clone();
        body.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let response = post(&client(), &gateway, &lease, WireApi::Messages)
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
        assert_eq!(fake.count(), 1);
    }
    let lease = grant(&gateway, Some(proof));
    let duplicate = r#"{"model":"alias","messages":[{"role":"user","role":"assistant","content":"synthetic"}]}"#;
    assert_eq!(
        post(&client(), &gateway, &lease, WireApi::Messages)
            .body(duplicate)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(fake.count(), 1);
    let lease = grant(&gateway, Some(proof));
    let response = post(&client(), &gateway, &lease, WireApi::Messages)
        .body(next.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    lease.finish(TurnOutcome::Completed).unwrap();
    assert_eq!(fake.count(), 2);
    drop(first);
    drop(lease);
    gateway.shutdown().await;
    fake.close().await;
}
