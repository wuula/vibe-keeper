use std::sync::Arc;

use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message as ServerMessage, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use tokio::sync::{Mutex, mpsc};
use vibe_storage::Database;

use super::*;
use crate::{ManualClock, RemoteGateway, RemotePolicy, relay::crypto::PhoneHandshake};

const TOKEN: &str = "desktop-token-for-tests";
static ASSETS: [WebAsset; 2] = [
    WebAsset {
        path: "/index.html",
        bytes: b"<html>relay</html>",
        content_type: "text/html; charset=utf-8",
        gzip: false,
        immutable: false,
    },
    // ADR0520: `body{color:red}`, gzip-compressed at build time.
    WebAsset {
        path: "/assets/index-Ab12Cd34.css",
        bytes: b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff\x4b\xca\x4f\xa9\xac\x4e\xce\xcf\xc9\x2f\xb2\x2a\x4a\x4d\xa9\x05\x00\xbd\xa4\x4c\x03\x0f\x00\x00\x00",
        content_type: "text/css; charset=utf-8",
        gzip: true,
        immutable: true,
    },
];

/// Plays the user's Durable Object: accepts the desktop socket and lets the test act as phones.
struct FakeRelay {
    address: std::net::SocketAddr,
    sockets: mpsc::Receiver<WebSocket>,
}

async fn upgrade(
    State(sockets): State<Arc<Mutex<mpsc::Sender<WebSocket>>>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        != Some(&format!("Bearer {TOKEN}"))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    upgrade.on_upgrade(move |socket| async move {
        let _ = sockets.lock().await.send(socket).await;
    })
}

impl FakeRelay {
    async fn start() -> Self {
        let (sender, sockets) = mpsc::channel(4);
        let router = axum::Router::new()
            .route("/v1/relay/desktop", get(upgrade))
            .with_state(Arc::new(Mutex::new(sender)));
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { address, sockets }
    }

    fn origin(&self) -> String {
        format!("ws://{}", self.address)
    }
}

struct Desktop(WebSocket);

impl Desktop {
    async fn send(&mut self, frame: &RelayInbound) {
        self.0
            .send(ServerMessage::Text(
                serde_json::to_string(frame).unwrap().into(),
            ))
            .await
            .expect("send to desktop");
    }

    async fn recv(&mut self) -> RelayOutbound {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(10), self.0.recv())
                .await
                .expect("desktop frame in time")
                .expect("desktop socket open")
                .expect("desktop frame");
            if let ServerMessage::Text(text) = message {
                return serde_json::from_str(&text).expect("outbound frame");
            }
        }
    }

    async fn recv_inner(&mut self, phone: u32) -> InnerFrame {
        match self.recv().await {
            RelayOutbound::Data { c, d } if c == phone => serde_json::from_str(&d).expect("inner"),
            other => panic!("expected data for phone {phone}, got {other:?}"),
        }
    }
}

/// The gateway branch accepts exactly the relay's Host with an `https://` Origin.
fn gateway(host: &str) -> RemoteGateway {
    let mut policy = RemotePolicy::loopback(host, format!("https://{host}"));
    policy.enabled = true;
    policy.secure_cookie_hosts.insert(host.to_owned());
    RemoteGateway::new(
        Database::open_in_memory().expect("database"),
        policy,
        Arc::new(ManualClock::new(1_000)),
    )
    .expect("gateway")
}

async fn connected(
    relay: &mut FakeRelay,
    gateway: &RemoteGateway,
    identity: &RelayIdentity,
) -> (Desktop, watch::Receiver<RelayState>, watch::Sender<bool>) {
    let endpoint =
        RelayEndpoint::new(&relay.origin(), Zeroizing::new(TOKEN.into())).expect("endpoint");
    let client = RelayClient::new(endpoint, identity.clone(), gateway.router(), &ASSETS);
    let status = client.status();
    let (stop, shutdown) = watch::channel(false);
    tokio::spawn(client.run(shutdown));
    let socket = tokio::time::timeout(Duration::from_secs(10), relay.sockets.recv())
        .await
        .expect("desktop dials in time")
        .expect("desktop socket");
    (Desktop(socket), status, stop)
}

struct Phone {
    id: u32,
    cipher: SessionCipher,
    next: u32,
}

