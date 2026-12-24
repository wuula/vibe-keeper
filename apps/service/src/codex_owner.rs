//! A UUID's writer and authenticated Host determine its engine; recent/origin never authorize it.
mod catalog;
mod connections;
mod context;
use super::{ServiceState, TerminalRecord, internal_error, storage_api_error};
use connections::{CatalogConnections, ObservationPeer};
use std::sync::Arc;
use vibe_integrations::{CodexAdapter, LiveCodex, LiveCodexError};
use vibe_platform::{NativeProcessIdentity, native_process_is_descendant, native_process_snapshot};
use vibe_protocol::{
    ApiError, ErrorCode, HostCodexRuntimeIdentity, TerminalIntegration, ToolKind, ToolSessionId,
};
use vibe_storage::WorkspaceRepository;

type OwnerCandidate = (
    vibe_protocol::TerminalId,
    vibe_protocol::HostGeneration,
    uuid::Uuid,
    CodexAdapter,
);
type OwnerKey = (vibe_protocol::TerminalId, vibe_protocol::HostGeneration);
type OwnerLock = std::sync::Weak<tokio::sync::Mutex<()>>;
#[derive(Default)]
pub(super) struct OwnerOperations(std::sync::Mutex<std::collections::HashMap<OwnerKey, OwnerLock>>);

impl OwnerOperations {
    pub(super) async fn lock(
        &self,
        terminal: vibe_protocol::TerminalId,
        generation: vibe_protocol::HostGeneration,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let operation = {
            let mut operations = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            operations.retain(|_, value| value.strong_count() > 0);
            if let Some(operation) = operations
                .get(&(terminal, generation))
                .and_then(std::sync::Weak::upgrade)
            {
                operation
            } else {
                let operation = Arc::new(tokio::sync::Mutex::new(()));
                operations.insert((terminal, generation), Arc::downgrade(&operation));
                operation
            }
        };
        operation.lock_owned().await
    }
}

pub(super) struct OwnedCodexTarget {
    pub adapter: CodexAdapter,
    pub native: Arc<LiveCodex>,
    pub id: uuid::Uuid,
    runtime: HostCodexRuntimeIdentity,
    terminal: TerminalRecord,
    writer: NativeProcessIdentity,
    host: Arc<super::HostProcessClient>,
}

pub(super) fn owner_error(_: impl std::fmt::Display) -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "verified Codex UUID owner unavailable",
        false,
    )
}

impl OwnedCodexTarget {
    pub(super) async fn mutation(
        &self,
        state: &ServiceState,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, ApiError> {
        let operation = state
            .codex_owner_operations
            .lock(self.terminal.terminal_id, self.terminal.host_generation)
            .await;
        self.revalidate(state).await?;
        Ok(operation)
    }
    pub(super) async fn record(
        &self,
    ) -> Result<Option<vibe_integrations::CodexSessionSummary>, ApiError> {
        let adapter = self.adapter.clone();
        let session = ToolSessionId::parse(format!(
            "codex:{}:{}",
            vibe_integrations::session_home_digest(adapter.home()),
            self.id
        ))
        .map_err(owner_error)?;
        tokio::task::spawn_blocking(move || adapter.read_session(&session).map_err(owner_error))
            .await
            .map_err(|_| internal_error())?
    }

    pub(super) async fn empty(&self) -> Result<vibe_integrations::EmptyCodexSession, ApiError> {
        let native = self.native.clone();
        let adapter = self.adapter.clone();
        let id = self.id;
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(native.verify_empty_thread(&adapter, id))
        })
        .await
        .map_err(|_| internal_error())?
        .map_err(native_error)
    }
    pub(super) fn generation(&self) -> uuid::Uuid {
        self.runtime.runtime_generation
    }
    pub(super) async fn revalidate(&self, state: &ServiceState) -> Result<(), ApiError> {
        state.running_terminal(self.terminal.terminal_id, self.terminal.host_generation)?;
        {
            let db = state.database.lock().map_err(|_| internal_error())?;
            if super::ReceiptRepository::new(&db)
                .terminal_end_requested(self.terminal.terminal_id, self.terminal.host_generation)
                .map_err(storage_api_error)?
            {
                return Err(owner_error("terminal end withdrew action authority"));
            }
        }
        if self.host.codex_runtime().await.map_err(owner_error)? != Some(self.runtime.clone()) {
            return Err(owner_error("changed runtime"));
        }
        vibe_platform::validate_owned_codex_endpoint(&self.runtime).map_err(owner_error)?;
        let adapter = self.adapter.clone();
        let id = self.id;
        let expected = self.writer;
        let engine = NativeProcessIdentity {
            process_id: self.runtime.process_id,
            started_at_us: self.runtime.started_at,
        };
        tokio::task::spawn_blocking(move || {
            let current = adapter
                .session_writer_process(id)
                .map_err(owner_error)?
                .ok_or_else(|| owner_error("missing writer"))?;
            let current = native_process_snapshot(current.process_id)
                .map_err(owner_error)?
                .identity;
            if current != expected
                || !native_process_is_descendant(current, engine).map_err(owner_error)?
            {
                return Err(owner_error("changed writer"));
            }
            Ok(())
        })
        .await
        .map_err(|_| internal_error())?
    }

    pub(super) async fn turn(
        &self,
        state: &ServiceState,
    ) -> Result<Option<super::CodexTurn>, ApiError> {
        let _operation = self.mutation(state).await?;
        self.turn_locked().await
    }

    pub(super) async fn turn_locked(&self) -> Result<Option<super::CodexTurn>, ApiError> {
        // Empty-thread observation never joins/materializes a rollout or sends a first turn.
        if self.record().await?.is_none() {
            self.empty().await?;
            return Ok(None);
        }
        self.native
            .latest_loaded_turn(self.id)
            .await
            .map_err(native_error)
    }
}

