//! Read-only discovery and explicit first-turn input for already loaded, unrecorded threads.
use crate::{CodexAdapter, LiveCodex, LiveCodexError};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Component, PathBuf},
    time::Duration,
};
use tokio::sync::Mutex;
use uuid::Uuid;

const MAX_LOADED: usize = 256;
const MAX_CANDIDATES: usize = 32;
const BUDGET: Duration = Duration::from_millis(1500);

impl LiveCodex {
    /// Starts one explicitly requested turn in an already loaded, unrecorded main thread.
    /// Call from a blocking worker: native metadata and fresh filesystem evidence are both needed.
    /// The caller must persist intent first and must never automatically replay this mutation.
    /// # Errors
    /// Rejects stale or unsafe targets before writing; an unconfirmed write is outcome unknown.
    pub async fn start_empty_turn(
        &self,
        adapter: &CodexAdapter,
        id: Uuid,
        operation: Uuid,
        text: &str,
    ) -> Result<String, LiveCodexError> {
        self.start_empty_turn_with_images(adapter, id, operation, text, &[])
            .await
    }

    /// Starts an explicitly selected empty main thread with validated image input.
    /// # Errors
    /// Refuses changed identities and never retries an unconfirmed submission.
    pub async fn start_empty_turn_with_images(
        &self,
        adapter: &CodexAdapter,
        id: Uuid,
        operation: Uuid,
        text: &str,
        images: &[String],
    ) -> Result<String, LiveCodexError> {
        let input = if images.is_empty() {
            super::codex::validate_message(&operation.to_string(), text)
                .map_err(|_| LiveCodexError::Rejected)?;
            vec![json!({"type":"text","text":text,"text_elements":[]})]
        } else {
            crate::image_input(text, images)?
        };
        self.verify_empty_thread(adapter, id).await?;
        self.start_verified_input(id, operation, input).await
    }

    /// Revalidates one loaded, idle, unrecorded main thread without sending input.
    /// Call from a blocking worker; filesystem and active-lock evidence are refreshed.
    /// # Errors
    /// Refuses missing, recorded, unsafe, changed or incompatible identities.
    pub async fn verify_empty_thread(
        &self,
        adapter: &CodexAdapter,
        id: Uuid,
    ) -> Result<EmptyCodexSession, LiveCodexError> {
        let missing = HashSet::from([id]);
        let empty = tokio::time::timeout(BUDGET, query(self, adapter, &missing))
            .await
            .map_err(|_| LiveCodexError::Unavailable)??;
        let verified = empty
            .into_iter()
            .find(|item| item.native_id == id)
            .ok_or(LiveCodexError::StaleRequest)?;
        // No cached list/metadata can authorize a send. A racing local first message, broken
        // rollout or removed writer lock must prevent the empty-thread mutation.
        let active = adapter
            .active_session_ids()
            .map_err(|_| LiveCodexError::Unavailable)?;
        let mut cache = crate::CodexSessionDiscoveryCache::default();
        adapter
            .discover_active_sessions_cached(&missing, &mut cache)
            .map_err(|_| LiveCodexError::Incompatible)?;
        if !active.contains(&id) || !cache.unrecorded_ids(&missing).contains(&id) {
            return Err(LiveCodexError::StaleRequest);
        }
        Ok(verified)
    }

    pub(super) async fn start_verified_turn(
        &self,
        id: Uuid,
        operation: Uuid,
        text: &str,
    ) -> Result<String, LiveCodexError> {
        self.start_verified_input(
            id,
            operation,
            vec![json!({"type":"text","text":text,"text_elements":[]})],
        )
        .await
    }

