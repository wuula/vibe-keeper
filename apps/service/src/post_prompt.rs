//! Optional metadata has its own Host connections, native proxy, memory lock and disk writer.
//! No observation task borrows the terminal input connection or writes the primary database.
use super::{
    ServiceState, TerminalRecord, TerminalRepository, TerminalState, WorkspaceTerminalRecord,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use vibe_integrations::{CodexAdapter, LiveCodex};
use vibe_protocol::{
    CodexHookEvent, HostCodexObservationBatch, HostGeneration, PostPromptCapabilities,
    RecentSessionObservation, SessionOrigin, TerminalId, TerminalIntegration, ToolKind,
    ToolSessionId,
};
use vibe_storage::{PostPromptProjectionStore, WorkspaceRepository};

type Key = (TerminalId, HostGeneration, uuid::Uuid);
type Store = Option<Result<PostPromptProjectionStore, ()>>;
const POLL: Duration = Duration::from_millis(100);
const LIVE_TTL: Duration = Duration::from_secs(3);
const MAX_ORIGINS: usize = 10_000;

#[derive(Default)]
pub(super) struct ObservationRuntime {
    snapshots: Mutex<HashMap<Key, Snapshot>>,
    store: Arc<Mutex<Store>>,
}

struct Snapshot {
    record: WorkspaceTerminalRecord,
    prompt_watermark: u64,
    last_verified: Option<Instant>,
}

fn key(record: &WorkspaceTerminalRecord) -> Option<Key> {
    match &record.integration {
        TerminalIntegration::CodexPostPromptV1 {
            runtime_generation, ..
        } => Some((
            record.terminal_id,
            record.host_generation,
            *runtime_generation,
        )),
        TerminalIntegration::Legacy => None,
    }
}

fn history_only(integration: &mut TerminalIntegration) {
    if let TerminalIntegration::CodexPostPromptV1 {
        capabilities,
        recent,
        origins,
        ..
    } = integration
    {
        *capabilities = PostPromptCapabilities::default();
        capabilities.origin_history = !origins.is_empty();
        *recent = None;
    }
}

fn session(home: &std::path::Path, native: uuid::Uuid) -> Option<ToolSessionId> {
    if native.is_nil() {
        return None;
    }
    ToolSessionId::parse(format!(
        "codex:{}:{native}",
        vibe_integrations::session_home_digest(home)
    ))
    .ok()
}

impl ObservationRuntime {
    pub(super) fn contains_session(&self, session: &ToolSessionId) -> bool {
        self.snapshots.lock().is_ok_and(|snapshots| snapshots.values().any(|snapshot| {
            matches!(&snapshot.record.integration, TerminalIntegration::CodexPostPromptV1 { recent, origins, .. }
                if recent.as_ref().is_some_and(|r| &r.session_id == session) || origins.iter().any(|o| &o.session_id == session))
        }))
    }
    /// A synchronous, short-lock overlay. Callers never wait for an observer or a disk write.
    pub(super) fn overlay(&self, mut record: WorkspaceTerminalRecord) -> WorkspaceTerminalRecord {
        let Some(key) = key(&record) else {
            return record;
        };
        history_only(&mut record.integration);
        if let Ok(snapshots) = self.snapshots.lock()
            && let Some(snapshot) = snapshots.get(&key)
        {
            record.integration = snapshot.record.integration.clone();
            if snapshot
                .last_verified
                .is_none_or(|seen| seen.elapsed() > LIVE_TTL)
                && let TerminalIntegration::CodexPostPromptV1 {
                    capabilities,
                    origins,
                    ..
                } = &mut record.integration
            {
                *capabilities = PostPromptCapabilities::default();
                capabilities.origin_history = !origins.is_empty();
            }
        }
        record
    }

    fn publish_batch(
        &self,
        key: Key,
        batch: HostCodexObservationBatch,
        now_ms: u64,
    ) -> Result<bool, ()> {
        if batch.runtime_generation != key.2 || batch.observations.len() > 64 {
            return Err(());
        }
        let mut snapshots = self.snapshots.lock().map_err(|_| ())?;
        let snapshot = snapshots.get_mut(&key).ok_or(())?;
        let home = &snapshot.record.tool_home.as_ref().ok_or(())?.1;
        let TerminalIntegration::CodexPostPromptV1 {
            capabilities,
            recent,
            ..
        } = &mut snapshot.record.integration
        else {
            return Err(());
        };
        // The attested initial tool, not a later shell command, owns this capability.
        capabilities.recent_observation = batch.initial_tool_live;
        let mut changed = !batch.initial_tool_live && recent.is_some();
        if !batch.initial_tool_live {
            *recent = None;
        }
        for event in batch.observations {
            if event.runtime_generation != key.2
                || event.event != CodexHookEvent::UserPromptSubmit
                || event.sequence <= snapshot.prompt_watermark
            {
                continue;
            }
            let Some(session_id) = session(home, event.native_session_id) else {
                continue;
            };
            snapshot.prompt_watermark = event.sequence;
            if batch.initial_tool_live {
                changed = true;
                *recent = Some(RecentSessionObservation {
                    session_id,
                    runtime_generation: key.2,
                    sequence: event.sequence,
                    observed_at_ms: now_ms,
                });
            }
        }
        snapshot.last_verified = Some(Instant::now());
        Ok(changed)
    }

    fn publish_origins(&self, key: Key, native: &[uuid::Uuid]) -> Result<bool, ()> {
        let mut snapshots = self.snapshots.lock().map_err(|_| ())?;
        let snapshot = snapshots.get_mut(&key).ok_or(())?;
        let home = &snapshot.record.tool_home.as_ref().ok_or(())?.1;
        let TerminalIntegration::CodexPostPromptV1 {
            capabilities,
            origins,
            ..
        } = &mut snapshot.record.integration
        else {
            return Err(());
        };
        let additions = native
            .iter()
            .map(|id| session(home, *id).ok_or(()))
            .collect::<Result<Vec<_>, _>>()?;
        let known = origins
            .iter()
            .map(|o| o.session_id.clone())
            .collect::<HashSet<_>>();
        let additions = additions
            .into_iter()
            .filter(|id| !known.contains(id))
            .collect::<HashSet<_>>();
        if origins.len() + additions.len() > MAX_ORIGINS {
            return Err(());
        }
        let mut additions = additions.into_iter().collect::<Vec<_>>();
        additions.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        let changed = !additions.is_empty();
        origins.extend(additions.into_iter().map(|session_id| SessionOrigin {
            session_id,
            runtime_generation: key.2,
        }));
        capabilities.origin_history = true;
        // The attested origin proxy establishes this generation's native UUID capability;
        // each individual action still resolves/revalidates its writer and end-intent fence.
        capabilities.uuid_actions = true;
        Ok(changed)
    }

    fn unavailable(&self, key: Key) {
        if let Ok(mut snapshots) = self.snapshots.lock()
            && let Some(snapshot) = snapshots.get_mut(&key)
        {
            history_only(&mut snapshot.record.integration);
            snapshot.last_verified = None;
        }
    }

    async fn disk<T: Send + 'static>(
        &self,
        path: PathBuf,
        operation: impl FnOnce(&PostPromptProjectionStore) -> Result<T, ()> + Send + 'static,
    ) -> Result<T, ()> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            let mut slot = store.lock().map_err(|_| ())?;
            let store =
                slot.get_or_insert_with(|| PostPromptProjectionStore::open(&path).map_err(|_| ()));
            let Ok(store) = store.as_ref() else {
                return Err(());
            };
            operation(store)
        })
        .await
        .map_err(|_| ())?
    }

    async fn restore(&self, path: PathBuf, mut record: WorkspaceTerminalRecord) -> Result<Key, ()> {
        let key = key(&record).ok_or(())?;
        let seed = record.clone();
        let persisted = self
            .disk(path, move |store| store.load(&seed).map_err(|_| ()))
            .await?;
        if let Some(integration) = persisted {
            record.integration = integration;
        }
        history_only(&mut record.integration);
        // Do not accept events queued before this Service observer was established.
        let watermark = vibe_platform::owned_codex_observation_sequence().map_err(|_| ())?;
        self.snapshots.lock().map_err(|_| ())?.insert(
            key,
            Snapshot {
                record,
                prompt_watermark: watermark,
                last_verified: None,
            },
        );
        Ok(key)
    }

    async fn persist(self: &Arc<Self>, path: PathBuf, key: Key) -> Result<(), ()> {
        let runtime = Arc::clone(self);
        self.disk(path, move |store| {
            // Read the newest merged snapshot only AFTER acquiring the separate disk lock.
            // Slow concurrent writers therefore cannot overwrite a newer prompt/origin batch.
            let record = runtime
                .snapshots
                .lock()
                .map_err(|_| ())?
                .get(&key)
                .ok_or(())?
                .record
                .clone();
            store.save(&record).map_err(|_| ())
        })
        .await
    }
}

