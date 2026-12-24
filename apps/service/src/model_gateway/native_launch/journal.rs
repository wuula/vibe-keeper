//! Exclusive runtime owner. Taking the pipe/database across awaits makes cancellation terminal.
use super::{CodexLaunchError, PreparedCodexLaunch, StoppedCodexSession};
use crate::model_gateway::{
    CodexNativeCallback, CodexNativeEvent, CodexNativeProgress, CodexStdioConnection,
    NativeConnectionError, TransportPhase, TurnOutcome,
};
use serde_json::Value;
use vibe_model_router::{Affinity, TurnRequest, WireApi};
use vibe_storage::{
    Database, RoutingRun, RoutingRunOutcome, RoutingRunPhase, RoutingRunRepository,
    RoutingRunWriter, StorageError,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodexJournalError {
    #[error("managed runtime durable receipt is unavailable")]
    Storage,
    #[error("managed runtime is closed or its outcome is unknown")]
    Closed,
    #[error("managed runtime launch failed: {0}")]
    Launch(#[from] CodexLaunchError),
    #[error("managed runtime native operation failed: {0}")]
    Native(#[from] NativeConnectionError),
}

/// Owns the only native connection and a dedicated database connection. No raw escape hatch.
pub struct CodexJournaledConnection {
    connection: Option<CodexStdioConnection>,
    database: Option<Database>,
    record: RoutingRun,
}
impl std::fmt::Debug for CodexJournaledConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexJournaledConnection([REDACTED])")
    }
}

// On cancellation the database stays absent; a late blocking commit cannot revive this owner.
async fn transact<T: Send + 'static>(
    slot: &mut Option<Database>,
    operation: impl FnOnce(&Database) -> Result<T, StorageError> + Send + 'static,
) -> Result<T, CodexJournalError> {
    let database = slot.take().ok_or(CodexJournalError::Closed)?;
    let (database, result) = tokio::task::spawn_blocking(move || {
        let result = operation(&database);
        (database, result)
    })
    .await
    .map_err(|_| CodexJournalError::Storage)?;
    *slot = Some(database);
    result.map_err(|_| CodexJournalError::Storage)
}

impl PreparedCodexLaunch {
    /// Persists a launch barrier before spawning and returns a connection with mandatory journaling.
    /// # Errors
    /// Refuses unknown/stale runtime state, storage failures and incompatible native startup.
    pub async fn spawn_journaled(
        self,
        database: Database,
    ) -> Result<CodexJournaledConnection, CodexJournalError> {
        let home = self.home.operation().as_uuid();
        let parent = self.journal_parent;
        let mut database = Some(database);
        let record = transact(&mut database, move |db| {
            RoutingRunRepository::new(db).launch(home, parent)
        })
        .await?;
        let mut connection = self.spawn_owned().await?;
        if let Err(error) = connection.bind_journal(record.generation) {
            let _ = connection.shutdown().await;
            return Err(error.into());
        }
        let expected = record.clone();
        match transact(&mut database, move |db| {
            RoutingRunRepository::new(db).activate(&expected)
        })
        .await
        {
            Ok(record) => Ok(CodexJournaledConnection {
                connection: Some(connection),
                database,
                record,
            }),
            Err(error) => {
                let _ = connection.shutdown().await;
                Err(error)
            }
        }
    }
}

impl CodexJournaledConnection {
    pub(in crate::model_gateway) fn initialize_result(&self) -> Result<&Value, CodexJournalError> {
        self.connection
            .as_ref()
            .and_then(CodexStdioConnection::initialize_result)
            .ok_or(CodexJournalError::Closed)
    }

