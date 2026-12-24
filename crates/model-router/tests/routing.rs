use std::{
    sync::{Arc, Barrier},
    time::{Duration, Instant},
};
use vibe_model_router::*;

fn catalog() -> Catalog {
    Catalog {
        routes: ["gpt-test", "deepseek-test", "review-test"]
            .into_iter()
            .enumerate()
            .map(|(index, model)| Route {
                id: RouteId(index as u128 + 1),
                config: ConfigRef {
                    id: index as u128 + 100,
                    revision: 7,
                },
                model: model.into(),
                apis: ApiSupport {
                    responses: true,
                    messages: true,
                },
                capabilities: Capabilities {
                    tools: true,
                    images: false,
                },
            })
            .collect(),
        groups: vec![Group {
            id: GroupId(1),
            members: vec![RouteId(1), RouteId(2)],
            fallback: FallbackPolicy::default(),
        }],
        ..Catalog::default()
    }
}

fn request() -> TurnRequest {
    TurnRequest {
        target: Target::Group(GroupId(1)),
        function: None,
        api: WireApi::Responses,
        required: Capabilities {
            tools: true,
            images: false,
        },
        history: History::Portable,
    }
}

fn http(status: u16, code: KnownErrorCode) -> Failure {
    Failure::Http {
        status,
        code,
        retry_after: None,
    }
}

#[test]
fn quota_switches_gpt_to_deepseek_with_exact_saved_revision() {
    let router = Router::new(catalog()).unwrap();
    let now = Instant::now();
    let mut turn = router.begin(&request()).unwrap();
    let primary = turn.next_attempt(now).unwrap();
    assert_eq!(primary.model, "gpt-test");
    assert_eq!(
        primary.config,
        ConfigRef {
            id: 100,
            revision: 7
        }
    );
    assert_eq!(
        turn.failed(http(429, KnownErrorCode::InsufficientQuota), now)
            .unwrap(),
        FailureOutcome::TryNext
    );
    let backup = turn.next_attempt(now).unwrap();
    assert_eq!(backup.model, "deepseek-test");
    assert_eq!(
        backup.config,
        ConfigRef {
            id: 101,
            revision: 7
        }
    );
    turn.complete();
    assert_eq!(router.active_turns(), 0);
}

#[test]
fn cooldown_is_shared_and_expiry_restores_primary_without_polling() {
    let router = Router::new(catalog()).unwrap();
    let clone = router.clone();
    let now = Instant::now();
    let mut first = router.begin(&request()).unwrap();
    first.next_attempt(now).unwrap();
    first.failed(http(429, KnownErrorCode::None), now).unwrap();
    let mut second = clone.begin(&request()).unwrap();
    assert_eq!(
        second
            .next_attempt(now + Duration::from_secs(29))
            .unwrap()
            .id,
        RouteId(2)
    );
    assert_eq!(first.next_attempt(now).unwrap().id, RouteId(2));
    let mut third = router.begin(&request()).unwrap();
    assert_eq!(
        third
            .next_attempt(now + Duration::from_secs(30))
            .unwrap()
            .id,
        RouteId(1)
    );
}

#[test]
fn http_retry_after_never_shrinks_an_existing_cooldown() {
    let router = Router::new(catalog()).unwrap();
    let now = Instant::now();
    let mut turns: Vec<_> = (0..2).map(|_| router.begin(&request()).unwrap()).collect();
    for turn in &mut turns {
        turn.next_attempt(now).unwrap();
    }
    turns[0]
        .failed(
            Failure::Http {
                status: 429,
                code: KnownErrorCode::RateLimited,
                retry_after: Some(Duration::from_secs(120)),
            },
            now,
        )
        .unwrap();
    turns[1]
        .failed(
            http(429, KnownErrorCode::None),
            now + Duration::from_secs(1),
        )
        .unwrap();
    let mut before = router.begin(&request()).unwrap();
    assert_eq!(
        before
            .next_attempt(now + Duration::from_secs(119))
            .unwrap()
            .id,
        RouteId(2)
    );
    let mut after = router.begin(&request()).unwrap();
    assert_eq!(
        after
            .next_attempt(now + Duration::from_secs(120))
            .unwrap()
            .id,
        RouteId(1)
    );
}

