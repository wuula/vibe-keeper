use super::*;

#[tokio::test]
async fn early_http_waits_for_exact_native_confirmation_and_keeps_tool_continuations() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let id = identity();
    let intent = lease
        .arm_turn(id.thread, &turn(WireApi::Responses))
        .unwrap();
    assert!(
        lease
            .arm_turn(id.thread, &turn(WireApi::Responses))
            .is_err()
    );
    assert!(lease.begin_turn(id, &turn(WireApi::Responses)).is_err());
    let client = client();
    let first = request(&client, &gateway, &lease, id);
    let waiting = tokio::spawn(async move { first.send().await.unwrap() });
    eventually(|| gateway.stats().requests == 1).await;
    assert_eq!(upstream.count(), 0);
    assert!(!waiting.is_finished());
    let duplicate = request(&client, &gateway, &lease, id).send().await.unwrap();
    assert_eq!(duplicate.status(), 401);
    assert!(drain(duplicate).await.contains("native_start_busy"));
    let wrong_thread = request(&client, &gateway, &lease, identity())
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_thread.status(), 401);
    drain(wrong_thread).await;
    let native = intent.confirm(id).unwrap();
    let response = waiting.await.unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    drain(request(&client, &gateway, &lease, id).send().await.unwrap()).await;
    assert_eq!(
        native
            .finish(id, TurnOutcome::Completed)
            .unwrap()
            .completed_responses,
        2
    );
    assert_eq!(upstream.count(), 2);
    drop(native);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn confirmation_before_http_is_allowed_but_a_waiting_wrong_turn_is_not() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let client = client();
    let id = identity();
    let intent = lease
        .arm_turn(id.thread, &turn(WireApi::Responses))
        .unwrap();
    let wrong = CodexRoutingIdentity {
        turn: uuid::Uuid::new_v4(),
        ..id
    };
    let early = request(&client, &gateway, &lease, wrong);
    let waiting = tokio::spawn(async move { early.send().await.unwrap() });
    eventually(|| gateway.stats().requests == 1).await;
    let native = intent.confirm(id).unwrap();
    let response = waiting.await.unwrap();
    assert_eq!(response.status(), 401);
    drain(response).await;
    assert_eq!(upstream.count(), 0);
    let response = request(&client, &gateway, &lease, id).send().await.unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    native.finish(id, TurnOutcome::Completed).unwrap();
    drop(native);
    // An immediate replay of the last turn cannot use the next trusted intent.
    let intent = lease
        .arm_turn(id.thread, &turn(WireApi::Responses))
        .unwrap();
    assert_eq!(
        request(&client, &gateway, &lease, id)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert!(intent.confirm(id).is_err());
    let next = CodexRoutingIdentity {
        turn: uuid::Uuid::new_v4(),
        ..id
    };
    let native = lease
        .arm_turn(next.thread, &turn(WireApi::Responses))
        .unwrap()
        .confirm(next)
        .unwrap();
    let response = request(&client, &gateway, &lease, next)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    native.finish(next, TurnOutcome::Completed).unwrap();
    drop(native);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn pending_http_uses_existing_global_capacity_and_no_upstream_until_confirmation() {
    let upstream = Fake::new(Mode::Json).await;
    let limits = Limits {
        requests: 1,
        ..Limits::default()
    };
    let gateway = gateway(&[&upstream], WireApi::Responses, limits, vec![]).await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let other = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let id = identity();
    let intent = lease
        .arm_turn(id.thread, &turn(WireApi::Responses))
        .unwrap();
    let client = client();
    let early = request(&client, &gateway, &lease, id);
    let waiting = tokio::spawn(async move { early.send().await.unwrap() });
    eventually(|| gateway.stats().requests == 1).await;
    let response = post(&client, &gateway, &other, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    drain(response).await;
    assert_eq!(upstream.count(), 0);
    drop(intent);
    assert_eq!(waiting.await.unwrap().status(), 401);
    eventually(|| gateway.stats().requests == 0).await;
    let response = post(&client, &gateway, &other, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    drop(other);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn timeout_and_ttl_reject_late_confirmation_and_stale_handles_preserve_new_intent() {
    for ttl_first in [false, true] {
        let upstream = Fake::new(Mode::Json).await;
        let short = Duration::from_millis(200);
        let limits = if ttl_first {
            Limits {
                grant_ttl: short,
                ..Limits::default()
            }
        } else {
            Limits {
                native_start_timeout: short,
                ..Limits::default()
            }
        };
        let gateway = gateway(&[&upstream], WireApi::Responses, limits, vec![]).await;
        let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
        let id = identity();
        let old = lease
            .arm_turn(id.thread, &turn(WireApi::Responses))
            .unwrap();
        let client = client();
        let response = request(&client, &gateway, &lease, id).send().await.unwrap();
        assert_eq!(response.status(), 401);
        assert!(drain(response).await.contains("native_start_expired"));
        assert_eq!(upstream.count(), 0);
        eventually(|| gateway.stats().requests == 0).await;
        let next = identity();
        let fresh = lease
            .arm_turn(next.thread, &turn(WireApi::Responses))
            .unwrap();
        assert!(old.confirm(id).is_err()); // Drop must not clear the fresh generation.
        let native = fresh.confirm(next).unwrap();
        let response = request(&client, &gateway, &lease, next)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        drain(response).await;
        native.finish(next, TurnOutcome::Completed).unwrap();
        drop(native);
        drop(lease);
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[tokio::test]
async fn cancelled_wait_future_and_wrong_native_event_revoke_only_their_own_intent() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let id = identity();
    let intent = lease
        .arm_turn(id.thread, &turn(WireApi::Responses))
        .unwrap();
    let access = gateway
        .shared
        .grants
        .lock()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-codex-turn-metadata",
        metadata(id).to_string().parse().unwrap(),
    );
    let mut resolving = Box::pin(access.resolve(&headers, WireApi::Responses));
    assert!(
        tokio::time::timeout(Duration::from_millis(20), resolving.as_mut())
            .await
            .is_err()
    );
    // Explicitly drop the future itself (the timeout only borrowed it).
    drop(resolving);
    assert!(intent.confirm(id).is_err());
    let bad = lease
        .arm_turn(id.thread, &turn(WireApi::Responses))
        .unwrap();
    assert!(bad.confirm(identity()).is_err());
    assert_eq!(upstream.count(), 0);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn revoke_drop_and_gateway_shutdown_wake_pending_http_without_upstream() {
    for mode in 0..3 {
        let upstream = Fake::new(Mode::Json).await;
        let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
        let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
        let id = identity();
        let intent = lease
            .arm_turn(id.thread, &turn(WireApi::Responses))
            .unwrap();
        let early = request(&client(), &gateway, &lease, id);
        let waiting = tokio::spawn(async move { early.send().await });
        eventually(|| gateway.stats().requests == 1).await;
        if mode == 0 {
            lease.revoke();
        } else if mode == 1 {
            drop(lease);
        } else {
            gateway.shared.stop();
        }
        let result = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap();
        if let Ok(response) = result {
            assert_eq!(response.status(), 401);
            drain(response).await;
        }
        eventually(|| gateway.stats().requests == 0).await;
        assert!(intent.confirm(id).is_err());
        assert_eq!(upstream.count(), 0);
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[test]
fn native_start_timeout_is_bounded_and_nonzero() {
    for timeout in [Duration::ZERO, Duration::from_secs(11)] {
        assert!(matches!(
            Limits {
                native_start_timeout: timeout,
                ..Limits::default()
            }
            .validate(),
            Err(GatewayError::InvalidLimits)
        ));
    }
    assert!(
        Limits {
            native_start_timeout: Duration::from_secs(10),
            ..Limits::default()
        }
        .validate()
        .is_ok()
    );
}

#[tokio::test]
async fn actual_http_disconnect_cancels_unconfirmed_intent_without_waiting_for_its_deadline() {
    use tokio::io::AsyncWriteExt;
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    let id = identity();
    let intent = lease
        .arm_turn(id.thread, &turn(WireApi::Responses))
        .unwrap();
    let mut socket = tokio::net::TcpStream::connect(gateway.address())
        .await
        .unwrap();
    socket.write_all(format!(
        "POST /v1/responses HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nx-codex-turn-metadata: {}\r\nContent-Length: 2\r\n\r\n{{}}",
        gateway.address(), lease.token(), metadata(id)
    ).as_bytes()).await.unwrap();
    eventually(|| gateway.stats().requests == 1).await;
    drop(socket);
    eventually(|| gateway.stats().requests == 0).await;
    assert!(intent.confirm(id).is_err());
    assert_eq!(upstream.count(), 0);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn unused_expired_intent_is_reclaimed_on_next_start_without_a_sweeper() {
    let upstream = Fake::new(Mode::Json).await;
    let limits = Limits {
        native_start_timeout: Duration::from_millis(40),
        ..Limits::default()
    };
    let gateway = gateway(&[&upstream], WireApi::Responses, limits, vec![]).await;
    let lease = gateway.grant_codex_client(CODEX_ROUTING_VERSION).unwrap();
    assert!(
        lease
            .arm_turn(uuid::Uuid::nil(), &turn(WireApi::Responses))
            .is_err()
    );
    assert!(
        lease
            .arm_turn(identity().thread, &turn(WireApi::Messages))
            .is_err()
    );
    let id = identity();
    let old = lease
        .arm_turn(id.thread, &turn(WireApi::Responses))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let fresh = lease
        .arm_turn(id.thread, &turn(WireApi::Responses))
        .unwrap();
    drop(old);
    let native = fresh.confirm(id).unwrap();
    assert_eq!(native.receipt().unwrap().phase, TransportPhase::Ready);
    assert_eq!(upstream.count(), 0);
    drop(native);
    drop(lease);
    gateway.shutdown().await;
    upstream.close().await;
}