impl Phone {
    async fn connect(desktop: &mut Desktop, id: u32, pinned: &[u8]) -> Self {
        desktop.send(&RelayInbound::Open { c: id }).await;
        let handshake = PhoneHandshake::start(pinned).expect("phone");
        let hello = InnerFrame::Hello {
            v: 1,
            e: URL_SAFE_NO_PAD.encode(handshake.public_bytes()),
            k: URL_SAFE_NO_PAD.encode(handshake.pinned_key_id()),
        };
        desktop
            .send(&RelayInbound::Data {
                c: id,
                d: serde_json::to_string(&hello).unwrap(),
            })
            .await;
        let InnerFrame::Welcome { e } = desktop.recv_inner(id).await else {
            panic!("welcome")
        };
        let mut cipher = handshake
            .finish(&URL_SAFE_NO_PAD.decode(e).unwrap())
            .expect("finish");
        let InnerFrame::Sealed { d } = desktop.recv_inner(id).await else {
            panic!("ready")
        };
        let ready: SecureMessage = serde_json::from_slice(
            &cipher
                .open(&URL_SAFE_NO_PAD.decode(d).unwrap())
                .expect("ready opens"),
        )
        .expect("ready json");
        assert_eq!(ready, SecureMessage::Ready);
        Self {
            id,
            cipher,
            next: 1,
        }
    }

