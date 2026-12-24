//! Side-client for an existing native daemon. The proxy is a byte transport, not an engine.
use std::{
    collections::HashMap,
    pin::Pin,
    process::Stdio,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    process::{ChildStdin, ChildStdout},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use uuid::Uuid;

use crate::CodexAdapter;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_PENDING: usize = 64;
const MAX_REQUEST_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LiveCodexError {
    #[error("existing native connection unavailable")]
    Unavailable,
    #[error("native connection lost; reconcile before another action")]
    Disconnected,
    #[error("native operation outcome is unknown")]
    OutcomeUnknown,
    #[error("native request rejected")]
    Rejected,
    #[error("native response or identity is incompatible")]
    Incompatible,
    #[error("native request is no longer pending")]
    StaleRequest,
}

/// Sensitive request content is deliberately excluded from Debug and persistence.
#[derive(Clone)]
pub struct NativePendingRequest {
    pub id: Uuid,
    pub thread_id: String,
    pub method: String,
    pub params: Value,
    pub submitted: bool,
    pub(super) native_id: Value,
}

#[derive(Default)]
struct State {
    connected: bool,
    revision: u64,
    pending: Vec<NativePendingRequest>,
    file_details: HashMap<Uuid, Value>,
    asynchronous: crate::codex_async::AsyncQuestions,
}

impl State {
    fn disconnect(&mut self) {
        self.connected = false;
        self.pending.clear();
        self.file_details.clear();
        self.revision = self.revision.saturating_add(1);
    }

    fn receive(&mut self, message: &Value) -> Result<(), LiveCodexError> {
        self.asynchronous.receive(&mut self.pending, message)?;
        self.revision = self.revision.saturating_add(1);
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let params = &message["params"];
        if method == "serverRequest/resolved" {
            self.pending.retain(|request| {
                request.native_id != params["requestId"]
                    || params["threadId"].as_str() != Some(request.thread_id.as_str())
            });
            self.file_details
                .retain(|id, _| self.pending.iter().any(|request| request.id == *id));
        } else if supported_request(method) && message.get("id").is_some() {
            let id = &message["id"];
            let thread = params["threadId"]
                .as_str()
                .ok_or(LiveCodexError::Incompatible)?;
            if !id.is_string() && !id.is_i64() {
                return Err(LiveCodexError::Incompatible);
            }
            if let Some(request) = self.pending.iter().find(|request| request.native_id == *id) {
                // A same-connection resume may replay a still-pending callback. Preserve its
                // identity and submitted flag; a changed payload under that ID is incompatible.
                return if request.method == method && request.params == *params {
                    Ok(())
                } else {
                    Err(LiveCodexError::Incompatible)
                };
            }
            if self.pending.len() >= MAX_PENDING || params.to_string().len() > MAX_REQUEST_BYTES {
                return Err(LiveCodexError::Incompatible);
            }
            self.pending.push(NativePendingRequest {
                id: Uuid::new_v4(),
                thread_id: thread.to_owned(),
                method: method.to_owned(),
                params: params.clone(),
                submitted: false,
                native_id: id.clone(),
            });
        }
        // Unknown requests are intentionally not answered: an error could consume the TUI callback.
        Ok(())
    }
}

fn supported_request(method: &str) -> bool {
    matches!(
        method,
        "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval"
            | "item/tool/requestUserInput"
    )
}

type Reply = oneshot::Sender<Result<Value, LiveCodexError>>;
enum Command {
    Request {
        method: String,
        params: Value,
        reply: Reply,
        deadline: Instant,
    },
    Notify {
        method: String,
        reply: Reply,
        deadline: Instant,
    },
    Answer {
        id: Uuid,
        thread: String,
        result: Value,
        reply: Reply,
        deadline: Instant,
    },
}

/// One connection generation. Reconnection creates a new instance and new pending request IDs.
pub struct LiveCodex {
    state: Arc<Mutex<State>>,
    commands: mpsc::Sender<Command>,
    task: JoinHandle<()>,
}

impl LiveCodex {
    /// Connects only to an already running native daemon. Never invokes daemon start/restart.
    ///
    /// # Errors
    /// Returns unavailable for a missing endpoint, or incompatible for an unverified native home.
    pub async fn connect(adapter: &CodexAdapter) -> Result<Self, LiveCodexError> {
        Self::connect_socket(adapter, None).await
    }

    /// Connects only to the exact attested owned engine, with no default-daemon fallback.
    /// # Errors
    /// Rejects changed process/socket/Home evidence before and after native initialization.
    pub async fn connect_owned(
        adapter: &CodexAdapter,
        runtime: &vibe_protocol::HostCodexRuntimeIdentity,
    ) -> Result<Self, LiveCodexError> {
        vibe_platform::validate_owned_codex_endpoint(runtime)
            .map_err(|_| LiveCodexError::Unavailable)?;
        let path = runtime
            .endpoint
            .strip_prefix("unix://")
            .ok_or(LiveCodexError::Incompatible)?;
        let client = Self::connect_socket(adapter, Some(path)).await?;
        vibe_platform::validate_owned_codex_endpoint(runtime)
            .map_err(|_| LiveCodexError::Unavailable)?;
        Ok(client)
    }

    async fn connect_socket(
        adapter: &CodexAdapter,
        socket_path: Option<&str>,
    ) -> Result<Self, LiveCodexError> {
        let mut command = tokio::process::Command::new(adapter.executable());
        command.args(["app-server", "proxy"]);
        if let Some(path) = socket_path {
            command.args(["--sock", path]);
        }
        command
            .env("CODEX_HOME", adapter.home())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        vibe_platform::configure_background_command(command.as_std_mut());
        let mut child = command.spawn().map_err(|_| LiveCodexError::Unavailable)?;
        let io = ProxyIo {
            input: child.stdin.take().ok_or(LiveCodexError::Unavailable)?,
            output: child.stdout.take().ok_or(LiveCodexError::Unavailable)?,
        };
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME))
            .max_frame_size(Some(MAX_FRAME));
        let (socket, _) = timeout(
            TIMEOUT,
            tokio_tungstenite::client_async_with_config("ws://localhost/", io, Some(config)),
        )
        .await
        .map_err(|_| LiveCodexError::Unavailable)?
        .map_err(|_| LiveCodexError::Unavailable)?;
        let state = Arc::new(Mutex::new(State {
            connected: true,
            ..State::default()
        }));
        let (commands, receiver) = mpsc::channel(32);
        let actor_state = Arc::clone(&state);
        let task = tokio::spawn(async move {
            run_actor(socket, receiver, &actor_state).await;
            let _ = child.kill().await;
            let _ = child.wait().await;
        });
        let client = Self {
            state,
            commands,
            task,
        };
        let initialized = client
            .call(
                "initialize",
                json!({"clientInfo": {"name": "vibe_keeper_native",
            "version": env!("CARGO_PKG_VERSION")}, "capabilities": {"experimentalApi": true}}),
            )
            .await?;
        if !initialized["userAgent"].is_string() {
            return Err(LiveCodexError::Incompatible);
        }
        let reported = initialized["codexHome"]
            .as_str()
            .ok_or(LiveCodexError::Incompatible)?;
        if std::fs::canonicalize(reported).ok().as_deref() != Some(adapter.home()) {
            return Err(LiveCodexError::Incompatible);
        }
        let (reply, receiver) = oneshot::channel();
        client
            .commands
            .try_send(Command::Notify {
                method: "initialized".to_owned(),
                reply,
                deadline: Instant::now() + TIMEOUT,
            })
            .map_err(|_| LiveCodexError::Unavailable)?;
        await_reply(receiver).await?;
        Ok(client)
    }

    /// Sends one RPC without retries; callers must persist intent before mutations.
    ///
    /// # Errors
    /// Transport timeouts and disconnects do not prove whether a mutation executed.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, LiveCodexError> {
        if params.to_string().len() > MAX_FRAME {
            return Err(LiveCodexError::Incompatible);
        }
        let (reply, receiver) = oneshot::channel();
        self.commands
            .try_send(Command::Request {
                method: method.to_owned(),
                params,
                reply,
                deadline: Instant::now() + TIMEOUT,
            })
            .map_err(|_| LiveCodexError::Unavailable)?;
        await_reply(receiver).await
    }

    /// Returns an in-memory snapshot; never treats stale requests as actionable.
    ///
    /// # Errors
    /// Returns disconnected when this connection generation is no longer live.
    pub fn pending(
        &self,
        thread: &str,
    ) -> Result<(u64, Vec<NativePendingRequest>), LiveCodexError> {
        let state = self
            .state
            .lock()
            .map_err(|_| LiveCodexError::Disconnected)?;
        if !state.connected {
            return Err(LiveCodexError::Disconnected);
        }
        Ok((
            state.revision,
            state
                .pending
                .iter()
                .filter(|request| request.thread_id == thread)
                .cloned()
                .collect(),
        ))
    }

    /// Reconciles async questions using stable paginated IDs, not resume's transient item IDs.
    /// # Errors
    /// Rejects oversized history, inconsistent identities, or unavailable native pagination.
    pub async fn refresh_async_questions(&self, thread: &str) -> Result<(), LiveCodexError> {
        let revision = self
            .state
            .lock()
            .map_err(|_| LiveCodexError::Disconnected)?
            .asynchronous
            .revision;
        let turns = self
            .call(
                "thread/turns/list",
                json!({"threadId":thread,"limit":1,"sortDirection":"desc","itemsView":"notLoaded"}),
            )
            .await?;
        let data = turns["data"]
            .as_array()
            .ok_or(LiveCodexError::Incompatible)?;
        let turn = data
            .first()
            .filter(|t| t["status"] == "inProgress")
            .and_then(|t| t["id"].as_str());
        let mut entries = Vec::new();
        if let Some(turn) = turn {
            let mut cursor = Value::Null;
            let mut bytes = 0;
            for page_index in 0..8 {
                let page = self
                    .call(
                        "thread/items/list",
                        json!({"threadId":thread,"turnId":turn,"limit":256,"sortDirection":"asc","cursor":cursor}),
                    )
                    .await?;
                bytes += page.to_string().len();
                let items = page["data"]
                    .as_array()
                    .ok_or(LiveCodexError::Incompatible)?;
                if items.len() > 256 || bytes > 4 * 1024 * 1024 {
                    return Err(LiveCodexError::Incompatible);
                }
                entries.extend(items.iter().cloned());
                if page["nextCursor"].is_null() {
                    break;
                }
                if page_index == 7
                    || !page["nextCursor"].is_string()
                    || page["nextCursor"] == cursor
                {
                    return Err(LiveCodexError::Incompatible);
                }
                cursor = page["nextCursor"].clone();
            }
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| LiveCodexError::Disconnected)?;
        if !state.connected {
            return Err(LiveCodexError::Disconnected);
        }
        // A native completion or answer observed during the read takes precedence over its snapshot.
        if state.asynchronous.revision == revision {
            let State {
                asynchronous,
                pending,
                ..
            } = &mut *state;
            asynchronous.hydrate(pending, thread, turn, &entries)?;
        }
        Ok(())
    }

    /// Submits a candidate answer; native resolution or an observed message reply withdraws it.
    ///
    /// # Errors
    /// Rejects missing, already-submitted or different-thread requests before writing.
    pub async fn respond(
        &self,
        id: Uuid,
        thread: &str,
        result: Value,
    ) -> Result<(), LiveCodexError> {
        if result.to_string().len() > MAX_REQUEST_BYTES {
            return Err(LiveCodexError::Incompatible);
        }
        let (reply, receiver) = oneshot::channel();
        self.commands
            .try_send(Command::Answer {
                id,
                thread: thread.to_owned(),
                result,
                reply,
                deadline: Instant::now() + TIMEOUT,
            })
            .map_err(|_| LiveCodexError::Unavailable)?;
        await_reply(receiver).await.map(|_| ())
    }

    /// Reads the exact pending file item's live changes. Persisted history excludes an approval
    /// that has not run yet. Cache only for the lifetime of this native callback.
    /// # Errors
    /// Fails closed if the callback, loaded thread, turn, item or bounded changes cannot be verified.
    pub async fn file_changes(&self, id: Uuid, thread: &str) -> Result<Value, LiveCodexError> {
        let (_, requests) = self.pending(thread)?;
        let request = requests
            .iter()
            .find(|r| r.id == id && r.method == "item/fileChange/requestApproval")
            .ok_or(LiveCodexError::StaleRequest)?;
        if let Some(changes) = self
            .state
            .lock()
            .map_err(|_| LiveCodexError::Disconnected)?
            .file_details
            .get(&id)
            .cloned()
        {
            return Ok(changes);
        }
        let loaded = self.call("thread/loaded/list", json!({})).await?;
        if !loaded["data"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(thread)))
        {
            return Err(LiveCodexError::StaleRequest);
        }
        let live = self
            .call(
                "thread/resume",
                json!({"threadId":thread, "excludeTurns":false}),
            )
            .await?;
        if live["thread"]["id"].as_str() != Some(thread) {
            return Err(LiveCodexError::Incompatible);
        }
        let turn = live["thread"]["turns"]
            .as_array()
            .and_then(|turns| turns.iter().find(|t| t["id"] == request.params["turnId"]))
            .ok_or(LiveCodexError::Incompatible)?;
        let item = turn["items"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|i| i["id"] == request.params["itemId"] && i["type"] == "fileChange")
            })
            .ok_or(LiveCodexError::Incompatible)?;
        let changes = item
            .get("changes")
            .filter(|v| v.is_array() && v.to_string().len() <= MAX_REQUEST_BYTES)
            .ok_or(LiveCodexError::Incompatible)?
            .clone();
        let mut state = self
            .state
            .lock()
            .map_err(|_| LiveCodexError::Disconnected)?;
        if !state.connected || !state.pending.iter().any(|r| r.id == id) {
            return Err(LiveCodexError::StaleRequest);
        }
        state.file_details.insert(id, changes.clone());
        Ok(changes)
    }
}

