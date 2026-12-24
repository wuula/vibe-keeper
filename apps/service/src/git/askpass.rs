//! ADR0457 §1: questions from Git and ssh during user-triggered network operations. The
//! `vibe-keeper` CLI runs as `GIT_ASKPASS`/`SSH_ASKPASS` with a one-time token for that single
//! operation; the main window polls the pending question and answers it. Answers pass through
//! memory only — never stored or logged.
use crate::ApiError;
use std::{collections::HashMap, sync::Mutex, time::Duration};
use tokio::sync::oneshot;
use vibe_protocol::{ErrorCode, GitPrompt};

const QUESTIONS_MAX: u32 = 5;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);

struct Pending {
    prompt: GitPrompt,
    reply: oneshot::Sender<Option<String>>,
}

struct Operation {
    repo_key: String,
    asked: u32,
    pending: Option<Pending>,
}

#[derive(Default)]
pub(crate) struct Prompts {
    operations: Mutex<HashMap<String, Operation>>,
}

fn locked<T>(prompts: &Prompts, work: impl FnOnce(&mut HashMap<String, Operation>) -> T) -> T {
    let mut guard = prompts
        .operations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    work(&mut guard)
}

/// Whether the prompt asks for something that must not be echoed.
pub(super) fn is_secret(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["password", "passphrase", "token", "pin", "密码"]
        .iter()
        .any(|word| lower.contains(word))
}

impl Prompts {
    /// Starts accepting questions for one operation; the token goes only to that Git process.
    pub(super) fn open(&self, repo_key: String) -> String {
        let token = uuid::Uuid::new_v4().simple().to_string();
        locked(self, |operations| {
            operations.insert(
                token.clone(),
                Operation {
                    repo_key,
                    asked: 0,
                    pending: None,
                },
            );
        });
        token
    }

    /// Ends the operation: the token stops working and an unanswered question is cancelled.
    pub(super) fn close(&self, token: &str) {
        locked(self, |operations| operations.remove(token));
    }

    /// Called for the helper: waits for the user's answer (`None` when cancelled or timed out).
    pub(super) async fn ask(&self, token: &str, text: &str) -> Result<Option<String>, ApiError> {
        self.ask_within(token, text, ANSWER_TIMEOUT).await
    }

    async fn ask_within(
        &self,
        token: &str,
        text: &str,
        wait: Duration,
    ) -> Result<Option<String>, ApiError> {
        let forbidden = || {
            ApiError::new(
                ErrorCode::Forbidden,
                "unknown or expired helper token",
                false,
            )
        };
        if text.len() > 2048 || text.contains('\0') {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "invalid prompt",
                false,
            ));
        }
        let receiver = locked(self, |operations| {
            let operation = operations.get_mut(token)?;
            if operation.pending.is_some() || operation.asked >= QUESTIONS_MAX {
                return None;
            }
            operation.asked += 1;
            let (reply, receiver) = oneshot::channel();
            let prompt = GitPrompt {
                id: uuid::Uuid::new_v4().simple().to_string(),
                text: text.trim().to_owned(),
                secret: is_secret(text),
            };
            operation.pending = Some(Pending { prompt, reply });
            Some(receiver)
        })
        .ok_or_else(forbidden)?;
        let answer = tokio::time::timeout(wait, receiver)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        locked(self, |operations| {
            if let Some(operation) = operations.get_mut(token) {
                operation.pending = None;
            }
        });
        Ok(answer)
    }

    /// The question waiting for this repository, if any.
    pub(super) fn pending(&self, repo_key: &str) -> Option<GitPrompt> {
        locked(self, |operations| {
            // Several operations of one repository may hold tokens; show whichever is asking.
            operations
                .values()
                .filter(|operation| operation.repo_key == repo_key)
                .find_map(|operation| {
                    operation
                        .pending
                        .as_ref()
                        .map(|pending| pending.prompt.clone())
                })
        })
    }

    /// Answers the question `id` of this repository; false when it is no longer waiting.
    pub(super) fn answer(&self, repo_key: &str, id: &str, answer: Option<String>) -> bool {
        locked(self, |operations| {
            let Some(operation) = operations.values_mut().find(|operation| {
                operation.repo_key == repo_key
                    && operation
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.prompt.id == id)
            }) else {
                return false;
            };
            let pending = operation.pending.take().expect("checked above");
            pending.reply.send(answer).is_ok()
        })
    }
}

/// The token of one running network operation; dropping it ends the operation's questions.
pub(super) struct PromptScope<'a> {
    prompts: &'a Prompts,
    pub(super) token: String,
}

impl Drop for PromptScope<'_> {
    fn drop(&mut self) {
        self.prompts.close(&self.token);
    }
}

impl crate::ServiceState {
    /// Login environment plus the askpass helper for one user-triggered network operation
    /// (T23). Without a staged helper Git simply cannot ask and fails with its own message.
    pub(super) async fn git_network_environment(
        &self,
        location: &super::Location,
    ) -> (PromptScope<'_>, Vec<(String, String)>) {
        let mut environment = self.git_hook_environment_now().await;
        let token = self.git.prompts.open(super::runtime::repo_key(location));
        if let Ok(helper) = self.staged_hook_helper().await {
            environment.extend(helper_environment(
                &helper,
                &token,
                &self.claude_hook_endpoint,
            ));
        }
        (
            PromptScope {
                prompts: &self.git.prompts,
                token,
            },
            environment,
        )
    }
}

