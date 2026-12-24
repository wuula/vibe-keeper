//! Claude's existing authenticated local inbox; no terminal input or new engine.
use crate::{ClaudeAdapter, ClaudeAgent, ClaudeAgentKind, ClaudeError};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, time::Duration};
use uuid::Uuid;
use vibe_platform::{
    NativeMessageConnection, ProcessIdentity, SecretBytes, native_message_endpoint,
    native_message_start_matches, process_identity, read_native_message_file,
};
use vibe_protocol::ToolSessionId;

const SOURCE: &str = "vibe-keeper";
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registry {
    pid: u32,
    session_id: Uuid,
    peer_protocol: u32,
    messaging_socket_path: String,
    status: String,
    /// ADR0426: why a `waiting` session waits (Claude's own `waitingFor`).
    waiting_for: Option<String>,
    cwd: Option<PathBuf>,
    status_updated_at: Option<u64>,
    proc_start: Option<String>,
    proc_start_ft: Option<String>,
}

struct Prepared {
    registry: Registry,
    registry_path: PathBuf,
    key_start: Option<String>,
    key_filetime: Option<String>,
}

/// A freshly verified native connection. Authentication material is never exposed to clients.
pub struct ClaudeNativeInput {
    adapter: ClaudeAdapter,
    session: ToolSessionId,
    process: ProcessIdentity,
    prepared: Prepared,
    connection: NativeMessageConnection,
}

/// Status is read only after validating the native peer and its process generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeNativeStatus {
    pub process: ProcessIdentity,
    pub idle: bool,
    pub busy: bool,
    /// ADR0426: `waiting` inside a turn (approval, question, sandbox/worker request). A dialog
    /// opened while idle (`dialog open`) or an unknown reason is not a turn.
    pub awaiting_user: bool,
    pub status_updated_at_ms: Option<u64>,
}

/// Claude 2.1.331 `waitingFor` values written only while a turn is blocked on the user.
const IN_TURN_WAITING: [&str; 5] = [
    "permission prompt",
    "input needed",
    "sandbox request",
    "worker request",
    "goal proposal",
];

fn awaiting_user(status: &str, waiting_for: Option<&str>) -> bool {
    status == "waiting" && waiting_for.is_some_and(|reason| IN_TURN_WAITING.contains(&reason))
}

impl ClaudeAdapter {
    /// Opens only an existing native inbox, validating session, start identity and actual peer.
    /// # Errors
    /// Rejects unavailable protocols, busy sessions, unsafe files and stale native identities.
    pub async fn native_input(
        &self,
        session: &ToolSessionId,
    ) -> Result<ClaudeNativeInput, ClaudeError> {
        self.native_connection(session, true).await
    }

    /// Reads a live, authenticated native status without submitting input.
    /// # Errors
    /// Rejects unsupported protocols, unsafe files and mismatched process/socket identities.
    pub async fn native_status(
        &self,
        session: &ToolSessionId,
    ) -> Result<ClaudeNativeStatus, ClaudeError> {
        let connection = self.native_connection(session, false).await?;
        Ok(native_status_of(&connection))
    }

