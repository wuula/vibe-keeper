//! A persisted origin grants historical reading, never permanent hiding or action authority.
use super::{CatalogConnections, ServiceState, owner_error};
use crate::{internal_error, storage_api_error};
use vibe_integrations::{CodexAdapter, LiveCodex};
use vibe_protocol::{
    ConversationReadResult, ConversationSummary, TerminalIntegration, ToolKind, ToolSessionId,
};
use vibe_storage::WorkspaceRepository;

async fn external_writer_identity(
    adapter: &CodexAdapter,
    id: uuid::Uuid,
) -> Result<
    (
        vibe_platform::ProcessIdentity,
        vibe_platform::NativeProcessIdentity,
    ),
    vibe_protocol::ApiError,
> {
    let adapter = adapter.clone();
    // Lock-owner discovery can run lsof/ps. Never execute it on the Service input executor.
    tokio::task::spawn_blocking(move || {
        let writer = adapter
            .session_writer_process(id)
            .map_err(owner_error)?
            .ok_or_else(|| owner_error("missing external writer"))?;
        let identity = vibe_platform::native_process_snapshot(writer.process_id)
            .map_err(owner_error)?
            .identity;
        Ok((writer, identity))
    })
    .await
    .map_err(|_| internal_error())?
}

impl ServiceState {
    pub(crate) fn post_prompt_origins(
        &self,
    ) -> Result<Vec<ToolSessionId>, vibe_protocol::ApiError> {
        let records = {
            let db = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRepository::new(&db)
                .list()
                .map_err(storage_api_error)?
        };
        let mut ids = std::collections::HashSet::new();
        for record in records {
            if let TerminalIntegration::CodexPostPromptV1 { origins, .. } =
                self.post_prompt.overlay(record).integration
            {
                ids.extend(origins.into_iter().map(|origin| origin.session_id));
            }
        }
        Ok(ids.into_iter().collect())
    }

