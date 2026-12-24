//! Private official TUI transport; inference always goes through the exclusive journal owner.
use super::{
    CodexJournaledConnection, CodexNativeCallback, CodexNativeProgress, StoppedCodexSession,
    TurnReceipt,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, oneshot, watch},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use vibe_model_router::TurnRequest;
use vibe_platform::CodexRelayListener;

const FRAME_LIMIT: usize = 4 * 1024 * 1024;
const BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CodexTuiError {
    #[error("managed TUI transport is unavailable")]
    Transport,
    #[error("managed TUI protocol is incompatible")]
    Protocol,
    #[error("managed TUI turn is active")]
    Busy,
    #[error("managed TUI runtime is unavailable or its outcome is unknown")]
    Runtime,
}

#[derive(Clone, Debug, Default)]
pub struct CodexTuiStatus {
    pub routing: Option<TurnRequest>,
    pub policy_generation: u64,
    pub active: bool,
    pub connected: bool,
    pub closed: bool,
    pub thread: Option<uuid::Uuid>,
    pub last_receipt: Option<TurnReceipt>,
}

struct Switch {
    routing: TurnRequest,
    expected: Option<u64>,
    result: oneshot::Sender<Result<(), CodexTuiError>>,
}

/// Trusted local control plane. The model HTTP endpoint and TUI cannot change this policy.
pub struct CodexTuiControl {
    sender: mpsc::Sender<Switch>,
    status: watch::Receiver<CodexTuiStatus>,
    stop: watch::Sender<bool>,
}
impl CodexTuiControl {
    /// # Errors
    /// Busy/closed connections refuse a switch; no queue or retry is created for the next turn.
    pub async fn switch(&self, routing: TurnRequest) -> Result<(), CodexTuiError> {
        self.switch_generation(routing, None).await
    }
    pub(crate) async fn switch_generation(
        &self,
        routing: TurnRequest,
        expected: Option<u64>,
    ) -> Result<(), CodexTuiError> {
        let (result, response) = oneshot::channel();
        self.sender
            .try_send(Switch {
                routing,
                expected,
                result,
            })
            .map_err(|_| CodexTuiError::Busy)?;
        tokio::time::timeout(BUDGET, response)
            .await
            .map_err(|_| CodexTuiError::Runtime)?
            .map_err(|_| CodexTuiError::Runtime)?
    }
    /// Requests shutdown independently of the bounded switch queue, including before TUI attach.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
    #[must_use]
    pub fn status(&self) -> CodexTuiStatus {
        let mut status = self.status.borrow().clone();
        if self.status.has_changed().is_err() {
            status.connected = false;
            status.closed = true;
        }
        status
    }
}

pub struct CodexTuiBridge {
    listener: CodexRelayListener,
    native: Option<CodexJournaledConnection>,
    routing: TurnRequest,
    updates: mpsc::Receiver<Switch>,
    status: watch::Sender<CodexTuiStatus>,
    requests: HashMap<u64, PendingRequest>,
    callbacks: HashMap<String, CodexNativeCallback>,
    initialized: bool,
    initialize_sent: bool,
    completed: bool,
    stop: watch::Receiver<bool>,
    owner_stop: Option<watch::Receiver<bool>>,
}
impl std::fmt::Debug for CodexTuiBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexTuiBridge([REDACTED])")
    }
}

