//! Explicit loaded-session operations on an already attested engine connection.
use crate::{CodexTurn, CodexTurnStatus, LiveCodex, LiveCodexError};
use serde_json::{Value, json};
use uuid::Uuid;

impl LiveCodex {
    /// Verifies loaded main-session metadata without loading an archived session.
    /// # Errors
    /// Refuses absent, internal, ephemeral or incompatible session identities.
    pub async fn verify_loaded_main(&self, thread: Uuid) -> Result<(), LiveCodexError> {
        self.require_loaded_thread(thread).await?;
        let metadata = self
            .call(
                "thread/read",
                json!({"threadId":thread,"includeTurns":false}),
            )
            .await?;
        let item = &metadata["thread"];
        if item["id"].as_str() != Some(thread.to_string().as_str())
            || item["ephemeral"] != false
            || !matches!(
                item["source"].as_str(),
                Some("cli" | "vscode" | "appServer")
            )
        {
            return Err(LiveCodexError::StaleRequest);
        }
        Ok(())
    }

    /// Joins this observer to one loaded UUID, preserving the engine's existing configuration.
    /// # Errors
    /// Rejects missing identities, malformed turns and unknown status values.
    pub async fn latest_loaded_turn(
        &self,
        thread: Uuid,
    ) -> Result<Option<CodexTurn>, LiveCodexError> {
        self.verify_loaded_main(thread).await?;
        let joined = self
            .call(
                "thread/resume",
                json!({"threadId":thread,"excludeTurns":true}),
            )
            .await?;
        if joined["thread"]["id"].as_str() != Some(thread.to_string().as_str()) {
            return Err(LiveCodexError::Incompatible);
        }
        let page = self
            .call(
                "thread/turns/list",
                json!({"threadId":thread,"limit":1,
            "sortDirection":"desc","itemsView":"notLoaded"}),
            )
            .await?;
        let turns = page["data"]
            .as_array()
            .filter(|v| v.len() <= 1)
            .ok_or(LiveCodexError::Incompatible)?;
        let Some(turn) = turns.first() else {
            return Ok(None);
        };
        let id = turn["id"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 128 && !v.chars().any(char::is_control))
            .ok_or(LiveCodexError::Incompatible)?;
        let status = match turn["status"].as_str() {
            Some("failed") => CodexTurnStatus::Failed,
            Some("completed") => CodexTurnStatus::Completed,
            Some("inProgress") => CodexTurnStatus::InProgress,
            Some("interrupted") => match turn.get("completedAt") {
                Some(Value::Null) => CodexTurnStatus::InProgress,
                Some(Value::Number(_) | Value::String(_)) => CodexTurnStatus::Interrupted,
                _ => return Err(LiveCodexError::Incompatible),
            },
            _ => return Err(LiveCodexError::Incompatible),
        };
        Ok(Some(CodexTurn {
            id: id.to_owned(),
            status,
            error_detail: crate::codex::codex_turn_error_detail(turn),
        }))
    }