    async fn request(
        &mut self,
        desktop: &mut Desktop,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> (u16, serde_json::Value, Option<String>) {
        let id = self.next;
        self.next += 1;
        let request = SecureMessage::Req {
            id,
            m: method.into(),
            p: path.into(),
            ct: body.as_ref().map(|_| "application/json".into()),
            tk: token.map(str::to_owned),
            b: body.map(|value| value.to_string()),
        };
        let sealed = self
            .cipher
            .seal(&serde_json::to_vec(&request).unwrap())
            .unwrap();
        let frame = InnerFrame::Sealed {
            d: URL_SAFE_NO_PAD.encode(sealed),
        };
        desktop
            .send(&RelayInbound::Data {
                c: self.id,
                d: serde_json::to_string(&frame).unwrap(),
            })
            .await;
        let InnerFrame::Sealed { d } = desktop.recv_inner(self.id).await else {
            panic!("sealed")
        };
        let opened = self
            .cipher
            .open(&URL_SAFE_NO_PAD.decode(d).unwrap())
            .expect("response opens");
        let SecureMessage::Res {
            id: answered,
            s,
            b,
            st,
            ..
        } = serde_json::from_slice(&opened).unwrap()
        else {
            panic!("response")
        };
        assert_eq!(answered, id);
        (
            s,
            serde_json::from_str(&b).unwrap_or(serde_json::Value::Null),
            st,
        )
    }
}

#[tokio::test]
async fn wrong_desktop_token_reports_unauthorized() {
    let relay = FakeRelay::start().await;
    let endpoint = RelayEndpoint::new(&relay.origin(), Zeroizing::new("wrong".into())).unwrap();
    let client = RelayClient::new(
        endpoint,
        RelayIdentity::generate().unwrap(),
        gateway("relay.example.com").router(),
        &ASSETS,
    );
    let mut status = client.status();
    let (_stop, shutdown) = watch::channel(false);
    tokio::spawn(client.run(shutdown));
    tokio::time::timeout(
        Duration::from_secs(10),
        status.wait_for(|state| *state == RelayState::Unauthorized),
    )
    .await
    .expect("unauthorized in time")
    .expect("status");
}

#[test]
fn endpoints_require_wss_except_loopback_tests() {
    let token = || Zeroizing::new("t".to_owned());
    assert_eq!(
        RelayEndpoint::new("wss://vibe-keeper-relay.example.workers.dev", token())
            .unwrap()
            .host(),
        "vibe-keeper-relay.example.workers.dev"
    );
    for invalid in [
        "ws://relay.example.com",
        "https://relay.example.com",
        "wss://relay.example.com/path",
        "wss://user@relay.example.com",
        "wss://",
    ] {
        assert!(RelayEndpoint::new(invalid, token()).is_err(), "{invalid}");
    }
    assert!(RelayEndpoint::new("ws://127.0.0.1:9", token()).is_ok());
    assert!(RelayEndpoint::new("wss://relay.example.com", Zeroizing::new(String::new())).is_err());
    assert_eq!(
        device_token("vibe_device=abc; HttpOnly; Max-Age=60").as_deref(),
        Some("abc")
    );
    assert_eq!(
        device_token("vibe_device=; HttpOnly; Max-Age=0").as_deref(),
        Some("")
    );
    assert_eq!(device_token("other=abc"), None);
}

#[tokio::test]
async fn assets_and_mismatched_identities_never_open_a_session() {
    let mut relay = FakeRelay::start().await;
    let gateway = gateway(&relay.address.to_string());
    let identity = RelayIdentity::generate().unwrap();
    let (mut desktop, mut status, _stop) = connected(&mut relay, &gateway, &identity).await;
    status
        .wait_for(|state| *state == RelayState::Connected)
        .await
        .unwrap();
    // Public assets come from the Service's compiled web build only.
    desktop
        .send(&RelayInbound::Asset {
            r: 7,
            p: "/remote".into(),
            g: true,
        })
        .await;
    let RelayOutbound::Asset {
        r: 7,
        s: 200,
        ct,
        b,
        e: None,
        i: false,
    } = desktop.recv().await
    else {
        panic!("asset")
    };
    assert_eq!(ct.as_deref(), Some("text/html; charset=utf-8"));
    assert_eq!(STANDARD.decode(b).unwrap(), b"<html>relay</html>");
    // ADR0520: a hashed asset is sent compressed and cacheable only to a gzip-capable Worker;
    // an older Worker (no `g`) receives the original bytes.
    for (request, accepts) in [(9, true), (10, false)] {
        desktop
            .send(&RelayInbound::Asset {
                r: request,
                p: "/assets/index-Ab12Cd34.css".into(),
                g: accepts,
            })
            .await;
        let RelayOutbound::Asset {
            s: 200, b, e, i, ..
        } = desktop.recv().await
        else {
            panic!("compressed asset")
        };
        assert!(i);
        let bytes = STANDARD.decode(b).unwrap();
        if accepts {
            assert_eq!(e.as_deref(), Some("gzip"));
            assert_eq!(bytes, ASSETS[1].bytes);
        } else {
            assert_eq!(e, None);
            assert_eq!(bytes, b"body{color:red}");
        }
    }
    desktop
        .send(&RelayInbound::Asset {
            r: 8,
            p: "/../secret".into(),
            g: false,
        })
        .await;
    assert!(matches!(
        desktop.recv().await,
        RelayOutbound::Asset { r: 8, s: 404, .. }
    ));

    // A phone pinned to another identity is refused before any session exists.
    let other = RelayIdentity::generate().unwrap();
    desktop.send(&RelayInbound::Open { c: 1 }).await;
    let handshake = PhoneHandshake::start(&other.public_bytes()).unwrap();
    let hello = InnerFrame::Hello {
        v: 1,
        e: URL_SAFE_NO_PAD.encode(handshake.public_bytes()),
        k: URL_SAFE_NO_PAD.encode(handshake.pinned_key_id()),
    };
    desktop
        .send(&RelayInbound::Data {
            c: 1,
            d: serde_json::to_string(&hello).unwrap(),
        })
        .await;
    assert_eq!(
        desktop.recv_inner(1).await,
        InnerFrame::Error {
            code: "identity_mismatch".into()
        }
    );
    assert_eq!(desktop.recv().await, RelayOutbound::Close { c: 1 });
}

#[tokio::test]
async fn sealed_requests_reuse_gateway_pairing_device_auth_and_logout() {
    let mut relay = FakeRelay::start().await;
    let gateway = gateway(&relay.address.to_string());
    let identity = RelayIdentity::generate().unwrap();
    let (mut desktop, mut status, _stop) = connected(&mut relay, &gateway, &identity).await;
    status
        .wait_for(|state| *state == RelayState::Connected)
        .await
        .unwrap();

    let mut phone = Phone::connect(&mut desktop, 2, &identity.public_bytes()).await;
    let (status_code, body, _) = phone
        .request(&mut desktop, "GET", "/v1/status", None, None)
        .await;
    assert_eq!(status_code, 200);
    assert_eq!(body["enabled"], true);
    let (unauthenticated, _, _) = phone
        .request(&mut desktop, "GET", "/v1/devices", None, None)
        .await;
    assert_eq!(unauthenticated, 401);

    let code = gateway.issue_pairing_code().expect("code");
    let (paired, body, token) = phone
        .request(
            &mut desktop,
            "POST",
            "/v1/pair",
            None,
            Some(
                serde_json::json!({ "code": code.expose_secret(), "display_name": "Relay phone" }),
            ),
        )
        .await;
    assert_eq!(paired, 200);
    assert_eq!(body["display_name"], "Relay phone");
    // Relay pairings are not plaintext HTTP: they keep the 90-day lifetime.
    assert_eq!(body["expires_at_ms"], 1_000 + 90 * 24 * 60 * 60 * 1000_i64);
    let token = token
        .filter(|token| !token.is_empty())
        .expect("device token in sealed response");
    let (devices, body, _) = phone
        .request(&mut desktop, "GET", "/v1/devices", Some(&token), None)
        .await;
    assert_eq!(devices, 200);
    assert_eq!(body.as_array().map(Vec::len), Some(1));

    let (terminal, _, _) = phone
        .request(
            &mut desktop,
            "GET",
            "/v1/terminals/x/stream",
            Some(&token),
            None,
        )
        .await;
    assert_eq!(terminal, 400);
    let (logout, _, cleared) = phone
        .request(
            &mut desktop,
            "POST",
            "/v1/logout",
            Some(&token),
            Some(serde_json::json!({})),
        )
        .await;
    assert_eq!(logout, 204);
    assert_eq!(cleared.as_deref(), Some(""));
    let (revoked, _, _) = phone
        .request(&mut desktop, "GET", "/v1/devices", Some(&token), None)
        .await;
    assert_eq!(revoked, 401);

    // A frame the phone did not seal ends that phone's session.
    let forged = InnerFrame::Sealed {
        d: URL_SAFE_NO_PAD.encode([0u8; 40]),
    };
    desktop
        .send(&RelayInbound::Data {
            c: 2,
            d: serde_json::to_string(&forged).unwrap(),
        })
        .await;
    assert_eq!(desktop.recv().await, RelayOutbound::Close { c: 2 });
}

/// ADR0385: the relay can reach `workers.dev` through an HTTP proxy with `CONNECT`.
#[tokio::test]
async fn http_proxy_tunnel_requires_a_200_answer() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn proxy(
        answer: &'static [u8],
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 512];
            let read = stream.read(&mut request).await.unwrap();
            stream.write_all(answer).await.unwrap();
            String::from_utf8_lossy(&request[..read]).into_owned()
        });
        (address, task)
    }
    let (address, request) = proxy(b"HTTP/1.1 200 Connection established\r\n\r\n").await;
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    assert!(
        proxy_tunnel(stream, "relay.example.com:443", Some("Basic dTpw"))
            .await
            .is_ok()
    );
    let sent = request.await.unwrap();
    assert!(
        sent.starts_with("CONNECT relay.example.com:443 HTTP/1.1\r\n"),
        "{sent}"
    );
    assert!(sent.contains("Proxy-Authorization: Basic dTpw\r\n"));
    let (address, _) = proxy(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n").await;
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    assert!(
        proxy_tunnel(stream, "relay.example.com:443", None)
            .await
            .is_err()
    );
}