    pub(super) async fn start_verified_input(
        &self,
        id: Uuid,
        operation: Uuid,
        input: Vec<serde_json::Value>,
    ) -> Result<String, LiveCodexError> {
        let result = self
            .call(
                "turn/start",
                json!({"threadId":id, "clientUserMessageId":operation,
                "input":input}),
            )
            .await
            .map_err(|error| match error {
                LiveCodexError::Incompatible | LiveCodexError::Disconnected => {
                    LiveCodexError::OutcomeUnknown
                }
                error => error,
            })?;
        // Once submitted, even a malformed ACK cannot establish that nothing happened.
        result["turn"]["id"]
            .as_str()
            .filter(|id| Uuid::parse_str(id).is_ok_and(|id| !id.is_nil()))
            .map(str::to_owned)
            .ok_or(LiveCodexError::OutcomeUnknown)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptyCodexSession {
    pub native_id: Uuid,
    pub working_directory: PathBuf,
    /// Native `originator` from the loaded thread, used to recognise embedded launches.
    pub originator: Option<String>,
}

/// One read-only connection per home. Never resumes a thread or reads history.
#[derive(Default)]
pub struct EmptyCodexObserver {
    connection: Mutex<Option<(PathBuf, LiveCodex)>>,
}

impl EmptyCodexObserver {
    /// Observes only active IDs for which file discovery found no rollout at all.
    /// # Errors
    /// Fails closed for unavailable, incompatible, unbounded or slow native metadata.
    pub async fn discover(
        &self,
        adapter: &CodexAdapter,
        missing: &HashSet<Uuid>,
    ) -> Result<Vec<EmptyCodexSession>, LiveCodexError> {
        if missing.is_empty() {
            return Ok(Vec::new());
        }
        let deadline = tokio::time::Instant::now() + BUDGET;
        let mut connection = tokio::time::timeout_at(deadline, self.connection.lock())
            .await
            .map_err(|_| LiveCodexError::Unavailable)?;
        let result = tokio::time::timeout_at(deadline, async {
            if connection
                .as_ref()
                .is_some_and(|(home, c)| home != adapter.home() || c.pending("").is_err())
            {
                *connection = None;
            }
            if connection.is_none() {
                *connection = Some((
                    adapter.home().to_owned(),
                    LiveCodex::connect(adapter).await?,
                ));
            }
            query(
                &connection.as_ref().ok_or(LiveCodexError::Unavailable)?.1,
                adapter,
                missing,
            )
            .await
        })
        .await
        .unwrap_or(Err(LiveCodexError::Unavailable));
        if result.is_err() {
            *connection = None;
        }
        result
    }
}

async fn query(
    client: &LiveCodex,
    adapter: &CodexAdapter,
    missing: &HashSet<Uuid>,
) -> Result<Vec<EmptyCodexSession>, LiveCodexError> {
    let mut loaded = HashSet::new();
    let mut cursors = HashSet::new();
    let mut cursor = None::<String>;
    loop {
        let value = client
            .call("thread/loaded/list", json!({"limit":64,"cursor":cursor}))
            .await?;
        let data = value["data"]
            .as_array()
            .ok_or(LiveCodexError::Incompatible)?;
        for id in data {
            let id = id
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or(LiveCodexError::Incompatible)?;
            if !loaded.insert(id) || loaded.len() > MAX_LOADED {
                return Err(LiveCodexError::Incompatible);
            }
        }
        match value.get("nextCursor") {
            None | Some(Value::Null) => break,
            Some(Value::String(next))
                if !next.is_empty() && cursors.insert(next.clone()) && cursors.len() < 4 =>
            {
                cursor = Some(next.clone());
            }
            _ => return Err(LiveCodexError::Incompatible),
        }
    }
    let mut candidates: Vec<_> = missing.intersection(&loaded).copied().collect();
    candidates.sort_unstable();
    let mut sessions = Vec::new();
    for id in candidates.into_iter().take(MAX_CANDIDATES) {
        let value = client
            .call("thread/read", json!({"threadId":id,"includeTurns":false}))
            .await?;
        if let Some(session) = parse_metadata(adapter, id, &value["thread"])? {
            sessions.push(session);
        }
    }
    Ok(sessions)
}

fn parse_metadata(
    adapter: &CodexAdapter,
    id: Uuid,
    value: &Value,
) -> Result<Option<EmptyCodexSession>, LiveCodexError> {
    let bad = LiveCodexError::Incompatible;
    if value["id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) != Some(id) {
        return Err(bad);
    }
    if !matches!(
        value["source"].as_str(),
        Some("cli" | "vscode" | "appServer")
    ) || value["ephemeral"] != false
        || value["status"]["type"] != "idle"
        || value
            .get("turns")
            .is_some_and(|turns| !turns.as_array().is_some_and(Vec::is_empty))
    {
        return Ok(None);
    }
    let cwd = value["cwd"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .ok_or(bad)?;
    let working_directory = PathBuf::from(cwd);
    let originator = value
        .get("originator")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if !working_directory.is_absolute() {
        return Err(bad);
    }
    let reported = PathBuf::from(value["path"].as_str().ok_or(bad)?);
    if !reported.is_absolute()
        || reported
            .components()
            .any(|p| matches!(p, Component::ParentDir | Component::CurDir))
        || super::codex::empty_rollout_id(&reported) != Some(id)
    {
        return Err(bad);
    }
    // Resolve spelling aliases at an existing ancestor (Windows verbatim prefixes and
    // macOS /var). Never canonicalize through links inside the selected home.
    let mut suffix = PathBuf::new();
    let mut resolved = None;
    for parent in reported.ancestors().skip(1) {
        match std::fs::symlink_metadata(parent) {
            Ok(metadata) => {
                if crate::is_unsafe_link(&metadata) || !metadata.is_dir() {
                    return Err(bad);
                }
                let canonical = std::fs::canonicalize(parent).map_err(|_| bad)?;
                if canonical == adapter.home() {
                    resolved = Some(
                        canonical
                            .join(&suffix)
                            .join(reported.file_name().ok_or(bad)?),
                    );
                    break;
                }
                if !canonical.starts_with(adapter.home()) {
                    return Err(bad);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(bad),
        }
        suffix = PathBuf::from(parent.file_name().ok_or(bad)?).join(suffix);
    }
    let path = resolved.ok_or(bad)?;
    if !path.starts_with(adapter.home().join("sessions")) {
        return Err(bad);
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Some(EmptyCodexSession {
            native_id: id,
            working_directory,
            originator,
        })),
        Err(_) => Err(bad),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_live::tests::{pair, read, send};

    fn fixture() -> (tempfile::TempDir, CodexAdapter, Uuid, Value) {
        let root = tempfile::tempdir().unwrap();
        let adapter = CodexAdapter::new(std::env::current_exe().unwrap(), root.path()).unwrap();
        let id = Uuid::new_v4();
        let value = json!({"id":id,"cwd":adapter.home(),"source":"cli","ephemeral":false,
            "status":{"type":"idle"},"turns":[],"path":adapter.home().join("sessions").join(format!("rollout-{id}.jsonl"))});
        (root, adapter, id, value)
    }

    #[test]
    fn native_unrecorded_path_accepts_the_home_filesystem_spelling() {
        let (root, adapter, id, mut value) = fixture();
        // Windows native metadata uses C:\... while canonicalize returns \\?\C:\... .
        // macOS can similarly report /var where the canonical home is under /private/var.
        value["path"] = json!(
            root.path()
                .join("sessions")
                .join(format!("rollout-{id}.jsonl"))
        );
        assert!(parse_metadata(&adapter, id, &value).unwrap().is_some());
        assert!(!root.path().join("sessions").exists());
    }

    #[test]
    fn native_unrecorded_metadata_preserves_originator() {
        let (root, adapter, id, mut value) = fixture();
        value["path"] = json!(
            root.path()
                .join("sessions")
                .join(format!("rollout-{id}.jsonl"))
        );
        value["originator"] = json!("vibe-keeper-embedded-terminal-generation");
        let session = parse_metadata(&adapter, id, &value)
            .unwrap()
            .expect("empty session");
        assert_eq!(
            session.originator.as_deref(),
            Some("vibe-keeper-embedded-terminal-generation")
        );
    }

    #[tokio::test]
    async fn first_turn_requires_native_ack_and_preserves_exact_input_without_overrides() {
        let (client, mut server) = pair().await;
        let id = Uuid::new_v4();
        let operation = Uuid::new_v4();
        let turn = Uuid::new_v4().to_string();
        let expected = turn.clone();
        let remote = async {
            let request = read(&mut server).await;
            assert_eq!(request["method"], "turn/start");
            assert_eq!(
                request["params"],
                json!({"threadId":id,"clientUserMessageId":operation,
                "input":[{"type":"text","text":"首条\nexact $() `text`","text_elements":[]}]})
            );
            send(
                &mut server,
                json!({"id":request["id"],"result":{"turn":{"id":turn}}}),
            )
            .await;
            assert!(
                tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                    .await
                    .is_err()
            );
        };
        let (result, ()) = tokio::join!(
            client.start_verified_turn(id, operation, "首条\nexact $() `text`"),
            remote
        );
        assert_eq!(result.unwrap(), expected);
    }

    #[tokio::test]
    async fn first_turn_lost_or_malformed_ack_is_unknown_and_never_replayed() {
        for result in [
            None,
            Some(json!({})),
            Some(json!({"turn":{"id":"wrong"}})),
            Some(json!({"omit_result":true})),
        ] {
            let (client, mut server) = pair().await;
            let remote = async {
                let request = read(&mut server).await;
                assert_eq!(request["method"], "turn/start");
                if let Some(result) = result {
                    let envelope = if result["omit_result"] == true {
                        json!({"id":request["id"]})
                    } else {
                        json!({"id":request["id"],"result":result})
                    };
                    send(&mut server, envelope).await;
                    assert!(
                        tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                            .await
                            .is_err()
                    );
                } else {
                    server.close(None).await.unwrap();
                }
            };
            let (result, ()) = tokio::join!(
                client.start_verified_turn(Uuid::new_v4(), Uuid::new_v4(), "hello"),
                remote
            );
            assert_eq!(result, Err(LiveCodexError::OutcomeUnknown));
        }
    }

    #[tokio::test]
    async fn first_turn_native_rejection_never_falls_back_to_queue_or_resume() {
        let (client, mut server) = pair().await;
        let remote = async {
            let request = read(&mut server).await;
            assert_eq!(request["method"], "turn/start");
            send(
                &mut server,
                json!({"id":request["id"],"error":{"code":-32601,"message":"unsupported"}}),
            )
            .await;
            assert!(
                tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                    .await
                    .is_err()
            );
        };
        let (result, ()) = tokio::join!(
            client.start_verified_turn(Uuid::new_v4(), Uuid::new_v4(), "hello"),
            remote
        );
        assert_eq!(result, Err(LiveCodexError::Rejected));
    }

    #[tokio::test]
    async fn first_turn_refuses_missing_lock_racing_rollout_and_invalid_input() {
        for file in [None, Some("broken\n")] {
            let (_root, adapter, id, metadata) = fixture();
            let (client, mut server) = pair().await;
            let remote = async {
                let loaded = read(&mut server).await;
                assert_eq!(loaded["method"], "thread/loaded/list");
                send(
                    &mut server,
                    json!({"id":loaded["id"],"result":{"data":[id]}}),
                )
                .await;
                let read_request = read(&mut server).await;
                assert_eq!(read_request["method"], "thread/read");
                assert_eq!(read_request["params"]["includeTurns"], false);
                if let Some(file) = file {
                    let path = PathBuf::from(metadata["path"].as_str().unwrap());
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, file).unwrap();
                }
                send(
                    &mut server,
                    json!({"id":read_request["id"],"result":{"thread":metadata}}),
                )
                .await;
                assert!(
                    tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                        .await
                        .is_err()
                );
            };
            let (result, ()) = tokio::join!(
                client.start_empty_turn(&adapter, id, Uuid::new_v4(), "hello"),
                remote
            );
            assert_eq!(result, Err(LiveCodexError::StaleRequest));
        }
        let (_root, adapter, id, _) = fixture();
        let (client, mut server) = pair().await;
        for text in [String::new(), "x".repeat(1024 * 1024), "bad\0input".into()] {
            assert_eq!(
                client
                    .start_empty_turn(&adapter, id, Uuid::new_v4(), &text)
                    .await,
                Err(LiveCodexError::Rejected)
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                .await
                .is_err()
        );
    }

    #[test]
    fn metadata_rejects_identity_paths_and_noninteractive_sources_without_writes() {
        let (_root, adapter, id, value) = fixture();
        assert!(parse_metadata(&adapter, id, &value).unwrap().is_some());
        for (key, wrong) in [
            ("id", json!(Uuid::new_v4())),
            ("cwd", json!("relative")),
            (
                "path",
                json!(adapter.home().join(format!("rollout-{id}.jsonl"))),
            ),
        ] {
            let mut changed = value.clone();
            changed[key] = wrong;
            assert_eq!(
                parse_metadata(&adapter, id, &changed),
                Err(LiveCodexError::Incompatible)
            );
        }
        for source in [
            json!({"subAgent":{"thread_spawn":{}}}),
            json!("exec"),
            json!("unknown"),
            Value::Null,
        ] {
            let mut changed = value.clone();
            changed["source"] = source;
            assert_eq!(parse_metadata(&adapter, id, &changed).unwrap(), None);
        }
        for (key, wrong) in [
            ("ephemeral", json!(true)),
            ("status", json!({"type":"active"})),
            ("turns", json!([{"id":"turn"}])),
        ] {
            let mut changed = value.clone();
            changed[key] = wrong;
            assert_eq!(parse_metadata(&adapter, id, &changed).unwrap(), None);
        }
        assert!(!adapter.home().join("sessions").exists());
    }

    #[test]
    fn malformed_rollout_cannot_be_hidden_by_empty_discovery() {
        let (_root, adapter, id, value) = fixture();
        let path = PathBuf::from(value["path"].as_str().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "broken\n").unwrap();
        assert!(parse_metadata(&adapter, id, &value).unwrap().is_none());
        let mut cache = crate::CodexSessionDiscoveryCache::default();
        let active = HashSet::from([id]);
        assert!(
            adapter
                .discover_active_sessions_cached(&active, &mut cache)
                .unwrap()
                .is_empty()
        );
        assert!(cache.unrecorded_ids(&active).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn absent_rollout_under_linked_ancestor_is_rejected() {
        let (_root, adapter, id, value) = fixture();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), adapter.home().join("sessions")).unwrap();
        assert_eq!(
            parse_metadata(&adapter, id, &value),
            Err(LiveCodexError::Incompatible)
        );
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn absent_rollout_under_junction_is_rejected() {
        let (_root, adapter, id, value) = fixture();
        let outside = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new("cmd.exe");
        vibe_platform::configure_background_command(&mut command);
        let status = command
            .args(["/d", "/c", "mklink", "/J"])
            .arg(adapter.home().join("sessions"))
            .arg(outside.path())
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        assert_eq!(
            parse_metadata(&adapter, id, &value),
            Err(LiveCodexError::Incompatible)
        );
        std::fs::remove_dir(adapter.home().join("sessions")).unwrap();
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn slow_metadata_is_bounded_and_discards_connection_without_cached_results() {
        let (_root, adapter, id, _) = fixture();
        let (client, mut server) = pair().await;
        let observer = EmptyCodexObserver {
            connection: Mutex::new(Some((adapter.home().to_owned(), client))),
        };
        let missing = HashSet::from([id]);
        let pending = observer.discover(&adapter, &missing);
        let remote = async {
            assert_eq!(read(&mut server).await["method"], "thread/loaded/list");
            // Keep the socket open and deliberately leave the request unanswered.
            std::future::pending::<()>().await;
        };
        tokio::select! {
            result = pending => assert_eq!(result, Err(LiveCodexError::Unavailable)),
            () = remote => unreachable!(),
        }
        assert!(observer.connection.lock().await.is_none());
        assert!(!adapter.home().join("sessions").exists());
    }

    #[tokio::test]
    async fn loaded_pages_only_query_exact_active_ids_without_resuming_or_reading_history() {
        let (_root, adapter, id, value) = fixture();
        let (client, mut server) = pair().await;
        let remote = tokio::spawn(async move {
            let first = read(&mut server).await;
            assert_eq!(first["method"], "thread/loaded/list");
            send(
                &mut server,
                json!({"id":first["id"],"result":{"data":[Uuid::new_v4()],"nextCursor":"page-2"}}),
            )
            .await;
            let next = read(&mut server).await;
            assert_eq!(next["params"]["cursor"], "page-2");
            send(
                &mut server,
                json!({"id":next["id"],"result":{"data":[id],"nextCursor":null}}),
            )
            .await;
            let metadata = read(&mut server).await;
            assert_eq!(metadata["method"], "thread/read");
            assert_eq!(
                metadata["params"],
                json!({"threadId":id,"includeTurns":false})
            );
            send(
                &mut server,
                json!({"id":metadata["id"],"result":{"thread":value}}),
            )
            .await;
            server
        });
        let sessions = query(&client, &adapter, &HashSet::from([id]))
            .await
            .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].native_id, id);
        let _server = remote.await.unwrap();
        assert!(!adapter.home().join("sessions").exists());
    }

    #[tokio::test]
    async fn repeated_loaded_cursor_fails_closed() {
        let (_root, adapter, id, _) = fixture();
        let (client, mut server) = pair().await;
        let remote = tokio::spawn(async move {
            for _ in 0..2 {
                let request = read(&mut server).await;
                send(
                    &mut server,
                    json!({"id":request["id"],"result":{"data":[],"nextCursor":"repeat"}}),
                )
                .await;
            }
            server
        });
        assert_eq!(
            query(&client, &adapter, &HashSet::from([id])).await,
            Err(LiveCodexError::Incompatible)
        );
        let _server = remote.await.unwrap();
    }
}