    pub(crate) async fn recorded_owned_history(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<ConversationReadResult>, vibe_protocol::ApiError> {
        if !self.post_prompt_origins()?.contains(session) {
            return Ok(None);
        }
        let adapter = self.owned_history_adapter(session)?;
        let session = session.clone();
        tokio::task::spawn_blocking(move || {
            let id = adapter.native_session_id(&session).map_err(owner_error)?;
            // An error is unknown, not absence. Live writers must go through exact owner resolution.
            if adapter
                .session_writer_process(id)
                .map_err(owner_error)?
                .is_some()
            {
                return Ok(None);
            }
            let record = adapter.read_session(&session).map_err(owner_error)?;
            Ok(record.map(|record| {
                let mut result = crate::conversations::project_codex_record(record, Err(()));
                result.conversation.embedded_terminal = true;
                result.conversation.actions = vibe_protocol::ConversationActions {
                    send: false,
                    stop: false,
                    fork: false,
                    guard: false,
                    send_unavailable_reason: None,
                };
                result
            }))
        })
        .await
        .map_err(|_| internal_error())?
    }

    fn owned_history_adapter(
        &self,
        session: &ToolSessionId,
    ) -> Result<CodexAdapter, vibe_protocol::ApiError> {
        let records = {
            let db = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRepository::new(&db)
                .list()
                .map_err(storage_api_error)?
        };
        let config = self
            .codex
            .as_ref()
            .ok_or_else(|| owner_error("missing executable"))?;
        for record in records {
            if record.integration.is_legacy() {
                continue;
            }
            if let Some((ToolKind::Codex, home)) = record.tool_home {
                let adapter = CodexAdapter::new(&config.executable, home).map_err(owner_error)?;
                if adapter.owns_session(session) {
                    return Ok(adapter);
                }
            }
        }
        Err(owner_error("history namespace unavailable"))
    }

    pub(crate) async fn refresh_post_prompt_catalog(
        &self,
        conversations: &mut Vec<ConversationSummary>,
    ) -> Result<(), vibe_protocol::ApiError> {
        use futures_util::{StreamExt, stream};
        let mut ids = self.post_prompt_origins()?;
        if let Ok(active) = self.owned_home_active_sessions().await {
            for id in active {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        for row in conversations.iter() {
            if row.tool == ToolKind::Codex
                && self.codex_session_has_owned_route(&row.session_id)
                && !ids.contains(&row.session_id)
            {
                ids.push(row.session_id.clone());
            }
        }
        let connections = CatalogConnections::default();
        let connections = &connections;
        let mut pending = stream::iter(ids.into_iter().map(|id| async move {
            let item = self.post_prompt_catalog_item(&id, connections).await;
            (id, item)
        }))
        .buffer_unordered(4);
        while let Some((id, item)) = pending.next().await {
            if let Some(index) = conversations.iter().position(|row| row.session_id == id) {
                // A file's old originator is not proof of a current embedded owner.
                conversations[index].embedded_terminal = false;
                if let Ok(Some(item)) = item {
                    conversations[index] = item;
                }
            } else if let Ok(Some(item)) = item {
                conversations.push(item);
            }
        }
        Ok(())
    }

    async fn post_prompt_catalog_item(
        &self,
        id: &ToolSessionId,
        connections: &CatalogConnections,
    ) -> Result<Option<ConversationSummary>, vibe_protocol::ApiError> {
        if let Some(history) = self.recorded_owned_history(id).await? {
            return Ok(Some(history.conversation));
        }
        if let Some(target) = self
            .resolve_owned_codex_target(id, Some(connections))
            .await?
        {
            let mut row = self.read_owned_codex(id, &target).await?.conversation;
            row.embedded_terminal = true;
            return Ok(Some(row));
        }
        self.verified_external_codex_read(id)
            .await
            .map(|result| result.map(|r| r.conversation))
    }

    pub(crate) async fn verified_external_codex_read(
        &self,
        id: &ToolSessionId,
    ) -> Result<Option<ConversationReadResult>, vibe_protocol::ApiError> {
        // Resolve owner first even for persisted origins: no default engine contact on ambiguity.
        if self.owned_codex_target(id).await?.is_some() {
            return Err(owner_error("owned writer is not external"));
        }
        let historical_origin = self.post_prompt_origins()?.contains(id);
        let adapter = self.owned_history_adapter(id)?;
        let native_id = adapter.native_session_id(id).map_err(owner_error)?;
        let writer = external_writer_identity(&adapter, native_id).await?;
        let native = LiveCodex::connect(&adapter).await.map_err(owner_error)?;
        native
            .verify_loaded_main(native_id)
            .await
            .map_err(owner_error)?;
        let reading_adapter = adapter.clone();
        let reading_id = id.clone();
        let record = tokio::task::spawn_blocking(move || {
            reading_adapter
                .read_session(&reading_id)
                .map_err(owner_error)
        })
        .await
        .map_err(|_| internal_error())??;
        let mut result = if let Some(record) = record {
            let turn = native
                .latest_loaded_turn(native_id)
                .await
                .map_err(owner_error)?;
            crate::conversations::project_codex_record(record, Ok(turn))
        } else {
            let empty_adapter = adapter.clone();
            let empty = tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current()
                    .block_on(native.verify_empty_thread(&empty_adapter, native_id))
            })
            .await
            .map_err(|_| internal_error())?
            .map_err(owner_error)?;
            ConversationReadResult {
                conversation: crate::conversations::empty_native_summary(
                    ToolKind::Codex,
                    adapter.home(),
                    native_id,
                    empty.working_directory,
                    false,
                ),
                error_detail: None,
                record_too_large: false,
                history: Some(vibe_protocol::ConversationHistory {
                    messages: vec![],
                    diagnostics: vec![],
                    truncated: false,
                }),
            }
        };
        if external_writer_identity(&adapter, native_id).await? != writer {
            return Err(owner_error("changed external writer"));
        }
        result.conversation.embedded_terminal = false;
        if historical_origin {
            result.conversation.actions = vibe_protocol::ConversationActions {
                send: false,
                stop: false,
                fork: false,
                guard: false,
                send_unavailable_reason: None,
            };
        }
        Ok(Some(result))
    }
}

impl ServiceState {
    pub(crate) async fn read_post_prompt_conversation(
        &self,
        id: &ToolSessionId,
    ) -> Result<Option<ConversationReadResult>, vibe_protocol::ApiError> {
        if crate::session_tool(id)? != ToolKind::Codex {
            return Ok(None);
        }
        let mut result = if let Some(history) = self.recorded_owned_history(id).await? {
            history
        } else if let Some(target) = self.owned_codex_target(id).await? {
            self.read_owned_codex(id, &target).await?
        } else if self.codex_session_has_owned_route(id) {
            self.verified_external_codex_read(id)
                .await?
                .ok_or_else(|| owner_error("external record unavailable"))?
        } else {
            return Ok(None);
        };
        result.conversation.display_name = self
            .workspace_preferences()?
            .session_names
            .get(id.as_str())
            .cloned();
        self.observe_terminal_reply(&result.conversation, crate::confirmed_message_id(&result));
        Ok(Some(result))
    }
}

impl ServiceState {
    async fn owned_home_active_sessions(
        &self,
    ) -> Result<Vec<ToolSessionId>, vibe_protocol::ApiError> {
        let homes = {
            let db = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRepository::new(&db)
                .list()
                .map_err(storage_api_error)?
                .into_iter()
                .filter(|r| !r.integration.is_legacy())
                .filter_map(|r| r.tool_home)
                .filter_map(|(tool, home)| (tool == ToolKind::Codex).then_some(home))
                .collect::<std::collections::HashSet<_>>()
        };
        let Some(config) = self.codex.as_ref() else {
            return Ok(vec![]);
        };
        let executable = config.executable.clone();
        tokio::task::spawn_blocking(move || {
            let mut ids = Vec::new();
            for home in homes {
                let adapter = CodexAdapter::new(&executable, home).map_err(owner_error)?;
                for id in adapter.active_session_ids().map_err(owner_error)? {
                    ids.push(
                        ToolSessionId::parse(format!(
                            "codex:{}:{id}",
                            vibe_integrations::session_home_digest(adapter.home())
                        ))
                        .map_err(owner_error)?,
                    );
                }
            }
            Ok(ids)
        })
        .await
        .map_err(|_| internal_error())?
    }
}
