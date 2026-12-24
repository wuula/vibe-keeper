//! Guard coordination and verified executor selection.
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use futures_util::StreamExt;

use super::{
    ApiError, CodexTurn, CodexTurnStatus, ConversationGuardRecord, ConversationGuardRepository,
    ConversationListResult, ConversationRuntimeStatus, ConversationSummary, ErrorCode, GuardConfig,
    GuardConfigureRequest, GuardConfigureResult, GuardCoordinator, GuardError, GuardExecutorKind,
    GuardFailureRequest, GuardListResult, GuardPauseReason, GuardReviewRequest,
    GuardRuntimePauseReason, GuardRuntimeState, GuardSnapshot, GuardState, GuardSummary, Hello,
    InputDisposition, ManagedTerminalTarget, Request, RequestDigest, Response, ServiceState,
    StorageError, TerminalInputRequest, Value, codex_adapter, codex_api_error, decode_params,
    decode_receipt, find_codex_session, internal_error, invalid_request, require_business_client,
    require_empty_params, serialize_result, session_tool, storage_api_error, unix_time_millis,
};

const NATIVE_GUARD_OBSERVATION_CONCURRENCY: usize = 4;
const NATIVE_GUARD_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn dispatch_guard(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_business_client(peer, "manage guards") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "guard.preview" => decode_params::<vibe_protocol::GuardPreviewRequest>(request)
            .and_then(|params| {
                vibe_core::preview_retry_policy(&params)
                    .map_err(|_| invalid_request("invalid retry preview"))
            })
            .and_then(serialize_result),
        "guard.list" => match require_empty_params(request) {
            Ok(()) => state.list_guards().and_then(serialize_result),
            Err(error) => Err(error),
        },
        "guard.configure" => match decode_params::<GuardConfigureRequest>(request) {
            Ok(params) => state
                .configure_guard(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "guard.uuid_configure" => {
            match decode_params::<vibe_protocol::UuidGuardConfigureRequest>(request) {
                Ok(params) => state
                    .configure_uuid_guard(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "guard.failure" => match decode_params::<GuardFailureRequest>(request) {
            Ok(params) => state
                .record_guard_failure(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "guard.review" => match decode_params::<GuardReviewRequest>(request) {
            Ok(params) => state.review_guard(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        _ => Err(invalid_request("unknown RPC method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

impl ServiceState {
    pub(super) fn list_guards(&self) -> Result<GuardListResult, ApiError> {
        let records = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            ConversationGuardRepository::new(&database)
                .list()
                .map_err(guard_storage_api_error)?
        };
        let guards = records
            .into_iter()
            .map(|record| Self::guard_summary(&record))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(GuardListResult { guards })
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn configure_guard(
        &self,
        request: GuardConfigureRequest,
    ) -> Result<GuardConfigureResult, ApiError> {
        self.configure_guard_with_context(request, None).await
    }

    pub(super) async fn configure_uuid_guard(
        &self,
        request: vibe_protocol::UuidGuardConfigureRequest,
    ) -> Result<GuardConfigureResult, ApiError> {
        if request.context.session_id != request.request.session_id
            || request.request.managed_terminal.is_some()
        {
            return Err(invalid_request("UUID context does not match guard target"));
        }
        self.configure_guard_with_context(request.request, Some(request.context))
            .await
    }

    #[allow(clippy::too_many_lines)]
    async fn configure_guard_with_context(
        &self,
        request: GuardConfigureRequest,
        context: Option<vibe_protocol::UuidActionContext>,
    ) -> Result<GuardConfigureResult, ApiError> {
        let session_operation = self.session_operation(&request.session_id);
        let _session_operation = session_operation.lock().await;
        let receipt_request = if let Some(context) = &context {
            serde_json::json!({"request":request,"context":context})
        } else {
            serde_json::to_value(&request).map_err(|_| internal_error())?
        };
        if context.is_some()
            && self.receipt_exists(request.operation_id)?
            && let Some(result) = self.begin_or_replay(
                "guard.configure",
                request.session_id.as_str(),
                None,
                request.operation_id,
                &receipt_request,
            )?
        {
            return decode_receipt(result);
        }
        if let Some(context) = &context {
            self.verify_uuid_read_target(&context.target())?;
        }
        let preferences = self.workspace_preferences()?;
        let locale = self.locale();
        let mut not_started = false;
        if request.enabled
            && preferences
                .guard_exclusions
                .contains(request.session_id.as_str())
        {
            return Err(ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "guard is excluded for this session",
                false,
            ));
        }
        let rule = preferences
            .guard_rules
            .iter()
            .find(|rule| request.session_id.as_str().starts_with(&rule.pattern));
        let retry_delay_ms = rule
            .and_then(|rule| rule.retry_delay_ms)
            .unwrap_or(request.retry_delay_ms);
        let max_attempts = rule
            .and_then(|rule| rule.max_attempts)
            .unwrap_or(request.max_attempts);
        session_tool(&request.session_id)?;
        let managed = request
            .managed_terminal
            .as_ref()
            .map(|target| ManagedTerminalTarget {
                terminal_id: target.terminal_id,
                host_generation: target.host_generation,
            });
        let native = managed.is_none();
        let owned = if request.enabled {
            self.owned_codex_target(&request.session_id).await?
        } else {
            None
        };
        if let Some(target) = &owned {
            if !native {
                return Err(super::codex_owner::owner_error(
                    "automatic PTY route unavailable",
                ));
            }
            target.revalidate(self).await?;
            not_started = target.record().await?.is_none();
        }
        // ADR0390: pi has no runtime adapter; the live extension session is the target.
        if request.enabled
            && native
            && session_tool(&request.session_id)? == vibe_protocol::ToolKind::Pi
        {
            not_started = self.pi_guard_not_started(&request.session_id).await?;
        } else if request.enabled
            && native
            && session_tool(&request.session_id)? == vibe_protocol::ToolKind::Antigravity
        {
            not_started = self.agy_guard_not_started(&request.session_id).await?;
        } else if request.enabled
            && native
            && owned.is_none()
            && let Some(runtime) =
                self.session_runtime(session_tool(&request.session_id)?, &request.session_id)?
        {
            let session = request.session_id.clone();
            let embedded_empty = session_tool(&session)? == vibe_protocol::ToolKind::Codex
                && !self.embedded_empty_codex(Some(&session)).await?.is_empty();
            not_started = if embedded_empty {
                true
            } else {
                tokio::task::spawn_blocking(move || match session_tool(&session)? {
                    vibe_protocol::ToolKind::Codex => {
                        let adapter = codex_adapter(&runtime)?;
                        super::conversations::verified_codex_guard_target(&adapter, &session)
                            .map(|(_, empty)| empty)
                    }
                    vibe_protocol::ToolKind::Claude => {
                        super::conversations::find_claude_session(&runtime, &session).map(|_| false)
                    }
                    vibe_protocol::ToolKind::Antigravity | vibe_protocol::ToolKind::Pi => {
                        Err(crate::tool_not_integrated())
                    }
                })
                .await
                .map_err(|_| internal_error())??
            };
        }
        let snapshot = if request.enabled {
            if let Some(target) = managed {
                self.running_terminal(target.terminal_id, target.host_generation)?;
            }
            let continuation = request
                .continuation
                .clone()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| {
                    preferences
                        .guard_continuations
                        .get(request.session_id.as_str())
                        .cloned()
                        .unwrap_or_else(|| {
                            vibe_i18n::platform::guard_default_continuation(locale).to_owned()
                        })
                });
            let coordinator = GuardCoordinator::new(GuardConfig {
                executor: if native {
                    GuardExecutorKind::NativeTool
                } else {
                    GuardExecutorKind::ManagedTerminal
                },
                managed_terminal: managed,
                continuation,
                retry_delay_ms,
                max_attempts,
                retry_policy: request.retry_policy.clone(),
            })
            .map_err(guard_api_error)?;
            let mut snapshot = coordinator.snapshot().clone();
            if !not_started {
                snapshot.native_turn_at_enable = self
                    .native_guard_turn(&request.session_id)
                    .await
                    .ok()
                    .flatten()
                    .filter(|turn| turn.status == CodexTurnStatus::Interrupted)
                    .map(|turn| turn.id);
            }
            Some(snapshot)
        } else {
            None
        };

        let _operation = self.guard_operations.lock().await;
        let replay = if context.is_some() {
            self.begin_or_replay(
                "guard.configure",
                request.session_id.as_str(),
                None,
                request.operation_id,
                &receipt_request,
            )?
        } else {
            // Preserve the pre-context struct serialization and every existing receipt digest.
            self.begin_or_replay(
                "guard.configure",
                request.session_id.as_str(),
                None,
                request.operation_id,
                &request,
            )?
        };
        if let Some(result) = replay {
            return decode_receipt(result);
        }

        let validation = if let Some(context) = &context {
            self.validate_uuid_guard_context(context).await.map(Some)
        } else {
            Ok(None)
        };
        let outcome = validation.and_then(|_gate| {
            let existing = {
                let database = self.database.lock().map_err(|_| internal_error())?;
                match ConversationGuardRepository::new(&database).get(&request.session_id) {
                    Ok(record) => Some(record),
                    Err(StorageError::NotFound) => None,
                    Err(error) => return Err(guard_storage_api_error(error)),
                }
            };
            let Some(snapshot) = snapshot.as_ref() else {
                let database = self.database.lock().map_err(|_| internal_error())?;
                ConversationGuardRepository::new(&database)
                    .disable(&request.session_id, existing.map(|record| record.revision))
                    .map_err(guard_storage_api_error)?;
                return Ok(GuardConfigureResult { guard: None });
            };
            let mut snapshot = snapshot.clone();
            if let Some(existing) = &existing {
                let previous = Self::restore_guard(existing)?;
                snapshot
                    .trigger_log
                    .clone_from(&previous.snapshot().trigger_log);
            }
            let record = {
                let database = self.database.lock().map_err(|_| internal_error())?;
                ConversationGuardRepository::new(&database)
                    .enable_scoped(
                        &request.session_id,
                        &serde_json::to_string(&snapshot).map_err(|_| internal_error())?,
                        existing.map(|record| record.revision),
                        if managed.is_some() {
                            vibe_storage::GuardSource::TerminalDefault
                        } else {
                            vibe_storage::GuardSource::ExplicitSession
                        },
                    )
                    .map_err(guard_storage_api_error)?
            };
            Ok(GuardConfigureResult {
                guard: Some(guard_summary_from_snapshot(&record, &snapshot)),
            })
        });
        self.finish_guard_operation(request.operation_id, outcome)
    }

    pub(super) async fn record_guard_failure(
        &self,
        request: GuardFailureRequest,
    ) -> Result<GuardConfigureResult, ApiError> {
        let _operation = self.guard_operations.lock().await;
        if let Some(result) = self.begin_or_replay(
            "guard.failure",
            request.session_id.as_str(),
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }

        let outcome = (|| {
            let record = self.guard_record(&request.session_id)?;
            let mut coordinator = Self::restore_guard(&record)?;
            let before = coordinator.snapshot().clone();
            let now = unix_time_millis().map_err(|_| internal_error())?;
            coordinator
                .record_explicit_failure(request.failure_id, now)
                .map_err(guard_api_error)?;
            let snapshot = coordinator.snapshot();
            let record = if snapshot == &before {
                record
            } else {
                self.save_guard_snapshot(&request.session_id, snapshot, Some(record.revision))?
            };
            Ok(GuardConfigureResult {
                guard: Some(guard_summary_from_snapshot(&record, snapshot)),
            })
        })();
        self.finish_guard_operation(request.operation_id, outcome)
    }

    pub(super) async fn review_guard(
        &self,
        request: GuardReviewRequest,
    ) -> Result<GuardConfigureResult, ApiError> {
        let _operation = self.guard_operations.lock().await;
        if let Some(result) = self.begin_or_replay(
            "guard.review",
            request.session_id.as_str(),
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }

        let outcome = (|| {
            let record = self.guard_record(&request.session_id)?;
            let mut coordinator = Self::restore_guard(&record)?;
            if !matches!(coordinator.snapshot().state, GuardState::Paused { .. }) {
                return Err(guard_api_error(GuardError::RequiresReview));
            }
            coordinator.resume_after_review();
            let snapshot = coordinator.snapshot();
            let record =
                self.save_guard_snapshot(&request.session_id, snapshot, Some(record.revision))?;
            Ok(GuardConfigureResult {
                guard: Some(guard_summary_from_snapshot(&record, snapshot)),
            })
        })();
        self.finish_guard_operation(request.operation_id, outcome)
    }

    pub(super) async fn native_guard_failure(
        &self,
        session: &vibe_protocol::ToolSessionId,
    ) -> Result<Option<(vibe_protocol::OperationId, Option<String>)>, ApiError> {
        Ok(self
            .native_guard_turn(session)
            .await?
            .filter(|turn| turn.status == CodexTurnStatus::Failed)
            .map(|turn| (native_failure_id(session, &turn.id), turn.error_detail)))
    }

    pub(super) async fn native_guard_turn(
        &self,
        session: &vibe_protocol::ToolSessionId,
    ) -> Result<Option<CodexTurn>, ApiError> {
        if session_tool(session)? == vibe_protocol::ToolKind::Pi {
            return self.pi_guard_turn(session).await;
        }
        if session_tool(session)? == vibe_protocol::ToolKind::Antigravity {
            return self.agy_guard_turn(session).await;
        }
        if session_tool(session)? == vibe_protocol::ToolKind::Claude {
            return self.claude_guard_turn(session).await;
        }
        if let Some(target) = self.owned_codex_target(session).await? {
            target.revalidate(self).await?;
            return target.turn(self).await;
        }
        let runtime = self
            .session_runtime(vibe_protocol::ToolKind::Codex, session)?
            .ok_or_else(|| {
                ApiError::new(ErrorCode::NotFound, "guard session unavailable", false)
            })?;
        let session = session.clone();
        tokio::task::spawn_blocking(move || {
            let adapter = codex_adapter(&runtime)?;
            let native_id = adapter
                .native_session_id(&session)
                .map_err(codex_api_error)?;
            let turn = adapter
                .connect()
                .map_err(codex_api_error)?
                .latest_turn(native_id)
                .map_err(codex_api_error)?;
            Ok(turn)
        })
        .await
        .map_err(|_| internal_error())?
    }

    /// Caller holds `guard_operations`, serializing default creation, retries and explicit enabling.
    pub(super) fn disable_guard_locked(
        &self,
        session: &vibe_protocol::ToolSessionId,
    ) -> Result<(), ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let repository = ConversationGuardRepository::new(&database);
        let revision = match repository.get(session) {
            Ok(record) => Some(record.revision),
            Err(StorageError::NotFound) => None,
            Err(error) => return Err(guard_storage_api_error(error)),
        };
        repository
            .disable(session, revision)
            .map_err(guard_storage_api_error)
    }

    /// Reconciles persisted guards against one successful discovery snapshot before observing.
    /// A source-level failure never disables a guard. When a source succeeded, a missing session
    /// has no current native identity and is persistently disabled so default discovery cannot
    /// recreate it from a stale backend lock later in the same process lifetime.
    pub(super) async fn reconcile_and_observe_native_guards(
        &self,
        discovered: &ConversationListResult,
    ) {
        let active = discovered
            .conversations
            .iter()
            .filter(|conversation| {
                !conversation.not_started
                    || (matches!(
                        conversation.tool,
                        vibe_protocol::ToolKind::Codex | vibe_protocol::ToolKind::Pi
                    ) && conversation.actions.guard)
            })
            .map(|conversation| (conversation.session_id.as_str(), conversation))
            .collect::<HashMap<_, _>>();
        let available_sources = discovered
            .sources
            .iter()
            .filter(|source| source.available)
            .map(|source| source.source_id.as_str())
            .collect::<HashSet<_>>();
        let records = {
            let Ok(database) = self.database.lock() else {
                return;
            };
            let Ok(records) = ConversationGuardRepository::new(&database).list() else {
                return;
            };
            records
        };
        // Supplemental metadata/Host failure is not evidence that an omitted Codex exited.
        // Resolve active writer locks outside the global guard lock; retain intent on uncertainty.
        let missing_codex = records
            .iter()
            .filter(|record| {
                !active.contains_key(record.tool_session_id.as_str())
                    && record
                        .tool_session_id
                        .as_str()
                        .rsplit_once(':')
                        .is_some_and(|(source, _)| {
                            source.starts_with("codex:") && available_sources.contains(source)
                        })
            })
            .map(|record| record.tool_session_id.clone())
            .collect::<Vec<_>>();
        let uncertain = self
            .codex_guards_with_uncertain_disappearance(&missing_codex)
            .await;
        let mut observable = Vec::new();
        {
            let _operation = self.guard_operations.lock().await;
            let Ok(database) = self.database.lock() else {
                return;
            };
            let repository = ConversationGuardRepository::new(&database);
            for record in records {
                if let Some(conversation) = active.get(record.tool_session_id.as_str()) {
                    if !conversation.not_started {
                        observable.push((record, *conversation));
                    }
                    continue;
                }
                let Some((source, _)) = record.tool_session_id.as_str().rsplit_once(':') else {
                    continue;
                };
                if available_sources.contains(source)
                    && !uncertain.contains(&record.tool_session_id)
                {
                    let _ = repository.disable(&record.tool_session_id, Some(record.revision));
                }
            }
        }
        futures_util::stream::iter(observable)
            .for_each_concurrent(
                NATIVE_GUARD_OBSERVATION_CONCURRENCY,
                |(record, conversation)| async move {
                    self.observe_discovered_guard_record(record, conversation)
                        .await;
                },
            )
            .await;
    }

    /// Observes all stored records for explicit tests and maintenance callers. Production uses
    /// `reconcile_and_observe_native_guards` so historical records never enter the hot path.
    #[cfg(all(test, unix))]
    pub(super) async fn observe_native_guards(&self) {
        let records = {
            let Ok(database) = self.database.lock() else {
                return;
            };
            let Ok(records) = ConversationGuardRepository::new(&database).list() else {
                return;
            };
            records
        };
        self.observe_guard_records(records).await;
    }

    #[cfg(all(test, unix))]
    async fn observe_guard_records(&self, records: Vec<ConversationGuardRecord>) {
        futures_util::stream::iter(records)
            .for_each_concurrent(NATIVE_GUARD_OBSERVATION_CONCURRENCY, |record| async move {
                self.observe_guard_record(record).await;
            })
            .await;
    }

    async fn observe_guard_record(&self, record: ConversationGuardRecord) {
        let Ok(Ok(Some(turn))) = tokio::time::timeout(
            NATIVE_GUARD_OBSERVATION_TIMEOUT,
            self.native_guard_turn(&record.tool_session_id),
        )
        .await
        else {
            return;
        };
        self.apply_guard_turn(record, turn).await;
    }

    async fn observe_discovered_guard_record(
        &self,
        record: ConversationGuardRecord,
        conversation: &ConversationSummary,
    ) {
        if conversation.tool != vibe_protocol::ToolKind::Codex
            || self.codex_session_has_owned_route(&record.tool_session_id)
        {
            self.observe_guard_record(record).await;
            return;
        }
        let Some(id) = conversation.native_turn_id.clone() else {
            return;
        };
        let turn = match conversation.status {
            ConversationRuntimeStatus::Idle => CodexTurn {
                id,
                status: CodexTurnStatus::Interrupted,
                error_detail: None,
            },
            ConversationRuntimeStatus::Completed => CodexTurn {
                id,
                status: CodexTurnStatus::Completed,
                error_detail: None,
            },
            ConversationRuntimeStatus::Failed => {
                let Ok(Ok(Some(turn))) = tokio::time::timeout(
                    NATIVE_GUARD_OBSERVATION_TIMEOUT,
                    self.native_guard_turn(&record.tool_session_id),
                )
                .await
                else {
                    return;
                };
                turn
            }
            ConversationRuntimeStatus::InProgress
            | ConversationRuntimeStatus::Closed
            | ConversationRuntimeStatus::Unknown => return,
        };
        self.apply_guard_turn(record, turn).await;
    }

    async fn apply_guard_turn(&self, record: ConversationGuardRecord, turn: CodexTurn) {
        let Ok(mut coordinator) = Self::restore_guard(&record) else {
            return;
        };
        let _operation = self.guard_operations.lock().await;
        if !self
            .guard_record(&record.tool_session_id)
            .is_ok_and(|current| current.revision == record.revision)
        {
            return;
        }
        let before = coordinator.snapshot().clone();
        if turn.status == CodexTurnStatus::Interrupted
            && before.native_turn_at_enable.as_deref() != Some(&turn.id)
        {
            let _ = self.disable_guard_locked(&record.tool_session_id);
            return;
        }
        if !matches!(
            before.state,
            GuardState::Armed { .. } | GuardState::AwaitingResult { .. }
        ) {
            return;
        }
        if turn.status == CodexTurnStatus::Completed
            && matches!(before.state, GuardState::AwaitingResult { .. })
        {
            coordinator.record_success();
            let _ = self.save_guard_snapshot(
                &record.tool_session_id,
                coordinator.snapshot(),
                Some(record.revision),
            );
            return;
        }
        if turn.status != CodexTurnStatus::Failed {
            return;
        }
        let Ok(now) = unix_time_millis() else {
            return;
        };
        if coordinator
            .record_failure_with_detail(
                native_failure_id(&record.tool_session_id, &turn.id),
                now,
                turn.error_detail.as_deref(),
            )
            .is_ok()
            && before != *coordinator.snapshot()
        {
            let _ = self.save_guard_snapshot(
                &record.tool_session_id,
                coordinator.snapshot(),
                Some(record.revision),
            );
        }
    }

    #[allow(clippy::too_many_lines)]
    #[cfg(all(test, unix))]
    pub(super) async fn tick_guards(&self) {
        self.tick_guard_records(None).await;
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn tick_active_guards(&self, active: &HashSet<String>) {
        self.tick_guard_records(Some(active)).await;
    }

    #[allow(clippy::too_many_lines)]
    async fn tick_guard_records(&self, active: Option<&HashSet<String>>) {
        let records = {
            let Ok(database) = self.database.lock() else {
                return;
            };
            let Ok(records) = ConversationGuardRepository::new(&database).list() else {
                return;
            };
            records
        };
        let Ok(now) = unix_time_millis() else {
            return;
        };
        for record in records {
            let Ok(mut coordinator) = Self::restore_guard(&record) else {
                continue;
            };
            if coordinator.snapshot().config.executor == GuardExecutorKind::NativeTool
                && active
                    .is_some_and(|sessions| !sessions.contains(record.tool_session_id.as_str()))
            {
                continue;
            }
            let GuardState::Waiting {
                failure_id,
                attempt,
                due_at_ms,
            } = coordinator.snapshot().state
            else {
                continue;
            };
            if now < due_at_ms {
                continue;
            }

            let session_operation = self.session_operation(&record.tool_session_id);
            let _session_operation = session_operation.lock().await;

            if coordinator.snapshot().config.executor == GuardExecutorKind::ManagedTerminal {
                let Some(target) = coordinator.snapshot().config.managed_terminal else {
                    continue;
                };
                if self
                    .running_terminal(target.terminal_id, target.host_generation)
                    .is_err()
                {
                    let mut paused = coordinator.snapshot().clone();
                    paused.state = GuardState::Paused {
                        failure_id: Some(failure_id),
                        attempts: attempt,
                        reason: GuardPauseReason::TargetMissing,
                    };
                    let _operation = self.guard_operations.lock().await;
                    if self
                        .guard_record(&record.tool_session_id)
                        .is_ok_and(|current| current.revision == record.revision)
                    {
                        let _ = self.save_guard_snapshot(
                            &record.tool_session_id,
                            &paused,
                            Some(record.revision),
                        );
                    }
                    continue;
                }
                let _operation = self.guard_operations.lock().await;
                if !self
                    .guard_record(&record.tool_session_id)
                    .is_ok_and(|current| current.revision == record.revision)
                {
                    continue;
                }
                // Stage an unknown result before the first Host input. A restart or a lost ACK
                // must never cause the continuation to be replayed automatically.
                let mut staged = coordinator.snapshot().clone();
                staged.state = GuardState::Paused {
                    failure_id: Some(failure_id),
                    attempts: attempt,
                    reason: GuardPauseReason::OutcomeUnknown,
                };
                let Ok(staged_record) = self.save_guard_snapshot(
                    &record.tool_session_id,
                    &staged,
                    Some(record.revision),
                ) else {
                    continue;
                };
                let continuation = coordinator.snapshot().config.continuation.clone();
                let submitted = self
                    .submit_managed_terminal_guard(target, &continuation)
                    .await;
                if submitted.is_ok() {
                    let _ = coordinator.mark_submitted();
                    let _ = self.save_guard_snapshot(
                        &record.tool_session_id,
                        coordinator.snapshot(),
                        Some(staged_record.revision),
                    );
                }
                continue;
            }

            let native_valid = self
                .native_guard_failure(&record.tool_session_id)
                .await
                .ok()
                .flatten()
                .is_some_and(|(id, _)| id == failure_id);
            let _operation = self.guard_operations.lock().await;
            if !self
                .guard_record(&record.tool_session_id)
                .is_ok_and(|current| current.revision == record.revision)
            {
                continue;
            }
            if !native_valid {
                let mut paused = coordinator.snapshot().clone();
                paused.state = GuardState::Paused {
                    failure_id: Some(failure_id),
                    attempts: attempt,
                    reason: GuardPauseReason::PlatformUnavailable,
                };
                let _ = self.save_guard_snapshot(
                    &record.tool_session_id,
                    &paused,
                    Some(record.revision),
                );
                continue;
            }
            // Stage an unknown result before crossing into the native tool process. A service
            // restart around this call must never replay the continuation automatically.
            let mut staged = coordinator.snapshot().clone();
            staged.state = GuardState::Paused {
                failure_id: Some(failure_id),
                attempts: attempt,
                reason: GuardPauseReason::OutcomeUnknown,
            };
            let Ok(staged_record) =
                self.save_guard_snapshot(&record.tool_session_id, &staged, Some(record.revision))
            else {
                continue;
            };
            let continuation = coordinator.snapshot().config.continuation.clone();
            let submitted = self
                .submit_native_guard(&record.tool_session_id, &continuation, failure_id)
                .await;
            if submitted.is_ok() {
                let _ = coordinator.mark_submitted();
                let _ = self.save_guard_snapshot(
                    &record.tool_session_id,
                    coordinator.snapshot(),
                    Some(staged_record.revision),
                );
            } else if session_tool(&record.tool_session_id).is_ok_and(|tool| {
                matches!(
                    tool,
                    vibe_protocol::ToolKind::Claude
                        | vibe_protocol::ToolKind::Pi
                        | vibe_protocol::ToolKind::Antigravity
                )
            }) && submitted
                .as_ref()
                .is_err_and(|error| error.code != ErrorCode::OutcomeUnknown)
            {
                // An explicit failure-Hook (or pi control, ADR0390) refusal happens before
                // delivery. Any uncertain result keeps staged OutcomeUnknown; never use another route.
                let mut paused = coordinator.snapshot().clone();
                paused.state = GuardState::Paused {
                    failure_id: Some(failure_id),
                    attempts: attempt,
                    reason: GuardPauseReason::PlatformUnavailable,
                };
                let _ = self.save_guard_snapshot(
                    &record.tool_session_id,
                    &paused,
                    Some(staged_record.revision),
                );
            }
        }
    }

    pub(super) async fn submit_native_guard(
        &self,
        session_id: &vibe_protocol::ToolSessionId,
        continuation: &str,
        failure_id: vibe_protocol::OperationId,
    ) -> Result<(), ApiError> {
        if session_tool(session_id)? == vibe_protocol::ToolKind::Pi {
            return self
                .submit_pi_guard(session_id, continuation, failure_id)
                .await;
        }
        if session_tool(session_id)? == vibe_protocol::ToolKind::Antigravity {
            return self
                .submit_agy_guard(session_id, continuation, failure_id)
                .await;
        }
        if session_tool(session_id)? == vibe_protocol::ToolKind::Claude {
            return self
                .submit_claude_guard(session_id, continuation, failure_id)
                .await;
        }
        if let Some(target) = self.owned_codex_target(session_id).await? {
            let _mutation = target.mutation(self).await?;
            let turn = target
                .turn_locked()
                .await?
                .filter(|t| {
                    t.status == CodexTurnStatus::Failed
                        && native_failure_id(session_id, &t.id) == failure_id
                })
                .ok_or_else(|| super::codex_owner::owner_error("changed failed turn"))?;
            target.revalidate(self).await?;
            target
                .native
                .continue_failed_turn(
                    target.id,
                    &turn.id,
                    failure_id
                        .to_string()
                        .parse()
                        .map_err(|_| internal_error())?,
                    continuation,
                )
                .await
                .map_err(super::codex_owner::native_error)?;
            return Ok(());
        }
        let runtime = self
            .session_runtime(vibe_protocol::ToolKind::Codex, session_id)?
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "Codex integration is unavailable",
                    false,
                )
            })?;
        let session_id = session_id.clone();
        let continuation = continuation.to_owned();
        tokio::task::spawn_blocking(move || {
            let adapter = codex_adapter(&runtime)?;
            let session = find_codex_session(&adapter, &session_id)?;
            let mut server = adapter.connect().map_err(codex_api_error)?;
            server
                .enqueue(
                    session.native_id,
                    &format!("guard-{failure_id}"),
                    &continuation,
                )
                .map(|_| ())
                .map_err(codex_api_error)
        })
        .await
        .map_err(|_| internal_error())?
    }

    pub(super) async fn submit_managed_terminal_guard(
        &self,
        target: ManagedTerminalTarget,
        continuation: &str,
    ) -> Result<(), ApiError> {
        {
            let db = self.database.lock().map_err(|_| internal_error())?;
            let metadata = vibe_storage::WorkspaceRepository::new(&db)
                .get(target.terminal_id)
                .map_err(storage_api_error)?;
            if metadata.is_some_and(|m| {
                m.host_generation != target.host_generation || !m.integration.is_legacy()
            }) {
                return Err(ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "automatic terminal input is unavailable for this route",
                    false,
                ));
            }
        }
        let text = self
            .terminal_input(TerminalInputRequest {
                terminal_id: target.terminal_id,
                host_generation: target.host_generation,
                operation_id: vibe_protocol::OperationId::new(),
                input: vibe_protocol::HostInputKind::Text {
                    text: continuation.to_owned(),
                },
            })
            .await?;
        if text.acknowledgement.disposition == InputDisposition::OutcomeUnknown {
            return Err(ApiError::outcome_unknown(
                "managed terminal continuation delivery could not be confirmed",
            ));
        }
        let enter = self
            .terminal_input(TerminalInputRequest {
                terminal_id: target.terminal_id,
                host_generation: target.host_generation,
                operation_id: vibe_protocol::OperationId::new(),
                input: vibe_protocol::HostInputKind::Enter,
            })
            .await?;
        if enter.acknowledgement.disposition == InputDisposition::OutcomeUnknown {
            return Err(ApiError::outcome_unknown(
                "managed terminal submit delivery could not be confirmed",
            ));
        }
        Ok(())
    }

    pub(super) fn guard_record(
        &self,
        session_id: &vibe_protocol::ToolSessionId,
    ) -> Result<ConversationGuardRecord, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        ConversationGuardRepository::new(&database)
            .get(session_id)
            .map_err(guard_storage_api_error)
    }

    pub(super) fn restore_guard(
        record: &ConversationGuardRecord,
    ) -> Result<GuardCoordinator, ApiError> {
        let snapshot = serde_json::from_str::<GuardSnapshot>(&record.snapshot_json)
            .map_err(|_| internal_error())?;
        GuardCoordinator::restore(snapshot).map_err(guard_api_error)
    }

    pub(super) fn guard_summary(
        record: &ConversationGuardRecord,
    ) -> Result<GuardSummary, ApiError> {
        let coordinator = Self::restore_guard(record)?;
        Ok(guard_summary_from_snapshot(record, coordinator.snapshot()))
    }

    pub(super) fn save_guard_snapshot(
        &self,
        session_id: &vibe_protocol::ToolSessionId,
        snapshot: &GuardSnapshot,
        expected_revision: Option<vibe_protocol::Revision>,
    ) -> Result<ConversationGuardRecord, ApiError> {
        let snapshot_json = serde_json::to_string(snapshot).map_err(|_| internal_error())?;
        let database = self.database.lock().map_err(|_| internal_error())?;
        ConversationGuardRepository::new(&database)
            .save(session_id, &snapshot_json, expected_revision)
            .map_err(guard_storage_api_error)
    }

    pub(super) fn finish_guard_operation(
        &self,
        operation_id: vibe_protocol::OperationId,
        outcome: Result<GuardConfigureResult, ApiError>,
    ) -> Result<GuardConfigureResult, ApiError> {
        match outcome {
            Ok(result) => {
                self.resolve_succeeded(operation_id, &result)?;
                Ok(result)
            }
            Err(error) => {
                self.resolve_failed(operation_id, error_code_text(&error))?;
                Err(error)
            }
        }
    }
}

pub(super) fn native_failure_id(
    session: &vibe_protocol::ToolSessionId,
    turn_id: &str,
) -> vibe_protocol::OperationId {
    let digest =
        RequestDigest::sha256(format!("guard-native:{}:{turn_id}", session.as_str()).as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest.as_bytes()[..16]);
    vibe_protocol::OperationId::from_uuid(uuid::Uuid::from_bytes(bytes))
}

pub(super) fn guard_summary_from_snapshot(
    record: &ConversationGuardRecord,
    snapshot: &GuardSnapshot,
) -> GuardSummary {
    let (state, attempts, pause_reason) = match snapshot.state {
        GuardState::Armed { attempts } => (GuardRuntimeState::Armed, attempts, None),
        GuardState::Waiting { attempt, .. } => (GuardRuntimeState::Waiting, attempt, None),
        GuardState::AwaitingResult { attempt, .. } => {
            (GuardRuntimeState::AwaitingResult, attempt, None)
        }
        GuardState::Paused {
            attempts, reason, ..
        } => (
            GuardRuntimeState::Paused,
            attempts,
            Some(guard_pause_reason(reason)),
        ),
    };
    GuardSummary {
        session_id: record.tool_session_id.clone(),
        enabled: true,
        state,
        attempts,
        pause_reason,
        revision: record.revision,
        retry_policy: snapshot.config.retry_policy.clone(),
        trigger_log: snapshot.trigger_log.clone(),
    }
}

pub(super) const fn guard_pause_reason(reason: GuardPauseReason) -> GuardRuntimePauseReason {
    match reason {
        GuardPauseReason::TargetMissing => GuardRuntimePauseReason::TargetMissing,
        GuardPauseReason::PlatformUnavailable => GuardRuntimePauseReason::PlatformUnavailable,
        GuardPauseReason::OutcomeUnknown => GuardRuntimePauseReason::OutcomeUnknown,
        GuardPauseReason::AttemptsExhausted => GuardRuntimePauseReason::AttemptsExhausted,
        GuardPauseReason::StopRuleMatched => GuardRuntimePauseReason::StopRuleMatched,
        GuardPauseReason::NoRetryRule => GuardRuntimePauseReason::NoRetryRule,
    }
}

pub(super) fn guard_api_error(error: GuardError) -> ApiError {
    match error {
        GuardError::InvalidConfig => ApiError::new(
            ErrorCode::InvalidRequest,
            "guard configuration is invalid",
            false,
        ),
        GuardError::RequiresReview => ApiError::new(
            ErrorCode::Conflict,
            "guard is paused and requires review",
            false,
        ),
        GuardError::InvalidSnapshot | GuardError::ClockOverflow => internal_error(),
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn guard_storage_api_error(error: StorageError) -> ApiError {
    match error {
        StorageError::NotFound => ApiError::new(ErrorCode::NotFound, "guard was not found", false),
        StorageError::StaleRevision => {
            ApiError::new(ErrorCode::StaleTarget, "guard state changed", false)
        }
        other => storage_api_error(other),
    }
}

pub(super) const fn error_code_text(error: &ApiError) -> &'static str {
    match error.code {
        ErrorCode::InvalidRequest => "invalid_request",
        ErrorCode::ProtocolMismatch => "protocol_mismatch",
        ErrorCode::NotFound => "not_found",
        ErrorCode::Conflict => "conflict",
        ErrorCode::CapacityExceeded => "capacity_exceeded",
        ErrorCode::StaleTarget => "stale_target",
        ErrorCode::Unauthorized => "unauthorized",
        ErrorCode::Forbidden => "forbidden",
        ErrorCode::CapabilityUnavailable => "capability_unavailable",
        ErrorCode::OutcomeUnknown => "outcome_unknown",
        ErrorCode::Internal => "internal",
    }
}