    /// Same as [`Self::native_status`], locating the process in the shared recent agent list
    /// (ADR0515). For list/detail display only; the registry, process start and authenticated
    /// peer are still verified fresh. Actions keep [`Self::native_status`].
    /// # Errors
    /// Same as [`Self::native_status`].
    pub async fn native_status_recent(
        &self,
        session: &ToolSessionId,
    ) -> Result<ClaudeNativeStatus, ClaudeError> {
        let adapter = self.clone();
        let target = session.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            let native = native_session_id(&adapter, &target)?;
            let pid = adapter
                .session_process_id_recent(native)?
                .ok_or(ClaudeError::IdentityMismatch)?;
            prepare_pinned(&adapter, &target, false, None, Some(pid))
        })
        .await
        .map_err(|_| ClaudeError::NativeInputUnavailable)??;
        let connection = self.connect_prepared(session, prepared).await?;
        Ok(native_status_of(&connection))
    }

    /// Opens an inbox pinned to an already authenticated Hook owner without running the tool CLI.
    /// # Errors
    /// Rejects changed sessions, process generations, native endpoints or unsupported protocols.
    pub async fn hook_native_input(
        &self,
        session: &ToolSessionId,
        owner: ProcessIdentity,
        require_idle: bool,
    ) -> Result<ClaudeNativeInput, ClaudeError> {
        let adapter = self.clone();
        let target = session.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            prepare_pinned(
                &adapter,
                &target,
                require_idle,
                None,
                Some(owner.process_id),
            )
        })
        .await
        .map_err(|_| ClaudeError::NativeInputUnavailable)??;
        let input = self.connect_prepared(session, prepared).await?;
        if input.process != owner {
            return Err(ClaudeError::IdentityMismatch);
        }
        Ok(input)
    }

    /// Confirms a submitted bridge command from its exact native user record.
    /// # Errors
    /// Missing or conflicting receipts and identity changes remain unknown; never resend.
    pub async fn confirm_native_input(
        &self,
        session: &ToolSessionId,
        process: ProcessIdentity,
        operation: Uuid,
        text: &str,
    ) -> Result<String, ClaudeError> {
        confirm_input(
            self,
            session,
            process,
            operation,
            &input_digest(text),
            CONFIRM_TIMEOUT,
        )
        .await
    }

    /// Verifies a metadata-only empty candidate from a freshly read agent list. Sends no bytes.
    /// # Errors
    /// Rejects background agents, unsafe cwd, mismatched registries, busy or stale native peers.
    pub async fn verify_empty_agent(&self, agent: &ClaudeAgent) -> Result<(), ClaudeError> {
        self.empty_agent_process(agent).await.map(|_| ())
    }

    /// Returns the live native peer identity for an unrecorded interactive agent.
    /// This is read-only evidence for terminal association, not action authority.
    /// # Errors
    /// Rejects unsafe metadata, changed process starts and mismatched native peers.
    pub async fn empty_agent_process(
        &self,
        agent: &ClaudeAgent,
    ) -> Result<ProcessIdentity, ClaudeError> {
        if agent.kind != ClaudeAgentKind::Interactive
            || agent.session_id.is_nil()
            || !agent.working_directory.is_absolute()
            || agent
                .working_directory
                .to_string_lossy()
                .chars()
                .any(char::is_control)
        {
            return Err(ClaudeError::InvalidSession);
        }
        let session = ToolSessionId::parse(format!(
            "claude:{}:{}",
            crate::session_home_digest(self.home()),
            agent.session_id
        ))
        .map_err(|_| ClaudeError::InvalidSession)?;
        let adapter = self.clone();
        let target = session.clone();
        let agent = agent.clone();
        let prepared =
            tokio::task::spawn_blocking(move || prepare(&adapter, &target, true, Some(&agent)))
                .await
                .map_err(|_| ClaudeError::NativeInputUnavailable)??;
        self.connect_prepared(&session, prepared)
            .await
            .map(|input| input.process)
    }

    async fn native_connection(
        &self,
        session: &ToolSessionId,
        require_idle: bool,
    ) -> Result<ClaudeNativeInput, ClaudeError> {
        let adapter = self.clone();
        let target = session.clone();
        let prepared =
            tokio::task::spawn_blocking(move || prepare(&adapter, &target, require_idle, None))
                .await
                .map_err(|_| ClaudeError::NativeInputUnavailable)??;
        self.connect_prepared(session, prepared).await
    }

    async fn connect_prepared(
        &self,
        session: &ToolSessionId,
        prepared: Prepared,
    ) -> Result<ClaudeNativeInput, ClaudeError> {
        let process = process_identity(prepared.registry.pid)
            .await
            .map_err(|_| ClaudeError::IdentityMismatch)?;
        for (start, filetime) in [
            (
                prepared.registry.proc_start.as_deref(),
                prepared.registry.proc_start_ft.as_deref(),
            ),
            (
                prepared.key_start.as_deref(),
                prepared.key_filetime.as_deref(),
            ),
        ] {
            if !native_message_start_matches(process, start, filetime).await {
                return Err(ClaudeError::IdentityMismatch);
            }
        }
        let connection =
            NativeMessageConnection::connect(&prepared.registry.messaging_socket_path, process)
                .await
                .map_err(|_| ClaudeError::IdentityMismatch)?;
        Ok(ClaudeNativeInput {
            adapter: self.clone(),
            session: session.clone(),
            process,
            prepared,
            connection,
        })
    }
}