impl ServiceState {
    fn observation_path(&self) -> PathBuf {
        self.state_root.join("post-prompt-observations.sqlite3")
    }

    pub(super) async fn run_post_prompt_observations(self: Arc<Self>) {
        let mut workers: HashMap<Key, super::GuardWorker> = HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let database = Arc::clone(&self.database);
            let Ok(Ok(records)) = tokio::task::spawn_blocking(move || {
                let db = database.lock().map_err(|_| ())?;
                let terminals = TerminalRepository::new(&db).list().map_err(|_| ())?;
                let metadata = WorkspaceRepository::new(&db).list().map_err(|_| ())?;
                Ok::<_, ()>(
                    metadata
                        .into_iter()
                        .filter_map(|meta| {
                            let key = key(&meta)?;
                            let terminal = terminals.iter().find(|t| {
                                t.terminal_id == key.0
                                    && t.host_generation == key.1
                                    && t.state != TerminalState::Ended
                                    // A worker retains this exact identity for reconnects.
                                    // Capturing Creating would retain its missing identity
                                    // forever, even after the launch commits a live Host.
                                    && t.state != TerminalState::Creating
                                    && t.process_id.is_some()
                                    && t.process_started_at.is_some()
                            })?;
                            Some((key, terminal.clone(), meta))
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .await
            else {
                continue;
            };
            let live = records
                .iter()
                .map(|(key, _, _)| *key)
                .collect::<HashSet<_>>();
            workers.retain(|key, _| {
                if live.contains(key) {
                    true
                } else {
                    self.post_prompt.unavailable(*key);
                    false
                }
            });
            for (key, terminal, metadata) in records {
                workers.entry(key).or_insert_with(|| {
                    let state = Arc::clone(&self);
                    super::GuardWorker(tokio::spawn(async move {
                        state.observe_post_prompt(terminal, metadata).await;
                    }))
                });
            }
        }
    }

    async fn observe_post_prompt(
        self: Arc<Self>,
        terminal: TerminalRecord,
        metadata: WorkspaceTerminalRecord,
    ) {
        let Ok(key) = self
            .post_prompt
            .restore(self.observation_path(), metadata.clone())
            .await
        else {
            return;
        };
        let source_state = Arc::clone(&self);
        let source_terminal = terminal.clone();
        let _origins = super::GuardWorker(tokio::spawn(async move {
            source_state
                .observe_post_prompt_origins(key, source_terminal, metadata)
                .await;
        }));
        loop {
            // This connection is never inserted into host_sessions or returned to input callers.
            if let Ok(client) = self.connect_host(&terminal, terminal.output_sequence).await {
                while let Ok(batch) = client.codex_observations().await {
                    let now = super::unix_time_millis().unwrap_or(0);
                    let Ok(changed) = self.post_prompt.publish_batch(key, batch, now) else {
                        break;
                    };
                    // Publish in memory first; failures drop optional persistence only.
                    if changed {
                        let _ = self.post_prompt.persist(self.observation_path(), key).await;
                    }
                    tokio::time::sleep(POLL).await;
                }
            }
            self.post_prompt.unavailable(key);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    async fn observe_post_prompt_origins(
        &self,
        key: Key,
        terminal: TerminalRecord,
        metadata: WorkspaceTerminalRecord,
    ) {
        let Some((ToolKind::Codex, home)) = metadata.tool_home else {
            return;
        };
        let Some(config) = self.codex.as_ref() else {
            return;
        };
        let Some(executable) = vibe_platform::owned_codex_executable(&config.executable) else {
            return;
        };
        let Ok(adapter) = CodexAdapter::new(executable, home) else {
            return;
        };
        loop {
            if let Ok(host) = self.connect_host(&terminal, terminal.output_sequence).await
                && let Ok(Some(runtime)) = host.codex_runtime().await
                && runtime.runtime_generation == key.2
                && let Ok(client) = LiveCodex::connect_owned(&adapter, &runtime).await
            {
                loop {
                    if self
                        .read_post_prompt_origins(key, &host, &client, &runtime)
                        .await
                        .is_err()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn read_post_prompt_origins(
        &self,
        key: Key,
        host: &super::HostProcessClient,
        client: &LiveCodex,
        runtime: &vibe_protocol::HostCodexRuntimeIdentity,
    ) -> Result<(), ()> {
        let mut cursor = None;
        let mut cursors = HashSet::new();
        let mut count = 0;
        loop {
            let page = vibe_integrations::owned_codex_origin_page(client, cursor.as_deref())
                .await
                .map_err(|_| ())?;
            count += page.native_ids.len();
            if count > MAX_ORIGINS
                || host.codex_runtime().await.map_err(|_| ())? != Some(runtime.clone())
            {
                return Err(());
            }
            if self.post_prompt.publish_origins(key, &page.native_ids)? {
                let _ = self.post_prompt.persist(self.observation_path(), key).await;
            }
            let Some(next) = page.next_cursor else {
                return Ok(());
            };
            if !cursors.insert(next.clone()) || cursors.len() > 1024 {
                return Err(());
            }
            cursor = Some(next);
        }
    }
}

#[cfg(test)]
mod tests;
