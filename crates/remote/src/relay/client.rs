//! Service side of the user-owned relay (ADR0385).
//!
//! The Service dials `wss://<relay>/v1/relay/desktop` with the deployment's bearer token. Each
//! phone connection completes a `vk-relay-1` handshake; sealed `/v1/*` requests are then run on
//! the gateway branch whose Host/Origin are the relay's, so pairing, device authentication,
//! revocation and operation receipts are exactly the gateway's. No local port is opened.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket},
    sync::Arc,
    time::{Duration, SystemTime},
};

use axum::{
    Router,
    body::Body,
    http::{HeaderValue, Method, Request, header},
};
use base64::{
    Engine as _, engine::general_purpose::STANDARD, engine::general_purpose::URL_SAFE_NO_PAD,
};
use futures_util::{SinkExt, StreamExt};
use tokio::{
    sync::{Notify, mpsc, watch},
    time::Instant,
};
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest};
use tower::ServiceExt as _;
use zeroize::Zeroizing;

use super::{
    crypto::{self, RelayIdentity, SessionCipher},
    frames::{InnerFrame, RelayInbound, RelayOutbound, SecureMessage},
};
use crate::{DEVICE_COOKIE, WebAsset};

const MAX_INNER_FRAME: usize = 8 * 1024 * 1024;
const MAX_OUTER_FRAME: usize = 12 * 1024 * 1024;
const MAX_RESPONSE_BODY: usize = 16 * 1024 * 1024;
const MAX_PHONE_CONNECTIONS: usize = 64;
const MAX_IN_FLIGHT_PER_PHONE: usize = 16;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// ADR0576: the relay answers protocol pings itself (without waking the Durable Object), so a
/// connection that stays silent past `idle` is dead even while the OS still considers it open.
const TIMING: Timing = Timing {
    keepalive: Duration::from_secs(15),
    idle: Duration::from_secs(45),
    probe: Duration::from_secs(5),
    watch: Duration::from_secs(5),
};
/// A gap between two watch ticks this much longer than the tick means the computer slept.
const SUSPEND_SLACK: Duration = Duration::from_secs(10);
const WRITER_DRAIN: Duration = Duration::from_secs(2);
const MAX_OFFLINE_BACKOFF: Duration = Duration::from_secs(15);
const UNAUTHORIZED_BACKOFF: Duration = Duration::from_secs(60);
/// Response headers the web app reads; everything else stays inside the Service.
const FORWARDED_HEADERS: [&str; 1] = ["x-vibe-device-scope"];

#[derive(Debug, Clone, Copy)]
struct Timing {
    /// Ping interval.
    keepalive: Duration,
    /// Longest silence tolerated from the relay.
    idle: Duration,
    /// Longest silence tolerated after the computer woke or changed networks.
    probe: Duration,
    /// How often sleep and network changes are looked for.
    watch: Duration,
}

/// Notices that the computer slept or moved to another network, from the wall clock and the
/// local address of the default route. Needs no OS-specific API and sends no packets.
struct HostWatch {
    every: Duration,
    ticks: tokio::time::Interval,
    last: SystemTime,
    route: Option<IpAddr>,
}

impl HostWatch {
    fn new(every: Duration) -> Self {
        let mut ticks = tokio::time::interval_at(Instant::now() + every, every);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self {
            every,
            ticks,
            last: SystemTime::now(),
            route: route_source(),
        }
    }

    /// Time spent not watching (e.g. while dialing) is not sleep.
    fn restart_clock(&mut self) {
        self.last = SystemTime::now();
    }

    /// Resolves once the computer woke from sleep or its default route changed. Cancel-safe.
    async fn changed(&mut self) {
        loop {
            self.ticks.tick().await;
            let now = SystemTime::now();
            let slept = now
                .duration_since(self.last)
                .is_ok_and(|elapsed| elapsed > self.every + SUSPEND_SLACK);
            self.last = now;
            let route = route_source();
            let moved = route != self.route;
            self.route = route;
            if slept || moved {
                return;
            }
        }
    }
}