    // This select cancels only a cancellation-safe native frame read, never terminal persistence.
    // Cancelling the outer future still drops the exclusively taken pipe and prevents reuse.
    pub(in crate::model_gateway) async fn select_input<T>(
        &mut self,
        input: impl std::future::Future<Output = T>,
    ) -> Result<Result<CodexNativeEvent, T>, CodexJournalError> {
        let mut connection = self.take()?;
        let event = tokio::select! {
            input = input => { self.connection = Some(connection); return Ok(Err(input)); }
            event = connection.next() => event,
        };
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                let _ = connection.shutdown().await;
                return Err(error.into());
            }
        };
        if let Err(error) = self.persist_terminal(&event.progress).await {
            let _ = connection.shutdown().await;
            return Err(error);
        }
        self.connection = Some(connection);
        Ok(Ok(event))
    }
    #[cfg(test)]
    pub(in crate::model_gateway) fn test_owned(
        connection: CodexStdioConnection,
        database: Database,
        record: RoutingRun,
    ) -> Self {
        Self {
            connection: Some(connection),
            database: Some(database),
            record,
        }
    }
    fn take(&mut self) -> Result<CodexStdioConnection, CodexJournalError> {
        if self.database.is_none() {
            return Err(CodexJournalError::Closed);
        }
        self.connection.take().ok_or(CodexJournalError::Closed)
    }
    async fn restore<T>(
        &mut self,
        connection: CodexStdioConnection,
        result: Result<T, NativeConnectionError>,
    ) -> Result<T, CodexJournalError> {
        match result {
            Ok(value) => {
                self.connection = Some(connection);
                Ok(value)
            }
            Err(error) => {
                let _ = connection.shutdown().await;
                Err(error.into())
            }
        }
    }

    /// Sends a bounded native control request. Inference is available only through `start_turn`.
    /// # Errors
    /// Native failures and cancellation permanently close this runtime owner.
    pub async fn request(&mut self, method: &str, params: Value) -> Result<u64, CodexJournalError> {
        let mut connection = self.take()?;
        let result = connection.request(method, params).await;
        self.restore(connection, result).await
    }

    /// # Errors
    /// Unknown is committed before sending any native user input; failure never retries it.
    pub async fn start_turn(
        &mut self,
        thread: uuid::Uuid,
        params: Value,
        routing: &TurnRequest,
    ) -> Result<u64, CodexJournalError> {
        if self.record.phase != RoutingRunPhase::Idle {
            return Err(CodexJournalError::Closed);
        }
        let mut connection = self.take()?;
        let expected = self.record.clone();
        match transact(&mut self.database, move |db| {
            RoutingRunRepository::new(db).begin_turn(&expected, thread)
        })
        .await
        {
            Ok(record) => self.record = record,
            Err(error) => {
                let _ = connection.shutdown().await;
                return Err(error);
            }
        }
        let result = connection.start_turn(thread, params, routing).await;
        self.restore(connection, result).await
    }

    /// Delivers terminal native output only after the durable receipt was confirmed.
    /// # Errors
    /// Read/SQL failure or cancellation closes the owner, retaining any unknown barrier.
    pub async fn next(&mut self) -> Result<CodexNativeEvent, CodexJournalError> {
        let mut connection = self.take()?;
        let event = match connection.next().await {
            Ok(event) => event,
            Err(error) => {
                let _ = connection.shutdown().await;
                return Err(error.into());
            }
        };
        if let Err(error) = self.persist_terminal(&event.progress).await {
            let _ = connection.shutdown().await;
            return Err(error);
        }
        self.connection = Some(connection);
        Ok(event)
    }

    async fn persist_terminal(
        &mut self,
        progress: &CodexNativeProgress,
    ) -> Result<(), CodexJournalError> {
        let mut turn = match progress {
            CodexNativeProgress::StartRejected | CodexNativeProgress::TurnFinished { .. } => {
                self.record.turn.clone().ok_or(CodexJournalError::Closed)?
            }
            _ => return Ok(()),
        };
        match progress {
            CodexNativeProgress::StartRejected => turn.outcome = Some(RoutingRunOutcome::Rejected),
            CodexNativeProgress::TurnFinished { identity, receipt } => {
                if identity.thread != turn.thread {
                    return Err(CodexJournalError::Closed);
                }
                let TransportPhase::Finished(outcome) = receipt.phase else {
                    return Err(CodexJournalError::Closed);
                };
                turn.native_turn = Some(identity.turn);
                turn.outcome = Some(match outcome {
                    TurnOutcome::Completed => RoutingRunOutcome::Completed,
                    TurnOutcome::Failed => RoutingRunOutcome::Failed,
                    TurnOutcome::Cancelled => RoutingRunOutcome::Cancelled,
                });
                turn.writer = receipt.writer.as_ref().map(writer).transpose()?;
                turn.attempts = receipt
                    .attempts
                    .iter()
                    .map(writer)
                    .collect::<Result<_, _>>()?;
                turn.completed_responses = receipt.completed_responses;
            }
            _ => return Err(CodexJournalError::Closed),
        }
        let expected = self.record.clone();
        self.record = transact(&mut self.database, move |db| {
            RoutingRunRepository::new(db).finish(&expected, turn)
        })
        .await?;
        Ok(())
    }

    /// # Errors
    /// One-shot callback identity, native I/O or a closed runtime rejects the reply.
    pub async fn reply(
        &mut self,
        callback: CodexNativeCallback,
        result: Value,
    ) -> Result<(), CodexJournalError> {
        let mut connection = self.take()?;
        let result = connection.reply(callback, result).await;
        self.restore(connection, result).await
    }

    /// Stops the owned child. In-flight or cancelled work never becomes a recovery capability.
    /// # Errors
    /// Await/SQL failures preserve the non-stopped barrier.
    pub async fn shutdown(mut self) -> Result<(), CodexJournalError> {
        let connection = self.take()?;
        connection.shutdown().await?;
        if self.record.phase == RoutingRunPhase::Idle {
            let expected = self.record.clone();
            self.record = transact(&mut self.database, move |db| {
                RoutingRunRepository::new(db).stop(&expected)
            })
            .await?;
        }
        Ok(())
    }

    /// # Errors
    /// Returns a one-shot recovery capability only after an idle child exit and durable stop.
    pub async fn shutdown_for_resume(mut self) -> Result<StoppedCodexSession, CodexJournalError> {
        let connection = self.take()?;
        if self.record.phase != RoutingRunPhase::Idle {
            let _ = connection.shutdown().await;
            return Err(CodexJournalError::Closed);
        }
        let stopped = connection.shutdown_for_resume().await?;
        let expected = self.record.clone();
        self.record = transact(&mut self.database, move |db| {
            RoutingRunRepository::new(db).stop(&expected)
        })
        .await?;
        Ok(stopped)
    }
}
fn writer(affinity: &Affinity) -> Result<RoutingRunWriter, CodexJournalError> {
    if affinity.api != WireApi::Responses {
        return Err(CodexJournalError::Closed);
    }
    Ok(RoutingRunWriter {
        route: uuid::Uuid::from_u128(affinity.route.0),
        config: uuid::Uuid::from_u128(affinity.config.id),
        revision: affinity.config.revision,
        model: affinity.model.clone(),
    })
}

#[cfg(test)]
mod tests;
