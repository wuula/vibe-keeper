//! Local continuation coordinator. Plans are ephemeral; accepted operations are never replayed.
use super::{
    ApiError, ErrorCode, Hello, ReceiptRepository, ReceiptState, Request, RequestDigest, Response,
    ServiceState, StorageError, ToolRuntimeConfig, Value, decode_params, internal_error,
    serialize_result, storage_api_error, unix_time_millis,
};
use std::{collections::HashMap, path::PathBuf};
use vibe_platform::NativeSessionLaunch;
use vibe_protocol::{
    ComponentKind, ContinuationConfirmation, ContinuationDiscard, ContinuationFailure,
    ContinuationLaunch, ContinuationMode, ContinuationModeCapability, ContinuationOperation,
    ContinuationOperationQuery, ContinuationPlan, ContinuationPrepare, ContinuationPreview,
    ContinuationSource, ContinuationTerminal, ConversationLaunchRequest, ConversationLaunchState,
    ConversationReadRequest, ConversationRuntimeStatus, HostResizeRequest, OperationId, Revision,
    TerminalCreateRequest, TerminalCreateResult, ToolKind, UuidTargetRequest, WorkspaceTarget,
};

mod claude_import;
mod codex_config;

#[derive(Default)]
pub(super) struct Plans {
    entries: HashMap<uuid::Uuid, Prepared>,
}
struct Prepared {
    public: ContinuationPlan,
    request: ContinuationPrepare,
    launch: NativeSessionLaunch,
    boundary: RequestDigest,
    config: Option<String>,
    selected_config: Option<RequestDigest>,
    executable: RequestDigest,
    version: Option<String>,
    snapshot: Option<PathBuf>,
    consumed: Option<ContinuationLaunch>,
    codex_fork: Option<codex_config::CodexConfigFork>,
}
fn failure(reason: ContinuationFailure) -> ApiError {
    // Fixed classifications only; no native error, path or conversation text in error messages.
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        serde_json::to_value(reason)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
        false,
    )
}
fn now() -> Result<u64, ApiError> {
    unix_time_millis().map_err(|_| internal_error())
}
fn mode_name(mode: ContinuationMode) -> &'static str {
    match mode {
        ContinuationMode::NativeFork => "native_fork",
        ContinuationMode::TextHandoff => "text_handoff",
        ContinuationMode::Blank => "blank",
    }
}
fn conflict() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "continuation plan already consumed or changed",
        false,
    )
}
fn digest<T: serde::Serialize>(value: &T) -> Result<RequestDigest, ApiError> {
    Ok(RequestDigest::sha256(
        &serde_json::to_vec(value).map_err(|_| internal_error())?,
    ))
}

pub(super) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if !peer.is_some_and(|p| p.component == ComponentKind::Desktop) {
        return Response::failure(
            request.request_id,
            ApiError::new(
                ErrorCode::Forbidden,
                "continuation requires local main window",
                false,
            ),
        );
    }
    let result = match request.method.as_str() {
        "continuation.prepare" => match decode_params(request) {
            Ok(p) => state
                .prepare_continuation(p)
                .await
                .and_then(serialize_result),
            Err(e) => Err(e),
        },
        "continuation.launch" => match decode_params(request) {
            Ok(p) => {
                let state = state.self_weak.upgrade();
                match state {
                    Some(state) => tokio::spawn(async move { state.launch_continuation(p).await })
                        .await
                        .map_err(|_| ApiError::outcome_unknown("continuation interrupted"))
                        .and_then(|v| v)
                        .and_then(serialize_result),
                    None => Err(internal_error()),
                }
            }
            Err(e) => Err(e),
        },
        "continuation.operation" => match decode_params::<ContinuationOperationQuery>(request) {
            Ok(p) => state
                .confirmed_continuation_operation(p.operation_id)
                .await
                .and_then(serialize_result),
            Err(e) => Err(e),
        },
        "continuation.discard" => match decode_params(request) {
            Ok(p) => state
                .discard_continuation(p)
                .await
                .and_then(serialize_result),
            Err(e) => Err(e),
        },
        _ => Err(super::invalid_request("unknown continuation method")),
    };
    match result {
        Ok(v) => super::success(request, v),
        Err(mut e) => {
            if e.code == ErrorCode::CapabilityUnavailable
                && serde_json::from_value::<ContinuationFailure>(Value::String(e.message.clone()))
                    .is_err()
            {
                e.message = "source_unverified".into();
            }
            Response::failure(request.request_id, e)
        }
    }
}

impl ServiceState {
    fn snapshot_root(&self) -> PathBuf {
        self.state_root
            .canonicalize()
            .unwrap_or_else(|_| self.state_root.clone())
            .join("continuation-snapshots")
    }
    fn check_source_receipts(
        &self,
        source: &ContinuationSource,
        failed: Option<OperationId>,
        accepted: Option<OperationId>,
    ) -> Result<(), ApiError> {
        let db = self.database.lock().map_err(|_| internal_error())?;
        let repo = ReceiptRepository::new(&db);
        if repo
            .has_unresolved_target_except(source.session_id.as_str(), accepted)
            .map_err(storage_api_error)?
        {
            return Err(failure(ContinuationFailure::OutcomeUnknown));
        }
        if let Some(id) = failed {
            let receipt = repo
                .get(id)
                .map_err(|_| failure(ContinuationFailure::SourceUnverified))?;
            if receipt.target_id != source.session_id.as_str() {
                return Err(failure(ContinuationFailure::SourceUnverified));
            }
            match receipt.state {
                ReceiptState::Pending | ReceiptState::OutcomeUnknown => {
                    return Err(failure(ContinuationFailure::OutcomeUnknown));
                }
                ReceiptState::Succeeded => return Err(failure(ContinuationFailure::SourceChanged)),
                ReceiptState::Failed => {}
            }
        }
        Ok(())
    }
    pub(super) async fn continuation_source(
        &self,
        request: &ContinuationPrepare,
    ) -> Result<
        (
            ToolRuntimeConfig,
            RequestDigest,
            Option<Vec<u8>>,
            ContinuationPreview,
        ),
        ApiError,
    > {
        self.continuation_source_recheck(request, None).await
    }
    /// An exact active session, or (ADR0358) a title hint the live Host title still names.
    /// A hint only selects a read-only context source; it grants no terminal operation.
    async fn verify_terminal_source(
        &self,
        terminal: &vibe_protocol::ContinuationTerminal,
        session: &vibe_protocol::ToolSessionId,
    ) -> Result<(), ApiError> {
        let list = self.workspace_list().await?;
        let active = list.terminals.iter().any(|t| {
            t.terminal.terminal_id == terminal.terminal_id
                && t.terminal.host_generation == terminal.host_generation
                && t.active_session_id.as_ref() == Some(session)
        });
        if active
            || self
                .title_source_matches(terminal.terminal_id, terminal.host_generation, session)
                .await
        {
            Ok(())
        } else {
            Err(failure(ContinuationFailure::SourceUnverified))
        }
    }