/// Only allow-listed response headers reach the phone; the device token travels as `st`.
#[tokio::test]
async fn dispatch_forwards_only_allow_listed_headers() {
    let router = axum::Router::new().route(
        "/v1/scope",
        get(|| async {
            (
                [
                    ("x-vibe-device-scope", "device-1"),
                    ("x-internal", "hidden"),
                    ("set-cookie", "vibe_device=tok; HttpOnly; Max-Age=60"),
                ],
                "{}",
            )
        }),
    );
    let context = Context {
        identity: RelayIdentity::generate().unwrap(),
        router,
        assets: &ASSETS,
        host: "relay.example.com".into(),
        origin: HeaderValue::from_static("https://relay.example.com"),
    };
    let response = dispatch(
        &context,
        SecureMessage::Req {
            id: 9,
            m: "GET".into(),
            p: "/v1/scope".into(),
            ct: None,
            tk: None,
            b: None,
        },
    )
    .await;
    let SecureMessage::Res {
        id: 9,
        s: 200,
        st,
        h,
        ..
    } = response
    else {
        panic!("response")
    };
    assert_eq!(st.as_deref(), Some("tok"));
    assert_eq!(h.len(), 1);
    assert_eq!(
        h.get("x-vibe-device-scope").map(String::as_str),
        Some("device-1")
    );
}

