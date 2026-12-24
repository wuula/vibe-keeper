//! Bounded metadata for threads observed on this owned connection. No transcript or tokens.
use super::{CodexStdioConnection, NativeConnectionError};
use crate::model_gateway::{StoppedCodexSession, TurnOutcome, TurnReceipt};
use std::collections::HashMap;
use vibe_model_router::{Affinity, History, TurnRequest};

pub(super) const THREAD_LIMIT: usize = 32;

#[derive(Default)]
pub(in crate::model_gateway) struct ThreadHistory {
    threads: HashMap<uuid::Uuid, Record>,
}
struct Record {
    writer: Option<Affinity>,
    policy: HistoryPolicy,
    loaded: bool,
    uncertain: bool,
    proof: Option<crate::model_gateway::replay::ReplayProof>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryPolicy {
    Live,
    Writer,
    Replay,
}
impl ThreadHistory {
    pub(in crate::model_gateway) fn checkpoint_threads(
        &self,
    ) -> Result<Vec<vibe_storage::RoutingCheckpointThread>, NativeConnectionError> {
        if self.threads.is_empty()
            || self
                .threads
                .values()
                .any(|record| record.loaded || record.uncertain || record.writer.is_none())
        {
            return Err(NativeConnectionError::Authorization);
        }
        self.threads
            .iter()
            .map(|(id, record)| {
                let writer = record
                    .writer
                    .as_ref()
                    .ok_or(NativeConnectionError::Authorization)?;
                if writer.api != vibe_model_router::WireApi::Responses {
                    return Err(NativeConnectionError::Authorization);
                }
                Ok(vibe_storage::RoutingCheckpointThread {
                    thread: *id,
                    route: uuid::Uuid::from_u128(writer.route.0),
                    config: uuid::Uuid::from_u128(writer.config.id),
                    revision: writer.config.revision,
                    model: writer.model.clone(),
                })
            })
            .collect()
    }
    pub(in crate::model_gateway) fn from_checkpoint(
        threads: Vec<vibe_storage::RoutingCheckpointThread>,
    ) -> Result<Self, NativeConnectionError> {
        if threads.is_empty() || threads.len() > THREAD_LIMIT {
            return Err(NativeConnectionError::Authorization);
        }
        let mut result = Self::default();
        for thread in threads {
            if thread.thread.is_nil()
                || result
                    .threads
                    .insert(
                        thread.thread,
                        Record {
                            writer: Some(Affinity {
                                route: vibe_model_router::RouteId(thread.route.as_u128()),
                                config: vibe_model_router::ConfigRef {
                                    id: thread.config.as_u128(),
                                    revision: thread.revision,
                                },
                                model: thread.model,
                                api: vibe_model_router::WireApi::Responses,
                            }),
                            policy: HistoryPolicy::Writer,
                            loaded: false,
                            uncertain: false,
                            proof: None,
                        },
                    )
                    .is_some()
            {
                return Err(NativeConnectionError::Authorization);
            }
        }
        Ok(result)
    }
    pub(super) fn can_open(&self, resume: Option<uuid::Uuid>) -> Result<(), NativeConnectionError> {
        if let Some(id) = resume {
            if !self
                .threads
                .get(&id)
                .is_some_and(|record| !record.loaded && !record.uncertain)
            {
                return Err(NativeConnectionError::Authorization);
            }
        } else if self.threads.len() >= THREAD_LIMIT {
            return Err(NativeConnectionError::Busy);
        }
        Ok(())
    }
    pub(super) fn opened(
        &mut self,
        id: uuid::Uuid,
        resume: bool,
    ) -> Result<(), NativeConnectionError> {
        if id.is_nil() {
            return Err(NativeConnectionError::Protocol);
        }
        if resume {
            self.can_open(Some(id))?;
            self.threads
                .get_mut(&id)
                .ok_or(NativeConnectionError::Protocol)?
                .loaded = true;
        } else {
            self.can_open(None)?;
            if self.threads.contains_key(&id) {
                return Err(NativeConnectionError::Protocol);
            }
            self.threads.insert(
                id,
                Record {
                    writer: None,
                    policy: HistoryPolicy::Live,
                    loaded: true,
                    uncertain: false,
                    proof: None,
                },
            );
        }
        Ok(())
    }
    pub(super) fn routing(
        &self,
        id: uuid::Uuid,
        request: &TurnRequest,
    ) -> Result<TurnRequest, NativeConnectionError> {
        let record = self
            .threads
            .get(&id)
            .filter(|record| record.loaded && !record.uncertain)
            .ok_or(NativeConnectionError::Authorization)?;
        let mut request = request.clone();
        if record.policy != HistoryPolicy::Live {
            let writer = record
                .writer
                .as_ref()
                .ok_or(NativeConnectionError::Authorization)?;
            if request.history == History::Unknown
                || matches!(&request.history, History::Pinned(other) if other != writer)
            {
                return Err(NativeConnectionError::Authorization);
            }
            if record.policy == HistoryPolicy::Replay {
                if record.proof.is_none() {
                    return Err(NativeConnectionError::Authorization);
                }
            } else {
                request.history = History::Pinned(writer.clone());
            }
        }
        Ok(request)
    }
    pub(super) fn finished(
        &mut self,
        id: uuid::Uuid,
        receipt: &TurnReceipt,
        proof: Option<crate::model_gateway::replay::ReplayProof>,
    ) -> Result<(), NativeConnectionError> {
        let record = self
            .threads
            .get_mut(&id)
            .ok_or(NativeConnectionError::Protocol)?;
        if receipt.phase == crate::model_gateway::TransportPhase::Finished(TurnOutcome::Completed) {
            let writer = receipt
                .writer
                .as_ref()
                .ok_or(NativeConnectionError::Protocol)?;
            if record.policy == HistoryPolicy::Writer && record.writer.as_ref() != Some(writer) {
                return Err(NativeConnectionError::Protocol);
            }
            record.writer = Some(writer.clone());
            record.proof = proof;
        } else {
            record.uncertain = true;
        }
        Ok(())
    }
    pub(super) fn rejected(&mut self, id: uuid::Uuid) {
        if let Some(record) = self.threads.get_mut(&id) {
            record.uncertain = true;
        }
    }
    pub(in crate::model_gateway) fn freeze(&mut self) -> Result<(), NativeConnectionError> {
        if self.threads.is_empty()
            || self
                .threads
                .values()
                .any(|record| record.uncertain || record.writer.is_none())
        {
            return Err(NativeConnectionError::Authorization);
        }
        for record in self.threads.values_mut() {
            record.loaded = false;
            record.policy = HistoryPolicy::Writer;
        }
        Ok(())
    }
    pub(in crate::model_gateway) fn writers(&self) -> impl Iterator<Item = &Affinity> {
        self.threads
            .values()
            .filter_map(|record| record.writer.as_ref())
    }