/// The local address the OS would use for outbound traffic. Connecting a UDP socket only performs
/// the route lookup; the destinations are documentation addresses (RFC 5737 / RFC 3849).
fn route_source() -> Option<IpAddr> {
    let source = |local: IpAddr, remote: IpAddr| {
        let socket = UdpSocket::bind((local, 0)).ok()?;
        socket.connect((remote, 9)).ok()?;
        Some(socket.local_addr().ok()?.ip())
    };
    source(
        Ipv4Addr::UNSPECIFIED.into(),
        Ipv4Addr::new(192, 0, 2, 1).into(),
    )
    .or_else(|| {
        source(
            Ipv6Addr::UNSPECIFIED.into(),
            Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into(),
        )
    })
}

/// Observable connection state for `access.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayState {
    Stopped,
    Connecting,
    Connected,
    /// The Worker rejected the desktop token (redeploy or reset required).
    Unauthorized,
    /// The relay could not be reached; retried with backoff.
    Offline,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RelayConfigError {
    #[error("relay URL must be wss://host")]
    InvalidUrl,
}

/// Where and how the Service dials the relay.
#[derive(Clone)]
pub struct RelayEndpoint {
    url: String,
    host: String,
    secure: bool,
    token: Arc<Zeroizing<String>>,
}

impl std::fmt::Debug for RelayEndpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RelayEndpoint")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl RelayEndpoint {
    /// Accepts `wss://host[:port]` (or `ws://` to a loopback address, for tests only).
    ///
    /// # Errors
    /// Rejects any other scheme, a path, credentials, or a malformed host.
    pub fn new(origin: &str, token: Zeroizing<String>) -> Result<Self, RelayConfigError> {
        let (secure, authority) = if let Some(rest) = origin.strip_prefix("wss://") {
            (true, rest)
        } else if let Some(rest) = origin.strip_prefix("ws://") {
            (false, rest)
        } else {
            return Err(RelayConfigError::InvalidUrl);
        };
        let valid = !authority.is_empty()
            && authority.len() <= 255
            && authority
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-:".contains(&byte));
        let loopback = authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host)
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
        if !valid || (!secure && !loopback) || token.is_empty() {
            return Err(RelayConfigError::InvalidUrl);
        }
        Ok(Self {
            url: format!("{origin}/v1/relay/desktop"),
            host: authority.to_owned(),
            secure,
            token: Arc::new(token),
        })
    }

    /// The Host the gateway branch must accept; its Origin is `https://{host}`.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }
}

/// One long-running relay connection with reconnect and backoff.
pub struct RelayClient {
    endpoint: RelayEndpoint,
    context: Arc<Context>,
    status: watch::Sender<RelayState>,
    timing: Timing,
}

struct Context {
    identity: RelayIdentity,
    router: Router,
    assets: &'static [WebAsset],
    host: String,
    origin: HeaderValue,
}

impl RelayClient {
    /// `router` must be the gateway branch whose policy allows exactly the relay Host/Origin.
    ///
    /// # Panics
    /// Never in practice: the validated host always forms a valid Origin header.
    #[must_use]
    pub fn new(
        endpoint: RelayEndpoint,
        identity: RelayIdentity,
        router: Router,
        assets: &'static [WebAsset],
    ) -> Self {
        let origin = HeaderValue::from_str(&format!("https://{}", endpoint.host))
            .expect("validated relay host forms an origin");
        Self {
            context: Arc::new(Context {
                identity,
                router,
                assets,
                host: endpoint.host.clone(),
                origin,
            }),
            endpoint,
            status: watch::channel(RelayState::Stopped).0,
            timing: TIMING,
        }
    }

    #[must_use]
    pub fn status(&self) -> watch::Receiver<RelayState> {
        self.status.subscribe()
    }

