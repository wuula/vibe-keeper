//! Durable confirmed stops only. Claim is persisted before constructing another spawn capability.
use super::{
    CodexLaunchError, CodexLaunchSpec, CodexResumeState, RunningGateway, StoppedCodexSession,
    directory,
};
use crate::model_gateway::native::ThreadHistory;
use sha2::{Digest, Sha256};
use std::path::Path;
use vibe_integrations::CodexRoutingCatalog;
use vibe_platform::{CodexRoutingExecutable, ModelConfigFiles};
use vibe_protocol::OperationId;
use vibe_storage::{
    Database, RoutingCheckpoint, RoutingCheckpointPhase, RoutingCheckpointRepository,
    RoutingRunPhase, RoutingRunRepository,
};

fn catalog_digest(catalog: &CodexRoutingCatalog) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"vk-stopped-catalog-v1");
    hash.update([u8::from(catalog.parallel_tools())]);
    hash.update(catalog.encoded().as_bytes());
    hash.finalize().into()
}
fn context_digest(
    executable: &Path,
    cwd: &Path,
    user_home: &Path,
) -> Result<[u8; 32], CodexLaunchError> {
    let paths = [executable, cwd, user_home].map(Path::to_str);
    if paths.iter().any(Option::is_none) {
        return Err(CodexLaunchError::InvalidPlan);
    }
    let raw = serde_json::to_vec(&("vk-stopped-context-v1", paths))
        .map_err(|_| CodexLaunchError::InvalidPlan)?;
    Ok(Sha256::digest(raw).into())
}
impl StoppedCodexSession {
    /// Consumes an awaited stop and saves metadata without native history or replay proofs.
    /// # Errors
    /// Changed files, stale publication/claim generations and storage failures are rejected.
    pub fn persist(self, database: &Database) -> Result<OperationId, CodexLaunchError> {
        if !self.can_persist {
            return Err(CodexLaunchError::Checkpoint);
        }
        self.state
            .executable
            .verify()
            .map_err(|_| CodexLaunchError::Filesystem)?;
        let operation = self.state.home.operation();
        verify_runtime(database, operation.as_uuid(), self.state.journal_parent)?;
        let record = RoutingCheckpoint {
            version: 1,
            home_operation: operation.as_uuid(),
            generation: uuid::Uuid::new_v4(),
            runtime_generation: self.state.journal_parent,
            phase: RoutingCheckpointPhase::Ready,
            home_digest: self
                .state
                .home
                .recovery_digest()
                .map_err(|_| CodexLaunchError::Filesystem)?,
            context_digest: context_digest(
                self.state.executable.path(),
                &self.state.cwd,
                &self.state.user_home,
            )?,
            catalog_digest: catalog_digest(&self.state.catalog),
            threads: self.history.checkpoint_threads()?,
        };
        RoutingCheckpointRepository::new(database)
            .publish(&record, self.state.claim)
            .map_err(|_| CodexLaunchError::Checkpoint)?;
        Ok(operation)
    }
}
impl RunningGateway {
    /// Verifies a registered durable stop and atomically consumes it before any native spawn.
    /// The caller must run bounded file/database work outside its shared async state lock.
    /// # Errors
    /// Missing/consumed checkpoints, source/context/file drift and CAS races fail without inference.
    pub fn claim_codex_checkpoint(
        &self,
        database: &Database,
        files: &ModelConfigFiles,
        spec: CodexLaunchSpec,
    ) -> Result<StoppedCodexSession, CodexLaunchError> {
        if !spec.working_directory.is_absolute() || !spec.user_home.is_absolute() {
            return Err(CodexLaunchError::InvalidPlan);
        }
        self.validate_codex_catalog(&spec.catalog)?;
        let repo = RoutingCheckpointRepository::new(database);
        let record = repo
            .get(spec.operation.as_uuid())
            .map_err(|_| CodexLaunchError::Checkpoint)?
            .filter(|record| record.phase == RoutingCheckpointPhase::Ready)
            .ok_or(CodexLaunchError::Checkpoint)?;
        verify_runtime(database, record.home_operation, record.runtime_generation)?;
        if record.catalog_digest != catalog_digest(&spec.catalog)
            || spec.model != spec.catalog.model()
        {
            return Err(CodexLaunchError::InvalidPlan);
        }
        let executable = CodexRoutingExecutable::observe(&spec.executable)
            .map_err(|_| CodexLaunchError::Filesystem)?;
        let cwd = directory(&spec.working_directory)?;
        let user_home = directory(&spec.user_home)?;
        if record.context_digest != context_digest(executable.path(), &cwd, &user_home)? {
            return Err(CodexLaunchError::InvalidPlan);
        }
        let home = files
            .reopen_codex_checked(spec.operation, record.home_digest)
            .map_err(|_| CodexLaunchError::Filesystem)?;
        let history = ThreadHistory::from_checkpoint(record.threads.clone())?;
        for writer in history.writers() {
            if !self
                .shared
                .endpoints
                .get(&writer.route)
                .is_some_and(|endpoint| {
                    endpoint.route.apis.responses
                        && endpoint
                            .route
                            .affinity(vibe_model_router::WireApi::Responses)
                            == *writer
                })
            {
                return Err(CodexLaunchError::InvalidPlan);
            }
        }
        repo.claim(record.home_operation, record.generation)
            .map_err(|_| CodexLaunchError::Checkpoint)?;
        let mut stopped = StoppedCodexSession::new(
            CodexResumeState {
                executable,
                home,
                cwd,
                user_home,
                catalog: spec.catalog,
                claim: Some(record.generation),
                journal_parent: record.runtime_generation,
            },
            history,
        );
        stopped.can_persist = false;
        Ok(stopped)
    }
}

fn verify_runtime(
    database: &Database,
    home: uuid::Uuid,
    expected: Option<uuid::Uuid>,
) -> Result<(), CodexLaunchError> {
    let record = RoutingRunRepository::new(database)
        .get(home)
        .map_err(|_| CodexLaunchError::Checkpoint)?;
    match (record, expected) {
        (None, None) => Ok(()),
        (Some(record), Some(generation))
            if record.phase == RoutingRunPhase::Stopped && record.generation == generation =>
        {
            Ok(())
        }
        _ => Err(CodexLaunchError::Checkpoint),
    }
}
