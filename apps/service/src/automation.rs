//! Local automation intent. The Service owns both durable state and the runtime clock.
use std::{collections::HashMap, sync::Arc};

use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;
use vibe_core::automation::{AutomationJob, Observation, validate};
use vibe_protocol::{
    AutomationControlRequest, AutomationDetail, AutomationGetRequest, AutomationListResult,
    AutomationSaveRequest, AutomationSchedule, AutomationSummary, Revision,
};
use vibe_storage::{AutomationRecord, AutomationRepository};

use super::{
    ApiError, Database, ErrorCode, Hello, Request, Response, ServiceState, StorageError,
    decode_params, decode_receipt, internal_error, invalid_request, require_business_client,
    require_empty_params, serialize_result, storage_api_error, unix_time_millis,
};

pub(super) struct Entry {
    pub revision: Revision,
    pub job: AutomationJob,
}
pub(super) struct AutomationRuntime {
    pub jobs: HashMap<Uuid, Entry>,
    pub last_tick: u64,
}

impl AutomationRuntime {
    pub fn load(database: &Database, now: u64) -> Result<Self, StorageError> {
        let repository = AutomationRepository::new(database);
        // ADR0506: idle heartbeats were removed; their rows are deleted before any snapshot is read.
        repository.purge_heartbeats()?;
        let mut jobs = HashMap::new();
        for record in repository.list()? {
            let mut snapshot: Value = serde_json::from_str(&record.snapshot_json)
                .map_err(|_| StorageError::InvalidIdentity)?;
            let had_pane = drop_terminal_pane_target(&mut snapshot);
            let mut job: AutomationJob =
                serde_json::from_value(snapshot).map_err(|_| StorageError::InvalidIdentity)?;
            validate(&job.config).map_err(|_| StorageError::InvalidIdentity)?;
            if job.config.id != record.id || job.config.session_id != record.session_id {
                return Err(StorageError::InvalidIdentity);
            }
            job.recover(now);
            if had_pane && job.pause_reason.is_none() {
                job.pause_reason = Some(BUILT_IN_TERMINAL_REQUIRED.into());
            }
            let entry = Entry {
                revision: record.revision,
                job,
            };
            repository.save(&entry.record()?, Some(record.revision))?;
            jobs.insert(record.id, entry);
        }
        Ok(Self {
            jobs,
            last_tick: now,
        })
    }
}

/// ADR0508/ADR0538 pause reason for a task whose session is not in a built-in terminal.
pub(super) const BUILT_IN_TERMINAL_REQUIRED: &str = "built_in_terminal_required";

/// ADR0508: earlier Claude tasks could target an external Terminal/iTerm2 pane. The field is gone,
/// so it is removed before decoding; returns whether a real pane target was present.
fn drop_terminal_pane_target(snapshot: &mut Value) -> bool {
    snapshot
        .get_mut("config")
        .and_then(Value::as_object_mut)
        .and_then(|config| config.remove("terminal_target"))
        .is_some_and(|target| !target.is_null())
}

impl Entry {
    pub fn record(&self) -> Result<AutomationRecord, StorageError> {
        Ok(AutomationRecord {
            id: self.job.config.id,
            session_id: self.job.config.session_id.clone(),
            revision: self.revision,
            snapshot_json: serde_json::to_string(&self.job)
                .map_err(|_| StorageError::InvalidIdentity)?,
        })
    }
}