    /// Runs until `shutdown` becomes true. Never returns an error: failures are reported through
    /// [`RelayClient::status`] and retried with exponential backoff, or at once when the computer
    /// wakes or changes networks (ADR0576).
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut backoff = Duration::from_secs(1);
        let mut host = HostWatch::new(self.timing.watch);
        while !*shutdown.borrow() {
            self.status.send_replace(RelayState::Connecting);
            let outcome = tokio::select! {
                outcome = self.connect_once(&mut host) => outcome,
                _ = shutdown.changed() => break,
            };
            let delay = match outcome {
                Ok(()) => {
                    backoff = Duration::from_secs(1);
                    self.status.send_replace(RelayState::Offline);
                    backoff
                }
                Err(state) => {
                    self.status.send_replace(state);
                    let delay = if state == RelayState::Unauthorized {
                        UNAUTHORIZED_BACKOFF
                    } else {
                        backoff
                    };
                    backoff = (backoff * 2).min(MAX_OFFLINE_BACKOFF);
                    delay
                }
            };
            host.restart_clock();
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = host.changed() => backoff = Duration::from_secs(1),
                _ = shutdown.changed() => break,
            }
        }
        self.status.send_replace(RelayState::Stopped);
    }

    async fn connect_once(&self, host: &mut HostWatch) -> Result<(), RelayState> {
        let mut request = self
            .endpoint
            .url
            .as_str()
            .into_client_request()
            .map_err(|_| RelayState::Offline)?;
        let bearer = Zeroizing::new(format!("Bearer {}", self.endpoint.token.as_str()));
        request.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&bearer).map_err(|_| RelayState::Unauthorized)?,
        );
        let mut config = tungstenite::protocol::WebSocketConfig::default();
        config.max_message_size = Some(MAX_OUTER_FRAME);
        config.max_frame_size = Some(MAX_OUTER_FRAME);
        let connected = tokio::time::timeout(CONNECT_TIMEOUT, async {
            let stream = connect_tcp(&self.endpoint)
                .await
                .map_err(|_| RelayState::Offline)?;
            Ok::<_, RelayState>(
                tokio_tungstenite::client_async_tls_with_config(
                    request,
                    stream,
                    Some(config),
                    None,
                )
                .await,
            )
        })
        .await
        .map_err(|_| RelayState::Offline)??;
        let (socket, _) = connected.map_err(|error| match error {
            tungstenite::Error::Http(response)
                if matches!(response.status().as_u16(), 401 | 403) =>
            {
                RelayState::Unauthorized
            }
            _ => RelayState::Offline,
        })?;
        self.status.send_replace(RelayState::Connected);
        serve(socket, Arc::clone(&self.context), self.timing, host).await;
        Ok(())
    }
}

/// Opens the TCP stream to the relay, through the OS/environment HTTP proxy when one applies
/// (ADR0385: networks that only reach `workers.dev` via a proxy). SOCKS proxies fall back to a
/// direct connection.
async fn connect_tcp(endpoint: &RelayEndpoint) -> std::io::Result<tokio::net::TcpStream> {
    let (host, port) = match endpoint.host.rsplit_once(':') {
        Some((host, port)) => (
            host.to_owned(),
            port.parse::<u16>()
                .map_err(|_| std::io::ErrorKind::InvalidInput)?,
        ),
        None => (
            endpoint.host.clone(),
            if endpoint.secure { 443 } else { 80 },
        ),
    };
    let target = format!("{host}:{port}");
    let proxy = if endpoint.secure {
        format!("https://{target}")
            .parse::<axum::http::Uri>()
            .ok()
            .and_then(|uri| {
                hyper_util::client::proxy::matcher::Matcher::from_system().intercept(&uri)
            })
            .filter(|intercept| intercept.uri().scheme_str() == Some("http"))
    } else {
        None
    };
    let Some(proxy) = proxy else {
        return tokio::net::TcpStream::connect((host.as_str(), port)).await;
    };
    let proxy_host = proxy.uri().host().ok_or(std::io::ErrorKind::InvalidInput)?;
    let proxy_port = proxy.uri().port_u16().unwrap_or(80);
    let stream = tokio::net::TcpStream::connect((proxy_host, proxy_port)).await?;
    let auth = proxy.basic_auth().and_then(|value| value.to_str().ok());
    proxy_tunnel(stream, &target, auth).await
}