    async fn continuation_source_recheck(
        &self,
        request: &ContinuationPrepare,
        accepted: Option<OperationId>,
    ) -> Result<
        (
            ToolRuntimeConfig,
            RequestDigest,
            Option<Vec<u8>>,
            ContinuationPreview,
        ),
        ApiError,
    > {
        self.check_source_receipts(&request.source, request.failure_operation_id, accepted)?;
        if let Some(terminal) = &request.source.terminal {
            self.verify_terminal_source(terminal, &request.source.session_id)
                .await?;
        }
        let initial = self
            .read_conversation(ConversationReadRequest {
                session_id: request.source.session_id.clone(),
            })
            .await?;
        let summary = initial.conversation;
        if summary.not_started
            || matches!(
                summary.status,
                ConversationRuntimeStatus::InProgress
                    | ConversationRuntimeStatus::Unknown
                    | ConversationRuntimeStatus::Closed
            )
        {
            return Err(failure(ContinuationFailure::SourceBusy));
        }
        let (runtime, owner) = self.continuation_source_runtime(request).await?;
        let process = if owner.is_none() {
            Some(
                self.conversation_writer_process(request.source.session_id.clone())
                    .await?,
            )
        } else {
            None
        };
        let file_boundary = self
            .continuation_file_boundary(&runtime, &request.source.session_id)
            .await?;
        let preview = self
            .continuation_preview(&runtime, &request.source.session_id)
            .await?;
        let raw = continuation_raw_record(
            &runtime,
            summary.tool,
            &summary.session_id,
            // ADR0400/ADR0563: every cross-tool import uses the complete resolved history.
            summary.tool != request.tool,
        )
        .await?;
        let raw_digest = raw.as_ref().map(|b| RequestDigest::sha256(b));
        let boundary = digest(&(
            &summary.session_id,
            &summary.latest_message_id,
            &summary.native_turn_id,
            &summary.updated_at,
            summary.status,
            preview.first_message_id.clone(),
            preview.last_message_id.clone(),
            RequestDigest::sha256(preview.text.as_bytes()).as_bytes(),
            raw_digest.as_ref().map(RequestDigest::as_bytes),
            &file_boundary,
            process.as_ref().map(|p| (p.process_id, p.started_at)),
            request.source.runtime_generation,
        ))?;
        self.check_source_receipts(&request.source, request.failure_operation_id, accepted)?;
        if let Some(owner) = owner {
            owner.revalidate(self).await?;
        } else if Some(
            self.conversation_writer_process(request.source.session_id.clone())
                .await?,
        ) != process
        {
            return Err(failure(ContinuationFailure::SourceChanged));
        }
        if self
            .continuation_file_boundary(&runtime, &request.source.session_id)
            .await?
            != file_boundary
        {
            return Err(failure(ContinuationFailure::SourceChanged));
        }
        self.detail_reads.invalidate();
        let final_summary = self
            .read_conversation(ConversationReadRequest {
                session_id: request.source.session_id.clone(),
            })
            .await?
            .conversation;
        if final_summary.status != summary.status
            || final_summary.latest_message_id != summary.latest_message_id
            || final_summary.native_turn_id != summary.native_turn_id
            || final_summary.updated_at != summary.updated_at
        {
            return Err(failure(ContinuationFailure::SourceChanged));
        }
        Ok((runtime, boundary, raw, preview))
    }
    async fn continuation_source_runtime(
        &self,
        request: &ContinuationPrepare,
    ) -> Result<
        (
            ToolRuntimeConfig,
            Option<super::codex_owner::OwnedCodexTarget>,
        ),
        ApiError,
    > {
        // Resolve an authenticated runtime owner or an active external native process.
        let owner = self.owned_codex_target(&request.source.session_id).await?;
        let runtime = if let Some(owner) = &owner {
            let terminal = request
                .source
                .terminal
                .as_ref()
                .ok_or_else(|| failure(ContinuationFailure::SourceUnverified))?;
            let generation = request
                .source
                .runtime_generation
                .ok_or_else(|| failure(ContinuationFailure::SourceUnverified))?;
            self.uuid_action_context(UuidTargetRequest {
                session_id: request.source.session_id.clone(),
                terminal_id: terminal.terminal_id,
                host_generation: terminal.host_generation,
                runtime_generation: generation,
            })
            .await?;
            ToolRuntimeConfig {
                executable: owner.adapter.executable().to_path_buf(),
                home: owner.adapter.home().to_path_buf(),
            }
        } else {
            if request.source.runtime_generation.is_some() {
                return Err(failure(ContinuationFailure::SourceUnverified));
            }
            let active = self
                .active_terminal_target(request.source.session_id.clone())
                .await?;
            let tool = super::conversations::session_tool(&request.source.session_id)?;
            // ADR0391: pi has no native adapter; its live extension session is the source.
            // ADR0399: a pi source may live in another verified pi agent directory.
            // ADR0403: an agy source is its live Hook-verified conversation in the agy home.
            let runtime = if matches!(tool, ToolKind::Pi | ToolKind::Antigravity) {
                self.tool_runtime(tool).map(|runtime| ToolRuntimeConfig {
                    executable: runtime.executable.clone(),
                    home: active.home.clone(),
                })
            } else {
                self.session_runtime(tool, &request.source.session_id)?
            }
            .ok_or_else(|| failure(ContinuationFailure::SourceUnverified))?;
            if runtime.home.canonicalize().ok().as_ref() != Some(&active.home) {
                return Err(failure(ContinuationFailure::SourceUnverified));
            }
            runtime
        };
        Ok((runtime, owner))
    }
    async fn continuation_file_boundary(
        &self,
        runtime: &ToolRuntimeConfig,
        session: &vibe_protocol::ToolSessionId,
    ) -> Result<String, ApiError> {
        let runtime = runtime.clone();
        let session = session.clone();
        let tool = super::conversations::session_tool(&session)?;
        tokio::task::spawn_blocking(move || match tool {
            ToolKind::Claude => {
                vibe_integrations::ClaudeAdapter::new(runtime.executable, runtime.home)
                    .ok()
                    .and_then(|a| a.continuation_fingerprint(&session).ok())
            }
            ToolKind::Codex => {
                vibe_integrations::CodexAdapter::new(runtime.executable, runtime.home)
                    .ok()
                    .and_then(|a| a.continuation_fingerprint(&session).ok())
            }
            ToolKind::Pi => native_id_from_session(&session)
                .and_then(|id| vibe_integrations::pi_continuation_fingerprint(&runtime.home, id)),
            ToolKind::Antigravity => native_id_from_session(&session)
                .and_then(|id| vibe_integrations::agy_continuation_fingerprint(&runtime.home, id)),
        })
        .await
        .map_err(|_| internal_error())?
        .ok_or_else(|| failure(ContinuationFailure::SourceUnverified))
    }
    async fn continuation_preview(
        &self,
        runtime: &ToolRuntimeConfig,
        session: &vibe_protocol::ToolSessionId,
    ) -> Result<ContinuationPreview, ApiError> {
        let runtime = runtime.clone();
        let session = session.clone();
        let tool = super::conversations::session_tool(&session)?;
        let page = tokio::task::spawn_blocking(move || match tool {
            ToolKind::Claude => {
                vibe_integrations::ClaudeAdapter::new(runtime.executable, runtime.home)
                    .ok()
                    .and_then(|a| a.read_continuation_page(&session).ok())
            }
            ToolKind::Codex => {
                vibe_integrations::CodexAdapter::new(runtime.executable, runtime.home)
                    .ok()
                    .and_then(|a| a.read_continuation_page(&session).ok())
            }
            ToolKind::Pi => pi_continuation_page(&runtime.home, &session),
            ToolKind::Antigravity => agy_continuation_page(&runtime.home, &session),
        })
        .await
        .map_err(|_| internal_error())?
        .ok_or_else(|| failure(ContinuationFailure::SourceUnverified))?;
        Ok(vibe_integrations::continuation_preview(
            &page.history.messages,
            page.source_truncated || page.next_cursor.is_some(),
        ))
    }
    fn selected_config_digest(
        &self,
        request: &ContinuationPrepare,
    ) -> Result<Option<RequestDigest>, ApiError> {
        self.fork_saved_selection(request)?
            .as_ref()
            .map(|selection| {
                let record = self
                    .model_config_record(selection.config_id)
                    .map_err(|_| failure(ContinuationFailure::ConfigUnavailable))?;
                if record.summary.revision != selection.revision
                    || record.summary.tool != request.tool
                {
                    return Err(failure(ContinuationFailure::ConfigChanged));
                }
                self.model_config_files
                    .read(record.content_id)
                    .map(|bytes| RequestDigest::sha256(bytes.as_bytes()))
                    .map_err(|_| failure(ContinuationFailure::ConfigUnavailable))
            })
            .transpose()
    }
    pub(super) async fn continuation_version(
        &self,
        tool: ToolKind,
        runtime: &ToolRuntimeConfig,
    ) -> Result<String, ApiError> {
        let runtime = runtime.clone();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::task::spawn_blocking(move || match tool {
                ToolKind::Codex => {
                    vibe_integrations::CodexAdapter::new(runtime.executable, runtime.home)
                        .ok()
                        .and_then(|a| a.version().ok())
                }
                ToolKind::Claude => {
                    vibe_integrations::ClaudeAdapter::new(runtime.executable, runtime.home)
                        .ok()
                        .and_then(|a| a.version().ok())
                }
                ToolKind::Pi => {
                    vibe_integrations::pi_version(&runtime.executable, &runtime.home).ok()
                }
                ToolKind::Antigravity => vibe_integrations::agy_version(&runtime.executable).ok(),
            }),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .ok_or_else(|| failure(ContinuationFailure::NativeVersionUnavailable))
    }
    fn reclaim_continuation_resources(&self, plans: &mut Plans, time: u64) -> Result<(), ApiError> {
        let inventory = vibe_platform::continuation_snapshots(&self.snapshot_root())
            .map_err(|_| internal_error())?;
        let db = self.database.lock().map_err(|_| internal_error())?;
        let receipts = ReceiptRepository::new(&db);
        for (id, modified) in inventory {
            let receipt = receipts
                .continuation_for_plan(id)
                .map_err(storage_api_error)?;
            let expired = modified
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .is_some_and(|d| u128::from(time) >= d.as_millis() + 30 * 60 * 1000);
            let safe = match receipt {
                None => expired,
                Some(r) if r.state == ReceiptState::Failed => true,
                Some(r) if r.state == ReceiptState::Succeeded => r
                    .result
                    .and_then(|v| serde_json::from_value::<TerminalCreateResult>(v).ok())
                    .is_some_and(|created| {
                        vibe_storage::TerminalRepository::new(&db)
                            .get(created.terminal.terminal_id)
                            .is_ok_and(|record| {
                                record.host_generation == created.terminal.host_generation
                                    && record.state == vibe_storage::TerminalState::Ended
                            })
                    }),
                Some(_) => false,
            };
            if safe {
                vibe_platform::discard_continuation_snapshot(&self.snapshot_root(), id)
                    .map_err(|_| internal_error())?;
                plans.entries.remove(&id);
            }
        }
        plans
            .entries
            .retain(|_, p| p.snapshot.is_some() || p.consumed.is_none());
        Ok(())
    }
    fn expire_continuation_plans(&self, plans: &mut Plans, time: u64) -> Result<(), ApiError> {
        self.reclaim_continuation_resources(plans, time)?;
        let expired: Vec<_> = plans
            .entries
            .iter()
            .filter(|(_, p)| p.public.expires_at_ms <= time && p.consumed.is_none())
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(p) = plans.entries.remove(&id)
                && p.snapshot.is_some()
            {
                vibe_platform::discard_continuation_snapshot(&self.snapshot_root(), id)
                    .map_err(|_| internal_error())?;
            }
        }
        if plans.entries.len() >= 8 {
            return Err(ApiError::new(
                ErrorCode::CapacityExceeded,
                "continuation plan limit reached",
                false,
            ));
        }
        Ok(())
    }
    pub(super) async fn prepare_continuation(
        &self,
        request: ContinuationPrepare,
    ) -> Result<ContinuationPlan, ApiError> {
        let mut plans = self.continuations.lock().await;
        let time = now()?;
        self.expire_continuation_plans(&mut plans, time)?;
        let (source, boundary, raw, preview) = self.continuation_source(&request).await?;
        let id = uuid::Uuid::new_v4();
        let launch = self
            .project_launch_plan(&ConversationLaunchRequest {
                operation_id: OperationId::new(),
                project_id: None,
                workspace_root_id: None,
                directory: Some(request.directory.clone()),
                tool: request.tool,
                model_config: request.model_config.clone(),
                config_source: request.config_source.clone(),
            })
            .await
            .map_err(|_| failure(ContinuationFailure::ConfigUnavailable))?;
        let config = vibe_platform::native_config_fingerprint(&launch.home, launch.tool)
            .map_err(|_| failure(ContinuationFailure::ConfigUnavailable))?;
        let selected_config = self.selected_config_digest(&request)?;
        let version = self
            .continuation_version(
                request.tool,
                &ToolRuntimeConfig {
                    executable: launch.executable.clone(),
                    home: launch.home.clone(),
                },
            )
            .await;
        let executable = executable_digest(&launch.executable)?;
        let source_tool = super::conversations::session_tool(&request.source.session_id)?;
        let mut native_reason = vibe_integrations::native_continuation_capability(
            source_tool,
            request.tool,
            version.as_deref().ok(),
            source.home.canonicalize().ok().as_ref() == Some(&launch.home),
            raw.is_some(),
        );
        let codex_fork = match self
            .prepare_saved_codex_fork(&request, &source, raw.as_deref())
            .await
        {
            Ok(Some(fork)) => {
                native_reason = None;
                Some(fork)
            }
            Ok(None) => None,
            Err(reason) => {
                native_reason = Some(reason);
                None
            }
        };
        let snapshot = self.prepare_claude_snapshot(
            &request,
            version.as_deref().ok(),
            id,
            raw.as_deref(),
            &mut native_reason,
        )?;
        let snapshot = match snapshot {
            Some(path) => Some(path),
            None => self.prepare_codex_import_snapshot(
                &request,
                version.as_deref().ok(),
                id,
                raw.as_deref(),
                &mut native_reason,
            )?,
        };
        let snapshot = match snapshot {
            Some(path) => Some(path),
            None => {
                self.prepare_pi_import_snapshot(&request, id, raw.as_deref(), &mut native_reason)?
            }
        };
        let public = public_plan(id, time, request.source.clone(), native_reason, preview);
        plans.entries.insert(
            id,
            Prepared {
                public: public.clone(),
                request,
                launch,
                boundary,
                config,
                selected_config,
                executable,
                version: version.ok(),
                codex_fork,
                snapshot,
                consumed: None,
            },
        );
        Ok(public)
    }
    fn prepare_claude_snapshot(
        &self,
        request: &ContinuationPrepare,
        version: Option<&str>,
        id: uuid::Uuid,
        raw: Option<&[u8]>,
        native_reason: &mut Option<ContinuationFailure>,
    ) -> Result<Option<PathBuf>, ApiError> {
        let source = request.source.session_id.as_str();
        // ADR0312 (Codex), ADR0400 (pi) and ADR0413 (agy) sources become a private Claude snapshot.
        let convert: Option<ClaudeSnapshot> = if source.starts_with("codex:") {
            Some(vibe_integrations::codex_claude_snapshot)
        } else if source.starts_with("pi:") {
            Some(vibe_integrations::pi_claude_snapshot)
        } else if source.starts_with("antigravity:") {
            Some(vibe_integrations::agy_claude_snapshot)
        } else {
            None
        };
        let imported = if let Some(convert) = convert
            && request.tool == ToolKind::Claude
        {
            match raw.map(|raw| {
                convert(
                    raw,
                    native_id_from_session(&request.source.session_id)
                        .ok_or(ContinuationFailure::SourceUnverified)?,
                    &request.directory,
                    version.unwrap_or_default(),
                )
            }) {
                Some(Ok(snapshot)) => Some(snapshot),
                Some(Err(reason)) => {
                    *native_reason = Some(reason);
                    None
                }
                None => None,
            }
        } else {
            None
        };
        if imported.is_some() {
            *native_reason = None;
        }
        let snapshot = if native_reason.is_none() && request.tool == ToolKind::Claude {
            Some(
                vibe_platform::stage_continuation_snapshot(
                    &self.snapshot_root(),
                    id,
                    imported.as_deref().or(raw).ok_or_else(internal_error)?,
                )
                .map_err(|_| {
                    ApiError::new(
                        ErrorCode::CapacityExceeded,
                        "native snapshot capacity or private storage unavailable",
                        false,
                    )
                })?,
            )
        } else {
            None
        };
        Ok(snapshot)
    }
    async fn revalidate_continuation(
        &self,
        p: &Prepared,
        mode: ContinuationMode,
        accepted: Option<OperationId>,
    ) -> Result<(), ApiError> {
        let (source, boundary, _, _) = self
            .continuation_source_recheck(&p.request, accepted)
            .await?;
        if boundary != p.boundary {
            return Err(failure(ContinuationFailure::SourceChanged));
        }
        if self.selected_config_digest(&p.request)? != p.selected_config
            || vibe_platform::native_config_fingerprint(&p.launch.home, p.launch.tool)
                .map_err(|_| failure(ContinuationFailure::ConfigChanged))?
                != p.config
        {
            return Err(failure(ContinuationFailure::ConfigChanged));
        }
        if self
            .continuation_version(
                p.launch.tool,
                &ToolRuntimeConfig {
                    executable: p.launch.executable.clone(),
                    home: p.launch.home.clone(),
                },
            )
            .await
            .ok()
            != p.version
        {
            return Err(failure(ContinuationFailure::SourceChanged));
        }
        if executable_digest(&p.launch.executable)? != p.executable
            || super::projects::local_launch_directory(&p.launch.directory)
                .ok()
                .as_ref()
                != Some(&p.launch.directory)
        {
            return Err(failure(ContinuationFailure::LaunchPreflightFailed));
        }
        if mode == ContinuationMode::NativeFork
            && let Some(fork) = &p.codex_fork
        {
            if source.home.canonicalize().ok().as_ref() != Some(&fork.launch.home)
                || source.executable != fork.launch.executable
                || executable_digest(&source.executable)? != fork.executable
                || self
                    .continuation_version(ToolKind::Codex, &source)
                    .await
                    .ok()
                    != fork.version
            {
                return Err(failure(ContinuationFailure::SourceChanged));
            }
            if vibe_platform::native_config_fingerprint(&fork.launch.home, ToolKind::Codex)
                .map_err(|_| failure(ContinuationFailure::ConfigUnavailable))?
                != fork.config
            {
                return Err(failure(ContinuationFailure::ConfigChanged));
            }
        }
        if let Some(source) = &p.request.config_source {
            let (_, home) = self.workspace_target(source).await?;
            if home.as_ref().map(|(_, home)| home) != Some(&p.launch.home) {
                return Err(failure(ContinuationFailure::ConfigChanged));
            }
        }
        self.ensure_shell_first_capacity().await?;
        Ok(())
    }
    pub(super) async fn launch_continuation(
        &self,
        request: ContinuationLaunch,
    ) -> Result<ContinuationOperation, ApiError> {
        let mut plans = self.continuations.lock().await;
        let _launch_gate = self.project_operations.lock().await;

        // A receipt may outlive the ephemeral plan. Compare its full request digest before replay.
        if self.receipt_exists(request.operation_id)? {
            let db = self.database.lock().map_err(|_| internal_error())?;
            let receipt = ReceiptRepository::new(&db)
                .get(request.operation_id)
                .map_err(storage_api_error)?;
            if receipt.method.as_str() != "continuation.launch"
                || receipt.request_digest != digest(&request)?
            {
                return Err(conflict());
            }
            drop(db);
            return self.continuation_operation(request.operation_id);
        }
        let p = plans
            .entries
            .get_mut(&request.plan_id)
            .ok_or_else(|| failure(ContinuationFailure::SourceChanged))?;
        if let Some(previous) = &p.consumed {
            if previous.operation_id == request.operation_id {
                return self.continuation_operation(request.operation_id);
            }
            return Err(conflict());
        }
        if p.public.revision != request.expected_revision || p.public.expires_at_ms <= now()? {
            return Err(conflict());
        }
        if request.mode != ContinuationMode::Blank && !request.context_share_confirmed {
            return Err(ApiError::new(
                ErrorCode::Forbidden,
                "context sharing confirmation required",
                false,
            ));
        }
        if !p
            .public
            .modes
            .iter()
            .any(|c| c.mode == request.mode && c.available)
        {
            return Err(failure(ContinuationFailure::NativeContinuationUnavailable));
        }
        self.revalidate_continuation(p, request.mode, None).await?;
        let mut launch = p.launch.clone();
        let mut private_environment = None;
        if request.mode == ContinuationMode::NativeFork {
            launch.arguments = native_continuation_arguments(p, request.plan_id)?;
        }
        if request.mode == ContinuationMode::NativeFork
            && let Some(fork) = &p.codex_fork
        {
            launch = fork.launch.clone();
            private_environment = Some(super::SpawnConfig {
                environment: fork.connection.environment.clone(),
                selected: Some(fork.selected.clone()),
            });
        }
        let target = format!(
            "local:continuation:{}:{}:{}",
            p.request.source.session_id,
            request.plan_id,
            mode_name(request.mode)
        );
        self.begin_or_replay(
            "continuation.launch",
            &target,
            None,
            request.operation_id,
            &request,
        )?;
        p.consumed = Some(request.clone());
        if !self
            .prepare_claude_import_launch(p, &request, &mut launch)
            .await?
        {
            return self.continuation_operation(request.operation_id);
        }
        self.spawn_continuation(&request, launch, private_environment)
            .await?;
        // Never infer fork success from opening a terminal. Source UUID is never a new target UUID.
        self.continuation_operation(request.operation_id)
    }
    async fn spawn_continuation(
        &self,
        request: &ContinuationLaunch,
        mut launch: NativeSessionLaunch,
        private_environment: Option<super::SpawnConfig>,
    ) -> Result<(), ApiError> {
        // Resume/fork arguments may have replaced the plan's; inject once more (idempotent).
        self.inject_claude_launch_hooks(&mut launch).await;
        self.inject_pi_launch_extension(&mut launch).await;
        self.inject_agy_launch_hooks(&mut launch).await;
        let operation_id = request.operation_id;
        let spawn = self.native_ai_spawn_plan(launch);
        let result = self
            .spawn_terminal_prepared(
                TerminalCreateRequest {
                    operation_id,
                    display_name: Some("Native continuation".into()),
                    working_directory: Some(spawn.working_directory.clone()),
                    initial_size: HostResizeRequest {
                        rows: 30,
                        columns: 100,
                        pixel_width: 0,
                        pixel_height: 0,
                    },
                },
                spawn,
                None,
                private_environment,
            )
            .await;
        if result.is_err() {
            let current = self.continuation_operation(operation_id)?;
            if current.state == ConversationLaunchState::Pending {
                self.resolve_unknown(operation_id)?;
            }
        }
        Ok(())
    }
    fn continuation_relation(
        &self,
        id: OperationId,
    ) -> Result<Option<(vibe_protocol::ToolSessionId, uuid::Uuid)>, ApiError> {
        let db = self.database.lock().map_err(|_| internal_error())?;
        let target = ReceiptRepository::new(&db)
            .get(id)
            .map_err(storage_api_error)?
            .target_id;
        Ok((|| {
            let (prefix, _) = target.rsplit_once(':')?;
            let (source, plan) = prefix.rsplit_once(':')?;
            Some((
                source.strip_prefix("local:continuation:")?.parse().ok()?,
                plan.parse().ok()?,
            ))
        })())
    }
    async fn confirmed_continuation_operation(
        &self,
        id: OperationId,
    ) -> Result<ContinuationOperation, ApiError> {
        let mut result = self.continuation_operation(id)?;
        if result.state != ConversationLaunchState::Opened
            || result.mode != Some(ContinuationMode::NativeFork)
        {
            return Ok(result);
        }
        let Some(terminal) = &result.terminal else {
            return Ok(result);
        };
        // No DB or plan lock crosses native discovery.
        let Some((source, plan)) = self.continuation_relation(id)? else {
            return Ok(result);
        };
        let Ok(workspace) = self.workspace_list().await else {
            return Ok(result);
        };
        let Some(active) = workspace
            .terminals
            .into_iter()
            .find(|entry| {
                entry.terminal.terminal_id == terminal.terminal_id
                    && entry.terminal.host_generation == terminal.host_generation
            })
            .and_then(|e| e.active_session_id)
        else {
            return Ok(result);
        };
        if active == source {
            return Ok(result);
        }
        let tool = super::conversations::session_tool(&active)?;
        if !continuation_pair_supported(super::conversations::session_tool(&source)?, tool) {
            return Ok(result);
        }
        let Some(native_id) = native_id_from_session(&active) else {
            return Ok(result);
        };
        if tool == ToolKind::Claude && native_id != plan {
            return Ok(result);
        }
        let Ok((_, Some((target_tool, home)))) = self
            .workspace_target(&WorkspaceTarget::Terminal {
                terminal_id: terminal.terminal_id,
                host_generation: terminal.host_generation,
            })
            .await
        else {
            return Ok(result);
        };
        if tool != target_tool
            || !active.as_str().starts_with(&format!(
                "{}:{}:",
                tool.as_str(),
                vibe_integrations::session_home_digest(&home)
            ))
        {
            return Ok(result);
        }
        let Some(runtime) = self
            .tool_runtime(tool)
            .filter(|_| tool.native_integration() || tool == ToolKind::Pi)
        else {
            return Ok(result);
        };
        let executable = runtime.executable.clone();
        let snapshot_root = self.snapshot_root();
        let candidate = active.clone();
        let proven = tokio::task::spawn_blocking(move || {
            read_fork_evidence(
                tool,
                &executable,
                &home,
                &snapshot_root,
                plan,
                &source,
                &candidate,
            )
        })
        .await
        .ok()
        .flatten()
            == Some(true);
        // Recheck the exact terminal generation after I/O; a stale response cannot rebind it.
        if proven
            && self.workspace_list().await.is_ok_and(|list| {
                list.terminals.iter().any(|e| {
                    e.terminal.terminal_id == terminal.terminal_id
                        && e.terminal.host_generation == terminal.host_generation
                        && e.active_session_id.as_ref() == Some(&active)
                })
            })
        {
            result.session_confirmation = ContinuationConfirmation::Verified { session_id: active };
        }
        Ok(result)
    }
    pub(super) fn continuation_operation(
        &self,
        id: OperationId,
    ) -> Result<ContinuationOperation, ApiError> {
        let db = self.database.lock().map_err(|_| internal_error())?;
        let receipt = match ReceiptRepository::new(&db).get(id) {
            Ok(r)
                if r.method.as_str() == "continuation.launch"
                    && r.target_id.starts_with("local:continuation:") =>
            {
                Some(r)
            }
            Ok(_) | Err(StorageError::NotFound) => None,
            Err(e) => return Err(storage_api_error(e)),
        };
        let mut result = ContinuationOperation {
            operation_id: id,
            state: ConversationLaunchState::NotFound,
            mode: None,
            error: None,
            terminal: None,
            session_confirmation: ContinuationConfirmation::Unavailable,
        };
        if let Some(r) = receipt {
            result.mode = r
                .target_id
                .rsplit(':')
                .next()
                .and_then(|m| serde_json::from_value(Value::String(m.into())).ok());
            result.state = match r.state {
                ReceiptState::Succeeded => {
                    if let Some(value) = r.result {
                        if let Ok(op) =
                            serde_json::from_value::<ContinuationOperation>(value.clone())
                        {
                            return Ok(op);
                        }
                        let created: TerminalCreateResult =
                            serde_json::from_value(value).map_err(|_| internal_error())?;
                        result.terminal = Some(ContinuationTerminal {
                            terminal_id: created.terminal.terminal_id,
                            host_generation: created.terminal.host_generation,
                        });
                        result.session_confirmation =
                            if result.mode == Some(ContinuationMode::NativeFork) {
                                ContinuationConfirmation::Pending
                            } else {
                                ContinuationConfirmation::Unavailable
                            };
                    }
                    ConversationLaunchState::Opened
                }
                ReceiptState::Failed => {
                    result.error = r
                        .error_code
                        .and_then(|s| serde_json::from_value(Value::String(s)).ok())
                        .or(Some(ContinuationFailure::LaunchPreflightFailed));
                    ConversationLaunchState::Failed
                }
                ReceiptState::Pending
                    if r.created_at_ms >= i64::try_from(self.started_at_ms).unwrap_or(i64::MAX) =>
                {
                    ConversationLaunchState::Pending
                }
                ReceiptState::Pending | ReceiptState::OutcomeUnknown => {
                    result.error = Some(ContinuationFailure::OutcomeUnknown);
                    ConversationLaunchState::OutcomeUnknown
                }
            };
        }
        Ok(result)
    }
    pub(crate) async fn discard_continuation(
        &self,
        request: ContinuationDiscard,
    ) -> Result<bool, ApiError> {
        let mut plans = self.continuations.lock().await;
        let Some(p) = plans.entries.get(&request.plan_id) else {
            return Ok(false);
        };
        if p.public.revision != request.expected_revision {
            return Err(conflict());
        }
        if p.consumed.is_some() {
            return Ok(false);
        }
        if p.snapshot.is_some() {
            vibe_platform::discard_continuation_snapshot(&self.snapshot_root(), request.plan_id)
                .map_err(|_| internal_error())?;
        }
        plans.entries.remove(&request.plan_id);
        Ok(true)
    }
}
pub(super) fn executable_digest(path: &std::path::Path) -> Result<RequestDigest, ApiError> {
    let metadata =
        std::fs::metadata(path).map_err(|_| failure(ContinuationFailure::LaunchPreflightFailed))?;
    digest(&(
        path,
        metadata.len(),
        metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos()),
    ))
}