fn read_registry(path: &std::path::Path) -> Result<Registry, ClaudeError> {
    let bytes = read_native_message_file(path, 16 * 1024, false)
        .map_err(|_| ClaudeError::IdentityMismatch)?;
    serde_json::from_slice(&bytes).map_err(|_| ClaudeError::NativeInputUnavailable)
}

fn native_session_id(
    adapter: &ClaudeAdapter,
    session: &ToolSessionId,
) -> Result<Uuid, ClaudeError> {
    if !adapter.owns_session(session) {
        return Err(ClaudeError::InvalidSession);
    }
    session
        .as_str()
        .rsplit(':')
        .next()
        .unwrap_or_default()
        .parse()
        .map_err(|_| ClaudeError::InvalidSession)
}

fn native_status_of(connection: &ClaudeNativeInput) -> ClaudeNativeStatus {
    let registry = &connection.prepared.registry;
    ClaudeNativeStatus {
        process: connection.process,
        idle: registry.status == "idle",
        busy: registry.status == "busy",
        awaiting_user: awaiting_user(&registry.status, registry.waiting_for.as_deref()),
        status_updated_at_ms: registry.status_updated_at,
    }
}

fn prepare(
    adapter: &ClaudeAdapter,
    session: &ToolSessionId,
    require_idle: bool,
    agent: Option<&ClaudeAgent>,
) -> Result<Prepared, ClaudeError> {
    prepare_pinned(adapter, session, require_idle, agent, None)
}