/// Asks an HTTP proxy to open a tunnel to `target`; succeeds only on a `200` answer.
async fn proxy_tunnel(
    mut stream: tokio::net::TcpStream,
    target: &str,
    auth: Option<&str>,
) -> std::io::Result<tokio::net::TcpStream> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut connect = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(auth) = auth {
        connect = format!("{connect}Proxy-Authorization: {auth}\r\n");
    }
    connect.push_str("\r\n");
    stream.write_all(connect.as_bytes()).await?;
    let mut response = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !response.ends_with(b"\r\n\r\n") {
        if response.len() >= 8192 || stream.read(&mut byte).await? == 0 {
            return Err(std::io::ErrorKind::ConnectionAborted.into());
        }
        response.push(byte[0]);
    }
    let status = response
        .split(|byte| *byte == b' ')
        .nth(1)
        .unwrap_or_default();
    if status != b"200" {
        return Err(std::io::ErrorKind::ConnectionRefused.into());
    }
    Ok(stream)
}

/// Runs one established connection until it closes or stops answering.
async fn serve<S>(
    socket: tokio_tungstenite::WebSocketStream<S>,
    context: Arc<Context>,
    timing: Timing,
    host: &mut HostWatch,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = socket.split();
    let (outgoing, mut outgoing_rx) = mpsc::channel::<RelayOutbound>(256);
    let probe = Arc::new(Notify::new());
    let probed = Arc::clone(&probe);
    let mut writer = tokio::spawn(async move {
        let mut keepalive = tokio::time::interval(timing.keepalive);
        keepalive.tick().await;
        loop {
            tokio::select! {
                frame = outgoing_rx.recv() => {
                    let Some(frame) = frame else { break };
                    let Ok(text) = serde_json::to_string(&frame) else { continue };
                    if sink.send(Message::text(text)).await.is_err() { break; }
                }
                _ = keepalive.tick() => {
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() { break; }
                }
                () = probed.notified() => {
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() { break; }
                }
            }
        }
        let _ = sink.close().await;
    });
    let mut phones: HashMap<u32, mpsc::Sender<String>> = HashMap::new();
    host.restart_clock();
    let mut deadline = Instant::now() + timing.idle;
    loop {
        let message = tokio::select! {
            message = stream.next() => message,
            () = tokio::time::sleep_until(deadline) => break,
            () = host.changed() => {
                probe.notify_one();
                deadline = deadline.min(Instant::now() + timing.probe);
                continue;
            }
        };
        let Some(Ok(message)) = message else { break };
        // Any frame, including the pong for our ping, proves the relay is still there.
        deadline = Instant::now() + timing.idle;
        let text = match message {
            Message::Text(text) => text,
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(frame) = serde_json::from_str::<RelayInbound>(&text) else {
            continue;
        };
        match frame {
            RelayInbound::Open { c } => {
                if phones.len() >= MAX_PHONE_CONNECTIONS || phones.contains_key(&c) {
                    let _ = outgoing.send(RelayOutbound::Close { c }).await;
                    continue;
                }
                let (sender, receiver) = mpsc::channel(64);
                phones.insert(c, sender);
                tokio::spawn(phone(c, receiver, outgoing.clone(), Arc::clone(&context)));
            }
            RelayInbound::Data { c, d } => {
                let delivered = match phones.get(&c) {
                    Some(sender) => d.len() <= MAX_INNER_FRAME && sender.send(d).await.is_ok(),
                    None => false,
                };
                if !delivered {
                    phones.remove(&c);
                    let _ = outgoing.send(RelayOutbound::Close { c }).await;
                }
            }
            RelayInbound::Close { c } => {
                phones.remove(&c);
            }
            RelayInbound::Asset { r, p, g } => {
                let _ = outgoing.send(asset(&context, r, &p, g)).await;
            }
        }
    }
    drop(phones);
    drop(outgoing);
    // A dead connection may never accept the remaining bytes; do not let it delay the redial.
    if tokio::time::timeout(WRITER_DRAIN, &mut writer)
        .await
        .is_err()
    {
        writer.abort();
    }
}

fn asset(context: &Context, request: u32, path: &str, accepts_gzip: bool) -> RelayOutbound {
    let path = match path {
        "/" | "/remote" | "/remote/" => "/index.html",
        path => path,
    };
    let found = context
        .assets
        .iter()
        .find(|asset| asset.path == path)
        .and_then(|asset| Some((asset, asset.body(accepts_gzip)?)));
    match found {
        None => RelayOutbound::Asset {
            r: request,
            s: 404,
            ct: None,
            b: String::new(),
            e: None,
            i: false,
        },
        Some((asset, (body, gzip))) => RelayOutbound::Asset {
            r: request,
            s: 200,
            ct: Some(asset.content_type.to_owned()),
            b: STANDARD.encode(body),
            e: gzip.then(|| "gzip".to_owned()),
            i: asset.immutable,
        },
    }
}

/// One phone: handshake, then sealed requests dispatched concurrently, answered in order.
async fn phone(
    c: u32,
    mut incoming: mpsc::Receiver<String>,
    outgoing: mpsc::Sender<RelayOutbound>,
    context: Arc<Context>,
) {
    let send = |frame: InnerFrame| {
        let outgoing = outgoing.clone();
        async move {
            let Ok(d) = serde_json::to_string(&frame) else {
                return false;
            };
            outgoing.send(RelayOutbound::Data { c, d }).await.is_ok()
        }
    };
    let Some(mut cipher) = handshake(&mut incoming, &context, &send).await else {
        let _ = outgoing.send(RelayOutbound::Close { c }).await;
        return;
    };
    let (responses, mut response_rx) = mpsc::channel::<SecureMessage>(MAX_IN_FLIGHT_PER_PHONE);
    let in_flight = Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT_PER_PHONE));
    loop {
        tokio::select! {
            frame = incoming.recv() => {
                let Some(frame) = frame else { break };
                let Some(request) = open(&mut cipher, &frame) else { break };
                let SecureMessage::Req { id, .. } = &request else { break };
                let id = *id;
                if let Ok(permit) = Arc::clone(&in_flight).try_acquire_owned() {
                    let (context, responses) = (Arc::clone(&context), responses.clone());
                    tokio::spawn(async move {
                        let response = dispatch(&context, request).await;
                        drop(permit);
                        let _ = responses.send(response).await;
                    });
                } else {
                    let busy = error_response(id, 429, "relay_busy");
                    if !seal_and_send(&mut cipher, &busy, &send).await { break; }
                }
            }
            response = response_rx.recv() => {
                let Some(response) = response else { break };
                if !seal_and_send(&mut cipher, &response, &send).await { break; }
            }
        }
    }
    let _ = outgoing.send(RelayOutbound::Close { c }).await;
}

