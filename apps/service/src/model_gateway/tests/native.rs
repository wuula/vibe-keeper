use super::*;
use vibe_integrations::{CODEX_ROUTING_VERSION, CodexRoutingIdentity};

mod admission;
mod connection;
pub(super) mod installed;
mod launch;

const SYNTHETIC_NATIVE_MODEL: &str = "vk-routing-synthetic";

fn synthetic_profiles(gateway: &RunningGateway) -> Vec<vibe_integrations::CodexModelProfile> {
    let mut profiles: Vec<_> = gateway
        .shared
        .endpoints
        .values()
        .filter(|endpoint| endpoint.route.apis.responses)
        .map(|endpoint| {
            let route = &endpoint.route;
            vibe_integrations::CodexModelProfile {
                source: vibe_integrations::CodexCatalogSource {
                    route: route.id.0,
                    config: route.config.id,
                    revision: route.config.revision,
                    model: route.model.clone(),
                },
                client_version: CODEX_ROUTING_VERSION.to_owned(),
                instructions:
                    "Synthetic shared agent contract; use only the supplied function tools."
                        .to_owned(),
                context_window: if route.id == RouteId(1) {
                    128_000
                } else {
                    64_000
                },
                output_truncation_bytes: 10_000,
                images: route.capabilities.images,
                parallel_tools: route.id == RouteId(1),
                function_tools: true,
                reasoning_efforts: None,
            }
        })
        .collect();
    profiles.sort_by_key(|profile| profile.source.route);
    profiles
}

fn synthetic_catalog(gateway: &RunningGateway) -> vibe_integrations::CodexRoutingCatalog {
    vibe_integrations::CodexRoutingCatalog::compile(
        CODEX_ROUTING_VERSION,
        SYNTHETIC_NATIVE_MODEL,
        synthetic_profiles(gateway),
    )
    .unwrap()
}

#[tokio::test]
async fn messages_accepts_only_the_fixed_native_sdk_query_without_forwarding_it() {
    for api in [WireApi::Messages, WireApi::Responses] {
        let upstream = Fake::new(Mode::Json).await;
        let gateway = gateway(&[&upstream], api, Limits::default(), vec![]).await;
        let lease = gateway.grant_turn(&turn(api)).unwrap();
        let client = client();
        let path = if api == WireApi::Messages {
            "messages"
        } else {
            "responses"
        };
        for (query, allowed) in [
            ("beta=true", api == WireApi::Messages),
            ("beta=true&model=other", false),
            ("beta=false", false),
        ] {
            let mut request = post(&client, &gateway, &lease, api).build().unwrap();
            *request.url_mut() = format!("http://{}/v1/{path}?{query}", gateway.address())
                .parse()
                .unwrap();
            let response = client.execute(request).await.unwrap();
            assert_eq!(response.status(), if allowed { 200 } else { 400 });
            drain(response).await;
        }
        assert_eq!(upstream.count(), usize::from(api == WireApi::Messages));
        drop(lease);
        gateway.shutdown().await;
        upstream.close().await;
    }
}

fn identity() -> CodexRoutingIdentity {
    CodexRoutingIdentity {
        thread: uuid::Uuid::new_v4(),
        turn: uuid::Uuid::new_v4(),
    }
}

fn metadata(id: CodexRoutingIdentity) -> serde_json::Value {
    serde_json::json!({"session_id":id.thread,"thread_id":id.thread,"turn_id":id.turn,
        "root_turn_id":id.turn,"agent_name":"/root","request_kind":"turn"})
}