/// Converts a source record into a private Claude resume snapshot (ADR0312/ADR0400).
type ClaudeSnapshot =
    fn(&[u8], uuid::Uuid, &std::path::Path, &str) -> Result<Vec<u8>, ContinuationFailure>;

fn native_id_from_session(session: &vibe_protocol::ToolSessionId) -> Option<uuid::Uuid> {
    session.as_str().rsplit(':').next()?.parse().ok()
}

fn public_plan(
    id: uuid::Uuid,
    time: u64,
    source: ContinuationSource,
    native_reason: Option<ContinuationFailure>,
    preview: ContinuationPreview,
) -> ContinuationPlan {
    ContinuationPlan {
        plan_id: id,
        revision: Revision::INITIAL,
        expires_at_ms: time.saturating_add(30 * 60 * 1000),
        prepared_at_ms: time,
        source,
        modes: vec![
            ContinuationModeCapability {
                mode: ContinuationMode::NativeFork,
                available: native_reason.is_none(),
                reason: native_reason,
            },
            ContinuationModeCapability {
                mode: ContinuationMode::TextHandoff,
                available: true,
                reason: None,
            },
            ContinuationModeCapability {
                mode: ContinuationMode::Blank,
                available: true,
                reason: None,
            },
        ],
        preview,
    }
}