    pub(in crate::model_gateway) fn enable_replay(&mut self) -> Result<(), NativeConnectionError> {
        if self.threads.is_empty()
            || self
                .threads
                .values()
                .any(|record| record.loaded || record.uncertain || record.proof.is_none())
        {
            return Err(NativeConnectionError::Authorization);
        }
        for record in self.threads.values_mut() {
            record.policy = HistoryPolicy::Replay;
        }
        Ok(())
    }
    pub(super) fn expected(
        &self,
        id: uuid::Uuid,
    ) -> Option<crate::model_gateway::replay::ReplayProof> {
        self.threads
            .get(&id)
            .filter(|record| record.policy == HistoryPolicy::Replay)
            .and_then(|record| record.proof)
    }
}

impl CodexStdioConnection {
    pub(super) fn prepare_thread(
        &self,
        method: &str,
        params: &mut serde_json::Value,
    ) -> Result<super::RequestKind, NativeConnectionError> {
        if self.pending.is_some()
            || self.active.is_some()
            || self
                .requests
                .values()
                .any(|kind| matches!(kind, super::RequestKind::Thread { .. }))
        {
            return Err(NativeConnectionError::Busy);
        }
        let params = params
            .as_object_mut()
            .ok_or(NativeConnectionError::Unsupported)?;
        if params
            .get("persistExtendedHistory")
            .is_some_and(|value| !value.is_null() && value != true)
        {
            return Err(NativeConnectionError::Unsupported);
        }
        let resume = if method == "thread/resume" {
            if params
                .get("dynamicTools")
                .is_some_and(|value| !value.is_null())
            {
                return Err(NativeConnectionError::Unsupported);
            }
            params.insert("excludeTurns".into(), serde_json::json!(true));
            Some(
                params
                    .get("threadId")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|id| id.parse().ok())
                    .ok_or(NativeConnectionError::Authorization)?,
            )
        } else {
            if params.get("threadId").is_some_and(|value| !value.is_null())
                || params
                    .get("ephemeral")
                    .is_some_and(|value| !value.is_null() && value != false)
            {
                return Err(NativeConnectionError::Unsupported);
            }
            None
        };
        self.history
            .as_ref()
            .ok_or(NativeConnectionError::Protocol)?
            .can_open(resume)?;
        let (config, cwd) = self
            .routing_guard
            .as_ref()
            .ok_or(NativeConnectionError::Protocol)?;
        params.insert("model".into(), serde_json::json!(config.model()));
        params.insert("modelProvider".into(), serde_json::json!(config.provider()));
        params.insert("cwd".into(), serde_json::json!(cwd));
        Ok(super::RequestKind::Thread { resume })
    }

