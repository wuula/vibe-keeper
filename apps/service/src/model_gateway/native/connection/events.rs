use super::{
    CodexNativeCallback, CodexNativeProgress, CodexStdioConnection, IN_FLIGHT_LIMIT, Id,
    Initialization, NativeConnectionError, RequestKind, TurnOutcome,
};
use serde::Deserialize;
use serde_json::value::RawValue;
use vibe_integrations::CodexRoutingIdentity;

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    method: Option<&'a str>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
}
#[derive(Deserialize)]
struct NativeTurn {
    id: uuid::Uuid,
    status: Option<String>,
}
#[derive(Deserialize)]
struct TurnEvent {
    #[serde(rename = "threadId")]
    thread: uuid::Uuid,
    turn: NativeTurn,
}
#[derive(Deserialize)]
struct StartResult {
    turn: NativeTurn,
}

impl CodexStdioConnection {
    pub(super) fn observe(
        &mut self,
        bytes: &[u8],
    ) -> Result<CodexNativeProgress, NativeConnectionError> {
        let envelope: Envelope<'_> =
            serde_json::from_slice(bytes).map_err(|_| NativeConnectionError::Protocol)?;
        if let Some(method) = envelope.method {
            if envelope.result.is_some() || envelope.error.is_some() {
                return Err(NativeConnectionError::Protocol);
            }
            if let Some(id) = envelope.id {
                let (identity, _) = self
                    .active
                    .as_ref()
                    .ok_or(NativeConnectionError::Protocol)?;
                let id = Id::parse(id)?;
                if ["turn/started", "turn/completed"].contains(&method)
                    || self.callbacks.len() >= IN_FLIGHT_LIMIT
                    || self.callbacks.contains_key(&id)
                {
                    return Err(NativeConnectionError::Protocol);
                }
                self.callback_sequence = self
                    .callback_sequence
                    .checked_add(1)
                    .ok_or(NativeConnectionError::Protocol)?;
                self.callbacks.insert(id.clone(), self.callback_sequence);
                return Ok(CodexNativeProgress::Callback(CodexNativeCallback {
                    identity: *identity,
                    id,
                    sequence: self.callback_sequence,
                }));
            }
            if ["turn/started", "turn/completed"].contains(&method) {
                return self.turn_event(
                    method,
                    envelope.params.ok_or(NativeConnectionError::Protocol)?,
                );
            }
            return Ok(CodexNativeProgress::Unchanged);
        }
        if envelope.params.is_some() || envelope.result.is_some() == envelope.error.is_some() {
            return Err(NativeConnectionError::Protocol);
        }
        let Id::Number(id) = Id::parse(envelope.id.ok_or(NativeConnectionError::Protocol)?)? else {
            return Err(NativeConnectionError::Protocol);
        };
        match self
            .requests
            .remove(&id)
            .ok_or(NativeConnectionError::Protocol)?
        {
            RequestKind::Initialize => {
                if envelope.error.is_some() {
                    return Err(NativeConnectionError::Protocol);
                }
                self.initialization = Initialization::Ready;
                self.initialize_result = Some(
                    serde_json::from_str(
                        envelope
                            .result
                            .ok_or(NativeConnectionError::Protocol)?
                            .get(),
                    )
                    .map_err(|_| NativeConnectionError::Protocol)?,
                );
            }
            RequestKind::Control => {}
            RequestKind::Thread { resume } => {
                if envelope.error.is_none() {
                    self.thread_result(
                        envelope.result.ok_or(NativeConnectionError::Protocol)?,
                        resume,
                    )?;
                }
            }
            RequestKind::Start => {
                let pending = self
                    .pending
                    .as_mut()
                    .filter(|pending| pending.request == id)
                    .ok_or(NativeConnectionError::Protocol)?;
                if envelope.error.is_some() {
                    if let Some(history) = &mut self.history {
                        history.rejected(pending.thread);
                    }
                    self.pending = None;
                    return Ok(CodexNativeProgress::StartRejected);
                }
                let result: StartResult = serde_json::from_str(
                    envelope
                        .result
                        .ok_or(NativeConnectionError::Protocol)?
                        .get(),
                )
                .map_err(|_| NativeConnectionError::Protocol)?;
                pending.returned = Some(result.turn.id);
                return self.confirm();
            }
        }
        Ok(CodexNativeProgress::Unchanged)
    }

    fn turn_event(
        &mut self,
        method: &str,
        params: &RawValue,
    ) -> Result<CodexNativeProgress, NativeConnectionError> {
        let event: TurnEvent =
            serde_json::from_str(params.get()).map_err(|_| NativeConnectionError::Protocol)?;
        let identity = CodexRoutingIdentity {
            thread: event.thread,
            turn: event.turn.id,
        };
        identity
            .validate()
            .map_err(|_| NativeConnectionError::Protocol)?;
        if method == "turn/started" {
            let pending = self
                .pending
                .as_mut()
                .filter(|pending| pending.thread == event.thread && pending.notified.is_none())
                .ok_or(NativeConnectionError::Protocol)?;
            if event.turn.status.as_deref() != Some("inProgress") {
                return Err(NativeConnectionError::Protocol);
            }
            pending.notified = Some(event.turn.id);
            return self.confirm();
        }
        let (current, lease) = self
            .active
            .as_ref()
            .filter(|(current, _)| *current == identity)
            .ok_or(NativeConnectionError::Protocol)?;
        let outcome = match event.turn.status.as_deref() {
            Some("completed") => TurnOutcome::Completed,
            Some("failed") => TurnOutcome::Failed,
            Some("interrupted") => TurnOutcome::Cancelled,
            _ => return Err(NativeConnectionError::Protocol),
        };
        if outcome == TurnOutcome::Completed && !self.callbacks.is_empty() {
            return Err(NativeConnectionError::Protocol);
        }
        self.callbacks.clear();
        let receipt = lease
            .finish(*current, outcome)
            .map_err(|_| NativeConnectionError::Authorization)?;
        if let Some(history) = &mut self.history {
            history.finished(identity.thread, &receipt, lease.replay_proof())?;
        }
        self.active = None;
        Ok(CodexNativeProgress::TurnFinished { identity, receipt })
    }

    fn confirm(&mut self) -> Result<CodexNativeProgress, NativeConnectionError> {
        let pending = self
            .pending
            .as_ref()
            .ok_or(NativeConnectionError::Protocol)?;
        let (Some(returned), Some(notified)) = (pending.returned, pending.notified) else {
            return Ok(CodexNativeProgress::Unchanged);
        };
        if returned != notified {
            return Err(NativeConnectionError::Protocol);
        }
        let pending = self.pending.take().ok_or(NativeConnectionError::Protocol)?;
        let identity = CodexRoutingIdentity {
            thread: pending.thread,
            turn: returned,
        };
        let lease = pending
            .intent
            .confirm(identity)
            .map_err(|_| NativeConnectionError::Authorization)?;
        self.active = Some((identity, lease));
        Ok(CodexNativeProgress::TurnStarted(identity))
    }
}