fn prepare_pinned(
    adapter: &ClaudeAdapter,
    session: &ToolSessionId,
    require_idle: bool,
    agent: Option<&ClaudeAgent>,
    pinned_pid: Option<u32>,
) -> Result<Prepared, ClaudeError> {
    let native = native_session_id(adapter, session)?;
    let root = adapter.home().join("sessions");
    if !root.exists() {
        return Err(ClaudeError::NativeInputUnavailable);
    }
    let pid = if let Some(agent) = agent {
        if agent.session_id != native || agent.process_id == 0 {
            return Err(ClaudeError::IdentityMismatch);
        }
        agent.process_id
    } else if let Some(pid) = pinned_pid {
        pid
    } else {
        adapter
            .session_process_id(native)?
            .ok_or(ClaudeError::IdentityMismatch)?
    };
    let registry_path = root.join(format!("{pid}.json"));
    if !registry_path.exists() {
        return Err(ClaudeError::NativeInputUnavailable);
    }
    let registry = read_registry(&registry_path)?;
    if registry.pid != pid || registry.session_id != native {
        return Err(ClaudeError::IdentityMismatch);
    }
    if agent.is_some_and(|agent| registry.cwd.as_ref() != Some(&agent.working_directory)) {
        return Err(ClaudeError::IdentityMismatch);
    }
    if registry.peer_protocol != 1 {
        return Err(ClaudeError::NativeInputUnavailable);
    }
    if require_idle && registry.status != "idle" {
        return Err(ClaudeError::SessionBusy);
    }
    let endpoint = native_message_endpoint(&registry.messaging_socket_path)
        .map_err(|_| ClaudeError::IdentityMismatch)?;
    let hash = Sha256::digest(endpoint.as_bytes());
    let key_path = root.join(format!("{pid}.{hash:x}.key"));
    if !key_path.exists() {
        return Err(ClaudeError::NativeInputUnavailable);
    }
    let bytes = SecretBytes::new(
        read_native_message_file(&key_path, 4096, true)
            .map_err(|_| ClaudeError::IdentityMismatch)?,
    )
    .map_err(|_| ClaudeError::IdentityMismatch)?;
    let mut key: Value =
        serde_json::from_slice(bytes.expose_secret()).map_err(|_| ClaudeError::IdentityMismatch)?;
    let token = key["peerToken"].take();
    let _token = token
        .as_str()
        .filter(|v| v.len() == 32 && v.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or(ClaudeError::IdentityMismatch)?;
    Ok(Prepared {
        registry,
        registry_path,
        key_start: key["procStart"].as_str().map(str::to_owned),
        key_filetime: key["procStartFt"].as_str().map(str::to_owned),
    })
}

impl ClaudeNativeInput {
    /// Submits once using a genuine Hook descendant token. Socket write is not a receipt.
    /// # Errors
    /// Any failure after attempting the write is unknown; callers must not fall back or resend.
    pub async fn submit_from_hook(
        mut self,
        operation: Uuid,
        text: &str,
        child_token: &SecretBytes,
        expected_process: ProcessIdentity,
    ) -> Result<(), ClaudeError> {
        if text.trim().is_empty()
            || text.len() > 8192
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(ClaudeError::InvalidInput);
        }
        if self.process != expected_process {
            return Err(ClaudeError::IdentityMismatch);
        }
        if self.read_receipt(operation).await?.is_some() {
            return Err(ClaudeError::OperationConflict);
        }
        let current = read_registry(&self.prepared.registry_path)?;
        let initial = &self.prepared.registry;
        if current.pid != initial.pid
            || current.session_id != initial.session_id
            || current.messaging_socket_path != initial.messaging_socket_path
            || current.proc_start != initial.proc_start
            || current.proc_start_ft != initial.proc_start_ft
            || current.peer_protocol != initial.peer_protocol
        {
            return Err(ClaudeError::IdentityMismatch);
        }
        if current.status != "idle" {
            return Err(ClaudeError::SessionBusy);
        }
        if process_identity(self.process.process_id)
            .await
            .map_err(|_| ClaudeError::IdentityMismatch)?
            != self.process
        {
            return Err(ClaudeError::IdentityMismatch);
        }
        let token = std::str::from_utf8(child_token.expose_secret())
            .map_err(|_| ClaudeError::IdentityMismatch)?;
        let auth = json!({"type":"auth", "token":token});
        let input = json!({"type":"user", "uuid":operation, "msg_id":operation, "from":SOURCE,
            "message":{"role":"user", "content":text}});
        let frames = SecretBytes::new(format!("{auth}\n{input}\n").into_bytes())
            .map_err(|_| ClaudeError::InvalidInput)?;
        self.connection
            .write(frames.expose_secret())
            .await
            .map_err(|_| ClaudeError::OutcomeUnknown)?;
        Ok(())
    }

    async fn read_receipt(&self, operation: Uuid) -> Result<Option<String>, ClaudeError> {
        input_receipt(&self.adapter, &self.session, operation).await
    }
}

async fn input_receipt(
    adapter: &ClaudeAdapter,
    session: &ToolSessionId,
    operation: Uuid,
) -> Result<Option<String>, ClaudeError> {
    let adapter = adapter.clone();
    let session = session.clone();
    tokio::task::spawn_blocking(move || {
        Ok(adapter
            .read_session(&session)?
            .and_then(|record| record.received_inputs.get(&operation).cloned()))
    })
    .await
    .map_err(|_| ClaudeError::ReadState)?
}

async fn confirm_input(
    adapter: &ClaudeAdapter,
    session: &ToolSessionId,
    process: ProcessIdentity,
    operation: Uuid,
    digest: &str,
    timeout: Duration,
) -> Result<String, ClaudeError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if process_identity(process.process_id)
            .await
            .map_err(|_| ClaudeError::OutcomeUnknown)?
            != process
        {
            return Err(ClaudeError::OutcomeUnknown);
        }
        let receipt = match input_receipt(adapter, session, operation).await {
            Ok(value) => value,
            // The first native write can contain only mode/permission-mode records, without
            // cwd yet. Keep waiting within the original budget; never accept these as a receipt.
            Err(ClaudeError::InvalidSession) => None,
            Err(_) => return Err(ClaudeError::OutcomeUnknown),
        };
        if receipt.as_deref() == Some(digest) {
            return Ok(operation.to_string());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ClaudeError::OutcomeUnknown);
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

