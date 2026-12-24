//! Explicit input on the original loaded engine, using its current native turn state.
use crate::{LiveCodex, LiveCodexError};
use serde_json::{Value, json};
use uuid::Uuid;

impl LiveCodex {
    /// Attaches to an already loaded recorded thread and returns the current running turn, or idle.
    /// # Errors
    /// Refuses missing, changed or incompatible targets without submitting any input.
    pub async fn prepare_send(&self, thread: Uuid) -> Result<Option<String>, LiveCodexError> {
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
        let turns = latest["data"]
            .as_array()
            .filter(|items| items.len() == 1)
            .ok_or(LiveCodexError::Incompatible)?;
        let turn = &turns[0];
        if turn["id"]
            .as_str()
            .is_none_or(|id| id.is_empty() || id.len() > 128 || id.chars().any(char::is_control))
        {
            return Err(LiveCodexError::Incompatible);
        }
        match turn["status"].as_str() {
            Some("inProgress") => Ok(turn["id"].as_str().map(str::to_owned)),
            Some("completed" | "failed") => Ok(None),
            Some("interrupted") => match turn.get("completedAt") {
                Some(Value::Null) => Ok(turn["id"].as_str().map(str::to_owned)),
                Some(Value::Number(_) | Value::String(_)) => Ok(None),
                _ => Err(LiveCodexError::Incompatible),
            },
            _ => Err(LiveCodexError::Incompatible),
        }
    }

    /// Submits once after caller revalidates writer/device and persists intent.
    /// # Errors
    /// A lost or malformed confirmation is unknown and must never trigger a fallback or replay.
    pub async fn send_prepared(
        &self,
        thread: Uuid,
        operation: Uuid,
        text: &str,
        running_turn: Option<&str>,
    ) -> Result<String, LiveCodexError> {
        self.send_prepared_with_images(thread, operation, text, &[], running_turn)
            .await
    }