async fn handshake<F, Fut>(
    incoming: &mut mpsc::Receiver<String>,
    context: &Context,
    send: &F,
) -> Option<SessionCipher>
where
    F: Fn(InnerFrame) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let first = tokio::time::timeout(CONNECT_TIMEOUT, incoming.recv())
        .await
        .ok()??;
    let Ok(InnerFrame::Hello { v: 1, e, k }) = serde_json::from_str::<InnerFrame>(&first) else {
        send(InnerFrame::Error {
            code: "unsupported_protocol".into(),
        })
        .await;
        return None;
    };
    if URL_SAFE_NO_PAD.decode(k).ok().as_deref() != Some(context.identity.key_id().as_slice()) {
        // The phone pinned another identity (reset or wrong address): it must re-copy the address.
        send(InnerFrame::Error {
            code: "identity_mismatch".into(),
        })
        .await;
        return None;
    }
    let phone_key = URL_SAFE_NO_PAD.decode(e).ok()?;
    let (welcome, mut cipher) = crypto::accept(&context.identity, &phone_key).ok()?;
    if !send(InnerFrame::Welcome {
        e: URL_SAFE_NO_PAD.encode(welcome),
    })
    .await
    {
        return None;
    }
    seal_and_send(&mut cipher, &SecureMessage::Ready, send)
        .await
        .then_some(cipher)
}