#[test]
fn excessive_retry_after_disables_route_in_snapshot_instead_of_retrying_early() {
    let router = Router::new(catalog()).unwrap();
    let now = Instant::now();
    let mut turn = router.begin(&request()).unwrap();
    turn.next_attempt(now).unwrap();
    turn.failed(
        Failure::Http {
            status: 429,
            code: KnownErrorCode::None,
            retry_after: Some(Duration::from_secs(3601)),
        },
        now,
    )
    .unwrap();
    let mut later = router.begin(&request()).unwrap();
    assert_eq!(
        later
            .next_attempt(now + Duration::from_secs(86_400))
            .unwrap()
            .id,
        RouteId(2)
    );
}

#[test]
fn auth_invalid_requests_and_unknown_network_outcomes_never_fallback() {
    let failures = [
        http(401, KnownErrorCode::InsufficientQuota),
        http(403, KnownErrorCode::RateLimited),
        http(400, KnownErrorCode::None),
        http(402, KnownErrorCode::None),
        http(500, KnownErrorCode::Overloaded),
        http(200, KnownErrorCode::InsufficientQuota),
        Failure::TransportOutcomeUnknown,
        Failure::Cancelled,
        Failure::ConnectBeforeSend,
    ];
    for failure in failures {
        let router = Router::new(catalog()).unwrap();
        let mut turn = router.begin(&request()).unwrap();
        turn.next_attempt(Instant::now()).unwrap();
        assert_eq!(
            turn.failed(failure, Instant::now()).unwrap(),
            FailureOutcome::Stopped(StopReason::Policy)
        );
        assert_eq!(
            turn.next_attempt(Instant::now()).unwrap_err(),
            RouterError::InvalidState
        );
        assert_eq!(router.active_turns(), 0);
    }
}

#[test]
fn structured_balance_and_rate_limit_are_distinct_and_policy_controlled() {
    for (failure, class) in [
        (
            http(402, KnownErrorCode::InsufficientBalance),
            FailureClass::Balance,
        ),
        (
            http(429, KnownErrorCode::InsufficientBalance),
            FailureClass::Balance,
        ),
        (
            http(429, KnownErrorCode::InsufficientQuota),
            FailureClass::Quota,
        ),
        (http(429, KnownErrorCode::None), FailureClass::RateLimit),
    ] {
        assert_eq!(failure.classify(), class);
        let mut data = catalog();
        let policy = &mut data.groups[0].fallback;
        match class {
            FailureClass::Balance => policy.balance = false,
            FailureClass::Quota => policy.quota = false,
            FailureClass::RateLimit => policy.rate_limit = false,
            _ => unreachable!(),
        }
        let router = Router::new(data).unwrap();
        let mut turn = router.begin(&request()).unwrap();
        turn.next_attempt(Instant::now()).unwrap();
        assert_eq!(
            turn.failed(failure, Instant::now()).unwrap(),
            FailureOutcome::Stopped(StopReason::Policy)
        );
    }
}

#[test]
fn overload_and_proven_no_send_require_explicit_opt_in() {
    for failure in [http(503, KnownErrorCode::None), Failure::ConnectBeforeSend] {
        for enabled in [false, true] {
            let mut data = catalog();
            data.groups[0].fallback.overload = enabled;
            data.groups[0].fallback.connect_before_send = enabled;
            let router = Router::new(data).unwrap();
            let mut turn = router.begin(&request()).unwrap();
            turn.next_attempt(Instant::now()).unwrap();
            let result = turn.failed(failure, Instant::now()).unwrap();
            assert_eq!(
                result,
                if enabled {
                    FailureOutcome::TryNext
                } else {
                    FailureOutcome::Stopped(StopReason::Policy)
                }
            );
        }
    }
}

#[test]
fn downstream_commit_is_irreversible_and_no_partial_response_is_replayed() {
    let router = Router::new(catalog()).unwrap();
    let now = Instant::now();
    let mut turn = router.begin(&request()).unwrap();
    assert_eq!(turn.commit(), Err(RouterError::InvalidState));
    turn.next_attempt(now).unwrap();
    turn.commit().unwrap();
    turn.commit().unwrap();
    assert_eq!(
        turn.failed(http(429, KnownErrorCode::None), now).unwrap(),
        FailureOutcome::Stopped(StopReason::Committed)
    );
    assert!(turn.current().is_none());
    assert_eq!(
        turn.next_attempt(now).unwrap_err(),
        RouterError::InvalidState
    );
    // A future user turn can select the backup. The failed one cannot be replayed.
    assert_eq!(
        router
            .begin(&request())
            .unwrap()
            .next_attempt(now)
            .unwrap()
            .id,
        RouteId(2)
    );
}