async fn await_reply(
    receiver: oneshot::Receiver<Result<Value, LiveCodexError>>,
) -> Result<Value, LiveCodexError> {
    timeout(TIMEOUT, receiver)
        .await
        .map_err(|_| LiveCodexError::OutcomeUnknown)?
        .map_err(|_| LiveCodexError::OutcomeUnknown)?
}

impl Drop for LiveCodex {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.disconnect();
        }
        self.task.abort();
    }
}

async fn run_actor<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: WebSocketStream<S>,
    mut receiver: mpsc::Receiver<Command>,
    state: &Mutex<State>,
) {
    let mut waiting: HashMap<String, Reply> = HashMap::new();
    loop {
        tokio::select! {
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(message) = serde_json::from_str::<Value>(&text) else { break; };
                        if message.get("method").is_none() {
                            if let Some(reply) = message["id"].as_str().and_then(|id| waiting.remove(id)) {
                                let result = if message.get("error").is_some() { Err(LiveCodexError::Rejected) }
                                    else { message.get("result").cloned().ok_or(LiveCodexError::Incompatible) };
                                let _ = reply.send(result);
                            }
                        } else if state.lock().map_or(true, |mut state| state.receive(&message).is_err()) { break; }
                    }
                    Some(Ok(Message::Ping(_))) => { if !matches!(timeout(TIMEOUT, socket.flush()).await, Ok(Ok(()))) { break; } }
                    Some(Ok(Message::Pong(_))) => {}
                    _ => break,
                }
            }
            command = receiver.recv() => {
                let Some(command) = command else { break; };
                if !dispatch(&mut socket, command, &mut waiting, state).await { break; }
            }
        }
        waiting.retain(|_, reply| !reply.is_closed());
    }
    if let Ok(mut state) = state.lock() {
        state.disconnect();
    }
    for (_, reply) in waiting {
        let _ = reply.send(Err(LiveCodexError::OutcomeUnknown));
    }
}