fn open(cipher: &mut SessionCipher, frame: &str) -> Option<SecureMessage> {
    let InnerFrame::Sealed { d } = serde_json::from_str::<InnerFrame>(frame).ok()? else {
        return None;
    };
    let ciphertext = URL_SAFE_NO_PAD.decode(d).ok()?;
    let plaintext = cipher.open(&ciphertext).ok()?;
    serde_json::from_slice(&plaintext).ok()
}

async fn seal_and_send<F, Fut>(
    cipher: &mut SessionCipher,
    message: &SecureMessage,
    send: &F,
) -> bool
where
    F: Fn(InnerFrame) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let Ok(plaintext) = serde_json::to_vec(message).map(Zeroizing::new) else {
        return false;
    };
    let Ok(sealed) = cipher.seal(&plaintext) else {
        return false;
    };
    send(InnerFrame::Sealed {
        d: URL_SAFE_NO_PAD.encode(sealed),
    })
    .await
}

fn error_response(id: u32, status: u16, code: &str) -> SecureMessage {
    SecureMessage::Res {
        id,
        s: status,
        ct: Some("application/json".into()),
        b: serde_json::json!({ "error": { "code": code } }).to_string(),
        st: None,
        h: std::collections::BTreeMap::new(),
    }
}

fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 256
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte))
}

fn valid_path(path: &str) -> bool {
    path.starts_with("/v1/")
        && path.len() <= 2048
        && !path.starts_with("/v1/terminals/")
        && !path.contains("..")
        && !path.contains("//")
        && path
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'#' && byte != b'\\')
}

/// Runs one sealed request on the relay gateway branch.
async fn dispatch(context: &Context, request: SecureMessage) -> SecureMessage {
    let SecureMessage::Req {
        id,
        m,
        p,
        ct,
        tk,
        b,
    } = request
    else {
        return error_response(0, 400, "invalid_request");
    };
    let method = match m.as_str() {
        "GET" => Method::GET,
        "POST" => Method::POST,
        _ => return error_response(id, 405, "invalid_request"),
    };
    if !valid_path(&p) || tk.as_deref().is_some_and(|token| !valid_token(token)) {
        return error_response(id, 400, "invalid_request");
    }
    let mut builder = Request::builder()
        .method(method)
        .uri(&p)
        .header(header::HOST, &context.host)
        .header(header::ORIGIN, context.origin.clone());
    if let Some(content_type) = ct.filter(|value| value.len() <= 128) {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    if let Some(token) = tk {
        builder = builder.header(header::COOKIE, format!("{DEVICE_COOKIE}={token}"));
    }
    let Ok(request) = builder.body(Body::from(b.unwrap_or_default())) else {
        return error_response(id, 400, "invalid_request");
    };
    let Ok(response) = context.router.clone().oneshot(request).await;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let forwarded = FORWARDED_HEADERS
        .iter()
        .filter_map(|name| {
            let value = response.headers().get(*name)?.to_str().ok()?;
            (value.len() <= 256).then(|| ((*name).to_owned(), value.to_owned()))
        })
        .collect();
    let token = response
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(device_token);
    let Ok(body) = axum::body::to_bytes(response.into_body(), MAX_RESPONSE_BODY).await else {
        return error_response(id, 502, "relay_response_too_large");
    };
    let Ok(body) = String::from_utf8(body.to_vec()) else {
        return error_response(id, 502, "relay_response_invalid");
    };
    SecureMessage::Res {
        id,
        s: status,
        ct: content_type,
        b: body,
        st: token,
        h: forwarded,
    }
}

/// Extracts the device token from the gateway's `Set-Cookie`; `Max-Age=0` means cleared.
fn device_token(cookie: &str) -> Option<String> {
    let (pair, attributes) = cookie.split_once(';').unwrap_or((cookie, ""));
    let value = pair.trim().strip_prefix(DEVICE_COOKIE)?.strip_prefix('=')?;
    let cleared = attributes
        .split(';')
        .any(|attribute| attribute.trim().eq_ignore_ascii_case("Max-Age=0"));
    Some(if cleared {
        String::new()
    } else {
        value.to_owned()
    })
}

#[cfg(test)]
mod tests;