#[test]
fn tool_continuations_remain_on_original_route_despite_other_turn_cooldown() {
    let router = Router::new(catalog()).unwrap();
    let now = Instant::now();
    let mut original = router.begin(&request()).unwrap();
    original.next_attempt(now).unwrap();
    original.commit().unwrap(); // First tool call/response committed to native client.
    let mut concurrent = router.begin(&request()).unwrap();
    concurrent.next_attempt(now).unwrap();
    concurrent
        .failed(http(429, KnownErrorCode::None), now)
        .unwrap();
    assert_eq!(original.current().unwrap().id, RouteId(1));
    assert_eq!(
        original.next_attempt(now).unwrap_err(),
        RouterError::InvalidState
    );
    assert_eq!(
        original
            .failed(Failure::TransportOutcomeUnknown, now)
            .unwrap(),
        FailureOutcome::Stopped(StopReason::Committed)
    );
}

#[test]
fn every_candidate_is_tried_at_most_once_and_exhaustion_does_not_loop() {
    let router = Router::new(catalog()).unwrap();
    let now = Instant::now();
    let mut turn = router.begin(&request()).unwrap();
    assert_eq!(turn.next_attempt(now).unwrap().id, RouteId(1));
    turn.failed(http(429, KnownErrorCode::None), now).unwrap();
    assert_eq!(
        turn.next_attempt(now + Duration::from_secs(60)).unwrap().id,
        RouteId(2)
    );
    assert_eq!(
        turn.failed(http(429, KnownErrorCode::None), now).unwrap(),
        FailureOutcome::Stopped(StopReason::Exhausted)
    );
    assert_eq!(
        turn.next_attempt(now).unwrap_err(),
        RouterError::InvalidState
    );
    assert_eq!(router.active_turns(), 0);
}

#[test]
fn all_cooled_candidates_fail_immediately_and_release_admission() {
    let router = Router::new(catalog()).unwrap();
    let now = Instant::now();
    let mut turn = router.begin(&request()).unwrap();
    for _ in 0..2 {
        turn.next_attempt(now).unwrap();
        turn.failed(http(429, KnownErrorCode::None), now).unwrap();
    }
    let mut unavailable = router.begin(&request()).unwrap();
    assert_eq!(
        unavailable.next_attempt(now).unwrap_err(),
        RouterError::AllUnavailable
    );
    assert_eq!(router.active_turns(), 0);
}

#[test]
fn explicit_single_model_function_binding_is_strict() {
    let mut data = catalog();
    data.bindings.push(FunctionBinding {
        function: Function::Review,
        target: Target::Route(RouteId(3)),
    });
    let router = Router::new(data).unwrap();
    let mut turn = router
        .begin(&TurnRequest {
            function: Some(Function::Review),
            ..request()
        })
        .unwrap();
    let now = Instant::now();
    assert_eq!(turn.next_attempt(now).unwrap().model, "review-test");
    assert_eq!(
        turn.failed(http(429, KnownErrorCode::None), now).unwrap(),
        FailureOutcome::Stopped(StopReason::Exhausted)
    );
}

#[test]
fn explicit_function_group_can_fallback_with_its_own_policy() {
    let mut data = catalog();
    data.groups.push(Group {
        id: GroupId(2),
        members: vec![RouteId(3), RouteId(2)],
        fallback: FallbackPolicy::default(),
    });
    data.bindings.push(FunctionBinding {
        function: Function::Summary,
        target: Target::Group(GroupId(2)),
    });
    let router = Router::new(data).unwrap();
    let mut turn = router
        .begin(&TurnRequest {
            function: Some(Function::Summary),
            ..request()
        })
        .unwrap();
    let now = Instant::now();
    assert_eq!(turn.next_attempt(now).unwrap().id, RouteId(3));
    assert_eq!(
        turn.failed(http(429, KnownErrorCode::None), now).unwrap(),
        FailureOutcome::TryNext
    );
    assert_eq!(turn.next_attempt(now).unwrap().id, RouteId(2));
}

