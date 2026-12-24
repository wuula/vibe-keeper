use super::{Entry, Exchange, Shared, cancelled, payload};
use axum::{
    Json,
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::stream;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime};
use std::{sync::Arc, time::Instant};
use tokio::sync::watch;
use vibe_integrations::{GatewayApi, GatewayAuth};
use vibe_model_router::WireApi;
use vibe_model_router::{Failure, FailureClass, FailureOutcome, KnownErrorCode};

pub(super) async fn responses(
    State(shared): State<Arc<Shared>>,
    request: axum::extract::Request,
) -> Response {
    forward(shared, request, WireApi::Responses).await
}
pub(super) async fn messages(
    State(shared): State<Arc<Shared>>,
    request: axum::extract::Request,
) -> Response {
    forward(shared, request, WireApi::Messages).await
}

fn error(status: StatusCode, code: &'static str) -> Response {
    let mut response = (
        status,
        Json(
            serde_json::json!({"error":{"type":"model_gateway_error","code":code,"message":code}}),
        ),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn authenticate(
    shared: &Shared,
    headers: &HeaderMap,
    api: WireApi,
) -> Result<super::native::Access, &'static str> {
    let unique = |name: &str| headers.get_all(name).iter().count() == 1;
    if !unique("host")
        || headers
            .get(header::HOST)
            .and_then(|host| host.to_str().ok())
            != Some(shared.host.as_str())
        || headers.contains_key(header::ORIGIN)
        || headers.keys().any(|key| {
            key.as_str().starts_with("sec-fetch-")
                || key.as_str().starts_with("x-forwarded-")
                || ["forwarded", "proxy-authorization"].contains(&key.as_str())
        })
    {
        return Err("origin_rejected");
    }
    if *shared.stopped.borrow() {
        return Err("gateway_stopped");
    }
    let token = match (headers.get(header::AUTHORIZATION), headers.get("x-api-key")) {
        (Some(value), None) if unique("authorization") => value
            .to_str()
            .ok()
            .and_then(|value| value.strip_prefix("Bearer ")),
        (None, Some(value)) if api == WireApi::Messages && unique("x-api-key") => {
            value.to_str().ok()
        }
        _ => None,
    }
    .ok_or("unauthorized")?;
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("unauthorized");
    }
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let access = shared
        .grants
        .lock()
        .map_err(|_| "state_unavailable")?
        .get(&digest)
        .cloned()
        .ok_or("unauthorized")?;
    Ok(access)
}

fn validate_entry(entry: &Entry, api: WireApi) -> Result<(), &'static str> {
    if entry.api != api {
        return Err("protocol_mismatch");
    }
    if entry.expires <= Instant::now() || *entry.revoked.borrow() {
        entry.revoke();
        return Err("turn_expired");
    }
    Ok(())
}