    /// Submits validated structured raster input on the same already attested native owner.
    /// # Errors
    /// A lost acknowledgement is unknown; this method never retries.
    pub async fn send_prepared_with_images(
        &self,
        thread: Uuid,
        operation: Uuid,
        text: &str,
        images: &[String],
        running_turn: Option<&str>,
    ) -> Result<String, LiveCodexError> {
        let input = if images.is_empty() {
            super::codex::validate_message(&operation.to_string(), text)
                .map_err(|_| LiveCodexError::Rejected)?;
            vec![json!({"type":"text","text":text,"text_elements":[]})]
        } else {
            crate::image_input(text, images)?
        };
        let Some(turn) = running_turn else {
            return self.start_verified_input(thread, operation, input).await;
        };
        if turn.is_empty() || turn.len() > 128 || turn.chars().any(char::is_control) {
            return Err(LiveCodexError::StaleRequest);
        }
        let result = self
            .call(
                "turn/steer",
                json!({"threadId":thread,"expectedTurnId":turn,"clientUserMessageId":operation,
            "input":input}),
            )
            .await
            .map_err(|error| match error {
                LiveCodexError::Incompatible | LiveCodexError::Disconnected => {
                    LiveCodexError::OutcomeUnknown
                }
                error => error,
            })?;
        if result["turnId"].as_str() != Some(turn) {
            return Err(LiveCodexError::OutcomeUnknown);
        }
        Ok(turn.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_live::tests::{pair, read, send};
    use std::time::Duration;

    #[tokio::test]
    async fn loaded_native_state_selects_start_or_steer_and_preserves_exact_input() {
        for (state, busy) in [
            (json!({"id":"old","status":"completed"}), false),
            (json!({"id":"old","status":"failed"}), false),
            (
                json!({"id":"old","status":"interrupted","completedAt":123}),
                false,
            ),
            (json!({"id":"old","status":"inProgress"}), true),
            (
                json!({"id":"old","status":"interrupted","completedAt":null}),
                true,
            ),
        ] {
            let (client, mut server) = pair().await;
            let thread = Uuid::new_v4();
            let operation = Uuid::new_v4();
            let action = Uuid::new_v4().to_string();
            let expected = if busy {
                "old".to_owned()
            } else {
                action.clone()
            };
            let peer = tokio::spawn(async move {
                for (method, result) in [
                    ("thread/loaded/list", json!({"data":[thread]})),
                    ("thread/resume", json!({"thread":{"id":thread}})),
                    ("thread/turns/list", json!({"data":[state]})),
                ] {
                    let request = read(&mut server).await;
                    assert_eq!(request["method"], method);
                    if method != "thread/loaded/list" {
                        assert_eq!(request["params"]["threadId"], thread.to_string());
                    }
                    send(&mut server, json!({"id":request["id"],"result":result})).await;
                }
                let request = read(&mut server).await;
                assert_eq!(
                    request["method"],
                    if busy { "turn/steer" } else { "turn/start" }
                );
                let mut params = json!({"threadId":thread,"clientUserMessageId":operation,
                    "input":[{"type":"text","text":"继续\nexact $() `text`","text_elements":[]}]});
                if busy {
                    params["expectedTurnId"] = json!("old");
                }
                assert_eq!(request["params"], params);
                let result = if busy {
                    json!({"turnId":"old"})
                } else {
                    json!({"turn":{"id":action}})
                };
                send(&mut server, json!({"id":request["id"],"result":result})).await;
                assert!(
                    tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                        .await
                        .is_err()
                );
            });
            assert_eq!(
                client.prepare_send(thread).await.unwrap().as_deref(),
                busy.then_some("old")
            );
            assert_eq!(
                client
                    .send_prepared(
                        thread,
                        operation,
                        "继续\nexact $() `text`",
                        busy.then_some("old")
                    )
                    .await
                    .unwrap(),
                expected
            );
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn incompatible_or_stale_native_state_never_submits_input() {
        for (stage, result, error) in [
            (0, json!({"data":[]}), LiveCodexError::StaleRequest),
            (
                1,
                json!({"thread":{"id":Uuid::new_v4()}}),
                LiveCodexError::Incompatible,
            ),
            (2, json!({"data":[]}), LiveCodexError::Incompatible),
            (
                2,
                json!({"data":[{"id":"old","status":"interrupted"}]}),
                LiveCodexError::Incompatible,
            ),
            (
                2,
                json!({"data":[{"id":"old","status":"future"}]}),
                LiveCodexError::Incompatible,
            ),
        ] {
            let (client, mut server) = pair().await;
            let thread = Uuid::new_v4();
            let peer = tokio::spawn(async move {
                for index in 0..=stage {
                    let request = read(&mut server).await;
                    assert!(!matches!(
                        request["method"].as_str(),
                        Some("turn/start" | "turn/steer")
                    ));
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
                    tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                        .await
                        .is_err()
                );
            });
            assert_eq!(client.prepare_send(thread).await, Err(error));
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn images_start_or_steer_on_exact_thread_and_unknown_ack_never_replays() {
        let image = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYGAAAAAEAAH2FzhVAAAAAElFTkSuQmCC";
        for busy in [false, true] {
            for acknowledged in [false, true] {
                let (client, mut server) = pair().await;
                let thread = Uuid::new_v4();
                let operation = Uuid::new_v4();
                let turn = Uuid::new_v4().to_string();
                let expected = turn.clone();
                let peer = tokio::spawn(async move {
                    let request = read(&mut server).await;
                    assert_eq!(
                        request["method"],
                        if busy { "turn/steer" } else { "turn/start" }
                    );
                    let mut params = json!({"threadId":thread,"clientUserMessageId":operation,"input":[{"type":"image","url":image}]});
                    if busy {
                        params["expectedTurnId"] = json!("busy");
                    }
                    assert_eq!(request["params"], params);
                    let result = if !acknowledged {
                        Value::Null
                    } else if busy {
                        json!({"turnId":"busy"})
                    } else {
                        json!({"turn":{"id":turn}})
                    };
                    send(&mut server, json!({"id":request["id"],"result":result})).await;
                    assert!(
                        tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                            .await
                            .is_err()
                    );
                });
                let result = client
                    .send_prepared_with_images(
                        thread,
                        operation,
                        "",
                        &[image.into()],
                        busy.then_some("busy"),
                    )
                    .await;
                assert_eq!(
                    result,
                    if acknowledged {
                        Ok(if busy { "busy".into() } else { expected })
                    } else {
                        Err(LiveCodexError::OutcomeUnknown)
                    }
                );
                peer.await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn invalid_turn_precondition_never_submits_input() {
        let (client, mut server) = pair().await;
        for turn in ["", "line\nbreak", &"x".repeat(129)] {
            assert_eq!(
                client
                    .send_prepared(Uuid::new_v4(), Uuid::new_v4(), "continue", Some(turn))
                    .await,
                Err(LiveCodexError::StaleRequest)
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn rejected_unknown_or_racing_submission_never_falls_back_or_replays() {
        for busy in [true, false] {
            for outcome in ["reject", "malformed", "wrong-turn", "disconnect"] {
                let (client, mut server) = pair().await;
                let peer = tokio::spawn(async move {
                    let request = read(&mut server).await;
                    assert_eq!(
                        request["method"],
                        if busy { "turn/steer" } else { "turn/start" }
                    );
                    if outcome == "disconnect" {
                        return;
                    }
                    let reply = if outcome == "reject" {
                        json!({"id":request["id"],"error":{"code":-32600}})
                    } else if outcome == "wrong-turn" {
                        json!({"id":request["id"],"result":{"turnId":"other-turn"}})
                    } else {
                        json!({"id":request["id"],"result":null})
                    };
                    send(&mut server, reply).await;
                    assert!(
                        tokio::time::timeout(Duration::from_millis(30), read(&mut server))
                            .await
                            .is_err()
                    );
                });
                assert_eq!(
                    client
                        .send_prepared(
                            Uuid::new_v4(),
                            Uuid::new_v4(),
                            "continue",
                            busy.then_some("old")
                        )
                        .await,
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
}