pub(super) fn native_error(error: LiveCodexError) -> ApiError {
    match error {
        LiveCodexError::OutcomeUnknown | LiveCodexError::Disconnected => {
            ApiError::outcome_unknown("Codex UUID operation could not be confirmed")
        }
        LiveCodexError::StaleRequest => ApiError::new(
            ErrorCode::StaleTarget,
            "Codex UUID or native turn changed",
            false,
        ),
        LiveCodexError::Rejected => {
            ApiError::new(ErrorCode::Conflict, "Codex rejected UUID operation", false)
        }
        _ => owner_error(error),
    }
}

impl ServiceState {
    pub(super) fn codex_session_has_owned_route(&self, session: &ToolSessionId) -> bool {
        let Ok(db) = self.database.lock() else {
            return true;
        };
        let Ok(records) = WorkspaceRepository::new(&db).list() else {
            return true;
        };
        records.iter().any(|r| {
            !r.integration.is_legacy()
                && r.tool_home.as_ref().is_some_and(|(tool, home)| {
                    *tool == ToolKind::Codex
                        && session.as_str().starts_with(&format!(
                            "codex:{}:",
                            vibe_integrations::session_home_digest(home)
                        ))
                })
        })
    }
    pub(super) async fn reject_owned_codex_process_route(
        &self,
        session: &ToolSessionId,
    ) -> Result<(), ApiError> {
        if self.owned_codex_target(session).await?.is_some() {
            return Err(owner_error("this action has no owned UUID implementation"));
        }
        Ok(())
    }
    /// None means no owned runtime can own this UUID. Unknown ownership is an error, never None.
    pub(super) async fn owned_codex_target(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<OwnedCodexTarget>, ApiError> {
        self.resolve_owned_codex_target(session, None).await
    }

    async fn resolve_owned_codex_target(
        &self,
        session: &ToolSessionId,
        connections: Option<&CatalogConnections>,
    ) -> Result<Option<OwnedCodexTarget>, ApiError> {
        if super::session_tool(session)? != ToolKind::Codex {
            return Ok(None);
        }
        let candidates = self.owned_codex_candidates(session)?;
        if candidates.is_empty() {
            return Ok(None);
        }
        let adapter = candidates[0].3.clone();
        let id = adapter.native_session_id(session).map_err(owner_error)?;
        let writer = tokio::task::spawn_blocking(move || {
            let writer = adapter
                .session_writer_process(id)
                .map_err(owner_error)?
                .ok_or_else(|| owner_error("writer unavailable"))?;
            native_process_snapshot(writer.process_id)
                .map(|s| s.identity)
                .map_err(owner_error)
        })
        .await
        .map_err(|_| internal_error())??;
        let mut found = None;
        for (terminal_id, generation, runtime_generation, adapter) in candidates {
            let terminal = self.running_terminal(terminal_id, generation)?;
            // Only a catalog scan shares this separate observation transport.
            let peer = if let Some(connections) = connections {
                connections.get(self, &terminal, runtime_generation).await?
            } else {
                ObservationPeer::connect(self, &terminal, runtime_generation).await?
            };
            let Some(peer) = peer else {
                continue;
            };
            let runtime = peer.runtime.clone();
            let engine = NativeProcessIdentity {
                process_id: runtime.process_id,
                started_at_us: runtime.started_at,
            };
            if !native_process_is_descendant(writer, engine).map_err(owner_error)? {
                continue;
            }
            if found.is_some() {
                return Err(owner_error("ambiguous owner"));
            }
            let native = peer.native(&adapter).await?;
            native.verify_loaded_main(id).await.map_err(native_error)?;
            let target = OwnedCodexTarget {
                adapter,
                native,
                id,
                runtime,
                terminal,
                writer,
                host: Arc::clone(&peer.host),
            };
            target.revalidate(self).await?;
            found = Some(target);
        }
        // A positively observed external writer may use existing legacy validation. Persisted
        // origins still fence its legacy path until external owner support is separately proven.
        Ok(found)
    }

    fn owned_codex_candidates(
        &self,
        session: &ToolSessionId,
    ) -> Result<Vec<OwnerCandidate>, ApiError> {
        let records = {
            let db = self.database.lock().map_err(|_| internal_error())?;
            let terminals = super::TerminalRepository::new(&db)
                .list()
                .map_err(storage_api_error)?;
            WorkspaceRepository::new(&db)
                .list()
                .map_err(storage_api_error)?
                .into_iter()
                .filter(|r| {
                    terminals.iter().any(|t| {
                        t.terminal_id == r.terminal_id
                            && t.host_generation == r.host_generation
                            && t.state != super::TerminalState::Ended
                    })
                })
                .collect::<Vec<_>>()
        };
        let mut candidates = Vec::new();
        for record in records {
            let TerminalIntegration::CodexPostPromptV1 {
                runtime_generation, ..
            } = record.integration
            else {
                continue;
            };
            let Some((ToolKind::Codex, home)) = record.tool_home else {
                continue;
            };
            if !session.as_str().starts_with(&format!(
                "codex:{}:",
                vibe_integrations::session_home_digest(&home)
            )) {
                continue;
            }
            let Some(config) = self.codex.as_ref() else {
                return Err(owner_error("missing executable"));
            };
            let executable = vibe_platform::owned_codex_executable(&config.executable)
                .ok_or_else(|| owner_error("unsupported executable"))?;
            let adapter = CodexAdapter::new(executable, home).map_err(owner_error)?;
            if !adapter.owns_session(session) {
                continue;
            }
            candidates.push((
                record.terminal_id,
                record.host_generation,
                runtime_generation,
                adapter,
            ));
        }
        Ok(candidates)
    }

    pub(super) fn codex_home_has_owned_route(
        &self,
        home: &std::path::Path,
    ) -> Result<bool, ApiError> {
        let db = self.database.lock().map_err(|_| internal_error())?;
        Ok(WorkspaceRepository::new(&db)
            .list()
            .map_err(storage_api_error)?
            .iter()
            .any(|r| {
                !r.integration.is_legacy()
                    && r.tool_home
                        .as_ref()
                        .is_some_and(|(tool, h)| *tool == ToolKind::Codex && h == home)
            }))
    }

    pub(super) async fn read_owned_codex(
        &self,
        session: &ToolSessionId,
        target: &OwnedCodexTarget,
    ) -> Result<vibe_protocol::ConversationReadResult, ApiError> {
        if target
            .adapter
            .native_session_id(session)
            .map_err(owner_error)?
            != target.id
        {
            return Err(owner_error("changed read target"));
        }
        let record = target.record().await?;
        target.revalidate(self).await?;
        if let Some(record) = record {
            let turn = target.turn(self).await?;
            let mut result = super::conversations::project_codex_record(record, Ok(turn));
            result.conversation.actions.fork = false;
            return Ok(result);
        }
        let empty = target.empty().await?;
        let mut conversation = super::conversations::empty_native_summary(
            ToolKind::Codex,
            target.adapter.home(),
            target.id,
            empty.working_directory,
            true,
        );
        conversation.actions.fork = false;
        Ok(vibe_protocol::ConversationReadResult {
            conversation,
            error_detail: None,
            record_too_large: false,
            history: Some(vibe_protocol::ConversationHistory {
                messages: vec![],
                diagnostics: vec![],
                truncated: false,
            }),
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runtime_mutation_and_end_are_serialized_without_blocking_other_hosts() {
        let operations = Arc::new(OwnerOperations::default());
        let terminal = vibe_protocol::TerminalId::new();
        let host = vibe_protocol::HostGeneration::new();
        let action = operations.lock(terminal, host).await;
        let contender = operations.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let end = tokio::spawn(async move {
            started_tx.send(()).unwrap();
            contender.lock(terminal, host).await
        });
        started_rx.await.unwrap();
        assert!(!end.is_finished());
        let _other = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            operations.lock(terminal, vibe_protocol::HostGeneration::new()),
        )
        .await
        .unwrap();
        drop(action);
        drop(
            tokio::time::timeout(std::time::Duration::from_secs(1), end)
                .await
                .unwrap()
                .unwrap(),
        );
    }
}