pub(crate) fn input_digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// Only the known native envelope with a structured Vibe Keeper origin is normalized.
pub(crate) fn received_input(record: &Value) -> Option<(Uuid, &str)> {
    if record["type"] != "user"
        || record["origin"]["kind"] != "peer"
        || record["origin"]["from"] != SOURCE
    {
        return None;
    }
    let id: Uuid = record["uuid"].as_str()?.parse().ok()?;
    record["sessionId"].as_str()?.parse::<Uuid>().ok()?;
    if record["origin"]["msg_id"].as_str()?.parse::<Uuid>().ok()? != id {
        return None;
    }
    let text = record["message"]["content"].as_str()?;
    let text = text.strip_prefix("Another Claude session sent a message:\n")?;
    let (body, _) =
        text.rsplit_once("\n\nThis came from another Claude session — not typed by your user,")?;
    Some((id, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn first_receipt_waits_for_native_user_after_mode_records_but_never_accepts_conflicts() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap();
        let adapter = ClaudeAdapter::new(std::env::current_exe().unwrap(), &home).unwrap();
        let native = Uuid::new_v4();
        let session = ToolSessionId::parse(format!(
            "claude:{}:{native}",
            crate::session_home_digest(&home)
        ))
        .unwrap();
        let projects = home.join("projects").join("synthetic");
        std::fs::create_dir_all(&projects).unwrap();
        let path = projects.join(format!("{native}.jsonl"));
        let mode = json!({"type":"permission-mode","sessionId":native});
        std::fs::write(&path, format!("{mode}\n")).unwrap();
        let process = process_identity(std::process::id()).await.unwrap();
        let mut user = record("first native message");
        user["sessionId"] = json!(native);
        user["cwd"] = json!(home);
        let operation = user["uuid"].as_str().unwrap().parse().unwrap();
        let target = path.clone();
        let content = format!("{mode}\n{user}\n");
        let append = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            std::fs::write(target, content).unwrap();
        });
        assert_eq!(
            confirm_input(
                &adapter,
                &session,
                process,
                operation,
                &input_digest("first native message"),
                Duration::from_secs(2)
            )
            .await
            .unwrap(),
            operation.to_string()
        );
        append.await.unwrap();
        let conflict = json!({"type":"permission-mode","sessionId":Uuid::new_v4()});
        std::fs::write(&path, format!("{conflict}\n{user}\n")).unwrap();
        assert_eq!(
            confirm_input(
                &adapter,
                &session,
                process,
                operation,
                &input_digest("first native message"),
                Duration::from_millis(150)
            )
            .await,
            Err(ClaudeError::OutcomeUnknown)
        );
    }

    #[tokio::test]
    async fn empty_agent_rejects_background_unsafe_cwd_and_registry_mismatch() {
        let root = tempfile::tempdir().unwrap();
        let adapter = ClaudeAdapter::new(std::env::current_exe().unwrap(), root.path()).unwrap();
        let mut agent = ClaudeAgent {
            session_id: Uuid::new_v4(),
            process_id: 123,
            working_directory: root.path().to_owned(),
            kind: ClaudeAgentKind::Background,
        };
        assert_eq!(
            adapter.verify_empty_agent(&agent).await,
            Err(ClaudeError::InvalidSession)
        );
        agent.kind = ClaudeAgentKind::Interactive;
        agent.working_directory = PathBuf::from("relative");
        assert_eq!(
            adapter.verify_empty_agent(&agent).await,
            Err(ClaudeError::InvalidSession)
        );
        agent.working_directory = root.path().to_owned();
        std::fs::create_dir(root.path().join("sessions")).unwrap();
        let session = ToolSessionId::parse(format!(
            "claude:{}:{}",
            crate::session_home_digest(adapter.home()),
            agent.session_id
        ))
        .unwrap();
        let registry = json!({"pid":123,"sessionId":agent.session_id,"version":"2.1.272","peerProtocol":1,
            "messagingSocketPath":"unused","status":"idle","cwd":root.path().join("other")});
        let path = root.path().join("sessions/123.json");
        std::fs::write(&path, registry.to_string()).unwrap();
        assert!(matches!(
            prepare(&adapter, &session, true, Some(&agent)),
            Err(ClaudeError::IdentityMismatch)
        ));
        let mut registry = registry;
        registry["cwd"] = json!(root.path());
        registry["status"] = json!("busy");
        for (version, protocol, expected) in [
            ("2.1.272", 1, ClaudeError::SessionBusy),
            ("2.1.302", 1, ClaudeError::SessionBusy),
            ("2.1.303", 1, ClaudeError::SessionBusy),
            ("9999.0.0-preview", 1, ClaudeError::SessionBusy),
            ("", 1, ClaudeError::SessionBusy),
            ("2.1.302", 2, ClaudeError::NativeInputUnavailable),
            ("9999.0.0-preview", 2, ClaudeError::NativeInputUnavailable),
        ] {
            registry["version"] = json!(version);
            registry["peerProtocol"] = json!(protocol);
            std::fs::write(&path, registry.to_string()).unwrap();
            // Version labels cannot affect admission; an incompatible protocol must still fail.
            assert!(
                matches!(
                    prepare(&adapter, &session, true, Some(&agent)),
                    Err(error) if error == expected
                ),
                "{version}/{protocol}"
            );
        }
        registry.as_object_mut().unwrap().remove("version");
        registry["peerProtocol"] = json!(1);
        std::fs::write(&path, registry.to_string()).unwrap();
        assert!(matches!(
            prepare(&adapter, &session, true, Some(&agent)),
            Err(ClaudeError::SessionBusy)
        ));
        for protocol in [Value::Null, json!("1"), json!(0), json!(2)] {
            registry["peerProtocol"] = protocol;
            std::fs::write(&path, registry.to_string()).unwrap();
            assert!(matches!(
                prepare(&adapter, &session, true, Some(&agent)),
                Err(ClaudeError::NativeInputUnavailable)
            ));
        }
        registry.as_object_mut().unwrap().remove("peerProtocol");
        std::fs::write(&path, registry.to_string()).unwrap();
        assert!(matches!(
            prepare(&adapter, &session, true, Some(&agent)),
            Err(ClaudeError::NativeInputUnavailable)
        ));
    }
    use crate::history::HistoryCollector;

    fn record(text: &str) -> Value {
        let id = Uuid::new_v4();
        json!({"type":"user", "sessionId":Uuid::new_v4(), "uuid":id,
            "origin":{"kind":"peer","from":"vibe-keeper","msg_id":id},
            "message":{"content":format!("Another Claude session sent a message:\n{text}\n\nThis came from another Claude session — not typed by your user, but working on their behalf.")}})
    }

    #[test]
    fn native_receipts_require_structured_origin_and_matching_ids() {
        let valid = record("手机消息\n第二行");
        assert_eq!(received_input(&valid).unwrap().1, "手机消息\n第二行");
        for field in ["type", "uuid", "sessionId"] {
            let mut invalid = valid.clone();
            invalid[field] = Value::Null;
            assert!(received_input(&invalid).is_none());
        }
        for field in ["kind", "from", "msg_id"] {
            let mut invalid = valid.clone();
            invalid["origin"][field] = json!("different");
            assert!(received_input(&invalid).is_none());
        }
        let mut mismatched = valid;
        mismatched["origin"]["msg_id"] = json!(Uuid::new_v4());
        assert!(received_input(&mismatched).is_none());
    }

    #[test]
    fn native_history_preserves_body_delimiters_and_unrelated_messages() {
        let body =
            "正文\n\nThis came from another Claude session — not typed by your user, 原文\n末行";
        let valid = record(body);
        let mut history = HistoryCollector::default();
        history.claude(&valid);
        assert_eq!(history.finish().messages[0].text, body);
        let mut unrelated = valid;
        unrelated["origin"]["from"] = json!("another-source");
        let mut history = HistoryCollector::default();
        history.claude(&unrelated);
        assert_eq!(
            history.finish().messages[0].text,
            unrelated["message"]["content"]
        );
    }

    #[test]
    fn native_meta_input_is_visible_only_with_exact_origin_and_no_private_channel() {
        let mut valid = record("手机首条消息\n第二行");
        valid["isMeta"] = json!(true);
        let mut history = HistoryCollector::default();
        history.claude(&valid);
        assert_eq!(history.finish().messages[0].text, "手机首条消息\n第二行");
        for (pointer, value) in [
            ("/origin/from", json!("another-source")),
            ("/origin/msg_id", json!(Uuid::new_v4())),
            ("/isCompactSummary", json!(true)),
            ("/isApiErrorMessage", json!(true)),
            ("/message/channel", json!("analysis")),
            ("/message/channel", json!("commentary")),
            ("/message/recipient", json!("private")),
        ] {
            let mut hidden = valid.clone();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            hidden.pointer_mut(parent).unwrap()[key] = value;
            let mut history = HistoryCollector::default();
            history.claude(&hidden);
            assert!(history.finish().messages.is_empty(), "{pointer}");
        }
    }
}