async fn dispatch<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    command: Command,
    waiting: &mut HashMap<String, Reply>,
    state: &Mutex<State>,
) -> bool {
    let (message, reply, deadline, request_id) = match command {
        Command::Request {
            method,
            params,
            reply,
            deadline,
        } => {
            if waiting.len() >= 64 {
                let _ = reply.send(Err(LiveCodexError::Unavailable));
                return true;
            }
            let id = Uuid::new_v4().to_string();
            (
                json!({"id": id, "method": method, "params": params}),
                reply,
                deadline,
                Some(id),
            )
        }
        Command::Notify {
            method,
            reply,
            deadline,
        } => (json!({"method": method}), reply, deadline, None),
        Command::Answer {
            id,
            thread,
            result,
            reply,
            deadline,
        } => {
            if deadline <= Instant::now() || reply.is_closed() {
                return true;
            }
            if waiting.len() >= MAX_PENDING {
                let _ = reply.send(Err(LiveCodexError::Unavailable));
                return true;
            }
            let request = state.lock().ok().and_then(|mut state| {
                let request = state.pending.iter_mut().find(|request| {
                    request.id == id && request.thread_id == thread && !request.submitted
                })?;
                request.submitted = true;
                Some(request.clone())
            });
            let Some(request) = request else {
                let _ = reply.send(Err(LiveCodexError::StaleRequest));
                return true;
            };
            if request.method == crate::codex_async::ASYNC_METHOD {
                let params = match crate::codex_async::steer(&request, &result) {
                    Ok(params) => params,
                    Err(error) => {
                        let _ = reply.send(Err(error));
                        return true;
                    }
                };
                let rpc_id = Uuid::new_v4().to_string();
                (
                    json!({"id":rpc_id,"method":"turn/steer","params":params}),
                    reply,
                    deadline,
                    Some(rpc_id),
                )
            } else {
                (
                    json!({"id": request.native_id, "result": result}),
                    reply,
                    deadline,
                    None,
                )
            }
        }
    };
    if deadline <= Instant::now() || reply.is_closed() {
        return true;
    }
    if !matches!(
        timeout(
            deadline.saturating_duration_since(Instant::now()),
            socket.send(Message::Text(message.to_string().into()))
        )
        .await,
        Ok(Ok(()))
    ) {
        let _ = reply.send(Err(LiveCodexError::OutcomeUnknown));
        return false;
    }
    if let Some(id) = request_id {
        waiting.insert(id, reply);
    } else {
        let _ = reply.send(Ok(Value::Null));
    }
    true
}