const FAST: Timing = Timing {
    keepalive: Duration::from_millis(50),
    idle: Duration::from_millis(400),
    probe: Duration::from_millis(100),
    watch: Duration::from_millis(20),
};

/// ADR0576: a relay that accepts the socket but never answers pings must not look connected.
#[tokio::test]
async fn silent_connections_are_replaced() {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let origin = format!("ws://{}", listener.local_addr().unwrap());
    let endpoint = RelayEndpoint::new(&origin, Zeroizing::new(TOKEN.into())).unwrap();
    let mut client = RelayClient::new(
        endpoint,
        RelayIdentity::generate().unwrap(),
        gateway("relay.example.com").router(),
        &ASSETS,
    );
    client.timing = FAST;
    let (_stop, shutdown) = watch::channel(false);
    tokio::spawn(client.run(shutdown));
    let mut held = Vec::new();
    for _ in 0..2 {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("desktop redials in time")
            .unwrap();
        // Never polled again: no pong and no close, like a half-open connection.
        held.push(tokio_tungstenite::accept_async(stream).await.unwrap());
    }
}

/// An idle but healthy connection survives on pongs alone.
#[tokio::test]
async fn answered_pings_keep_an_idle_connection() {
    let mut relay = FakeRelay::start().await;
    let endpoint = RelayEndpoint::new(&relay.origin(), Zeroizing::new(TOKEN.into())).unwrap();
    let mut client = RelayClient::new(
        endpoint,
        RelayIdentity::generate().unwrap(),
        gateway("relay.example.com").router(),
        &ASSETS,
    );
    client.timing = FAST;
    let (_stop, shutdown) = watch::channel(false);
    tokio::spawn(client.run(shutdown));
    let mut socket = tokio::time::timeout(Duration::from_secs(10), relay.sockets.recv())
        .await
        .unwrap()
        .unwrap();
    let ended = tokio::time::timeout(FAST.idle * 4, async {
        while let Some(Ok(message)) = socket.recv().await {
            if matches!(message, ServerMessage::Close(_)) {
                break;
            }
        }
    })
    .await;
    assert!(ended.is_err(), "healthy connection was dropped");
}

/// After sleep the connection is probed at once, and a stuck writer cannot delay the redial.
#[tokio::test]
async fn waking_probes_the_connection_without_waiting_for_the_idle_limit() {
    let timing = Timing {
        idle: Duration::from_secs(600),
        ..FAST
    };
    let (near, _far) = tokio::io::duplex(1);
    let socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
        near,
        tungstenite::protocol::Role::Client,
        None,
    )
    .await;
    let context = Arc::new(Context {
        identity: RelayIdentity::generate().unwrap(),
        router: Router::new(),
        assets: &ASSETS,
        host: "relay.example.com".into(),
        origin: HeaderValue::from_static("https://relay.example.com"),
    });
    let mut host = HostWatch::new(timing.watch);
    // The next tick sees a different local address, as after waking on another network.
    host.route = Some(Ipv4Addr::new(203, 0, 113, 7).into());
    tokio::time::timeout(
        Duration::from_secs(10),
        serve(socket, context, timing, &mut host),
    )
    .await
    .expect("dead connection is given up after the probe");
}

#[tokio::test]
async fn host_watch_reports_sleep_and_network_changes_only() {
    let every = Duration::from_millis(20);
    let mut host = HostWatch::new(every);
    let quiet = Duration::from_millis(200);
    assert!(tokio::time::timeout(quiet, host.changed()).await.is_err());
    host.last = SystemTime::now() - Duration::from_secs(60);
    assert!(tokio::time::timeout(quiet, host.changed()).await.is_ok());
    host.route = Some(Ipv4Addr::new(203, 0, 113, 7).into());
    assert!(tokio::time::timeout(quiet, host.changed()).await.is_ok());
    assert!(tokio::time::timeout(quiet, host.changed()).await.is_err());
}