#[test]
fn protocols_and_required_tools_images_filter_before_dispatch() {
    let mut data = catalog();
    data.routes[0].apis.messages = false;
    data.routes[0].capabilities.tools = false;
    data.routes[1].capabilities.images = true;
    let router = Router::new(data).unwrap();
    for api in [WireApi::Responses, WireApi::Messages] {
        let mut turn = router.begin(&TurnRequest { api, ..request() }).unwrap();
        assert_eq!(turn.next_attempt(Instant::now()).unwrap().id, RouteId(2));
    }
    let mut turn = router
        .begin(&TurnRequest {
            required: Capabilities {
                tools: false,
                images: true,
            },
            ..request()
        })
        .unwrap();
    assert_eq!(turn.next_attempt(Instant::now()).unwrap().id, RouteId(2));
    let result = router.begin(&TurnRequest {
        target: Target::Route(RouteId(1)),
        required: Capabilities {
            tools: false,
            images: true,
        },
        ..request()
    });
    assert!(matches!(result, Err(RouterError::NoCompatibleRoute)));
}

#[test]
fn opaque_history_pins_source_and_unknown_history_never_routes() {
    let router = Router::new(catalog()).unwrap();
    let now = Instant::now();
    let mut turn = router
        .begin(&TurnRequest {
            history: History::Pinned(catalog().routes[1].affinity(WireApi::Responses)),
            ..request()
        })
        .unwrap();
    assert_eq!(turn.next_attempt(now).unwrap().id, RouteId(2));
    assert_eq!(
        turn.failed(http(429, KnownErrorCode::None), now).unwrap(),
        FailureOutcome::Stopped(StopReason::Exhausted)
    );
    assert!(matches!(
        router.begin(&TurnRequest {
            history: History::Unknown,
            ..request()
        }),
        Err(RouterError::HistoryUnavailable)
    ));
    assert!(matches!(
        router.begin(&TurnRequest {
            history: History::Pinned(catalog().routes[2].affinity(WireApi::Responses)),
            ..request()
        }),
        Err(RouterError::NoCompatibleRoute)
    ));
}

#[test]
fn function_binding_cannot_bypass_history_affinity_or_invalid_explicit_target() {
    let mut data = catalog();
    data.bindings.push(FunctionBinding {
        function: Function::Review,
        target: Target::Route(RouteId(3)),
    });
    let router = Router::new(data).unwrap();
    assert!(matches!(
        router.begin(&TurnRequest {
            function: Some(Function::Review),
            history: History::Pinned(catalog().routes[0].affinity(WireApi::Responses)),
            ..request()
        }),
        Err(RouterError::NoCompatibleRoute)
    ));
    assert!(matches!(
        router.begin(&TurnRequest {
            function: Some(Function::Review),
            target: Target::Group(GroupId(999)),
            ..request()
        }),
        Err(RouterError::UnknownTarget)
    ));
}

#[test]
fn cancellation_drop_and_terminal_errors_release_capacity_exactly_once() {
    let mut data = catalog();
    data.max_concurrent_turns = 1;
    let router = Router::new(data).unwrap();
    let turn = router.begin(&request()).unwrap();
    assert!(matches!(router.begin(&request()), Err(RouterError::Busy)));
    drop(turn);
    let mut turn = router.begin(&request()).unwrap();
    turn.next_attempt(Instant::now()).unwrap();
    turn.failed(Failure::Cancelled, Instant::now()).unwrap();
    assert_eq!(router.active_turns(), 0);
    assert_eq!(
        turn.failed(Failure::Cancelled, Instant::now()),
        Err(RouterError::InvalidState)
    );
    drop(turn);
    assert_eq!(router.active_turns(), 0);
    router.begin(&request()).unwrap().complete();
    assert_eq!(router.active_turns(), 0);
}

#[test]
fn concurrent_admission_is_bounded_and_reusable_without_background_workers() {
    let router = Router::new(catalog()).unwrap();
    let barrier = Arc::new(Barrier::new(33));
    let threads: Vec<_> = (0..32)
        .map(|_| {
            let router = router.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let result = router.begin(&request());
                let admitted = result.is_ok();
                barrier.wait();
                barrier.wait();
                drop(result);
                admitted
            })
        })
        .collect();
    barrier.wait();
    assert_eq!(router.active_turns(), 16);
    barrier.wait();
    assert_eq!(
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .filter(|admitted| *admitted)
            .count(),
        16
    );
    assert_eq!(router.active_turns(), 0);
    router.begin(&request()).unwrap().complete();
}