fn request(
    client: &reqwest::Client,
    gateway: &RunningGateway,
    lease: &CodexClientLease,
    id: CodexRoutingIdentity,
) -> reqwest::RequestBuilder {
    client
        .post(format!("http://{}/v1/responses", gateway.address()))
        .bearer_auth(lease.token())
        .header("content-type", "application/json")
        .header("x-codex-turn-metadata", metadata(id).to_string())
        .body(r#"{"model":"native-visible-model","input":"synthetic"}"#)
}

#[tokio::test]
async fn authenticated_catalog_boundary_rejects_unsupported_wire_settings_before_upstream() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway
        .grant_codex_client_with_catalog(CODEX_ROUTING_VERSION, Some(synthetic_catalog(&gateway)))
        .unwrap();
    let client = client();
    for patch in [
        serde_json::json!({"model":"other-model"}),
        serde_json::json!({"reasoning":{"effort":"high"}}),
        serde_json::json!({"reasoning":{"summary":"auto"}}),
        serde_json::json!({"service_tier":"fast"}),
        serde_json::json!({"text":{"format":{"type":"json_schema"}}}),
    ] {
        let id = identity();
        let native = lease.begin_turn(id, &turn(WireApi::Responses)).unwrap();
        let mut body = serde_json::json!({"model":SYNTHETIC_NATIVE_MODEL,"input":[]});
        body.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let response = request(&client, &gateway, &lease, id)
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        assert!(
            response
                .text()
                .await
                .unwrap()
                .contains("native_capability_mismatch")
        );
        assert_eq!(upstream.count(), 0);
        assert_eq!(
            native.receipt().unwrap().phase,
            TransportPhase::Finished(TurnOutcome::Failed)
        );
        native.finish(id, TurnOutcome::Failed).unwrap();
    }
    let id = identity();
    let native = lease.begin_turn(id, &turn(WireApi::Responses)).unwrap();
    let response = request(&client, &gateway, &lease, id)
        .body(
            serde_json::json!({"model":SYNTHETIC_NATIVE_MODEL,"input":[],
            "reasoning":{"effort":"none"},"parallel_tool_calls":true,
            "include":["reasoning.encrypted_content"]})
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    {
        let seen = upstream.state.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].body.get("reasoning").is_none());
        // This one-source catalog supports parallel calls; the original true is preserved.
        assert_eq!(seen[0].body["parallel_tool_calls"], true);
        assert_eq!(seen[0].body["include"], serde_json::json!([]));
    }
    native.finish(id, TurnOutcome::Completed).unwrap();
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn http_cannot_start_native_turn_and_metadata_never_authorizes_itself() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    assert!(gateway.grant_codex_client("0.165.1").is_err());
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let id = identity();
    let client = client();
    assert_eq!(
        request(&client, &gateway, &lease, id)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let native = lease.begin_turn(id, &turn(WireApi::Responses)).unwrap();
    assert!(!format!("{lease:?} {native:?}").contains(lease.token()));
    for (field, value) in [
        ("thread_id", serde_json::json!(uuid::Uuid::new_v4())),
        ("turn_id", serde_json::json!(uuid::Uuid::new_v4())),
        ("session_id", serde_json::json!(uuid::Uuid::new_v4())),
        ("root_turn_id", serde_json::json!(uuid::Uuid::new_v4())),
        ("agent_name", serde_json::json!("/root/child")),
        ("request_kind", serde_json::json!("compact")),
    ] {
        let mut changed = metadata(id);
        changed[field] = value;
        let response = request(&client, &gateway, &lease, id)
            .headers({
                let mut headers = HeaderMap::new();
                headers.insert(
                    "x-codex-turn-metadata",
                    changed.to_string().parse().unwrap(),
                );
                headers
            })
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
    }
    assert_eq!(
        request(&client, &gateway, &lease, id)
            .header("x-codex-turn-metadata", metadata(id).to_string())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(upstream.count(), 0);
    assert_eq!(native.receipt().unwrap().phase, TransportPhase::Ready);
    assert_eq!(
        request(&client, &gateway, &lease, id)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    native.revoke();
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn native_completion_separates_turns_and_stale_handles_cannot_cancel_the_new_one() {
    let primary = Fake::new(Mode::Error(429, "insufficient_quota")).await;
    let backup = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let client = client();
    let old = identity();
    let native = lease.begin_turn(old, &turn(WireApi::Responses)).unwrap();
    for _ in 0..2 {
        drain(
            request(&client, &gateway, &lease, old)
                .send()
                .await
                .unwrap(),
        )
        .await;
    }
    let receipt = native.receipt().unwrap();
    assert_eq!(
        receipt
            .attempts
            .iter()
            .map(|writer| writer.route)
            .collect::<Vec<_>>(),
        [RouteId(1), RouteId(2)]
    );
    assert_eq!(
        receipt.writer.as_ref().unwrap().config,
        ConfigRef {
            id: 102,
            revision: 7
        }
    );
    assert_eq!(receipt.completed_responses, 2);
    assert_eq!(receipt.phase, TransportPhase::AwaitingContinuation);
    assert!(
        lease
            .begin_turn(identity(), &turn(WireApi::Responses))
            .is_err()
    );
    assert!(native.finish(identity(), TurnOutcome::Completed).is_err());
    assert_eq!(
        native.finish(old, TurnOutcome::Completed).unwrap().phase,
        TransportPhase::Finished(TurnOutcome::Completed)
    );
    assert!(lease.begin_turn(old, &turn(WireApi::Responses)).is_err());
    let new = CodexRoutingIdentity {
        turn: uuid::Uuid::new_v4(),
        ..old
    };
    let next = lease.begin_turn(new, &turn(WireApi::Responses)).unwrap();
    assert_eq!(
        request(&client, &gateway, &lease, old)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert!(native.finish(old, TurnOutcome::Failed).is_err());
    drop(native);
    drain(
        request(&client, &gateway, &lease, new)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let receipt = next.finish(new, TurnOutcome::Completed).unwrap();
    assert_eq!(receipt.attempts.len(), 1);
    assert_eq!(receipt.writer.unwrap().route, RouteId(2));
    assert_eq!(primary.count(), 1);
    assert_eq!(backup.count(), 3);
    assert!(
        backup
            .state
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|seen| !seen.headers.contains_key("x-codex-turn-metadata"))
    );
    drop(next);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
async fn streaming_native_turn_cannot_finish_successfully_or_switch_and_revoke_reclaims_it() {
    let upstream = Fake::new(Mode::Stream {
        release: Arc::new(Notify::new()),
        broken: false,
    })
    .await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let id = identity();
    let client = client();
    let native = lease.begin_turn(id, &turn(WireApi::Responses)).unwrap();
    let mut response = request(&client, &gateway, &lease, id).send().await.unwrap();
    assert!(response.chunk().await.unwrap().is_some());
    assert_eq!(native.receipt().unwrap().phase, TransportPhase::Streaming);
    assert!(native.finish(id, TurnOutcome::Completed).is_err());
    assert!(
        lease
            .begin_turn(identity(), &turn(WireApi::Responses))
            .is_err()
    );
    native.finish(id, TurnOutcome::Cancelled).unwrap();
    assert!(response.chunk().await.is_err());
    eventually(|| {
        gateway.stats().requests == 0 && upstream.state.bodies.load(Ordering::SeqCst) == 0
    })
    .await;
    assert_eq!(native.receipt().unwrap().completed_responses, 0);
    upstream.mode(Mode::Json);
    let new = identity();
    let next = lease.begin_turn(new, &turn(WireApi::Responses)).unwrap();
    drop(native);
    drain(
        request(&client, &gateway, &lease, new)
            .send()
            .await
            .unwrap(),
    )
    .await;
    next.finish(new, TurnOutcome::Completed).unwrap();
    drop(next);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn native_clients_share_grant_capacity_and_drop_revokes_active_http() {
    let upstream = Fake::new(Mode::Stream {
        release: Arc::new(Notify::new()),
        broken: false,
    })
    .await;
    let limits = Limits {
        grants: 1,
        ..Limits::default()
    };
    let gateway = gateway(&[&upstream], WireApi::Responses, limits, vec![]).await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    assert!(matches!(
        gateway.grant_turn(&turn(WireApi::Responses)),
        Err(GatewayError::Capacity)
    ));
    assert!(matches!(
        gateway.grant_codex_client(CODEX_ROUTING_VERSION),
        Err(GatewayError::Capacity)
    ));
    let id = identity();
    let native = lease.begin_turn(id, &turn(WireApi::Responses)).unwrap();
    let client = client();
    let mut response = request(&client, &gateway, &lease, id).send().await.unwrap();
    assert!(response.chunk().await.unwrap().is_some());
    drop(lease);
    assert!(response.chunk().await.is_err());
    eventually(|| gateway.stats().grants == 0 && gateway.stats().requests == 0).await;
    assert_eq!(
        native.receipt().unwrap().phase,
        TransportPhase::Finished(TurnOutcome::Cancelled)
    );
    drop(native);
    let direct = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    drop(direct);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn failed_attempts_and_native_failures_never_produce_success_receipts() {
    let upstream = Fake::new(Mode::Error(401, "private-key-detail")).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let id = identity();
    let client = client();
    let native = lease.begin_turn(id, &turn(WireApi::Responses)).unwrap();
    let response = request(&client, &gateway, &lease, id).send().await.unwrap();
    assert_eq!(response.status(), 401);
    drain(response).await;
    let receipt = native.receipt().unwrap();
    assert_eq!(receipt.attempts.len(), 1);
    assert!(receipt.writer.is_none());
    assert_eq!(receipt.completed_responses, 0);
    assert_eq!(receipt.phase, TransportPhase::Finished(TurnOutcome::Failed));
    assert!(!format!("{receipt:?}").contains("private-key-detail"));
    assert!(native.finish(id, TurnOutcome::Completed).is_err());
    native.finish(id, TurnOutcome::Failed).unwrap();
    drop(native);
    upstream.mode(Mode::Json);
    let id = identity();
    let native = lease.begin_turn(id, &turn(WireApi::Responses)).unwrap();
    drain(request(&client, &gateway, &lease, id).send().await.unwrap()).await;
    assert_eq!(
        native.finish(id, TurnOutcome::Failed).unwrap().phase,
        TransportPhase::Finished(TurnOutcome::Failed)
    );
    drop(native);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn per_process_messages_lease_requires_explicit_native_completion() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Messages, Limits::default(), vec![]).await;
    let lease = gateway.grant_turn(&turn(WireApi::Messages)).unwrap();
    assert!(lease.finish(TurnOutcome::Completed).is_err());
    drain(
        post(&client(), &gateway, &lease, WireApi::Messages)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        lease.receipt().unwrap().phase,
        TransportPhase::AwaitingContinuation
    );
    let receipt = lease.finish(TurnOutcome::Completed).unwrap();
    assert_eq!(receipt.writer.unwrap().api, WireApi::Messages);
    assert!(lease.finish(TurnOutcome::Failed).is_err());
    assert_eq!(
        post(&client(), &gateway, &lease, WireApi::Messages)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        lease.receipt().unwrap().phase,
        TransportPhase::Finished(TurnOutcome::Completed)
    );
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

mod replay;

mod claude;