/// Environment for one network operation: Git and ssh ask through the CLI helper.
pub(super) fn helper_environment(
    helper: &std::path::Path,
    token: &str,
    endpoint: &str,
) -> Vec<(String, String)> {
    let helper = helper.to_string_lossy().into_owned();
    let hex = vibe_integrations::agy_endpoint_hex(endpoint);
    vec![
        ("GIT_ASKPASS".into(), helper.clone()),
        ("SSH_ASKPASS".into(), helper),
        ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
        ("VIBE_GIT_ASKPASS".into(), "1".into()),
        ("VIBE_GIT_HELPER_TOKEN".into(), token.into()),
        ("VIBE_GIT_HELPER_ENDPOINT_HEX".into(), hex),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    async fn until_pending(prompts: &Prompts, repo: &str) -> GitPrompt {
        for _ in 0..200 {
            if let Some(prompt) = prompts.pending(repo) {
                return prompt;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no pending prompt");
    }

    #[tokio::test]
    async fn questions_reach_only_their_repository_and_answers_return_to_the_helper() {
        let prompts = Arc::new(Prompts::default());
        let token = prompts.open("repo-a".into());
        let asking = {
            let prompts = prompts.clone();
            let token = token.clone();
            tokio::spawn(async move {
                prompts
                    .ask(&token, "Password for 'https://u@example.com': ")
                    .await
            })
        };
        let prompt = until_pending(&prompts, "repo-a").await;
        assert!(prompt.secret);
        assert_eq!(prompt.text, "Password for 'https://u@example.com':");
        assert!(prompts.pending("repo-b").is_none());
        assert!(!prompts.answer("repo-b", &prompt.id, Some("x".into())));
        assert!(!prompts.answer("repo-a", "other", Some("x".into())));
        assert!(prompts.answer("repo-a", &prompt.id, Some("s3cret".into())));
        assert_eq!(asking.await.unwrap().unwrap().as_deref(), Some("s3cret"));
        assert!(prompts.pending("repo-a").is_none());
        // Host keys are confirmed, not secret; cancelling gives Git no answer.
        let asking = {
            let prompts = prompts.clone();
            let token = token.clone();
            tokio::spawn(async move {
                prompts
                    .ask(
                        &token,
                        "Are you sure you want to continue connecting (yes/no/[fingerprint])?",
                    )
                    .await
            })
        };
        let prompt = until_pending(&prompts, "repo-a").await;
        assert!(!prompt.secret);
        assert!(prompts.answer("repo-a", &prompt.id, None));
        assert_eq!(asking.await.unwrap().unwrap(), None);
        prompts.close(&token);
        assert_eq!(
            prompts.ask(&token, "Password:").await.unwrap_err().code,
            ErrorCode::Forbidden
        );
        assert_eq!(
            prompts.ask("forged", "Password:").await.unwrap_err().code,
            ErrorCode::Forbidden
        );
    }

    #[tokio::test]
    async fn questions_are_limited_bounded_and_cancelled_with_the_operation() {
        let prompts = Arc::new(Prompts::default());
        let token = prompts.open("repo".into());
        for _ in 0..QUESTIONS_MAX {
            assert_eq!(
                prompts
                    .ask_within(&token, "Username:", Duration::from_millis(10))
                    .await
                    .unwrap(),
                None
            );
        }
        assert_eq!(
            prompts.ask(&token, "Username:").await.unwrap_err().code,
            ErrorCode::Forbidden
        );
        assert_eq!(
            prompts
                .ask(&token, &"x".repeat(4096))
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );
        let token = prompts.open("repo".into());
        assert_eq!(
            prompts.ask(&token, "a\0b").await.unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        let asking = {
            let prompts = prompts.clone();
            let token = token.clone();
            tokio::spawn(async move { prompts.ask(&token, "Username:").await })
        };
        until_pending(&prompts, "repo").await;
        prompts.close(&token);
        assert_eq!(asking.await.unwrap().unwrap(), None);
        assert!(prompts.pending("repo").is_none());
    }

    #[test]
    fn helper_environment_points_git_and_ssh_at_the_cli() {
        let environment = helper_environment(
            std::path::Path::new("/opt/vk/vibe-keeper"),
            "tok",
            "/tmp/s.sock",
        );
        let get = |key: &str| {
            environment
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("GIT_ASKPASS"), Some("/opt/vk/vibe-keeper"));
        assert_eq!(get("SSH_ASKPASS"), Some("/opt/vk/vibe-keeper"));
        assert_eq!(get("SSH_ASKPASS_REQUIRE"), Some("force"));
        assert_eq!(get("VIBE_GIT_HELPER_TOKEN"), Some("tok"));
        assert_eq!(
            get("VIBE_GIT_HELPER_ENDPOINT_HEX"),
            Some("2f746d702f732e736f636b")
        );
    }
}