async fn continuation_raw_record(
    runtime: &ToolRuntimeConfig,
    tool: ToolKind,
    session: &vibe_protocol::ToolSessionId,
    import_context: bool,
) -> Result<Option<Vec<u8>>, ApiError> {
    let runtime = runtime.clone();
    let session = session.clone();
    tokio::task::spawn_blocking(move || match tool {
        ToolKind::Claude => vibe_integrations::ClaudeAdapter::new(runtime.executable, runtime.home)
            .ok()
            .and_then(|a| {
                if import_context {
                    a.continuation_import_record(&session).ok()
                } else {
                    a.continuation_record(&session).ok()
                }
            }),
        ToolKind::Codex => vibe_integrations::CodexAdapter::new(runtime.executable, runtime.home)
            .ok()
            .and_then(|a| {
                if import_context {
                    a.continuation_import_record(&session).ok()
                } else {
                    a.continuation_record(&session).ok()
                }
            }),
        ToolKind::Pi => native_id_from_session(&session)
            .and_then(|id| vibe_integrations::find_pi_session_file(&runtime.home, id))
            .and_then(|file| vibe_integrations::pi_continuation_record(&file.path).ok()),
        ToolKind::Antigravity => native_id_from_session(&session)
            .and_then(|id| vibe_integrations::find_agy_transcript_file(&runtime.home, id))
            .and_then(|file| vibe_integrations::agy_continuation_record(&file.path).ok()),
    })
    .await
    .map_err(|_| internal_error())
}
fn read_fork_evidence(
    tool: ToolKind,
    executable: &std::path::Path,
    home: &std::path::Path,
    snapshot_root: &std::path::Path,
    plan: uuid::Uuid,
    source: &vibe_protocol::ToolSessionId,
    candidate: &vibe_protocol::ToolSessionId,
) -> Option<bool> {
    let source_id = native_id_from_session(source)?;
    let native_id = native_id_from_session(candidate)?;
    let (original, fork) = match tool {
        ToolKind::Claude => {
            let adapter = vibe_integrations::ClaudeAdapter::new(executable, home).ok()?;
            (
                vibe_platform::read_continuation_record(
                    snapshot_root,
                    &snapshot_root.join(format!("{plan}.jsonl")),
                )
                .ok()?,
                adapter.continuation_record(candidate).ok()?,
            )
        }
        ToolKind::Codex => {
            let adapter = vibe_integrations::CodexAdapter::new(executable, home).ok()?;
            (
                if source.as_str().starts_with("claude:")
                    || source.as_str().starts_with("pi:")
                    || source.as_str().starts_with("antigravity:")
                {
                    vibe_platform::read_continuation_record(
                        snapshot_root,
                        &snapshot_root.join(format!("{plan}.jsonl")),
                    )
                    .ok()?
                } else {
                    adapter.continuation_record(source).ok()?
                },
                adapter.continuation_record(candidate).ok()?,
            )
        }
        ToolKind::Pi if !source.as_str().starts_with("pi:") => {
            // ADR0400: the new session was forked from this plan's private pi snapshot.
            let path = snapshot_root.join(format!("{plan}.jsonl"));
            let fork_file = vibe_integrations::find_pi_session_file(home, native_id)?;
            return Some(vibe_integrations::pi_fork_evidence(
                &path,
                plan,
                native_id,
                &vibe_platform::read_continuation_record(snapshot_root, &path).ok()?,
                &vibe_integrations::pi_continuation_record(&fork_file.path).ok()?,
            ));
        }
        ToolKind::Pi => {
            let source_file = vibe_integrations::find_pi_session_file(home, source_id)?;
            let fork_file = vibe_integrations::find_pi_session_file(home, native_id)?;
            return Some(vibe_integrations::pi_fork_evidence(
                &source_file.path,
                source_id,
                native_id,
                &vibe_integrations::pi_continuation_record(&source_file.path).ok()?,
                &vibe_integrations::pi_continuation_record(&fork_file.path).ok()?,
            ));
        }
        ToolKind::Antigravity => return None,
    };
    let source_tool = super::conversations::session_tool(source).ok()?;
    if tool == ToolKind::Claude && source_tool == ToolKind::Codex {
        Some(vibe_integrations::codex_claude_import_evidence(
            source_id, native_id, &original, &fork,
        ))
    } else if tool == ToolKind::Claude && source_tool == ToolKind::Pi {
        Some(vibe_integrations::pi_claude_import_evidence(
            source_id, native_id, &original, &fork,
        ))
    } else if tool == ToolKind::Claude && source_tool == ToolKind::Antigravity {
        Some(vibe_integrations::agy_claude_import_evidence(
            source_id, native_id, &original, &fork,
        ))
    } else if tool == ToolKind::Codex
        && matches!(
            source_tool,
            ToolKind::Claude | ToolKind::Pi | ToolKind::Antigravity
        )
    {
        let adapter = vibe_integrations::CodexAdapter::new(executable, home).ok()?;
        let evidence = match source_tool {
            ToolKind::Pi => vibe_integrations::pi_codex_import_evidence,
            ToolKind::Antigravity => vibe_integrations::agy_codex_import_evidence,
            _ => vibe_integrations::claude_codex_import_evidence,
        };
        Some(
            adapter
                .claude_import_recorded(plan, source_id, native_id)
                .ok()?
                && evidence(source_id, native_id, &original, &fork),
        )
    } else {
        Some(vibe_integrations::native_fork_evidence(
            tool, source_id, native_id, &original, &fork,
        ))
    }
}

