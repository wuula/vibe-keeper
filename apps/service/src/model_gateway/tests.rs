use super::*;
use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use futures_util::stream;
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tokio::{net::TcpListener, sync::Notify};
use vibe_integrations::{gateway_connection, preview_model_config};
use vibe_model_router::{
    ApiSupport, Capabilities, ConfigRef, FallbackPolicy, Function, FunctionBinding, Group, GroupId,
    Route, RouteId, Target,
};
use vibe_protocol::{ModelConfigPreviewRequest, SimpleModelConfig, ToolKind};

mod native;

#[derive(Clone)]
enum Mode {
    Json,
    NativeBlocked(Arc<Notify>),
    Error(u16, &'static str),
    Redirect(String),
    Stream { release: Arc<Notify>, broken: bool },
    LargeStream,
    SlowHeaders(Arc<Notify>),
    HugeError,
    Native { tool_once: bool },
}

struct Seen {
    headers: HeaderMap,
    path: String,
    body: serde_json::Value,
}
struct FakeState {
    mode: Mutex<Mode>,
    seen: Mutex<Vec<Seen>>,
    stopped: watch::Sender<bool>,
    bodies: Arc<AtomicUsize>,
    produced: Arc<AtomicUsize>,
}
struct Fake {
    address: SocketAddr,
    state: Arc<FakeState>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Fake {
    async fn new(mode: Mode) -> Self {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let (stopped, _) = watch::channel(false);
        let state = Arc::new(FakeState {
            mode: Mutex::new(mode),
            seen: Mutex::new(Vec::new()),
            stopped,
            bodies: Arc::new(AtomicUsize::new(0)),
            produced: Arc::new(AtomicUsize::new(0)),
        });
        let router = axum::Router::new()
            .fallback(any(fake_request))
            .with_state(state.clone());
        let mut stop = state.stopped.subscribe();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    cancelled(&mut stop).await;
                })
                .await;
        });
        Self {
            address,
            state,
            task: Some(task),
        }
    }
    fn count(&self) -> usize {
        self.state.seen.lock().unwrap().len()
    }
    fn mode(&self, mode: Mode) {
        *self.state.mode.lock().unwrap() = mode;
    }
    async fn close(mut self) {
        self.state.stopped.send_replace(true);
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(Duration::from_secs(2), &mut task)
                .await
                .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        self.state.stopped.send_replace(true);
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
struct BodyCount(Arc<AtomicUsize>);
impl Drop for BodyCount {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn fake_request(State(state): State<Arc<FakeState>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 4 * 1024 * 1024).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    state.seen.lock().unwrap().push(Seen {
        headers: parts.headers,
        path: parts.uri.path().to_owned(),
        body: value.clone(),
    });
    let mode = state.mode.lock().unwrap().clone();
    match mode {
        Mode::NativeBlocked(release) => {
            release.notified().await;
            native::installed::fake_native_response(&value["model"], true, false, state.seen.lock().unwrap().len())
        }
        Mode::Native { tool_once } => {
            *state.mode.lock().unwrap() = Mode::Native { tool_once: false };
            native::installed::fake_native_response(&value["model"], parts.uri.path().ends_with("messages"), tool_once, state.seen.lock().unwrap().len())
        }
        Mode::Json => {
            let body = if state.seen.lock().unwrap().last().unwrap().path.ends_with("messages") {
                serde_json::json!({"id":"msg_synthetic","type":"message","role":"assistant","model":value["model"],"content":[{"type":"text","text":"synthetic-reply"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}})
            } else {
                serde_json::json!({"id":"resp_synthetic","object":"response","model":value["model"],"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"synthetic-reply"}]}]})
            };
            Json(body).into_response()
        },
        Mode::Error(status, code) => (StatusCode::from_u16(status).unwrap(), Json(serde_json::json!({"error":{"code":code,"message":"private-upstream-detail fake-upstream-key"}}))).into_response(),
        Mode::Redirect(url) => (StatusCode::TEMPORARY_REDIRECT, [("location", url)]).into_response(),
        Mode::SlowHeaders(release) => {
            let mut stop = state.stopped.subscribe();
            tokio::select! { () = release.notified() => {}, () = cancelled(&mut stop) => {} }
            Json(serde_json::json!({"ok":true})).into_response()
        }
        Mode::HugeError => (StatusCode::TOO_MANY_REQUESTS, "x".repeat(70*1024)).into_response(),
        Mode::Stream { release, broken } => {
            state.bodies.fetch_add(1, Ordering::SeqCst);
            let guard = BodyCount(state.bodies.clone());
            let stop = state.stopped.subscribe();
            let body = Body::from_stream(stream::try_unfold((false, release, stop, guard), move |(sent, release, mut stop, guard)| async move {
                if !sent { return Ok::<_, std::io::Error>(Some((Bytes::from_static(b"data: {\"marker\":\"first\"}\n\n"), (true, release, stop, guard)))); }
                tokio::select! { () = release.notified() => {}, () = cancelled(&mut stop) => {} }
                if broken { Err(std::io::Error::other("synthetic upstream disconnect")) } else { Ok(None) }
            }));
            let mut response = Response::new(body); response.headers_mut().insert("content-type", "text/event-stream".parse().unwrap()); response
        }
        Mode::LargeStream => {
            state.bodies.fetch_add(1, Ordering::SeqCst); let guard = BodyCount(state.bodies.clone());
            let produced = state.produced.clone();
            let body = Body::from_stream(stream::unfold((0, guard), move |(count, guard)| {
                let produced = produced.clone();
                async move {
                    if count == 4096 { return None; }
                    produced.fetch_add(1, Ordering::SeqCst);
                    Some((Ok::<_, std::io::Error>(Bytes::from(vec![b'x'; 32*1024])), (count + 1, guard)))
                }
            }));
            let mut response = Response::new(body); response.headers_mut().insert("content-type", "text/event-stream".parse().unwrap()); response
        }
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
}

async fn gateway(
    fakes: &[&Fake],
    api: WireApi,
    limits: Limits,
    bindings: Vec<FunctionBinding>,
) -> RunningGateway {
    gateway_with(fakes, api, limits, bindings, |_| {}).await
}

async fn gateway_with(
    fakes: &[&Fake],
    api: WireApi,
    limits: Limits,
    bindings: Vec<FunctionBinding>,
    change: impl FnOnce(&mut Vec<ResolvedRoute>),
) -> RunningGateway {
    let mut resolved = Vec::new();
    for (index, fake) in fakes.iter().enumerate() {
        let id = index as u128 + 1;
        let (tool, base) = match api {
            WireApi::Responses => (ToolKind::Codex, format!("http://{}/v1", fake.address)),
            WireApi::Messages => (ToolKind::Claude, format!("http://{}", fake.address)),
        };
        let raw = preview_model_config(&ModelConfigPreviewRequest {
            tool,
            config: String::new(),
            simple: Some(SimpleModelConfig {
                url: base,
                api_key: format!("fake-upstream-key-{id}"),
                model: format!("model-{id}"),
            }),
        })
        .unwrap()
        .config;
        let connection = gateway_connection(tool, &raw).unwrap();
        resolved.push(ResolvedRoute {
            route: Route {
                id: RouteId(id),
                config: ConfigRef {
                    id: 100 + id,
                    revision: 7,
                },
                model: format!("model-{id}"),
                apis: ApiSupport {
                    responses: api == WireApi::Responses,
                    messages: api == WireApi::Messages,
                },
                capabilities: Capabilities {
                    tools: true,
                    images: false,
                },
            },
            connection,
        });
    }
    change(&mut resolved);
    let routes = resolved.iter().map(|route| route.route.clone()).collect();
    let catalog = Catalog {
        routes,
        groups: vec![Group {
            id: GroupId(1),
            members: (1..=fakes.len()).map(|id| RouteId(id as u128)).collect(),
            fallback: FallbackPolicy::default(),
        }],
        bindings,
        max_concurrent_turns: 16,
    };
    PreparedGateway::new(catalog, resolved, limits)
        .unwrap()
        .start()
        .await
        .unwrap()
}

fn turn(api: WireApi) -> TurnRequest {
    TurnRequest {
        target: Target::Group(GroupId(1)),
        function: None,
        api,
        required: Capabilities {
            tools: true,
            images: false,
        },
        history: History::Portable,
    }
}
fn post(
    client: &reqwest::Client,
    gateway: &RunningGateway,
    lease: &TurnLease,
    api: WireApi,
) -> reqwest::RequestBuilder {
    let path = if api == WireApi::Responses {
        "responses"
    } else {
        "messages"
    };
    client.post(format!("http://{}/v1/{path}", gateway.address())).bearer_auth(lease.token())
        .header("content-type", "application/json").body(if api == WireApi::Responses {
            r#"{"model":"client-visible","input":"synthetic"}"#
        } else {
            r#"{"model":"client-visible","messages":[{"role":"user","content":"synthetic"}],"max_tokens":32}"#
        })
}
async fn drain(response: reqwest::Response) -> String {
    response.text().await.unwrap()
}
async fn eventually(mut predicate: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !predicate() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn both_protocols_use_target_key_model_and_fixed_native_path() {
    for api in [WireApi::Responses, WireApi::Messages] {
        let upstream = Fake::new(Mode::Json).await;
        let gateway = gateway(&[&upstream], api, Limits::default(), vec![]).await;
        let lease = gateway.grant_turn(&turn(api)).unwrap();
        let client = client();
        let response = post(&client, &gateway, &lease, api)
            .header("cookie", "private-client-cookie")
            .header("x-client-secret", "private-client-header")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert!(drain(response).await.contains("model-1"));
        {
            let seen = upstream.state.seen.lock().unwrap();
            assert_eq!(
                seen[0].path,
                if api == WireApi::Responses {
                    "/v1/responses"
                } else {
                    "/v1/messages"
                }
            );
            assert_eq!(seen[0].body["model"], "model-1");
            assert_eq!(
                seen[0].headers["authorization"],
                "Bearer fake-upstream-key-1"
            );
            assert!(!seen[0].headers.contains_key("cookie"));
            assert!(!seen[0].headers.contains_key("x-client-secret"));
            if api == WireApi::Messages {
                assert_eq!(seen[0].headers["anthropic-version"], "2023-06-01");
            }
        }
        drop(lease);
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[tokio::test]
async fn quota_fallback_cooldown_and_tool_continuation_use_the_same_turn() {
    let primary = Fake::new(Mode::Error(429, "insufficient_quota")).await;
    let backup = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let client = client();
    assert!(
        drain(
            post(&client, &gateway, &lease, WireApi::Responses)
                .send()
                .await
                .unwrap()
        )
        .await
        .contains("model-2")
    );
    let result = post(&client, &gateway, &lease, WireApi::Responses)
        .body(r#"{"model":"client-visible","input":[{"type":"function_call_output","call_id":"synthetic","output":"result"}]}"#).send().await.unwrap();
    assert!(drain(result).await.contains("model-2"));
    let next = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    assert!(
        drain(
            post(&client, &gateway, &next, WireApi::Responses)
                .send()
                .await
                .unwrap()
        )
        .await
        .contains("model-2")
    );
    assert_eq!(primary.count(), 1);
    assert_eq!(backup.count(), 3);
    drop(next);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
async fn authentication_error_is_surfaced_without_secret_body_or_backup() {
    let primary = Fake::new(Mode::Error(401, "insufficient_quota")).await;
    let backup = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let response = post(&client(), &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    let text = drain(response).await;
    assert!(text.contains("upstream_authentication"));
    assert!(!text.contains("private-upstream-detail"));
    assert!(!text.contains("fake-upstream-key"));
    assert_eq!(primary.count(), 1);
    assert_eq!(backup.count(), 0);
    assert!(!format!("{lease:?}").contains(lease.token()));
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
async fn strict_function_route_never_uses_the_other_group_member() {
    let primary = Fake::new(Mode::Error(429, "insufficient_quota")).await;
    let backup = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![FunctionBinding {
            function: Function::Review,
            target: Target::Route(RouteId(1)),
        }],
    )
    .await;
    let lease = gateway
        .grant_turn(&TurnRequest {
            function: Some(Function::Review),
            ..turn(WireApi::Responses)
        })
        .unwrap();
    let response = post(&client(), &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(backup.count(), 0);
    drop(response);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
async fn committed_tool_chain_cannot_fallback_on_a_later_http_request() {
    let primary = Fake::new(Mode::Json).await;
    let backup = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let client = client();
    drain(
        post(&client, &gateway, &lease, WireApi::Responses)
            .send()
            .await
            .unwrap(),
    )
    .await;
    primary.mode(Mode::Error(429, "insufficient_quota"));
    let response = post(&client, &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    drop(response);
    assert_eq!(primary.count(), 2);
    assert_eq!(backup.count(), 0);
    let response = post(&client, &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    assert_eq!(primary.count(), 2);
    drop(response);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
async fn interrupted_stream_is_not_spliced_or_replayed_to_backup() {
    let release = Arc::new(Notify::new());
    let primary = Fake::new(Mode::Stream {
        release: release.clone(),
        broken: true,
    })
    .await;
    let backup = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let mut response = post(&client(), &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(
        response
            .chunk()
            .await
            .unwrap()
            .unwrap()
            .starts_with(b"data:")
    );
    release.notify_one();
    assert!(response.chunk().await.is_err());
    drop(response);
    eventually(|| gateway.stats().requests == 0).await;
    assert_eq!(primary.count(), 1);
    assert_eq!(backup.count(), 0);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
async fn revoking_an_active_stream_cancels_upstream_and_releases_capacity() {
    let primary = Fake::new(Mode::Stream {
        release: Arc::new(Notify::new()),
        broken: false,
    })
    .await;
    let gateway = gateway(&[&primary], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let mut response = post(&client(), &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    response.chunk().await.unwrap().unwrap();
    assert_eq!(gateway.stats().requests, 1);
    lease.revoke();
    assert!(response.chunk().await.is_err());
    drop(response);
    eventually(|| {
        gateway.stats().requests == 0 && primary.state.bodies.load(Ordering::SeqCst) == 0
    })
    .await;
    assert_eq!(gateway.stats().grants, 0);
    gateway.shutdown().await;
    primary.close().await;
}

#[tokio::test]
async fn dropping_downstream_does_not_leave_a_stream_worker_or_replay() {
    let primary = Fake::new(Mode::Stream {
        release: Arc::new(Notify::new()),
        broken: false,
    })
    .await;
    let gateway = gateway(&[&primary], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let client = client();
    let mut response = post(&client, &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    response.chunk().await.unwrap();
    drop(response);
    drop(client);
    eventually(|| gateway.stats().requests == 0).await;
    let result = post(&self::client(), &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), 409);
    assert_eq!(primary.count(), 1);
    drop(result);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
}

#[tokio::test]
async fn backpressure_does_not_read_the_entire_response_and_drop_reclaims_it() {
    let primary = Fake::new(Mode::LargeStream).await;
    let gateway = gateway(&[&primary], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let response = post(&client(), &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(primary.state.produced.load(Ordering::SeqCst) < 4096);
    assert_eq!(gateway.stats().requests, 1);
    drop(response);
    lease.revoke();
    eventually(|| gateway.stats().requests == 0).await;
    gateway.shutdown().await;
    primary.close().await;
}

#[tokio::test]
async fn global_request_limit_is_held_through_the_response_body() {
    let primary = Fake::new(Mode::Stream {
        release: Arc::new(Notify::new()),
        broken: false,
    })
    .await;
    let limits = Limits {
        requests: 1,
        ..Limits::default()
    };
    let gateway = gateway(&[&primary], WireApi::Responses, limits, vec![]).await;
    let first = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let second = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let client = client();
    let response = post(&client, &gateway, &first, WireApi::Responses)
        .send()
        .await
        .unwrap();
    let blocked = post(&client, &gateway, &second, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), 429);
    assert!(drain(blocked).await.contains("gateway_busy"));
    assert_eq!(primary.count(), 1);
    drop(response);
    first.revoke();
    eventually(|| gateway.stats().requests == 0).await;
    drop(second);
    gateway.shutdown().await;
    primary.close().await;
}

#[tokio::test]
async fn same_grant_rejects_parallel_requests_while_other_grants_remain_independent() {
    let primary = Fake::new(Mode::Stream {
        release: Arc::new(Notify::new()),
        broken: false,
    })
    .await;
    let gateway = gateway(&[&primary], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let client = client();
    let response = post(&client, &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    let blocked = post(&client, &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), 409);
    assert_eq!(primary.count(), 1);
    drop(blocked);
    drop(response);
    lease.revoke();
    gateway.shutdown().await;
    primary.close().await;
}

#[tokio::test]
async fn invalid_origin_host_forwarding_and_wrong_protocol_never_contact_upstream() {
    let primary = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&primary], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let client = client();
    for (name, value) in [
        ("origin", "http://untrusted.invalid"),
        ("host", "untrusted.invalid"),
        ("forwarded", "host=untrusted.invalid"),
        ("x-forwarded-host", "untrusted.invalid"),
        ("sec-fetch-site", "same-origin"),
    ] {
        assert_eq!(
            post(&client, &gateway, &lease, WireApi::Responses)
                .header(name, value)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    assert_eq!(
        post(&client, &gateway, &lease, WireApi::Messages)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(primary.count(), 0);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
}

#[tokio::test]
async fn wrong_and_duplicate_credentials_cannot_consume_or_change_an_authorized_turn() {
    let primary = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&primary], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let client = client();
    for request in [
        post(&client, &gateway, &lease, WireApi::Responses).header("authorization", "Bearer wrong"),
        post(&client, &gateway, &lease, WireApi::Responses).header("x-api-key", lease.token()),
        client
            .post(format!("http://{}/v1/responses", gateway.address()))
            .body("unauthorized"),
    ] {
        assert_eq!(request.send().await.unwrap().status(), 401);
    }
    assert_eq!(primary.count(), 0);
    assert_eq!(gateway.stats().requests, 0);
    let response = post(&client, &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    assert_eq!(primary.count(), 1);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
}

#[tokio::test]
async fn messages_api_key_authentication_is_isolated_from_the_client_capability() {
    let primary = Fake::new(Mode::Json).await;
    let raw = serde_json::json!({"model":"key-model","env":{"ANTHROPIC_BASE_URL":format!("http://{}",primary.address),"ANTHROPIC_API_KEY":"fake-target-api-key"}}).to_string();
    let connection = gateway_connection(ToolKind::Claude, &raw).unwrap();
    let route = Route {
        id: RouteId(1),
        config: ConfigRef {
            id: 101,
            revision: 1,
        },
        model: "key-model".into(),
        apis: ApiSupport {
            responses: false,
            messages: true,
        },
        capabilities: Capabilities::default(),
    };
    let catalog = Catalog {
        routes: vec![route.clone()],
        ..Catalog::default()
    };
    let gateway = PreparedGateway::new(
        catalog,
        vec![ResolvedRoute { route, connection }],
        Limits::default(),
    )
    .unwrap()
    .start()
    .await
    .unwrap();
    let lease = gateway
        .grant_turn(&TurnRequest {
            target: Target::Route(RouteId(1)),
            required: Capabilities::default(),
            ..turn(WireApi::Messages)
        })
        .unwrap();
    let response = client().post(format!("http://{}/v1/messages",gateway.address())).header("x-api-key",lease.token())
        .header("content-type","application/json").body(r#"{"model":"visible","messages":[{"role":"user","content":"synthetic"}],"max_tokens":32}"#)
        .send().await.unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    {
        let seen = primary.state.seen.lock().unwrap();
        assert_eq!(seen[0].headers["x-api-key"], "fake-target-api-key");
        assert!(!seen[0].headers.contains_key("authorization"));
    }
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
}

#[tokio::test]
async fn oversized_duplicate_or_opaque_payloads_are_rejected_before_upstream() {
    let primary = Fake::new(Mode::Json).await;
    let limits = Limits {
        request_bytes: 1024,
        ..Limits::default()
    };
    let gateway = gateway(&[&primary], WireApi::Responses, limits, vec![]).await;
    let client = client();
    for (body, status) in [
        ("x".repeat(1025), 413),
        (r#"{"model":"a","model":"b"}"#.into(), 400),
        (
            r#"{"model":"a","previous_response_id":"remote"}"#.into(),
            409,
        ),
        (
            r#"{"model":"a","input":[{"type":"reasoning","encrypted_content":"opaque"}]}"#.into(),
            409,
        ),
        (
            r#"{"model":"a","input":[{"type":"input_image","image_url":"fake"}]}"#.into(),
            409,
        ),
    ] {
        let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
        assert_eq!(
            post(&client, &gateway, &lease, WireApi::Responses)
                .body(body)
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
        assert_eq!(primary.count(), 0);
    }
    gateway.shutdown().await;
    primary.close().await;
}

#[tokio::test]
async fn pinned_remote_state_is_preserved_without_fallback() {
    let primary = Fake::new(Mode::Json).await;
    let backup = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let route = &gateway.shared.endpoints[&RouteId(1)].route;
    let lease = gateway
        .grant_turn(&TurnRequest {
            history: History::Pinned(route.affinity(WireApi::Responses)),
            ..turn(WireApi::Responses)
        })
        .unwrap();
    let response = post(&client(), &gateway, &lease, WireApi::Responses)
        .body(r#"{"model":"a","previous_response_id":"owned-synthetic-remote"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drain(response).await;
    assert_eq!(
        primary.state.seen.lock().unwrap()[0].body["previous_response_id"],
        "owned-synthetic-remote"
    );
    assert_eq!(backup.count(), 0);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
async fn redirects_are_not_followed_and_target_credentials_are_not_forwarded() {
    let sink = Fake::new(Mode::Json).await;
    let primary = Fake::new(Mode::Redirect(format!(
        "http://{}/v1/responses",
        sink.address
    )))
    .await;
    let gateway = gateway(&[&primary], WireApi::Responses, Limits::default(), vec![]).await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let response = post(&client(), &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
    drop(response);
    assert_eq!(sink.count(), 0);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
    sink.close().await;
}

#[tokio::test]
async fn bounded_error_body_does_not_trigger_an_unverified_retry() {
    let primary = Fake::new(Mode::HugeError).await;
    let backup = Fake::new(Mode::Json).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![],
    )
    .await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    let response = post(&client(), &gateway, &lease, WireApi::Responses)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
    assert!(drain(response).await.contains("upstream_error_unreadable"));
    assert_eq!(backup.count(), 0);
    drop(lease);
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

#[tokio::test]
async fn slow_headers_timeout_and_explicit_revoke_do_not_replay_or_hold_permits() {
    for revoke in [false, true] {
        let release = Arc::new(Notify::new());
        let primary = Fake::new(Mode::SlowHeaders(release.clone())).await;
        let backup = Fake::new(Mode::Json).await;
        let limits = Limits {
            request_timeout: Duration::from_millis(250),
            ..Limits::default()
        };
        let gateway = gateway(&[&primary, &backup], WireApi::Responses, limits, vec![]).await;
        let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
        let request = post(&client(), &gateway, &lease, WireApi::Responses);
        let pending = tokio::spawn(async move { request.send().await.unwrap() });
        eventually(|| primary.count() == 1).await;
        if revoke {
            lease.revoke();
        }
        let response = pending.await.unwrap();
        assert_eq!(response.status(), if revoke { 409 } else { 504 });
        drop(response);
        eventually(|| gateway.stats().requests == 0).await;
        assert_eq!(backup.count(), 0);
        release.notify_one();
        drop(lease);
        gateway.shutdown().await;
        primary.close().await;
        backup.close().await;
    }
}

#[tokio::test]
async fn response_limit_and_idle_stream_timeout_close_the_original_turn() {
    for limit in [true, false] {
        let release = Arc::new(Notify::new());
        let mode = if limit {
            Mode::LargeStream
        } else {
            Mode::Stream {
                release,
                broken: false,
            }
        };
        let primary = Fake::new(mode).await;
        let limits = Limits {
            response_bytes: if limit { 1024 } else { 1024 * 1024 },
            idle_timeout: Duration::from_millis(200),
            ..Limits::default()
        };
        let gateway = gateway(&[&primary], WireApi::Responses, limits, vec![]).await;
        let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
        let sent = post(&client(), &gateway, &lease, WireApi::Responses)
            .send()
            .await;
        if let Ok(response) = sent {
            assert!(response.bytes().await.is_err());
        }
        eventually(|| gateway.stats().requests == 0).await;
        assert_eq!(primary.count(), 1);
        drop(lease);
        gateway.shutdown().await;
        primary.close().await;
    }
}

#[tokio::test]
async fn grants_expire_drop_revoke_and_shutdown_closes_only_the_owned_listener() {
    let primary = Fake::new(Mode::Json).await;
    let limits = Limits {
        grants: 1,
        grant_ttl: Duration::from_millis(80),
        ..Limits::default()
    };
    let gateway = gateway(&[&primary], WireApi::Responses, limits, vec![]).await;
    let lease = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    assert!(matches!(
        gateway.grant_turn(&turn(WireApi::Responses)),
        Err(GatewayError::Capacity)
    ));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        post(&client(), &gateway, &lease, WireApi::Responses)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let next = gateway.grant_turn(&turn(WireApi::Responses)).unwrap();
    drop(next);
    assert_eq!(gateway.stats().grants, 0);
    let address = gateway.address();
    gateway.shutdown().await;
    assert!(tokio::net::TcpStream::connect(address).await.is_err());
    assert_eq!(primary.count(), 0);
    drop(lease);
    primary.close().await;
}

#[tokio::test]
async fn connection_and_header_limits_do_not_create_unbounded_waiting_tasks() {
    use tokio::io::AsyncWriteExt;
    let primary = Fake::new(Mode::Json).await;
    let limits = Limits {
        connections: 1,
        header_timeout: Duration::from_millis(120),
        ..Limits::default()
    };
    let gateway = gateway(&[&primary], WireApi::Responses, limits, vec![]).await;
    let mut first = tokio::net::TcpStream::connect(gateway.address())
        .await
        .unwrap();
    first
        .write_all(b"POST /v1/responses HTTP/1.1\r\n")
        .await
        .unwrap();
    eventually(|| gateway.stats().connections == 1).await;
    let mut second = tokio::net::TcpStream::connect(gateway.address())
        .await
        .unwrap();
    second.write_all(b"GET / HTTP/1.1\r\n\r\n").await.ok();
    assert_eq!(gateway.stats().connections, 1);
    eventually(|| gateway.stats().connections == 0).await;
    assert_eq!(primary.count(), 0);
    drop(first);
    drop(second);
    gateway.shutdown().await;
    primary.close().await;
}