#[test]
fn immutable_catalog_snapshots_keep_exact_model_and_revision() {
    let mut source = catalog();
    let router = Router::new(source.clone()).unwrap();
    source.routes[0].model = "edited-model".into();
    source.routes[0].config.revision += 1;
    let replacement = Router::new(source).unwrap();
    let now = Instant::now();
    let mut original = router.begin(&request()).unwrap();
    let mut updated = replacement.begin(&request()).unwrap();
    assert_eq!(original.next_attempt(now).unwrap().config.revision, 7);
    assert_eq!(original.current().unwrap().model, "gpt-test");
    assert_eq!(updated.next_attempt(now).unwrap().config.revision, 8);
    assert_eq!(updated.current().unwrap().model, "edited-model");
}

#[test]
fn malformed_catalogs_never_create_partially_valid_snapshots() {
    let mut cases = Vec::new();
    let mut data = catalog();
    data.routes[0].id = RouteId(0);
    cases.push(data);
    let mut data = catalog();
    data.routes[0].config.id = 0;
    cases.push(data);
    let mut data = catalog();
    data.routes[0].model = "bad\nmodel".into();
    cases.push(data);
    let mut data = catalog();
    data.routes[0].model = "x".repeat(257);
    cases.push(data);
    let mut data = catalog();
    data.routes[0].apis = ApiSupport::default();
    cases.push(data);
    let mut data = catalog();
    data.routes[1].id = data.routes[0].id;
    cases.push(data);
    let mut data = catalog();
    data.groups[0].members.push(RouteId(1));
    cases.push(data);
    let mut data = catalog();
    data.groups[0].members[0] = RouteId(999);
    cases.push(data);
    let mut data = catalog();
    data.groups[0].members.clear();
    cases.push(data);
    let mut data = catalog();
    data.groups.push(data.groups[0].clone());
    cases.push(data);
    let mut data = catalog();
    data.groups[0].fallback.cooldown = Duration::ZERO;
    cases.push(data);
    let mut data = catalog();
    data.groups[0].fallback.cooldown = Duration::from_secs(3601);
    cases.push(data);
    for limit in [0, 65] {
        let mut data = catalog();
        data.max_concurrent_turns = limit;
        cases.push(data);
    }
    let mut data = catalog();
    data.bindings.push(FunctionBinding {
        function: Function::Coding,
        target: Target::Route(RouteId(999)),
    });
    cases.push(data);
    let mut data = catalog();
    data.bindings = vec![
        FunctionBinding {
            function: Function::Coding,
            target: Target::Route(RouteId(1))
        };
        2
    ];
    cases.push(data);
    for data in cases {
        assert!(matches!(
            Router::new(data),
            Err(RouterError::InvalidCatalog)
        ));
    }
}

#[test]
fn catalog_memory_bounds_are_validated() {
    let mut data = catalog();
    data.routes = (1..=129)
        .map(|id| Route {
            id: RouteId(id),
            ..data.routes[0].clone()
        })
        .collect();
    assert!(matches!(
        Router::new(data),
        Err(RouterError::InvalidCatalog)
    ));
    let mut data = catalog();
    data.groups = vec![data.groups[0].clone(); 33];
    assert!(matches!(
        Router::new(data),
        Err(RouterError::InvalidCatalog)
    ));
    let mut data = catalog();
    data.groups[0].members = vec![RouteId(1); 9];
    assert!(matches!(
        Router::new(data),
        Err(RouterError::InvalidCatalog)
    ));
}

#[test]
fn opaque_state_cannot_follow_route_id_across_config_model_or_protocol_changes() {
    let source = catalog();
    let affinity = source.routes[0].affinity(WireApi::Responses);
    for changed in 0..4 {
        let mut replacement = source.clone();
        let mut api = WireApi::Responses;
        match changed {
            0 => replacement.routes[0].config.revision += 1,
            1 => replacement.routes[0].config.id += 1,
            2 => replacement.routes[0].model = "another-model".into(),
            _ => api = WireApi::Messages,
        }
        let router = Router::new(replacement).unwrap();
        assert!(matches!(
            router.begin(&TurnRequest {
                api,
                history: History::Pinned(affinity.clone()),
                ..request()
            }),
            Err(RouterError::NoCompatibleRoute)
        ));
        assert_eq!(router.active_turns(), 0);
    }
}