pub(super) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_business_client(peer, "manage local automations") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "automation.targets" => {
            match decode_params::<vibe_protocol::ConversationReadRequest>(request) {
                Ok(params) => state
                    .automation_targets(&params.session_id)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "automation.list" => match require_empty_params(request) {
            Ok(()) => serialize_result(state.automation_list().await),
            Err(error) => Err(error),
        },
        "automation.get" => match decode_params::<AutomationGetRequest>(request) {
            Ok(params) => state
                .automation_get(params.id)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "automation.save" => match decode_params::<AutomationSaveRequest>(request) {
            Ok(params) => state
                .automation_save(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "automation.set_enabled" | "automation.delete" | "automation.review" => {
            match decode_params::<AutomationControlRequest>(request) {
                Ok(params) => {
                    state
                        .automation_control(request.method.as_str(), params)
                        .await
                }
                Err(error) => Err(error),
            }
        }
        _ => Err(invalid_request("unknown automation method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

impl ServiceState {
    pub(super) async fn tick_automations(&self) {
        let Ok(now) = unix_time_millis() else {
            return;
        };
        let candidates = {
            let mut runtime = self.automations.lock().await;
            if now < runtime.last_tick || now.saturating_sub(runtime.last_tick) > 30_000 {
                for entry in runtime.jobs.values_mut() {
                    entry.job.recover(now);
                    if self
                        .persist_automation(entry, Some(entry.revision))
                        .is_err()
                    {
                        entry.job.pause_reason = Some("storage_unavailable".into());
                    }
                }
            }
            runtime.last_tick = now;
            let mut entries: Vec<_> = runtime
                .jobs
                .values()
                .filter(|entry| {
                    entry.job.enabled && !entry.job.completed && entry.job.pause_reason.is_none()
                })
                .map(|entry| {
                    (
                        entry.job.next_due_at_ms,
                        entry.job.config.id,
                        entry.revision,
                        entry.job.config.session_id.clone(),
                    )
                })
                .collect();
            entries.sort_by_key(|item| (item.0, item.1));
            entries
        };
        let sessions: std::collections::HashSet<_> =
            candidates.iter().map(|item| item.3.clone()).collect();
        let observations: HashMap<_, _> =
            futures_util::stream::iter(sessions.into_iter().map(|session| async move {
                let observation = self.automation_observation(&session).await;
                (session, observation)
            }))
            .buffer_unordered(4)
            .collect()
            .await;
        for (_, id, revision, session) in candidates {
            let Some(observation) = observations.get(&session).cloned() else {
                continue;
            };
            let Ok(now) = unix_time_millis() else {
                continue;
            };
            let ready = {
                let mut runtime = self.automations.lock().await;
                let blocked = runtime.jobs.values().any(|entry| entry.job.config.session_id == session &&
                    (entry.job.pause_reason.as_deref() == Some("outcome_unknown") || matches!(&observation, Observation::Idle(identity) if entry.job.waiting_for_turn(identity))));
                let Some(entry) = runtime
                    .jobs
                    .get_mut(&id)
                    .filter(|entry| entry.revision == revision)
                else {
                    continue;
                };
                let before = entry.job.clone();
                let ready = entry.job.observe(
                    now,
                    if blocked {
                        &Observation::Busy
                    } else {
                        &observation
                    },
                );
                if entry.job != before && self.persist_automation(entry, Some(revision)).is_err() {
                    entry.job.pause_reason = Some("storage_unavailable".into());
                    false
                } else {
                    ready
                }
            };
            if ready {
                self.execute_automation(id, revision, &session).await;
            }
        }
    }

    async fn execute_automation(
        &self,
        id: Uuid,
        revision: Revision,
        session: &vibe_protocol::ToolSessionId,
    ) {
        let operation = self.session_operation(session);
        let _operation = operation.lock().await;
        // ADR0538: a Codex/pi session no longer in a built-in terminal pauses before staging:
        // nothing is sent and no execution is recorded. Unknown ownership waits for the next tick.
        if matches!(
            super::session_tool(session),
            Ok(vibe_protocol::ToolKind::Codex | vibe_protocol::ToolKind::Pi)
        ) {
            match self.native_automation_in_builtin_terminal(session).await {
                Ok(true) => {}
                Ok(false) => {
                    let mut runtime = self.automations.lock().await;
                    if let Some(entry) = runtime
                        .jobs
                        .get_mut(&id)
                        .filter(|entry| entry.revision == revision && entry.job.pending.is_none())
                    {
                        entry.job.pause_reason = Some(BUILT_IN_TERMINAL_REQUIRED.into());
                        if self.persist_automation(entry, Some(revision)).is_err() {
                            entry.job.pause_reason = Some("storage_unavailable".into());
                        }
                    }
                    return;
                }
                Err(_) => return,
            }
        }
        let observation = self.automation_observation(session).await;
        let Ok(now) = unix_time_millis() else {
            return;
        };
        let operation_id = vibe_protocol::OperationId::new();
        let config = {
            let mut runtime = self.automations.lock().await;
            if runtime.jobs.values().any(|entry| &entry.job.config.session_id == session &&
                (entry.job.pending.is_some() || entry.job.pause_reason.as_deref() == Some("outcome_unknown") ||
                 matches!(&observation, Observation::Idle(identity) if entry.job.waiting_for_turn(identity)))) {
                return;
            }
            let Some(entry) = runtime
                .jobs
                .get_mut(&id)
                .filter(|entry| entry.revision == revision)
            else {
                return;
            };
            if !entry.job.observe(now, &observation) {
                let _ = self.persist_automation(entry, Some(revision));
                return;
            }
            let Observation::Idle(identity) = observation else {
                return;
            };
            entry.job.stage(now, operation_id, identity);
            if self.persist_automation(entry, Some(revision)).is_err() {
                entry.job.pause_reason = Some("storage_unavailable".into());
                return;
            }
            entry.job.config.clone()
        };
        let result = self.send_automation(&config, operation_id).await;
        let now = unix_time_millis().unwrap_or(now);
        let (outcome, reason) = match result {
            Ok(()) => (vibe_protocol::AutomationOutcome::Sent, None),
            Err(error) if error.code == ErrorCode::OutcomeUnknown => (
                vibe_protocol::AutomationOutcome::OutcomeUnknown,
                Some("delivery_unconfirmed".into()),
            ),
            Err(error) => (
                vibe_protocol::AutomationOutcome::Failed,
                Some(super::error_code_text(&error).into()),
            ),
        };
        let mut runtime = self.automations.lock().await;
        if let Some(entry) = runtime.jobs.get_mut(&id) {
            entry.job.finish(now, outcome, reason);
            if self
                .persist_automation(entry, Some(entry.revision))
                .is_err()
            {
                entry.job.pause_reason = Some("outcome_unknown".into());
            }
        }
    }

    pub(super) fn session_operation(
        &self,
        session: &vibe_protocol::ToolSessionId,
    ) -> Arc<AsyncMutex<()>> {
        let mut operations = self
            .conversation_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        operations.retain(|_, value| value.strong_count() > 0);
        if let Some(operation) = operations
            .get(session.as_str())
            .and_then(std::sync::Weak::upgrade)
        {
            return operation;
        }
        let operation = Arc::new(AsyncMutex::new(()));
        operations.insert(session.as_str().to_owned(), Arc::downgrade(&operation));
        operation
    }

    pub(super) fn persist_automation(
        &self,
        entry: &Entry,
        expected: Option<Revision>,
    ) -> Result<(), ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        AutomationRepository::new(&database)
            .save(&entry.record().map_err(storage_api_error)?, expected)
            .map_err(storage_api_error)
    }

    async fn automation_list(&self) -> AutomationListResult {
        let runtime = self.automations.lock().await;
        let mut tasks: Vec<_> = runtime
            .jobs
            .values()
            .map(|entry| entry.job.detail(entry.revision).summary)
            .collect();
        tasks.sort_by_key(|task| task.id);
        AutomationListResult { tasks }
    }

    async fn automation_get(&self, id: Uuid) -> Result<AutomationDetail, ApiError> {
        self.automations
            .lock()
            .await
            .jobs
            .get(&id)
            .map(|entry| entry.job.detail(entry.revision))
            .ok_or_else(not_found)
    }

    async fn automation_save(
        &self,
        request: AutomationSaveRequest,
    ) -> Result<AutomationSummary, ApiError> {
        let operation = self.session_operation(&request.config.session_id);
        let _operation = operation.lock().await;
        validate(&request.config).map_err(invalid_request)?;
        super::session_tool(&request.config.session_id)?;
        if request.enabled {
            self.validate_automation_target(&request.config).await?;
        }
        let now = unix_time_millis().map_err(|_| internal_error())?;
        if matches!(request.config.schedule, AutomationSchedule::Once { at_ms } if at_ms <= now) {
            return Err(invalid_request("one-time schedule must be in the future"));
        }
        let mut runtime = self.automations.lock().await;
        if let Some(receipt) = self.begin_or_replay(
            "automation.save",
            &request.config.id.to_string(),
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(receipt);
        }
        let outcome = (|| {
            let old = runtime.jobs.get(&request.config.id);
            check_revision(old, request.expected_revision)?;
            let mut job = AutomationJob::new(request.config.clone(), request.enabled, now);
            let revision = if let Some(old) = old {
                check_editable(old)?;
                if old.job.config.session_id != request.config.session_id {
                    return Err(invalid_request("task session cannot change"));
                }
                if request.enabled && old.job.pause_reason.as_deref() == Some("outcome_unknown") {
                    return Err(invalid_request("review the unknown result before enabling"));
                }
                job = old.job.clone();
                job.reconfigure(request.config.clone(), request.enabled, now);
                // The enabled save verified the new built-in terminal target above.
                if request.enabled
                    && job.pause_reason.as_deref() == Some(BUILT_IN_TERMINAL_REQUIRED)
                {
                    job.pause_reason = None;
                }
                next_revision(old.revision)?
            } else {
                Revision::new(0)
            };
            let entry = Entry { revision, job };
            self.persist_automation(&entry, request.expected_revision)?;
            let summary = entry.job.detail(revision).summary;
            runtime.jobs.insert(request.config.id, entry);
            Ok(summary)
        })();
        self.finish_conversation_action(request.operation_id, outcome)
    }

    pub(super) async fn automation_control(
        &self,
        method: &str,
        request: AutomationControlRequest,
    ) -> Result<Value, ApiError> {
        let config = if method == "automation.review"
            || (method == "automation.set_enabled" && request.enabled)
        {
            Some(self.automation_get(request.id).await?.config)
        } else {
            None
        };
        let operation = config
            .as_ref()
            .map(|config| self.session_operation(&config.session_id));
        let _operation = if let Some(operation) = &operation {
            Some(operation.lock().await)
        } else {
            None
        };
        if let Some(config) = &config {
            self.validate_automation_target(config).await?;
        }
        let mut runtime = self.automations.lock().await;
        if let Some(receipt) = self.begin_or_replay(
            method,
            &request.id.to_string(),
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(receipt);
        }
        let outcome = (|| {
            let entry = runtime.jobs.get(&request.id).ok_or_else(not_found)?;
            check_revision(Some(entry), Some(request.expected_revision))?;
            check_editable(entry)?;
            if method == "automation.delete" {
                let database = self.database.lock().map_err(|_| internal_error())?;
                AutomationRepository::new(&database)
                    .delete(request.id, request.expected_revision)
                    .map_err(storage_api_error)?;
                runtime.jobs.remove(&request.id);
                return Ok(serde_json::json!({"accepted": true}));
            }
            let mut updated = Entry {
                revision: next_revision(entry.revision)?,
                job: entry.job.clone(),
            };
            let now = unix_time_millis().map_err(|_| internal_error())?;
            if method == "automation.review" {
                if updated.job.pause_reason.is_none() {
                    return Err(invalid_request("task does not require review"));
                }
                updated.job.review(now);
            } else if request.enabled {
                if updated.job.pause_reason.is_some() {
                    return Err(invalid_request("review the paused task before enabling"));
                }
                updated.job.resume(now);
            } else {
                updated.job.enabled = false;
            }
            self.persist_automation(&updated, Some(entry.revision))?;
            let summary = serialize_result(updated.job.detail(updated.revision).summary)?;
            runtime.jobs.insert(request.id, updated);
            Ok(summary)
        })();
        self.finish_conversation_action(request.operation_id, outcome)
    }

    /// Caller holds the session operation lock, excluding sends and concurrent task edits.
    pub(super) async fn disable_session_automations_locked(
        &self,
        session: &vibe_protocol::ToolSessionId,
    ) -> Result<(), ApiError> {
        let mut runtime = self.automations.lock().await;
        for entry in runtime
            .jobs
            .values_mut()
            .filter(|entry| &entry.job.config.session_id == session)
        {
            let mut updated = Entry {
                revision: next_revision(entry.revision)?,
                job: entry.job.clone(),
            };
            updated.job.enabled = false;
            // Keep pending/unknown outcomes for manual reconciliation; never mark them delivered.
            self.persist_automation(&updated, Some(entry.revision))?;
            *entry = updated;
        }
        Ok(())
    }
}

fn check_revision(entry: Option<&Entry>, expected: Option<Revision>) -> Result<(), ApiError> {
    match (entry, expected) {
        (None, None) => Ok(()),
        (Some(entry), Some(expected)) if entry.revision == expected => Ok(()),
        _ => Err(ApiError::new(
            ErrorCode::Conflict,
            "automation revision changed; reload before editing",
            false,
        )),
    }
}
fn check_editable(entry: &Entry) -> Result<(), ApiError> {
    if entry.job.pending.is_some() {
        Err(ApiError::new(
            ErrorCode::Conflict,
            "automation send is in progress",
            false,
        ))
    } else {
        Ok(())
    }
}
fn next_revision(revision: Revision) -> Result<Revision, ApiError> {
    revision.checked_next().ok_or_else(internal_error)
}
fn not_found() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "automation was not found", false)
}