struct ProxyIo {
    input: ChildStdin,
    output: ChildStdout,
}
impl AsyncRead for ProxyIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.output).poll_read(cx, buffer)
    }
}
impl AsyncWrite for ProxyIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.input).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.input).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.input).poll_shutdown(cx)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) async fn pair() -> (LiveCodex, WebSocketStream<tokio::io::DuplexStream>) {
        let (left, right) = tokio::io::duplex(256 * 1024);
        let (client, server) = tokio::join!(
            tokio_tungstenite::client_async("ws://localhost/", left),
            tokio_tungstenite::accept_async(right)
        );
        let (socket, _) = client.expect("client handshake");
        let state = Arc::new(Mutex::new(State {
            connected: true,
            ..State::default()
        }));
        let (commands, receiver) = mpsc::channel(32);
        let shared = Arc::clone(&state);
        let task = tokio::spawn(async move {
            run_actor(socket, receiver, &shared).await;
        });
        (
            LiveCodex {
                state,
                commands,
                task,
            },
            server.expect("server handshake"),
        )
    }

    pub(crate) async fn send(
        server: &mut WebSocketStream<tokio::io::DuplexStream>,
        message: Value,
    ) {
        server
            .send(Message::Text(message.to_string().into()))
            .await
            .expect("send");
    }

    pub(crate) async fn read(server: &mut WebSocketStream<tokio::io::DuplexStream>) -> Value {
        let text = server
            .next()
            .await
            .expect("frame")
            .expect("valid frame")
            .into_text()
            .expect("text");
        serde_json::from_str(&text).expect("JSON")
    }

    fn question() -> Value {
        json!({"id": 7, "method": "item/tool/requestUserInput", "params": {"threadId": "thread-a",
            "turnId": "turn-a", "itemId": "item-a", "questions": []}})
    }

    #[tokio::test]
    async fn async_pagination_uses_stable_ids_and_steer_waits_for_ack() {
        let (client, mut server) = pair().await;
        let remote = tokio::spawn(async move {
            let turns = read(&mut server).await;
            assert_eq!(turns["method"], "thread/turns/list");
            send(
                &mut server,
                json!({"id":turns["id"],"result":{"data":[{"id":"turn-a","status":"inProgress"}]}}),
            )
            .await;
            let first = read(&mut server).await;
            assert_eq!(first["method"], "thread/items/list");
            send(&mut server, json!({"id":first["id"],"result":{"data":[{"turnId":"turn-a","item":{
                "type":"agentMessage","id":"stable-call","delivery":"async","questions":[{"title":"Color?","options":["Green"]}]
            }}],"nextCursor":"page-2"}})).await;
            let second = read(&mut server).await;
            assert_eq!(second["params"]["cursor"], "page-2");
            send(
                &mut server,
                json!({"id":second["id"],"result":{"data":[],"nextCursor":null}}),
            )
            .await;
            server
        });
        client.refresh_async_questions("thread-a").await.unwrap();
        let mut server = remote.await.unwrap();
        let request = client.pending("thread-a").unwrap().1.remove(0);
        let key = request.params["questionItemId"].as_str().unwrap();
        assert_eq!(key, "[\"request_user_input_async\",\"stable-call\",0]");
        let result = json!({"answers":{key:{"answers":["Green"]}}});
        let client = Arc::new(client);
        let submitting = Arc::clone(&client);
        let answer =
            tokio::spawn(async move { submitting.respond(request.id, "thread-a", result).await });
        let rpc = read(&mut server).await;
        assert_eq!(rpc["method"], "turn/steer");
        assert_eq!(rpc["params"]["expectedTurnId"], "turn-a");
        assert!(!answer.is_finished(), "writing a frame is not a native ACK");
        send(
            &mut server,
            json!({"id":rpc["id"],"result":{"turnId":"turn-a"}}),
        )
        .await;
        answer.await.unwrap().unwrap();
        assert!(client.pending("thread-a").unwrap().1[0].submitted);
        assert_eq!(
            client.respond(request.id, "thread-a", json!({})).await,
            Err(LiveCodexError::StaleRequest)
        );
    }

    #[tokio::test]
    async fn native_completion_during_pagination_overrides_older_snapshot() {
        let (client, mut server) = pair().await;
        let remote = tokio::spawn(async move {
            let turns = read(&mut server).await;
            send(
                &mut server,
                json!({"id":turns["id"],"result":{"data":[{"id":"turn-a","status":"inProgress"}]}}),
            )
            .await;
            let items = read(&mut server).await;
            send(&mut server, json!({"method":"turn/completed","params":{"threadId":"thread-a","turn":{"id":"turn-a"}}})).await;
            send(&mut server, json!({"id":items["id"],"result":{"data":[{"turnId":"turn-a","item":{
                "type":"agentMessage","id":"stable-call","delivery":"async","questions":[{"title":"Color?"}]
            }}],"nextCursor":null}})).await;
            server
        });
        client.refresh_async_questions("thread-a").await.unwrap();
        let _server = remote.await.unwrap();
        assert!(client.pending("thread-a").unwrap().1.is_empty());
    }

    #[tokio::test]
    async fn interleaved_requests_do_not_consume_unknown_callbacks() {
        let (client, mut server) = pair().await;
        let remote = tokio::spawn(async move {
            let request = read(&mut server).await;
            send(
                &mut server,
                json!({"id": 1, "method": "future/request", "params": {}}),
            )
            .await;
            send(&mut server, question()).await;
            send(
                &mut server,
                json!({"id": request["id"], "result": {"ok": true}}),
            )
            .await;
            // Neither the known pending request nor the unknown request is automatically answered.
            assert!(
                timeout(Duration::from_millis(50), server.next())
                    .await
                    .is_err()
            );
            server
        });
        assert_eq!(
            client.call("thread/read", json!({})).await.expect("RPC"),
            json!({"ok": true})
        );
        let mut server = remote.await.expect("remote");
        let (_, pending) = client.pending("thread-a").expect("pending");
        assert_eq!(pending.len(), 1);
        let id = pending[0].id;
        assert!(
            client
                .pending("thread-b")
                .expect("other thread")
                .1
                .is_empty()
        );
        assert_eq!(
            client.respond(id, "thread-b", json!({})).await,
            Err(LiveCodexError::StaleRequest)
        );
        client
            .respond(id, "thread-a", json!({"answers": {}}))
            .await
            .expect("candidate");
        assert_eq!(
            read(&mut server).await,
            json!({"id": 7, "result": {"answers": {}}})
        );
        assert!(client.pending("thread-a").expect("still pending").1[0].submitted);
        assert_eq!(
            client.respond(id, "thread-a", json!({})).await,
            Err(LiveCodexError::StaleRequest)
        );
        send(&mut server, json!({"method": "serverRequest/resolved", "params": {"threadId": "thread-a", "requestId": 7}})).await;
        for _ in 0..20 {
            if client.pending("thread-a").expect("snapshot").1.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("native resolved did not withdraw the request");
    }

    #[tokio::test]
    async fn disconnect_withdraws_requests_and_never_replays_writes() {
        let (client, mut server) = pair().await;
        let remote = tokio::spawn(async move {
            let request = read(&mut server).await;
            assert_eq!(request["method"], "thread/fork");
            send(&mut server, question()).await;
            server.close(None).await.expect("close");
        });
        assert_eq!(
            client.call("thread/fork", json!({})).await,
            Err(LiveCodexError::OutcomeUnknown)
        );
        remote.await.expect("server");
        assert!(matches!(
            client.pending("thread-a"),
            Err(LiveCodexError::Disconnected)
        ));
    }

    #[test]
    fn resolved_is_scoped_and_pending_is_bounded() {
        let mut state = State::default();
        state.receive(&question()).expect("pending");
        state.receive(&json!({"method": "serverRequest/resolved", "params": {"threadId": "other", "requestId": 7}})).expect("other thread");
        assert_eq!(state.pending.len(), 1);
        let id = state.pending[0].id;
        state.pending[0].submitted = true;
        state.receive(&question()).expect("identical native replay");
        assert_eq!(state.pending[0].id, id);
        assert!(state.pending[0].submitted);
        let mut changed = question();
        changed["params"]["threadId"] = json!("other");
        assert_eq!(state.receive(&changed), Err(LiveCodexError::Incompatible));
        state.pending.clear();
        for id in 0..MAX_PENDING {
            let mut event = question();
            event["id"] = json!(id);
            state.receive(&event).expect("bounded");
        }
        let mut extra = question();
        extra["id"] = json!(MAX_PENDING);
        assert_eq!(state.receive(&extra), Err(LiveCodexError::Incompatible));
    }

    #[tokio::test]
    async fn pending_file_changes_use_live_exact_item_and_cache_until_resolution() {
        let (client, mut server) = pair().await;
        let native = json!({"id":7, "method":"item/fileChange/requestApproval", "params":{
            "threadId":"thread-a", "turnId":"turn-a", "itemId":"item-a"
        }});
        let changes = json!([{"path":"/private/probe.txt", "kind":{"type":"add"}, "diff":"private proposed text"}]);
        let expected = changes.clone();
        let remote = tokio::spawn(async move {
            let sync = read(&mut server).await;
            send(&mut server, native.clone()).await;
            send(&mut server, json!({"id":sync["id"], "result":{}})).await;
            let loaded = read(&mut server).await;
            assert_eq!(loaded["method"], "thread/loaded/list");
            send(
                &mut server,
                json!({"id":loaded["id"], "result":{"data":["thread-a"]}}),
            )
            .await;
            let resume = read(&mut server).await;
            assert_eq!(resume["method"], "thread/resume");
            assert_eq!(resume["params"]["excludeTurns"], false);
            send(&mut server, native).await;
            send(
                &mut server,
                json!({"id":resume["id"], "result":{"thread":{"id":"thread-a","turns":[{
                    "id":"turn-a", "items":[{"id":"item-a","type":"fileChange","changes":changes}]
                }]}}}),
            )
            .await;
            server
        });
        client.call("sync", json!({})).await.unwrap();
        let id = client.pending("thread-a").unwrap().1[0].id;
        assert_eq!(client.file_changes(id, "thread-a").await.unwrap(), expected);
        let mut server = remote.await.unwrap();
        assert_eq!(client.file_changes(id, "thread-a").await.unwrap(), expected);
        assert!(
            timeout(Duration::from_millis(30), server.next())
                .await
                .is_err()
        );
        assert!(client.file_changes(id, "other").await.is_err());
        send(&mut server, json!({"method":"serverRequest/resolved","params":{"threadId":"thread-a","requestId":7}})).await;
        for _ in 0..20 {
            if client.pending("thread-a").unwrap().1.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(client.file_changes(id, "thread-a").await.is_err());
        assert!(client.state.lock().unwrap().file_details.is_empty());
    }

    #[tokio::test]
    async fn expired_commands_have_no_side_effects() {
        let (client, mut server) = pair().await;
        let (reply, receiver) = oneshot::channel();
        client
            .commands
            .send(Command::Request {
                method: "thread/fork".to_owned(),
                params: json!({}),
                reply,
                deadline: Instant::now() - Duration::from_secs(1),
            })
            .await
            .expect("queue");
        assert!(receiver.await.is_err());
        assert!(
            timeout(Duration::from_millis(50), server.next())
                .await
                .is_err()
        );
    }
}
