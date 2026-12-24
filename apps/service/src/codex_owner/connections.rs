//! One catalog refresh may share transport, never writer or action authorization.
use super::{ServiceState, TerminalRecord, owner_error};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use vibe_integrations::{CodexAdapter, LiveCodex};
use vibe_protocol::{ApiError, HostCodexRuntimeIdentity, HostGeneration, TerminalId};

type Key = (TerminalId, HostGeneration, uuid::Uuid);

#[derive(Default)]
pub(super) struct CatalogConnections(tokio::sync::Mutex<HashMap<Key, Arc<ObservationPeer>>>);

pub(super) struct ObservationPeer {
    pub host: Arc<crate::HostProcessClient>,
    pub runtime: HostCodexRuntimeIdentity,
    native: tokio::sync::Mutex<Option<NativePeer>>,
}

struct NativePeer {
    home: PathBuf,
    client: Arc<LiveCodex>,
}

impl ObservationPeer {
    pub async fn connect(
        state: &ServiceState,
        terminal: &TerminalRecord,
        generation: uuid::Uuid,
    ) -> Result<Option<Arc<Self>>, ApiError> {
        let host = Arc::new(
            state
                .connect_host(terminal, terminal.output_sequence)
                .await?,
        );
        let Some(runtime) = host.codex_runtime().await.map_err(owner_error)? else {
            return Ok(None);
        };
        if runtime.runtime_generation != generation {
            return Err(owner_error("changed generation"));
        }
        Ok(Some(Arc::new(Self {
            host,
            runtime,
            native: tokio::sync::Mutex::new(None),
        })))
    }

    /// Called only after this UUID's actual writer was proven to belong to this engine.
    pub async fn native(&self, adapter: &CodexAdapter) -> Result<Arc<LiveCodex>, ApiError> {
        let mut native = self.native.lock().await;
        if let Some(client) = native.as_ref() {
            if client.home != adapter.home() {
                return Err(owner_error("changed observation namespace"));
            }
            return Ok(Arc::clone(&client.client));
        }
        let client = Arc::new(
            LiveCodex::connect_owned(adapter, &self.runtime)
                .await
                .map_err(owner_error)?,
        );
        *native = Some(NativePeer {
            home: adapter.home().to_path_buf(),
            client: Arc::clone(&client),
        });
        Ok(client)
    }
}

impl CatalogConnections {
    pub async fn get(
        &self,
        state: &ServiceState,
        terminal: &TerminalRecord,
        generation: uuid::Uuid,
    ) -> Result<Option<Arc<ObservationPeer>>, ApiError> {
        let key = (terminal.terminal_id, terminal.host_generation, generation);
        // This mutex belongs only to one optional catalog scan, never input or output.
        let mut peers = self.0.lock().await;
        if let Some(peer) = peers.get(&key) {
            if peer.host.codex_runtime().await.map_err(owner_error)? != Some(peer.runtime.clone()) {
                return Err(owner_error("changed cached runtime"));
            }
            return Ok(Some(Arc::clone(peer)));
        }
        let peer = ObservationPeer::connect(state, terminal, generation).await?;
        if let Some(peer) = &peer {
            peers.insert(key, Arc::clone(peer));
        }
        Ok(peer)
    }
}