async fn forward(shared: Arc<Shared>, request: axum::extract::Request, api: WireApi) -> Response {
    let (parts, body) = request.into_parts();
    if parts
        .uri
        .query()
        .is_some_and(|query| api != WireApi::Messages || query != "beta=true")
    {
        return error(StatusCode::BAD_REQUEST, "invalid_path");
    }
    let access = match authenticate(&shared, &parts.headers, api) {
        Ok(access) => access,
        Err(code) => return error(StatusCode::UNAUTHORIZED, code),
    };
    let Ok(permit) = shared.requests.clone().try_acquire_owned() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "gateway_busy");
    };
    let entry = match access.resolve(&parts.headers, api).await {
        Ok(entry) => entry,
        Err(code) => return error(StatusCode::UNAUTHORIZED, code),
    };
    if let Err(code) = validate_entry(&entry, api) {
        return error(StatusCode::UNAUTHORIZED, code);
    }
    let exchange = match Exchange::take(entry.clone(), permit) {
        Ok(exchange) => exchange,
        Err(code) => return error(StatusCode::CONFLICT, code),
    };
    if parts.headers.get_all(header::CONTENT_TYPE).iter().count() != 1
        || parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| value.split(';').next().map(str::trim) != Some("application/json"))
        || parts.headers.contains_key(header::CONTENT_ENCODING)
    {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required");
    }
    let mut revoked = entry.revoked.subscribe();
    let bytes = tokio::select! {
        biased;
        () = cancelled(&mut revoked) => return error(StatusCode::CONFLICT, "turn_cancelled"),
        () = tokio::time::sleep_until(entry.expires.into()) => return error(StatusCode::CONFLICT, "turn_expired"),
        result = tokio::time::timeout(shared.limits.body_timeout, axum::body::to_bytes(body, shared.limits.request_bytes)) => {
            match result {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(_)) => return error(StatusCode::PAYLOAD_TOO_LARGE, "request_limit"),
                Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "request_timeout"),
            }
        }
    };
    let Ok(mut payload) = payload::Payload::parse(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "invalid_json");
    };
    drop(bytes);
    let HistoryInputs {
        replay_input,
        messages_input,
    } = match prepare_history(&entry, &mut payload) {
        Ok(inputs) => inputs,
        Err(fault) => return fault.response(),
    };
    let Ok(protocol_headers) = protocol_headers(&parts.headers, api) else {
        return error(StatusCode::BAD_REQUEST, "invalid_protocol_headers");
    };
    let deadline = Instant::now()
        .checked_add(shared.limits.request_timeout)
        .unwrap_or(entry.expires)
        .min(entry.expires);
    Dispatch {
        shared,
        exchange,
        payload,
        protocol_headers,
        revoked,
        deadline,
        replay_input,
        messages_input,
    }
    .run()
    .await
}

struct HistoryInputs {
    replay_input: Option<super::replay::ReplayProof>,
    messages_input: Option<super::messages_replay::Witness>,
}
fn prepare_history(entry: &Entry, payload: &mut payload::Payload) -> Result<HistoryInputs, Fault> {
    if let Some(catalog) = &entry.catalog
        && payload.prepare_codex(catalog).is_err()
    {
        return Err(Fault(StatusCode::BAD_REQUEST, "native_capability_mismatch"));
    }
    let replay_input = if entry.catalog.is_some() {
        let proof = payload.replay_input(entry.expected_replay);
        if entry.expected_replay.is_some() && proof.is_err() {
            return Err(Fault(StatusCode::CONFLICT, "native_history_mismatch"));
        }
        proof.ok()
    } else {
        None
    };
    if let Ok(mut proof) = entry.replay.lock() {
        *proof = None;
    }
    let messages_input = if let Some(history) = &entry.messages {
        let proof = payload.messages_input(history.expected);
        if history.expected.is_some() && proof.is_err() {
            return Err(Fault(StatusCode::CONFLICT, "native_history_mismatch"));
        }
        // A later unprovable exchange must not retain a witness from an earlier tool step.
        if let Ok(mut prior) = history.proof.lock() {
            *prior = None;
        }
        proof.ok()
    } else {
        None
    };
    let Ok(features) = payload.features() else {
        return Err(Fault(StatusCode::BAD_REQUEST, "invalid_history"));
    };
    if features.opaque && !entry.pinned {
        return Err(Fault(StatusCode::CONFLICT, "writer_affinity_required"));
    }
    if (features.tools && !entry.required.tools) || (features.images && !entry.required.images) {
        return Err(Fault(StatusCode::CONFLICT, "undeclared_capability"));
    }
    Ok(HistoryInputs {
        replay_input,
        messages_input,
    })
}

