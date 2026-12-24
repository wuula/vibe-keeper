//! Exact turn interruption on an existing daemon; never start a replacement engine.
use crate::{LiveCodex, LiveCodexError};
use serde_json::{Value, json};
use uuid::Uuid;

impl LiveCodex {
    /// Attaches only to an already loaded thread and validates its current running turn.
    /// # Errors
    /// Rejects stale targets and malformed or unbounded native responses before interruption.
    pub async fn prepare_interrupt(&self, thread: Uuid, turn: &str) -> Result<(), LiveCodexError> {
        if turn.trim().is_empty() || turn.len() > 128 || turn.chars().any(char::is_control) {
            return Err(LiveCodexError::StaleRequest);
        }
        self.require_loaded_thread(thread).await?;
        let attached = self
            .call(
                "thread/resume",
                json!({"threadId":thread,"excludeTurns":true}),
            )
            .await?;
        if attached["thread"]["id"].as_str() != Some(thread.to_string().as_str()) {
            return Err(LiveCodexError::Incompatible);
        }
        let latest = self
            .call(
                "thread/turns/list",
                json!({"threadId":thread,"limit":1,
            "sortDirection":"desc","itemsView":"notLoaded"}),
            )
            .await?;
        let data = latest["data"]
            .as_array()
            .filter(|items| items.len() <= 1)
            .ok_or(LiveCodexError::Incompatible)?;
        let running = data.first().is_some_and(|item| {
            item["id"] == turn
                && (item["status"] == "inProgress"
                    || (item["status"] == "interrupted"
                        && item.get("completedAt").is_some_and(Value::is_null)))
        });
        if !running {
            return Err(LiveCodexError::StaleRequest);
        }
        Ok(())
    }

    pub(super) async fn require_loaded_thread(&self, thread: Uuid) -> Result<(), LiveCodexError> {
        if self.is_thread_loaded(thread).await? {
            Ok(())
        } else {
            Err(LiveCodexError::StaleRequest)
        }
    }

    pub(super) async fn is_thread_loaded(&self, thread: Uuid) -> Result<bool, LiveCodexError> {
        let mut cursor = Value::Null;
        for _ in 0..4 {
            let page = self
                .call("thread/loaded/list", json!({"limit":64,"cursor":cursor}))
                .await?;
            let ids = page["data"]
                .as_array()
                .filter(|ids| ids.len() <= 64)
                .ok_or(LiveCodexError::Incompatible)?;
            if ids
                .iter()
                .any(|id| id.as_str().is_none_or(|id| Uuid::parse_str(id).is_err()))
            {
                return Err(LiveCodexError::Incompatible);
            }
            if ids
                .iter()
                .any(|id| id.as_str() == Some(thread.to_string().as_str()))
            {
                return Ok(true);
            }
            if page["nextCursor"].is_null() {
                return Ok(false);
            }
            if !page["nextCursor"].is_string() || page["nextCursor"] == cursor {
                return Err(LiveCodexError::Incompatible);
            }
            cursor = page["nextCursor"].clone();
        }
        Err(LiveCodexError::Incompatible)
    }

