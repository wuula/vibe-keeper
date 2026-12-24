//! Explicitly close a recorded thread on its existing daemon, without killing its writer.
use crate::{CodexAdapter, LiveCodex, LiveCodexError};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

impl LiveCodex {
    /// Validates the loaded main thread and reads its current execution without resuming it.
    /// # Errors
    /// Missing, internal, changed or incompatible native targets are refused before mutations.
    pub async fn prepare_close(&self, thread: Uuid) -> Result<Option<String>, LiveCodexError> {
        self.require_loaded_thread(thread).await?;
        self.close_running_turn(thread).await
    }

    async fn close_running_turn(&self, thread: Uuid) -> Result<Option<String>, LiveCodexError> {
        let value = self
            .call(
                "thread/read",
                json!({"threadId":thread,"includeTurns":false}),
            )
            .await?;
        let metadata = &value["thread"];
        if metadata["id"].as_str() != Some(thread.to_string().as_str())
            || !matches!(
                metadata["source"].as_str(),
                Some("cli" | "vscode" | "appServer")
            )
        {
            return Err(LiveCodexError::Incompatible);
        }
        let active = match metadata["status"]["type"].as_str() {
            Some("active") => true,
            Some("idle" | "systemError") => false,
            Some("notLoaded") => return Err(LiveCodexError::StaleRequest),
            _ => return Err(LiveCodexError::Incompatible),
        };
        let value = self
            .call(
                "thread/turns/list",
                json!({"threadId":thread,
            "limit":1,"sortDirection":"desc","itemsView":"notLoaded"}),
            )
            .await?;
        let turns = value["data"]
            .as_array()
            .filter(|turns| turns.len() <= 1)
            .ok_or(LiveCodexError::Incompatible)?;
        let Some(turn) = turns.first() else {
            return if active {
                Err(LiveCodexError::Incompatible)
            } else {
                Ok(None)
            };
        };
        let id = turn["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
            .ok_or(LiveCodexError::Incompatible)?;
        let running = match turn["status"].as_str() {
            Some("inProgress") => true,
            Some("completed" | "failed") => false,
            Some("interrupted") => match turn.get("completedAt") {
                Some(Value::Null) => true,
                Some(Value::Number(_) | Value::String(_)) => false,
                _ => return Err(LiveCodexError::Incompatible),
            },
            _ => return Err(LiveCodexError::Incompatible),
        };
        if running != active {
            return Err(LiveCodexError::StaleRequest);
        }
        Ok(running.then(|| id.to_owned()))
    }

    /// Stops the exact execution first, then archives once and confirms unloading.
    /// The caller must persist intent and stop local automations before invoking this method.
    /// # Errors
    /// An unconfirmed interruption/archive is unknown and must never be replayed automatically.
    pub async fn close_prepared(
        &self,
        thread: Uuid,
        running: Option<&str>,
    ) -> Result<(), LiveCodexError> {
        if let Some(turn) = running {
            if self.prepare_close(thread).await?.as_deref() != Some(turn) {
                return Err(LiveCodexError::StaleRequest);
            }
            self.interrupt(thread, turn).await?;
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match self.close_running_turn(thread).await? {
                        None => return Ok(()),
                        Some(current) if current == turn => {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        Some(_) => return Err(LiveCodexError::StaleRequest),
                    }
                }
            })
            .await
            .map_err(|_| LiveCodexError::OutcomeUnknown)?
            .map_err(|_| LiveCodexError::OutcomeUnknown)?;
        } else if self.close_running_turn(thread).await?.is_some() {
            // A newly started turn was not the execution the user confirmed.
            return Err(LiveCodexError::StaleRequest);
        }
        self.archive_and_confirm(thread).await
    }

    /// Closes a freshly verified empty thread without turns/history or a synthetic first input.
    /// Call from a blocking worker. A racing first prompt prevents the empty-thread mutation.
    /// # Errors
    /// Refuses stale identities; an unconfirmed archive remains unknown and is never replayed.
    pub async fn close_empty_thread(
        &self,
        adapter: &CodexAdapter,
        thread: Uuid,
    ) -> Result<(), LiveCodexError> {
        self.verify_empty_thread(adapter, thread).await?;
        self.archive_and_confirm(thread).await
    }

    async fn archive_and_confirm(&self, thread: Uuid) -> Result<(), LiveCodexError> {
        let result = self
            .call("thread/archive", json!({"threadId":thread}))
            .await
            .map_err(|error| match error {
                LiveCodexError::Rejected => error,
                _ => LiveCodexError::OutcomeUnknown,
            })?;
        if !result.is_object() {
            return Err(LiveCodexError::OutcomeUnknown);
        }
        match self.is_thread_loaded(thread).await {
            Ok(false) => Ok(()),
            _ => Err(LiveCodexError::OutcomeUnknown),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_live::tests::{pair, read, send};

    fn metadata(thread: Uuid, active: bool) -> Value {
        json!({"thread":{"id":thread,"source":"cli","status":{"type":if active {"active"} else {"idle"}}}})
    }

    #[tokio::test]
    async fn close_idle_archives_only_the_selected_thread_and_confirms_unloading() {
        let thread = Uuid::new_v4();
        let other = Uuid::new_v4();
        let (client, mut server) = pair().await;
        let peer = tokio::spawn(async move {
            for (method, result) in [
                ("thread/loaded/list", json!({"data":[thread,other]})),
                ("thread/read", metadata(thread, false)),
                ("thread/turns/list", json!({"data":[]})),
                ("thread/read", metadata(thread, false)),
                ("thread/turns/list", json!({"data":[]})),
                ("thread/archive", json!({})),
                ("thread/loaded/list", json!({"data":[other]})),
            ] {
                let request = read(&mut server).await;
                assert_eq!(request["method"], method);
                if method != "thread/loaded/list" {
                    assert_eq!(request["params"]["threadId"], thread.to_string());
                }
                send(&mut server, json!({"id":request["id"],"result":result})).await;
            }
        });
        assert_eq!(client.prepare_close(thread).await.unwrap(), None);
        client.close_prepared(thread, None).await.unwrap();
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn close_busy_confirms_exact_turn_interruption_before_archiving() {
        let thread = Uuid::new_v4();
        let (client, mut server) = pair().await;
        let peer = tokio::spawn(async move {
            for (method, result) in [
                ("thread/loaded/list", json!({"data":[thread]})),
                ("thread/read", metadata(thread, true)),
                (
                    "thread/turns/list",
                    json!({"data":[{"id":"busy","status":"inProgress"}]}),
                ),
                ("thread/loaded/list", json!({"data":[thread]})),
                ("thread/read", metadata(thread, true)),
                (
                    "thread/turns/list",
                    json!({"data":[{"id":"busy","status":"inProgress"}]}),
                ),
                ("turn/interrupt", json!({})),
                ("thread/read", metadata(thread, false)),
                (
                    "thread/turns/list",
                    json!({"data":[{"id":"busy","status":"interrupted","completedAt":123}]}),
                ),
                ("thread/archive", json!({})),
                ("thread/loaded/list", json!({"data":[]})),
            ] {
                let request = read(&mut server).await;
                assert_eq!(request["method"], method);
                if method == "turn/interrupt" {
                    assert_eq!(request["params"]["turnId"], "busy");
                }
                if method != "thread/loaded/list" {
                    assert_eq!(request["params"]["threadId"], thread.to_string());
                }
                send(&mut server, json!({"id":request["id"],"result":result})).await;
            }
        });
        let running = client.prepare_close(thread).await.unwrap();
        assert_eq!(running.as_deref(), Some("busy"));
        client
            .close_prepared(thread, running.as_deref())
            .await
            .unwrap();
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn close_rejects_missing_internal_malformed_and_new_execution_before_archive() {
        for mode in [
            "missing",
            "internal",
            "wrong_id",
            "unknown_state",
            "new_turn",
        ] {
            let thread = Uuid::new_v4();
            let (client, mut server) = pair().await;
            let peer = tokio::spawn(async move {
                let request = read(&mut server).await;
                send(&mut server, json!({"id":request["id"],"result":{"data":if mode=="missing" {vec![]} else {vec![thread]}}})).await;
                if mode != "missing" {
                    let request = read(&mut server).await;
                    let mut value = metadata(thread, mode == "new_turn");
                    match mode {
                        "internal" => value["thread"]["source"] = json!({"subagent":{}}),
                        "wrong_id" => value["thread"]["id"] = json!(Uuid::new_v4()),
                        "unknown_state" => value["thread"]["status"] = json!({"type":"future"}),
                        _ => (),
                    }
                    send(&mut server, json!({"id":request["id"],"result":value})).await;
                    if mode == "new_turn" {
                        let request = read(&mut server).await;
                        send(&mut server,json!({"id":request["id"],"result":{"data":[{"id":"new","status":"inProgress"}]}})).await;
                        let request = read(&mut server).await;
                        send(
                            &mut server,
                            json!({"id":request["id"],"result":metadata(thread,true)}),
                        )
                        .await;
                        let request = read(&mut server).await;
                        send(&mut server,json!({"id":request["id"],"result":{"data":[{"id":"new","status":"inProgress"}]}})).await;
                    }
                }
                assert!(
                    tokio::time::timeout(Duration::from_millis(50), read(&mut server))
                        .await
                        .is_err()
                );
            });
            let prepared = client.prepare_close(thread).await;
            if mode == "new_turn" {
                assert_eq!(
                    client.close_prepared(thread, None).await,
                    Err(LiveCodexError::StaleRequest)
                );
            } else {
                assert!(prepared.is_err());
            }
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn close_archive_rejection_is_distinct_from_unknown_and_never_retried() {
        for mode in ["rejected", "disconnect", "malformed", "still_loaded"] {
            let thread = Uuid::new_v4();
            let (client, mut server) = pair().await;
            let peer = tokio::spawn(async move {
                let request = read(&mut server).await;
                send(
                    &mut server,
                    json!({"id":request["id"],"result":metadata(thread,false)}),
                )
                .await;
                let request = read(&mut server).await;
                send(
                    &mut server,
                    json!({"id":request["id"],"result":{"data":[]}}),
                )
                .await;
                let request = read(&mut server).await;
                assert_eq!(request["method"], "thread/archive");
                if mode == "disconnect" {
                    return;
                }
                let response = match mode {
                    "rejected" => json!({"id":request["id"],"error":{"code":-32600}}),
                    "malformed" => json!({"id":request["id"],"result":null}),
                    _ => json!({"id":request["id"],"result":{}}),
                };
                send(&mut server, response).await;
                if mode == "still_loaded" {
                    let request = read(&mut server).await;
                    assert_eq!(request["method"], "thread/loaded/list");
                    send(
                        &mut server,
                        json!({"id":request["id"],"result":{"data":[thread]}}),
                    )
                    .await;
                }
                assert!(
                    tokio::time::timeout(Duration::from_millis(50), read(&mut server))
                        .await
                        .is_err()
                );
            });
            assert_eq!(
                client.close_prepared(thread, None).await,
                Err(if mode == "rejected" {
                    LiveCodexError::Rejected
                } else {
                    LiveCodexError::OutcomeUnknown
                })
            );
            peer.await.unwrap();
        }
    }
}