struct PendingRequest {
    id: Value,
    method: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    #[serde(default)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: Option<String>,
    params: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    result: Option<Value>,
    error: Option<Value>,
}
fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl CodexTuiBridge {
    #[cfg(test)]
    pub(in crate::model_gateway) async fn test_relay<S: AsyncRead + AsyncWrite + Unpin>(
        mut self,
        mut socket: WebSocketStream<S>,
    ) -> Result<(), CodexTuiError> {
        self.status.send_modify(|status| status.connected = true);
        let result = self.relay(&mut socket).await;
        self.finish(result).await.map(|_| ())
    }
    /// Binds a private transport for exactly one official TUI without starting another backend.
    /// # Errors
    /// Unsupported platforms, unsafe transports and uninitialized runtimes are rejected.
    pub fn new(
        native: CodexJournaledConnection,
        routing: TurnRequest,
    ) -> Result<(Self, CodexTuiControl), CodexTuiError> {
        native
            .initialize_result()
            .map_err(|_| CodexTuiError::Runtime)?;
        let listener = CodexRelayListener::bind().map_err(|_| CodexTuiError::Transport)?;
        let (sender, updates) = mpsc::channel(1);
        let (stop, stopped) = watch::channel(false);
        let (status, receiver) = watch::channel(CodexTuiStatus {
            routing: Some(routing.clone()),
            ..CodexTuiStatus::default()
        });
        Ok((
            Self {
                listener,
                native: Some(native),
                routing,
                updates,
                status,
                requests: HashMap::new(),
                callbacks: HashMap::new(),
                initialized: false,
                initialize_sent: false,
                completed: false,
                stop: stopped,
                owner_stop: None,
            },
            CodexTuiControl {
                sender,
                status: receiver,
                stop,
            },
        ))
    }

    pub(crate) fn with_owner_stop(mut self, stop: watch::Receiver<bool>) -> Self {
        self.owner_stop = Some(stop);
        self
    }

    #[must_use]
    pub fn url(&self) -> String {
        self.listener.url()
    }
    /// Applies the platform's private transport authentication only to the owned TUI child.
    pub fn configure_command(&self, command: &mut tokio::process::Command) {
        self.listener.configure_command(command);
    }

    /// Serves one authenticated TUI. Native/transport failures never start a direct fallback.
    /// # Errors
    /// Unknown input, identity, durable receipt or I/O failures close the owned backend.
    pub async fn run(mut self) -> Result<Option<StoppedCodexSession>, CodexTuiError> {
        let result = self.serve().await;
        self.finish(result).await
    }

    async fn finish(
        mut self,
        result: Result<(), CodexTuiError>,
    ) -> Result<Option<StoppedCodexSession>, CodexTuiError> {
        self.status.send_modify(|status| {
            status.connected = false;
            status.closed = true;
        });
        let native = self.native.take().ok_or(CodexTuiError::Runtime)?;
        if result.is_ok() && self.completed && !self.status.borrow().active {
            return native
                .shutdown_for_resume()
                .await
                .map(Some)
                .map_err(|_| CodexTuiError::Runtime);
        }
        let shutdown = native.shutdown().await.map_err(|_| CodexTuiError::Runtime);
        result?;
        shutdown?;
        Ok(None)
    }

    async fn serve(&mut self) -> Result<(), CodexTuiError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut socket = loop {
            let socket = tokio::select! {
                biased;
                () = stopped(&mut self.stop, &mut self.owner_stop) => return Ok(()),
                socket = tokio::time::timeout_at(deadline, self.listener.accept()) => {
                    socket.map_err(|_| CodexTuiError::Transport)?
                        .map_err(|_| CodexTuiError::Transport)?
                }
            };
            let handshake = tokio_tungstenite::accept_hdr_async_with_config(
                socket,
                |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                    if !request.headers().contains_key("origin")
                        && self.listener.authorizes(
                            request
                                .headers()
                                .get("authorization")
                                .and_then(|v| v.to_str().ok()),
                        )
                    {
                        Ok(response)
                    } else {
                        Err(tokio_tungstenite::tungstenite::http::Response::builder()
                            .status(401)
                            .body(Some("unauthorized".into()))
                            .expect("fixed response"))
                    }
                },
                Some(socket_config()),
            );
            let handshake = tokio::select! {
                biased;
                () = stopped(&mut self.stop, &mut self.owner_stop) => return Ok(()),
                result = tokio::time::timeout_at(
                    deadline.min(tokio::time::Instant::now() + BUDGET), handshake,
                ) => result,
            };
            if let Ok(Ok(socket)) = handshake {
                break socket;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CodexTuiError::Transport);
            }
        };
        self.status.send_modify(|status| status.connected = true);
        self.relay(&mut socket).await
    }

    async fn relay<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        socket: &mut WebSocketStream<S>,
    ) -> Result<(), CodexTuiError> {
        enum Input {
            Socket(Option<Result<Message, tokio_tungstenite::tungstenite::Error>>),
            Switch(Option<Switch>),
            Stop,
        }
        loop {
            let input = async {
                tokio::select! {
                    biased;
                    () = stopped(&mut self.stop, &mut self.owner_stop) => Input::Stop,
                    frame = socket.next() => Input::Socket(frame),
                    policy = self.updates.recv(), if !self.updates.is_closed() => Input::Switch(policy),
                }
            };
            let event = self
                .native
                .as_mut()
                .ok_or(CodexTuiError::Runtime)?
                .select_input(input)
                .await
                .map_err(|_| CodexTuiError::Runtime)?;
            match event {
                Ok(mut event) => {
                    match event.progress {
                        CodexNativeProgress::Callback(callback) => {
                            let id = event.message.get("id").ok_or(CodexTuiError::Protocol)?;
                            if self.callbacks.len() >= 16
                                || self.callbacks.insert(id_key(id)?, callback).is_some()
                            {
                                return Err(CodexTuiError::Protocol);
                            }
                        }
                        CodexNativeProgress::TurnFinished { receipt, .. } => {
                            self.callbacks.clear();
                            self.completed = receipt.phase
                                == super::TransportPhase::Finished(super::TurnOutcome::Completed);
                            self.status.send_modify(|status| {
                                status.active = false;
                                status.last_receipt = Some(receipt);
                            });
                        }
                        CodexNativeProgress::StartRejected => {
                            self.status.send_modify(|status| status.active = false);
                        }
                        _ => {}
                    }
                    if event.message.get("method").is_none() {
                        let id = event
                            .message
                            .get("id")
                            .and_then(Value::as_u64)
                            .ok_or(CodexTuiError::Protocol)?;
                        let request = self.requests.remove(&id).ok_or(CodexTuiError::Protocol)?;
                        if ["thread/start", "thread/resume"].contains(&request.method.as_str())
                            && let Some(thread) = event
                                .message
                                .pointer("/result/thread/id")
                                .and_then(Value::as_str)
                                .and_then(|id| id.parse::<uuid::Uuid>().ok())
                        {
                            self.status
                                .send_modify(|status| status.thread = Some(thread));
                        }
                        event.message["id"] = request.id;
                    }
                    send(socket, event.message).await?;
                }
                Err(Input::Stop | Input::Socket(None | Some(Ok(Message::Close(_))))) => {
                    return Ok(());
                }
                Err(Input::Switch(Some(policy))) => self.apply_switch(policy),
                Err(Input::Socket(Some(Ok(Message::Text(text))))) => {
                    let envelope: Envelope =
                        serde_json::from_str(&text).map_err(|_| CodexTuiError::Protocol)?;
                    if let Some(reply) = self.input(envelope).await? {
                        send(socket, reply).await?;
                    }
                }
                Err(Input::Socket(Some(Ok(Message::Ping(bytes))))) => {
                    tokio::time::timeout(BUDGET, socket.send(Message::Pong(bytes)))
                        .await
                        .map_err(|_| CodexTuiError::Transport)?
                        .map_err(|_| CodexTuiError::Transport)?;
                }
                Err(Input::Switch(None) | Input::Socket(Some(Ok(Message::Pong(_))))) => {}
                Err(Input::Socket(_)) => return Err(CodexTuiError::Transport),
            }
        }
    }

    fn apply_switch(&mut self, policy: Switch) {
        if policy.result.is_closed() {
            return;
        }
        if self.status.borrow().active
            || policy
                .expected
                .is_some_and(|expected| expected != self.status.borrow().policy_generation)
            || self.status.borrow().policy_generation == u64::MAX
        {
            let _ = policy.result.send(Err(CodexTuiError::Busy));
        } else {
            self.routing = policy.routing;
            self.status.send_modify(|status| {
                status.routing = Some(self.routing.clone());
                status.policy_generation += 1;
            });
            let _ = policy.result.send(Ok(()));
        }
    }

    async fn input(&mut self, input: Envelope) -> Result<Option<Value>, CodexTuiError> {
        if input
            .jsonrpc
            .as_deref()
            .is_some_and(|version| version != "2.0")
        {
            return Err(CodexTuiError::Protocol);
        }
        let native = self.native.as_mut().ok_or(CodexTuiError::Runtime)?;
        let Some(method) = input.method.as_deref() else {
            if input.params.is_some() || input.error.is_some() || input.result.is_none() {
                return Err(CodexTuiError::Protocol);
            }
            let callback = self
                .callbacks
                .remove(&id_key(input.id.as_ref().ok_or(CodexTuiError::Protocol)?)?)
                .ok_or(CodexTuiError::Protocol)?;
            native
                .reply(callback, input.result.ok_or(CodexTuiError::Protocol)?)
                .await
                .map_err(|_| CodexTuiError::Runtime)?;
            return Ok(None);
        };
        if input.result.is_some() || input.error.is_some() {
            return Err(CodexTuiError::Protocol);
        }
        if method == "initialized"
            && input.id.is_none()
            && self.initialize_sent
            && !self.initialized
        {
            self.initialized = true;
            return Ok(None);
        }
        let id = input.id.ok_or(CodexTuiError::Protocol)?;
        id_key(&id)?;
        if method == "initialize" && !self.initialize_sent {
            self.initialize_sent = true;
            return Ok(Some(
                json!({"id":id,"result":native.initialize_result().map_err(|_| CodexTuiError::Runtime)?}),
            ));
        }
        if !self.initialized
            || self.requests.values().any(|pending| pending.id == id)
            || self.requests.len() >= 16
        {
            return Err(CodexTuiError::Protocol);
        }
        if method != "turn/start" && !super::native::CONTROL_METHODS.contains(&method) {
            return Ok(Some(
                json!({"id":id,"error":{"code":-32601,"message":"This operation is unavailable in the managed routing session"}}),
            ));
        }
        let params = input.params.unwrap_or_else(|| json!({}));

        if ["thread/start", "thread/resume"].contains(&method)
            && (self.status.borrow().active
                || params.get("ephemeral") == Some(&Value::Bool(true))
                || params.get("config").is_some_and(|value| {
                    !value.is_null() && !value.as_object().is_some_and(serde_json::Map::is_empty)
                }))
        {
            return Ok(Some(
                json!({"id":id,"error":{"code":-32601,"message":"Background threads and configuration overrides are unavailable in the managed routing session"}}),
            ));
        }
        let sequence = if method == "turn/start" {
            if self.status.borrow().active {
                return Ok(Some(
                    json!({"id":id,"error":{"code":-32000,"message":"A managed turn is already active"}}),
                ));
            }
            let thread = params["threadId"]
                .as_str()
                .and_then(|id| id.parse().ok())
                .ok_or(CodexTuiError::Protocol)?;
            let sequence = native
                .start_turn(thread, params, &self.routing)
                .await
                .map_err(|_| CodexTuiError::Runtime)?;
            self.status.send_modify(|status| status.active = true);
            sequence
        } else {
            native
                .request(method, params)
                .await
                .map_err(|_| CodexTuiError::Runtime)?
        };
        self.requests.insert(
            sequence,
            PendingRequest {
                id,
                method: method.to_owned(),
            },
        );
        Ok(None)
    }
}
fn id_key(value: &Value) -> Result<String, CodexTuiError> {
    match value {
        Value::Number(number) if number.is_u64() => Ok(format!("n:{number}")),
        Value::String(text)
            if !text.is_empty() && text.len() <= 256 && !text.chars().any(char::is_control) =>
        {
            Ok(format!("s:{text}"))
        }
        _ => Err(CodexTuiError::Protocol),
    }
}
fn socket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(FRAME_LIMIT))
        .max_frame_size(Some(FRAME_LIMIT))
        .write_buffer_size(0)
        .max_write_buffer_size(FRAME_LIMIT + 1024)
}
async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    value: Value,
) -> Result<(), CodexTuiError> {
    let text = serde_json::to_string(&value).map_err(|_| CodexTuiError::Protocol)?;
    if text.len() > FRAME_LIMIT {
        return Err(CodexTuiError::Protocol);
    }
    tokio::time::timeout(BUDGET, socket.send(Message::Text(text.into())))
        .await
        .map_err(|_| CodexTuiError::Transport)?
        .map_err(|_| CodexTuiError::Transport)
}

async fn stopped(stop: &mut watch::Receiver<bool>, owner: &mut Option<watch::Receiver<bool>>) {
    tokio::select! {
        biased;
        () = super::cancelled(stop) => {},
        () = async {
            match owner {
                Some(owner) => super::cancelled(owner).await,
                None => std::future::pending::<()>().await,
            }
        } => {},
    }
}