/// Only a public structured native API error can become detail or a history diagnostic.
pub(crate) fn native_error_detail(record: &Value) -> Option<String> {
    if record["type"] != "assistant"
        || record["isApiErrorMessage"] != true
        || ["isMeta", "isCompactSummary", "isSidechain"]
            .iter()
            .any(|key| record[*key] == true)
        || crate::history_text::internal_message(&record["message"])
        || ["channel", "phase"]
            .iter()
            .any(|key| record["message"][*key] == "commentary")
    {
        return None;
    }
    let content = &record["message"]["content"];
    let text = content.as_str().map_or_else(
        || {
            content
                .as_array()
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter(|block| block["type"] == "text")
                        .filter_map(|block| block["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        },
        str::to_owned,
    );
    let mut result = String::new();
    for ch in text
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
    {
        if result.len() + ch.len_utf8() > 8192 {
            break;
        }
        result.push(ch);
    }
    (!result.trim().is_empty()).then_some(result)
}

#[cfg(test)]
mod error_tests {
    use super::*;
    #[test]
    fn only_native_api_errors_are_projected_and_utf8_is_bounded() {
        let mut record = json!({"type":"assistant", "message":{"content":[{"type":"text","text":"API Error: quota exceeded"}]}});
        assert!(native_error_detail(&record).is_none());
        record["isApiErrorMessage"] = json!(true);
        assert_eq!(
            native_error_detail(&record).as_deref(),
            Some("API Error: quota exceeded")
        );
        record["message"]["content"] = json!("中".repeat(8192));
        let text = native_error_detail(&record).unwrap();
        assert!(text.len() <= 8192);
        assert!(text.chars().all(|ch| ch == '中'));
        record["type"] = json!("user");
        assert!(native_error_detail(&record).is_none());
    }

    #[test]
    fn only_an_in_turn_waiting_reason_counts_as_awaiting_the_user() {
        assert!(awaiting_user("waiting", Some("permission prompt")));
        assert!(awaiting_user("waiting", Some("input needed")));
        assert!(!awaiting_user("waiting", Some("dialog open")));
        assert!(!awaiting_user("waiting", Some("something new")));
        assert!(!awaiting_user("waiting", None));
        assert!(!awaiting_user("idle", Some("permission prompt")));
        assert!(!awaiting_user("busy", None));
        let registry: Registry = serde_json::from_value(json!({
            "pid": 1, "sessionId": Uuid::nil(), "peerProtocol": 1, "messagingSocketPath": "s",
            "status": "waiting", "waitingFor": "permission prompt"}))
        .unwrap();
        assert_eq!(registry.waiting_for.as_deref(), Some("permission prompt"));
        let older: Registry = serde_json::from_value(json!({
            "pid": 1, "sessionId": Uuid::nil(), "peerProtocol": 1, "messagingSocketPath": "s",
            "status": "waiting"}))
        .unwrap();
        assert_eq!(older.waiting_for, None);
    }
}