struct Fault(StatusCode, &'static str);
impl Fault {
    fn response(self) -> Response {
        error(self.0, self.1)
    }
}

struct Dispatch {
    shared: Arc<Shared>,
    exchange: Exchange,
    payload: payload::Payload,
    protocol_headers: HeaderMap,
    revoked: watch::Receiver<bool>,
    deadline: Instant,
    replay_input: Option<super::replay::ReplayProof>,
    messages_input: Option<super::messages_replay::Witness>,
}

impl Dispatch {
    fn request(&mut self) -> Result<reqwest::RequestBuilder, Fault> {
        let turn = self
            .exchange
            .turn
            .as_mut()
            .ok_or(Fault(StatusCode::CONFLICT, "turn_finished"))?;
        let selected = if let Some(route) = turn.current() {
            route.clone()
        } else {
            turn.next_attempt(Instant::now())
                .map_err(|_| Fault(StatusCode::SERVICE_UNAVAILABLE, "routes_unavailable"))?
                .clone()
        };
        let endpoint = self
            .shared
            .endpoints
            .get(&selected.id)
            .ok_or(Fault(StatusCode::BAD_GATEWAY, "snapshot_unavailable"))?;
        let encoded = self
            .payload
            .encode(&selected.model)
            .map_err(|()| Fault(StatusCode::BAD_REQUEST, "invalid_json"))?;
        self.exchange
            .entry
            .attempted(&selected)
            .map_err(|_| Fault(StatusCode::CONFLICT, "turn_finished"))?;
        // Only a fixed suffix is appended; HTTP cannot supply upstream URLs or credentials.
        let mut url = endpoint.connection.base_url().clone();
        let path = match endpoint.connection.api() {
            GatewayApi::Responses => format!("{}/responses", url.path().trim_end_matches('/')),
            GatewayApi::Messages => format!("{}/v1/messages", url.path().trim_end_matches('/')),
        };
        url.set_path(&path);
        let (name, mut auth) = upstream_auth(&endpoint.connection)?;
        auth.set_sensitive(true);
        Ok(self
            .shared
            .client
            .post(url)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(name, auth)
            .headers(self.protocol_headers.clone())
            .body(encoded)
            .timeout(self.deadline.saturating_duration_since(Instant::now())))
    }

    fn retry(&mut self, failure: Failure) -> bool {
        self.exchange.turn.as_mut().is_some_and(|turn| {
            matches!(
                turn.failed(failure, Instant::now()),
                Ok(FailureOutcome::TryNext)
            )
        })
    }

    async fn run(mut self) -> Response {
        loop {
            let request = match self.request() {
                Ok(request) => request,
                Err(fault) => return fault.response(),
            };
            let sent = tokio::select! {
                biased;
                () = cancelled(&mut self.revoked) => return error(StatusCode::CONFLICT,"turn_cancelled"),
                () = tokio::time::sleep_until(self.deadline.into()) => return error(StatusCode::GATEWAY_TIMEOUT,"upstream_timeout"),
                result = request.send() => result,
            };
            let mut response = match sent {
                Ok(response) => response,
                Err(failure) => {
                    let normalized = if failure.is_connect() {
                        Failure::ConnectBeforeSend
                    } else {
                        Failure::TransportOutcomeUnknown
                    };
                    if self.retry(normalized) {
                        continue;
                    }
                    return error(StatusCode::BAD_GATEWAY, "upstream_transport_failed");
                }
            };
            if response.status().is_success() {
                return self.commit(response);
            }
            let failure = match self.failure(&mut response).await {
                Ok(failure) => failure,
                Err(fault) => return fault.response(),
            };
            if self.retry(failure) {
                continue;
            }
            return error(response.status(), class_code(failure.classify()));
        }
    }

    async fn failure(&mut self, response: &mut reqwest::Response) -> Result<Failure, Fault> {
        if response.status().is_redirection() {
            return Err(Fault(StatusCode::BAD_GATEWAY, "upstream_redirect_rejected"));
        }
        let retry_after = retry_after(response.headers());
        let body = tokio::select! {
            biased;
            () = cancelled(&mut self.revoked) => return Err(Fault(StatusCode::CONFLICT,"turn_cancelled")),
            () = tokio::time::sleep_until(self.deadline.into()) => return Err(Fault(StatusCode::GATEWAY_TIMEOUT,"upstream_timeout")),
            result = read_error(response,self.shared.limits.error_bytes) => result,
        }.map_err(|()| Fault(StatusCode::BAD_GATEWAY,"upstream_error_unreadable"))?;
        Ok(Failure::Http {
            status: response.status().as_u16(),
            code: error_code(&body),
            retry_after,
        })
    }

    fn commit(mut self, response: reqwest::Response) -> Response {
        let content_type = match response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim)
        {
            Some("application/json") => HeaderValue::from_static("application/json"),
            Some("text/event-stream") => HeaderValue::from_static("text/event-stream"),
            _ => return error(StatusCode::BAD_GATEWAY, "upstream_content_type_rejected"),
        };
        if response.headers().contains_key(header::CONTENT_ENCODING) {
            return error(StatusCode::BAD_GATEWAY, "upstream_encoding_rejected");
        }
        let Some(turn) = self.exchange.turn.as_mut() else {
            return error(StatusCode::CONFLICT, "turn_finished");
        };
        if turn.commit().is_err() {
            return error(StatusCode::CONFLICT, "turn_finished");
        }
        if turn
            .current()
            .is_none_or(|route| self.exchange.entry.committed(route).is_err())
        {
            return error(StatusCode::CONFLICT, "receipt_unavailable");
        }
        let status = response.status();
        let replay = (content_type == "text/event-stream")
            .then(|| self.replay_input.map(super::replay::ReplayStream::new))
            .flatten();
        let state = StreamState {
            response,
            exchange: self.exchange,
            revoked: self.revoked,
            deadline: self.deadline,
            bytes: 0,
            max_bytes: self.shared.limits.response_bytes,
            idle_timeout: self.shared.limits.idle_timeout,
            replay,
            messages: (content_type == "text/event-stream")
                .then(|| self.messages_input.map(super::messages_replay::Stream::new))
                .flatten(),
        };
        stream_response(state, status, content_type)
    }
}