    /// Interrupts only the supplied turn, once. Persist intent and validate the target first.
    /// # Errors
    /// A lost connection or malformed ACK after submission is an unknown outcome.
    pub async fn interrupt(&self, thread: Uuid, turn: &str) -> Result<(), LiveCodexError> {
        if turn.trim().is_empty() || turn.len() > 128 || turn.chars().any(char::is_control) {
            return Err(LiveCodexError::StaleRequest);
        }
        let result = self
            .call("turn/interrupt", json!({"threadId":thread,"turnId":turn}))
            .await
            .map_err(|error| match error {
                LiveCodexError::Incompatible | LiveCodexError::Disconnected => {
                    LiveCodexError::OutcomeUnknown
                }
                error => error,
            })?;
        result
            .is_object()
            .then_some(())
            .ok_or(LiveCodexError::OutcomeUnknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_live::tests::{pair, read, send};

    #[tokio::test]
    async fn exact_running_turn_is_attached_before_interrupt_and_native_ack_is_required() {
        for status in [
            json!({"id":"turn-a","status":"inProgress"}),
            json!({"id":"turn-a","status":"interrupted","completedAt":null}),
        ] {
            let thread = Uuid::new_v4();
            let (client, mut server) = pair().await;
            let peer = tokio::spawn(async move {
                for (method, result) in [
                    ("thread/loaded/list", json!({"data":[],"nextCursor":"next"})),
                    (
                        "thread/loaded/list",
                        json!({"data":[thread],"nextCursor":null}),
                    ),
                    ("thread/resume", json!({"thread":{"id":thread}})),
                    ("thread/turns/list", json!({"data":[status]})),
                    ("turn/interrupt", json!({})),
                ] {
                    let request = read(&mut server).await;
                    assert_eq!(request["method"], method);
                    if method == "thread/resume"
                        || method == "thread/turns/list"
                        || method == "turn/interrupt"
                    {
                        assert_eq!(request["params"]["threadId"], thread.to_string());
                    }
                    if method == "turn/interrupt" {
                        assert_eq!(request["params"]["turnId"], "turn-a");
                    }
                    send(&mut server, json!({"id":request["id"],"result":result})).await;
                }
            });
            client.prepare_interrupt(thread, "turn-a").await.unwrap();
            client.interrupt(thread, "turn-a").await.unwrap();
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn stale_missing_and_incompatible_targets_never_interrupt() {
        for (stage, result, expected) in [
            (
                0,
                json!({"data":[],"nextCursor":null}),
                LiveCodexError::StaleRequest,
            ),
            (0, json!({"data":[7]}), LiveCodexError::Incompatible),
            (
                1,
                json!({"thread":{"id":Uuid::new_v4()}}),
                LiveCodexError::Incompatible,
            ),
            (
                2,
                json!({"data":[{"id":"new-turn","status":"inProgress"}]}),
                LiveCodexError::StaleRequest,
            ),
            (
                2,
                json!({"data":[{"id":"turn-a","status":"completed"}]}),
                LiveCodexError::StaleRequest,
            ),
            (
                2,
                json!({"data":[{"id":"turn-a","status":"interrupted","completedAt":"done"}]}),
                LiveCodexError::StaleRequest,
            ),
        ] {
            let thread = Uuid::new_v4();
            let (client, mut server) = pair().await;
            let peer = tokio::spawn(async move {
                for index in 0..=stage {
                    let request = read(&mut server).await;
                    assert_ne!(request["method"], "turn/interrupt");
                    let reply = if index == stage {
                        result.clone()
                    } else if index == 0 {
                        json!({"data":[thread]})
                    } else {
                        json!({"thread":{"id":thread}})
                    };
                    send(&mut server, json!({"id":request["id"],"result":reply})).await;
                }
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(50), read(&mut server))
                        .await
                        .is_err()
                );
            });
            assert_eq!(
                client.prepare_interrupt(thread, "turn-a").await,
                Err(expected)
            );
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn loaded_pagination_and_invalid_turns_are_bounded_without_resume() {
        let (client, mut server) = pair().await;
        for turn in ["", " ", "line\nbreak", &"a".repeat(129)] {
            assert_eq!(
                client.prepare_interrupt(Uuid::new_v4(), turn).await,
                Err(LiveCodexError::StaleRequest)
            );
        }
        let peer = tokio::spawn(async move {
            for index in 0..4 {
                let request = read(&mut server).await;
                assert_eq!(request["method"], "thread/loaded/list");
                assert_eq!(request["params"]["limit"], 64);
                send(
                    &mut server,
                    json!({"id":request["id"],"result":{"data":[],"nextCursor":index.to_string()}}),
                )
                .await;
            }
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), read(&mut server))
                    .await
                    .is_err()
            );
        });
        assert_eq!(
            client.prepare_interrupt(Uuid::new_v4(), "turn-a").await,
            Err(LiveCodexError::Incompatible)
        );
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn interrupt_distinguishes_rejection_from_unknown_without_replay() {
        for outcome in ["reject", "malformed", "disconnect"] {
            let (client, mut server) = pair().await;
            let peer = tokio::spawn(async move {
                let request = read(&mut server).await;
                assert_eq!(request["method"], "turn/interrupt");
                if outcome == "disconnect" {
                    return;
                }
                let reply = if outcome == "reject" {
                    json!({"id":request["id"],"error":{"code":-32600}})
                } else {
                    json!({"id":request["id"],"result":null})
                };
                send(&mut server, reply).await;
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(50), read(&mut server))
                        .await
                        .is_err()
                );
            });
            assert_eq!(
                client.interrupt(Uuid::new_v4(), "turn-a").await,
                Err(if outcome == "reject" {
                    LiveCodexError::Rejected
                } else {
                    LiveCodexError::OutcomeUnknown
                })
            );
            peer.await.unwrap();
        }
    }
}
