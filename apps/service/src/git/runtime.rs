//! ADR0453 §3 / ADR0467: per-repository write locks and the repository key. Writes are not
//! recorded and there is no undo: ADR0467 removed the operation log of ADR0455. ADR0509
//! removed the Git workbench store (it only held the AI commit-message settings).
use super::Location;
use std::sync::{Arc, Mutex};

/// Per-repository write locks and network operation state.
#[derive(Default)]
pub(crate) struct GitRuntime {
    locks: Mutex<std::collections::HashMap<std::path::PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    /// ADR0457: questions asked by Git/ssh during network operations.
    pub(super) prompts: super::askpass::Prompts,
    /// M11-T23: running and last finished fetch/pull/push per repository.
    pub(super) remote: super::remote::RemoteOps,
}

impl GitRuntime {
    /// One write at a time per repository (ADR0453 §3).
    pub(super) fn write_lock(&self, toplevel: &std::path::Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if locks.len() > 256 {
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(locks.entry(toplevel.to_path_buf()).or_default())
    }
}

/// Repository key for locks, prompts and network operations: the canonical top-level path.
pub(super) fn repo_key(location: &Location) -> String {
    location.toplevel.to_string_lossy().into_owned()
}