fn upstream_auth(
    connection: &vibe_integrations::GatewayConnection,
) -> Result<(header::HeaderName, HeaderValue), Fault> {
    let (name, value) = match connection.auth() {
        GatewayAuth::Bearer => (
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", connection.api_key())),
        ),
        GatewayAuth::ApiKey => (
            header::HeaderName::from_static("x-api-key"),
            HeaderValue::from_str(connection.api_key()),
        ),
    };
    Ok((
        name,
        value.map_err(|_| Fault(StatusCode::BAD_GATEWAY, "authentication_unavailable"))?,
    ))
}

fn stream_response(state: StreamState, status: StatusCode, content_type: HeaderValue) -> Response {
    let stream = stream::try_unfold(state, |mut state| async move {
        let next = tokio::select! {
            biased;
            () = cancelled(&mut state.revoked) => return Err(std::io::Error::other("model turn cancelled")),
            () = tokio::time::sleep_until(state.deadline.into()) => return Err(std::io::Error::other("model stream timed out")),
            result = tokio::time::timeout(state.idle_timeout, state.response.chunk()) => result,
        };
        match next {
            Ok(Ok(Some(bytes))) => {
                state.bytes = state.bytes.saturating_add(bytes.len());
                if state.bytes > state.max_bytes {
                    return Err(std::io::Error::other("model response limit"));
                }
                if let Some(replay) = &mut state.replay {
                    replay.feed(&bytes);
                }
                if let Some(messages) = &mut state.messages {
                    messages.feed(&bytes);
                }
                Ok(Some((bytes, state)))
            }
            Ok(Ok(None)) => {
                if let Some(replay) = state.replay.take()
                    && let Ok(mut proof) = state.exchange.entry.replay.lock()
                {
                    *proof = replay.finish();
                }
                if let Some(messages) = state.messages.take()
                    && let Some(history) = &state.exchange.entry.messages
                    && let Ok(mut proof) = history.proof.lock()
                {
                    *proof = messages.finish();
                }
                state.exchange.ready();
                Ok(None)
            }
            _ => Err(std::io::Error::other("model upstream stream failed")),
        }
    });
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

struct StreamState {
    response: reqwest::Response,
    exchange: Exchange,
    revoked: watch::Receiver<bool>,
    deadline: Instant,
    bytes: usize,
    max_bytes: usize,
    idle_timeout: Duration,
    replay: Option<super::replay::ReplayStream>,
    messages: Option<super::messages_replay::Stream>,
}

fn protocol_headers(incoming: &HeaderMap, api: WireApi) -> Result<HeaderMap, ()> {
    let mut headers = HeaderMap::new();
    if api == WireApi::Messages {
        if incoming.get_all("anthropic-version").iter().count() > 1 {
            return Err(());
        }
        let version = incoming
            .get("anthropic-version")
            .cloned()
            .unwrap_or(HeaderValue::from_static("2023-06-01"));
        if version != "2023-06-01" {
            return Err(());
        }
        headers.insert("anthropic-version", version);
        if incoming.get_all("anthropic-beta").iter().count() > 1 {
            return Err(());
        }
        if let Some(beta) = incoming.get("anthropic-beta") {
            let value = beta.to_str().map_err(|_| ())?;
            if value.len() > 1024
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-, ".contains(&byte))
            {
                return Err(());
            }
            headers.insert("anthropic-beta", beta.clone());
        }
    }
    Ok(headers)
}

async fn read_error(response: &mut reqwest::Response, limit: usize) -> Result<Vec<u8>, ()> {
    let mut result = Vec::new();
    while let Some(bytes) = response.chunk().await.map_err(|_| ())? {
        if result.len().saturating_add(bytes.len()) > limit {
            return Err(());
        }
        result.extend_from_slice(&bytes);
    }
    Ok(result)
}

fn error_code(bytes: &[u8]) -> KnownErrorCode {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return KnownErrorCode::None;
    };
    let Some(error) = value.get("error") else {
        return KnownErrorCode::None;
    };
    for key in ["code", "type"] {
        match error.get(key).and_then(serde_json::Value::as_str) {
            Some("insufficient_quota") => return KnownErrorCode::InsufficientQuota,
            Some("insufficient_balance") => return KnownErrorCode::InsufficientBalance,
            Some("rate_limit_exceeded" | "rate_limit_error") => return KnownErrorCode::RateLimited,
            Some("overloaded_error") => return KnownErrorCode::Overloaded,
            _ => {}
        }
    }
    KnownErrorCode::None
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get_all(header::RETRY_AFTER)
        .iter()
        .filter_map(|value| {
            let value = value.to_str().ok()?;
            if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Some(
                    value
                        .parse::<u64>()
                        .map_or(Duration::MAX, Duration::from_secs),
                );
            }
            if value.len() > 64 {
                return None;
            }
            httpdate::parse_http_date(value)
                .ok()?
                .duration_since(SystemTime::now())
                .ok()
        })
        .max()
}

fn class_code(class: FailureClass) -> &'static str {
    match class {
        FailureClass::Authentication => "upstream_authentication",
        FailureClass::Quota => "upstream_quota",
        FailureClass::RateLimit => "upstream_rate_limit",
        FailureClass::Balance => "upstream_balance",
        FailureClass::Overload => "upstream_overload",
        _ => "upstream_rejected",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_after_overflow_and_multiple_values_never_shorten_cooldown() {
        let mut headers = HeaderMap::new();
        headers.append(header::RETRY_AFTER, HeaderValue::from_static("1"));
        headers.append(header::RETRY_AFTER, HeaderValue::from_static("3601"));
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(3601)));
        headers.append(
            header::RETRY_AFTER,
            HeaderValue::from_static("999999999999999999999999999999999999"),
        );
        assert_eq!(retry_after(&headers), Some(Duration::MAX));
    }
}