fn continuation_pair_supported(source: ToolKind, target: ToolKind) -> bool {
    source == target
        || matches!(
            (source, target),
            (ToolKind::Codex, ToolKind::Claude)
                | (ToolKind::Claude, ToolKind::Codex)
                // ADR0400: pi and Codex/Claude in both directions.
                | (ToolKind::Codex | ToolKind::Claude, ToolKind::Pi)
                | (ToolKind::Pi, ToolKind::Codex | ToolKind::Claude)
                // ADR0413: agy one-way export into Codex, Claude or pi.
                | (
                    ToolKind::Antigravity,
                    ToolKind::Codex | ToolKind::Claude | ToolKind::Pi
                )
        )
}

fn native_continuation_arguments(p: &Prepared, plan: uuid::Uuid) -> Result<Vec<String>, ApiError> {
    Ok(match p.launch.tool {
        ToolKind::Claude => vec![
            "--resume".into(),
            p.snapshot
                .as_ref()
                .ok_or_else(internal_error)?
                .to_string_lossy()
                .into_owned(),
            "--fork-session".into(),
            "--session-id".into(),
            plan.to_string(),
        ],
        ToolKind::Codex => vec![
            "fork".into(),
            p.request
                .source
                .session_id
                .as_str()
                .rsplit(':')
                .next()
                .ok_or_else(internal_error)?
                .into(),
        ],
        // ADR0391: pi copies the exact source file into a new session in the same home; a saved
        // model configuration's arguments (ADR0395) stay in front of the fork. ADR0400: a
        // Codex/Claude source is forked from this plan's private pi snapshot instead.
        ToolKind::Pi => {
            let fork = if p.request.source.session_id.as_str().starts_with("pi:") {
                native_id_from_session(&p.request.source.session_id)
                    .and_then(|id| vibe_integrations::find_pi_session_file(&p.launch.home, id))
                    .ok_or_else(|| failure(ContinuationFailure::SourceChanged))?
                    .path
            } else {
                p.snapshot.clone().ok_or_else(internal_error)?
            };
            [p.launch.arguments.clone(), vec!["--fork".into()]]
                .concat()
                .into_iter()
                .chain([fork.to_string_lossy().into_owned()])
                .collect()
        }
        ToolKind::Antigravity => return Err(crate::tool_not_integrated()),
    })
}

/// The agy transcript as a continuation page (ADR0403): the same projection as the read view.
fn agy_continuation_page(
    home: &std::path::Path,
    session: &vibe_protocol::ToolSessionId,
) -> Option<vibe_protocol::ConversationHistoryPage> {
    let file = vibe_integrations::find_agy_transcript_file(home, native_id_from_session(session)?)?;
    let transcript = vibe_integrations::read_agy_transcript(&file).ok()?;
    Some(vibe_protocol::ConversationHistoryPage {
        source_truncated: transcript.history.truncated,
        history: transcript.history,
        next_cursor: None,
    })
}

/// The current pi branch as a continuation page (ADR0391); thinking and tools are excluded.
fn pi_continuation_page(
    home: &std::path::Path,
    session: &vibe_protocol::ToolSessionId,
) -> Option<vibe_protocol::ConversationHistoryPage> {
    let file = vibe_integrations::find_pi_session_file(home, native_id_from_session(session)?)?;
    let transcript = vibe_integrations::read_pi_session(&file).ok()?;
    Some(vibe_protocol::ConversationHistoryPage {
        source_truncated: transcript.history.truncated,
        history: transcript.history,
        next_cursor: None,
    })
}