    pub(super) fn thread_result(
        &mut self,
        raw: &serde_json::value::RawValue,
        resume: Option<uuid::Uuid>,
    ) -> Result<(), NativeConnectionError> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Result {
            thread: Thread,
            model: String,
            model_provider: String,
            cwd: String,
        }
        #[derive(serde::Deserialize)]
        struct Thread {
            id: uuid::Uuid,
        }
        let result: Result =
            serde_json::from_str(raw.get()).map_err(|_| NativeConnectionError::Protocol)?;
        let (config, cwd) = self
            .routing_guard
            .as_ref()
            .ok_or(NativeConnectionError::Protocol)?;
        if result.model != config.model()
            || result.model_provider != config.provider()
            || result.cwd != *cwd
            || resume.is_some_and(|id| id != result.thread.id)
        {
            return Err(NativeConnectionError::Protocol);
        }
        self.history
            .as_mut()
            .ok_or(NativeConnectionError::Protocol)?
            .opened(result.thread.id, resume.is_some())
    }

    /// Stops and reaps only this owned, idle backend before returning a one-shot resume capability.
    /// Consumes and shuts down the connection even on error; do not use this to poll readiness.
    /// This capability lives in memory; Service crashes do not manufacture a replacement.
    /// # Errors
    /// Rejects in-flight work, unverified launch ownership, missing writers or uncertain histories.
    pub async fn shutdown_for_resume(
        mut self,
    ) -> Result<StoppedCodexSession, NativeConnectionError> {
        let checkpoint = self.take_checkpoint();
        let shutdown = self.shutdown_child().await;
        let (owner, history) = checkpoint?;
        shutdown?;
        if let Some(child) = &mut self.child
            && !child
                .try_wait()
                .map_err(|_| NativeConnectionError::Io)?
                .is_some_and(|status| status.success())
        {
            return Err(NativeConnectionError::Io);
        }
        Ok(StoppedCodexSession::new(owner, history))
    }

    fn take_checkpoint(
        &mut self,
    ) -> Result<
        (
            crate::model_gateway::native_launch::CodexResumeState,
            ThreadHistory,
        ),
        NativeConnectionError,
    > {
        self.ready()?;
        if self.pending.is_some()
            || self.active.is_some()
            || !self.requests.is_empty()
            || !self.callbacks.is_empty()
        {
            return Err(NativeConnectionError::Busy);
        }
        let owner = self
            .resume_owner
            .take()
            .ok_or(NativeConnectionError::Unsupported)?;
        let mut history = self
            .history
            .take()
            .ok_or(NativeConnectionError::Unsupported)?;
        history.freeze()?;
        Ok((owner, history))
    }
}

#[cfg(test)]
mod tests;
