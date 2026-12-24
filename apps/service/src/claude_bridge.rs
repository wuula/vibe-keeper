//! Ordinary input is claimed once by a real Claude Hook child. Claims never prove delivery.
use super::{ServiceState, ToolRuntimeConfig, internal_error, invalid_request};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, oneshot},
    time::Instant,
};
use uuid::Uuid;
use vibe_platform::{ProcessIdentity, ProcessPlatform};
use vibe_protocol::{ApiError, ErrorCode, ToolKind, ToolSessionId};
use vibe_storage::{ClaudeBridgeRecord, ClaudeBridgeRepository};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    home: PathBuf,
    session_id: Uuid,
    claude_process: ProcessIdentity,
    hook_process: ProcessIdentity,
    bridge_process: ProcessIdentity,
}
impl Identity {
    fn session(&self) -> Result<ToolSessionId, ApiError> {
        ToolSessionId::parse(format!(
            "claude:{}:{}",
            vibe_integrations::session_home_digest(&self.home),
            self.session_id
        ))
        .map_err(|_| invalid_request("invalid bridge session"))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Authentication {
    identity: Identity,
    lease: String,
}

#[derive(Deserialize)]
pub(super) struct BootstrapRequest {
    home: PathBuf,
    session_id: Uuid,
    hook_process: ProcessIdentity,
}

struct Pending {
    operation: Uuid,
    text: String,
    owner: Option<Uuid>,
    expires: Instant,
    claimed: oneshot::Sender<()>,
}
struct Bridge {
    identity: Identity,
    digest: [u8; 32],
    seen: Instant,
    notify: Arc<Notify>,
    pending: Option<Pending>,
}
#[derive(Default)]
pub(super) struct Runtime {
    bridges: HashMap<String, Bridge>,
}

fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "Claude session bridge is unavailable; reopen Claude to connect",
        false,
    )
}
fn unknown() -> ApiError {
    ApiError::new(
        ErrorCode::OutcomeUnknown,
        "Claude input receipt is unconfirmed; do not resend",
        false,
    )
}
fn digest(lease: &str) -> Result<[u8; 32], ApiError> {
    if lease.len() != 64 || !lease.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(unavailable());
    }
    Ok(Sha256::digest(lease.as_bytes()).into())
}

impl ServiceState {
    pub(super) async fn bootstrap_claude_bridge(
        &self,
        params: BootstrapRequest,
    ) -> Result<Value, ApiError> {
        let process = self
            .claude_hook_process(params.session_id, &params.home, params.hook_process)
            .await?;
        Ok(json!({"claude_process":process}))
    }

    async fn validate_bridge(&self, identity: &Identity) -> Result<ToolRuntimeConfig, ApiError> {
        let session = identity.session()?;
        let mut runtime = self
            .session_runtime(ToolKind::Claude, &session)?
            .ok_or_else(unavailable)?;
        runtime.home = super::conversations::claude_adapter(&runtime)?
            .home()
            .to_path_buf();
        if runtime.home != identity.home {
            return Err(unavailable());
        }
        let preferences = self.integration_preferences()?;
        if preferences
            .homes
            .get(&identity.home.to_string_lossy().into_owned())
            == Some(&false)
        {
            return Err(unavailable());
        }
        for process in [identity.claude_process, identity.bridge_process] {
            if self.hook_processes.identity(process.process_id).await.ok() != Some(process) {
                return Err(unavailable());
            }
        }
        Ok(runtime)
    }

    pub(super) async fn register_claude_bridge(
        &self,
        auth: Authentication,
    ) -> Result<Value, ApiError> {
        let digest = digest(&auth.lease)?;
        let identity = auth.identity;
        let session = identity.session()?;
        let runtime = self.validate_bridge(&identity).await?;
        let status = super::conversations::claude_adapter(&runtime)?
            .native_status(&session)
            .await
            .map_err(super::conversations::claude_api_error)?;
        if status.process != identity.claude_process {
            return Err(unavailable());
        }
        let stored = {
            let db = self.database.lock().map_err(|_| internal_error())?;
            ClaudeBridgeRepository::new(&db)
                .get(session.as_str())
                .map_err(super::storage_api_error)?
        };
        let encoded = serde_json::to_value(&identity).map_err(|_| internal_error())?;
        let recovered = stored
            .as_ref()
            .is_some_and(|r| r.identity == encoded && r.lease_digest == digest);
        if !recovered {
            // Initial registration must finish before the original SessionStart Hook returns.
            if !self
                .hook_processes
                .is_descendant(identity.hook_process, identity.claude_process)
                .await
                .unwrap_or(false)
                || !self
                    .hook_processes
                    .is_descendant(identity.bridge_process, identity.hook_process)
                    .await
                    .unwrap_or(false)
            {
                return Err(unavailable());
            }
        }
        let mut bridges = self.claude_bridges.lock().await;
        // A live registered owner cannot be replaced by another descendant or lease.
        if let Some(existing) = bridges.bridges.get(session.as_str()) {
            if existing.identity == identity && existing.digest == digest {
                return Ok(json!({"registered":true}));
            }
            let old = existing.identity.bridge_process;
            if self.hook_processes.identity(old.process_id).await.ok() == Some(old) {
                return Err(unavailable());
            }
            // Resume can reuse a native UUID after the previous bridge process exited.
            bridges.bridges.remove(session.as_str());
        }
        if bridges.bridges.len() >= 256 {
            bridges
                .bridges
                .retain(|_, b| b.seen.elapsed() < Duration::from_secs(10));
            if bridges.bridges.len() >= 256 {
                return Err(unavailable());
            }
        }
        {
            let db = self.database.lock().map_err(|_| internal_error())?;
            ClaudeBridgeRepository::new(&db)
                .save(&ClaudeBridgeRecord {
                    session: session.as_str().to_owned(),
                    identity: encoded,
                    lease_digest: digest,
                })
                .map_err(super::storage_api_error)?;
        }
        bridges.bridges.insert(
            session.as_str().to_owned(),
            Bridge {
                identity,
                digest,
                seen: Instant::now(),
                notify: Arc::new(Notify::new()),
                pending: None,
            },
        );
        Ok(json!({"registered":true}))
    }