    /// Revalidates the same failed turn immediately before one continuation submission.
    /// # Errors
    /// A changed/completed turn sends nothing. Unconfirmed submissions remain unknown.
    pub async fn continue_failed_turn(
        &self,
        thread: Uuid,
        failed: &str,
        operation: Uuid,
        text: &str,
    ) -> Result<String, LiveCodexError> {
        let turn = self.latest_loaded_turn(thread).await?;
        if !turn.is_some_and(|turn| turn.id == failed && turn.status == CodexTurnStatus::Failed) {
            return Err(LiveCodexError::StaleRequest);
        }
        self.start_verified_turn(thread, operation, text).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_live::tests::{pair, read, send};
    use std::time::Duration;

    async fn answer(
        socket: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
        method: &str,
        result: Value,
    ) {
        let request = read(socket).await;
        assert_eq!(request["method"], method);
        send(socket, json!({"id":request["id"],"result":result})).await;
    }

    #[tokio::test]
    async fn failure_continuation_checks_loaded_main_and_exact_failure_before_one_start() {
        for status in ["failed", "completed", "inProgress"] {
            let (client, mut socket) = pair().await;
            let id = Uuid::new_v4();
            let operation = Uuid::new_v4();
            let action = Uuid::new_v4().to_string();
            let expected = action.clone();
            let peer = tokio::spawn(async move {
                answer(&mut socket, "thread/loaded/list", json!({"data":[id]})).await;
                answer(
                    &mut socket,
                    "thread/read",
                    json!({"thread":{"id":id,"source":"cli","ephemeral":false}}),
                )
                .await;
                let join = read(&mut socket).await;
                assert_eq!(join["method"], "thread/resume");
                // No model, permissions, cwd or approval policy overrides may accompany join.
                assert_eq!(join["params"], json!({"threadId":id,"excludeTurns":true}));
                send(
                    &mut socket,
                    json!({"id":join["id"],"result":{"thread":{"id":id}}}),
                )
                .await;
                answer(
                    &mut socket,
                    "thread/turns/list",
                    json!({"data":[{"id":"failure","status":status}]}),
                )
                .await;
                if status == "failed" {
                    let start = read(&mut socket).await;
                    assert_eq!(start["method"], "turn/start");
                    assert_eq!(start["params"]["threadId"], id.to_string());
                    assert_eq!(
                        start["params"]["clientUserMessageId"],
                        operation.to_string()
                    );
                    send(
                        &mut socket,
                        json!({"id":start["id"],"result":{"turn":{"id":action}}}),
                    )
                    .await;
                }
                assert!(
                    tokio::time::timeout(Duration::from_millis(30), read(&mut socket))
                        .await
                        .is_err()
                );
            });
            let result = client
                .continue_failed_turn(id, "failure", operation, "continue")
                .await;
            if status == "failed" {
                assert_eq!(result.unwrap(), expected);
            } else {
                assert_eq!(result.unwrap_err(), LiveCodexError::StaleRequest);
            }
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn missing_internal_or_ephemeral_thread_never_joins_or_sends() {
        for source in ["absent", "subAgent", "ephemeral"] {
            let (client, mut socket) = pair().await;
            let id = Uuid::new_v4();
            let peer = tokio::spawn(async move {
                answer(
                    &mut socket,
                    "thread/loaded/list",
                    if source == "absent" {
                        json!({"data":[]})
                    } else {
                        json!({"data":[id]})
                    },
                )
                .await;
                if source != "absent" {
                    answer(&mut socket, "thread/read", json!({"thread":{"id":id,"source":source,"ephemeral":source == "ephemeral"}})).await;
                }
                assert!(
                    tokio::time::timeout(Duration::from_millis(30), read(&mut socket))
                        .await
                        .is_err()
                );
            });
            assert_eq!(
                client
                    .continue_failed_turn(id, "failure", Uuid::new_v4(), "continue")
                    .await
                    .unwrap_err(),
                LiveCodexError::StaleRequest
            );
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn accepted_continuation_without_ack_is_unknown_and_is_not_replayed() {
        let (client, mut socket) = pair().await;
        let id = Uuid::new_v4();
        let peer = tokio::spawn(async move {
            answer(&mut socket, "thread/loaded/list", json!({"data":[id]})).await;
            answer(
                &mut socket,
                "thread/read",
                json!({"thread":{"id":id,"source":"cli","ephemeral":false}}),
            )
            .await;
            answer(&mut socket, "thread/resume", json!({"thread":{"id":id}})).await;
            answer(
                &mut socket,
                "thread/turns/list",
                json!({"data":[{"id":"failure","status":"failed"}]}),
            )
            .await;
            let accepted = read(&mut socket).await;
            assert_eq!(accepted["method"], "turn/start");
            // The native peer accepted the exact input, then lost the response connection.
            drop(socket);
        });
        assert_eq!(
            client
                .continue_failed_turn(id, "failure", Uuid::new_v4(), "continue")
                .await
                .unwrap_err(),
            LiveCodexError::OutcomeUnknown
        );
        peer.await.unwrap();
    }
}