    pub(super) async fn poll_claude_bridge(&self, auth: Authentication) -> Result<Value, ApiError> {
        let digest = digest(&auth.lease)?;
        let session = auth.identity.session()?;
        self.validate_bridge(&auth.identity).await?;
        let notify = {
            let mut runtime = self.claude_bridges.lock().await;
            let bridge = runtime
                .bridges
                .get_mut(session.as_str())
                .ok_or_else(unavailable)?;
            if bridge.identity != auth.identity || bridge.digest != digest {
                return Err(unavailable());
            }
            bridge.seen = Instant::now();
            Arc::clone(&bridge.notify)
        };
        // notify_one retains a permit if a send races between the check and waiting.
        let _ = tokio::time::timeout(Duration::from_secs(2), notify.notified()).await;
        self.validate_bridge(&auth.identity).await?;
        let mut runtime = self.claude_bridges.lock().await;
        let bridge = runtime
            .bridges
            .get_mut(session.as_str())
            .ok_or_else(unavailable)?;
        if bridge.identity != auth.identity || bridge.digest != digest {
            return Err(unavailable());
        }
        bridge.seen = Instant::now();
        let Some(pending) = bridge.pending.take() else {
            return Ok(Value::Null);
        };
        if pending.expires <= Instant::now() || pending.claimed.is_closed() {
            return Ok(Value::Null);
        }
        if let Some(owner) = pending.owner {
            self.check_interaction_device(owner)?;
        }
        // Taking is irreversible. A lost RPC reply remains unknown; it is never put back.
        if pending.claimed.send(()).is_err() {
            return Ok(Value::Null);
        }
        Ok(json!({"operation":pending.operation,"text":pending.text}))
    }

    pub(super) async fn claude_bridge_ready(
        &self,
        session: &ToolSessionId,
        native: ProcessIdentity,
    ) -> bool {
        let identity = {
            let runtime = self.claude_bridges.lock().await;
            let Some(bridge) = runtime.bridges.get(session.as_str()) else {
                return false;
            };
            if bridge.identity.claude_process != native
                || bridge.seen.elapsed() > Duration::from_secs(6)
            {
                return false;
            }
            bridge.identity.clone()
        };
        self.validate_bridge(&identity).await.is_ok()
    }

    pub(super) async fn send_via_claude_bridge(
        &self,
        runtime: &ToolRuntimeConfig,
        request: &vibe_protocol::ConversationSendRequest,
        owner: Option<Uuid>,
    ) -> Result<vibe_protocol::ConversationSendResult, ApiError> {
        if request.text.trim().is_empty()
            || request.text.len() > 8192
            || request
                .text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(invalid_request("conversation input is invalid"));
        }
        let adapter = super::conversations::claude_adapter(runtime)?;
        let status = adapter
            .native_status(&request.session_id)
            .await
            .map_err(super::conversations::claude_api_error)?;
        if !status.idle {
            return Err(super::conversations::claude_api_error(
                vibe_integrations::ClaudeError::SessionBusy,
            ));
        }
        if !self
            .claude_bridge_ready(&request.session_id, status.process)
            .await
        {
            return Err(unavailable());
        }
        let operation = request
            .operation_id
            .to_string()
            .parse()
            .map_err(|_| internal_error())?;
        let (claimed, receipt) = oneshot::channel();
        {
            let mut bridges = self.claude_bridges.lock().await;
            let bridge = bridges
                .bridges
                .get_mut(request.session_id.as_str())
                .ok_or_else(unavailable)?;
            if bridge
                .pending
                .as_ref()
                .is_some_and(|p| !p.claimed.is_closed() && p.expires > Instant::now())
            {
                return Err(unavailable());
            }
            bridge.pending = Some(Pending {
                operation,
                text: request.text.clone(),
                owner,
                expires: Instant::now() + Duration::from_secs(4),
                claimed,
            });
            bridge.notify.notify_one();
        }
        // An absent claim is also conservatively unknown: its RPC reply may have been lost.
        if !matches!(
            tokio::time::timeout(Duration::from_secs(4), receipt).await,
            Ok(Ok(()))
        ) {
            let mut bridges = self.claude_bridges.lock().await;
            if let Some(bridge) = bridges.bridges.get_mut(request.session_id.as_str())
                && bridge
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.operation == operation)
            {
                bridge.pending = None;
            }
            return Err(unknown());
        }
        let native_action_id = adapter
            .confirm_native_input(
                &request.session_id,
                status.process,
                operation,
                &request.text,
            )
            .await
            .map_err(super::conversations::claude_api_error)?;
        Ok(vibe_protocol::ConversationSendResult {
            accepted: true,
            native_action_id,
            session_id: None,
        })
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
