//! ADR0457 §1 / M11-T23: fetch, pull and push. An operation runs in the background under the
//! Service, so it survives the request that started it; the main window polls its progress,
//! answers Git's questions (askpass) and may cancel it, which ends the whole process group and
//! leaves the outcome unknown. One network operation per repository at a time.
use super::{Location, git_error, runtime};
use crate::{ApiError, ServiceState, internal_error, invalid_request};
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
};
use tokio::sync::{mpsc, oneshot};
use vibe_platform::{GitAccess, GitBudget, GitCommand, GitExecError, run_git};
use vibe_protocol::{
    ErrorCode, GitPullMode, GitRemoteAction, GitRemoteFinished, GitRemoteRequest, GitRemoteRunning,
    GitRemoteStarted, GitRemoteStatus, GitRemotes, GitRepoTarget,
};

const PROGRESS_LINES: usize = 50;

struct Running {
    op_id: String,
    command: String,
    progress: VecDeque<String>,
    cancel: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct Slot {
    running: Option<Running>,
    finished: Option<GitRemoteFinished>,
}

#[derive(Default)]
pub(crate) struct RemoteOps {
    slots: Mutex<HashMap<String, Slot>>,
}

impl RemoteOps {
    fn with<T>(&self, work: impl FnOnce(&mut HashMap<String, Slot>) -> T) -> T {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        work(&mut slots)
    }

    fn progress(&self, key: &str, op_id: &str, line: String) {
        self.with(|slots| {
            if let Some(running) = slots.get_mut(key).and_then(|slot| slot.running.as_mut())
                && running.op_id == op_id
            {
                // `\r` progress rewrites the same phase; keep only its latest value.
                let phase = |text: &str| text.split(':').next().map(str::to_owned);
                if running
                    .progress
                    .back()
                    .is_some_and(|last| phase(last) == phase(&line) && line.contains('%'))
                {
                    running.progress.pop_back();
                }
                running.progress.push_back(line);
                while running.progress.len() > PROGRESS_LINES {
                    running.progress.pop_front();
                }
            }
        });
    }
}

/// Hides user information in URLs (`https://user:token@host` → `https://***@host`).
pub(super) fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("://") {
        let (head, tail) = rest.split_at(index + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                out.push_str("***");
                out.push_str(&tail[at..end]);
            }
            None => out.push_str(&tail[..end]),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn valid_remote(name: &str, remotes: &[String]) -> bool {
    !name.starts_with('-') && remotes.iter().any(|remote| remote == name)
}

impl ServiceState {
    pub(super) async fn git_remotes(&self, target: &GitRepoTarget) -> Result<GitRemotes, ApiError> {
        let location = self.git_locate(target).await?;
        Ok(GitRemotes {
            names: remote_names(&location).await?,
        })
    }

    pub(super) fn git_remote_status(&self, location: &Location) -> GitRemoteStatus {
        let key = runtime::repo_key(location);
        self.git.remote.with(|slots| {
            let slot = slots.get(&key);
            GitRemoteStatus {
                running: slot.and_then(|slot| slot.running.as_ref()).map(|running| {
                    GitRemoteRunning {
                        op_id: running.op_id.clone(),
                        command: running.command.clone(),
                        progress: running.progress.iter().cloned().collect(),
                    }
                }),
                finished: slot.and_then(|slot| slot.finished.clone()),
            }
        })
    }

    /// Asks the running operation `op_id` to stop; false when it is no longer running.
    pub(super) fn git_remote_cancel(&self, location: &Location, op_id: &str) -> bool {
        let key = runtime::repo_key(location);
        self.git.remote.with(|slots| {
            slots
                .get_mut(&key)
                .and_then(|slot| slot.running.as_mut())
                .filter(|running| running.op_id == op_id)
                .and_then(|running| running.cancel.take())
                .is_some_and(|cancel| cancel.send(()).is_ok())
        })
    }

    pub(super) async fn git_remote_start(
        &self,
        request: GitRemoteRequest,
    ) -> Result<GitRemoteStarted, ApiError> {
        let location = self.git_write_location(&request.target).await?;
        let (kind, args) = self
            .git_remote_arguments(&location, &request.action)
            .await?;
        let command = format!("git {}", args.join(" "));
        let key = runtime::repo_key(&location);
        let op_id = uuid::Uuid::new_v4().simple().to_string();
        let (cancel, cancelled) = oneshot::channel();
        let state = self.self_weak.upgrade().ok_or_else(internal_error)?;
        self.git.remote.with(|slots| {
            let slot = slots.entry(key.clone()).or_default();
            if slot.running.is_some() {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "another network operation is running",
                    true,
                ));
            }
            slot.running = Some(Running {
                op_id: op_id.clone(),
                command: command.clone(),
                progress: VecDeque::new(),
                cancel: Some(cancel),
            });
            Ok(())
        })?;
        let started = GitRemoteStarted {
            op_id: op_id.clone(),
        };
        tokio::spawn(async move {
            let outcome = state
                .git_remote_run(&location, &key, &op_id, kind, args, cancelled)
                .await;
            let (result, error, cancelled) = match outcome {
                Ok((result, cancelled)) => (Some(result), None, cancelled),
                Err(error) => (None, Some(error.message), false),
            };
            state.git.remote.with(|slots| {
                let slot = slots.entry(key).or_default();
                slot.running = None;
                slot.finished = Some(GitRemoteFinished {
                    op_id,
                    command,
                    result,
                    error,
                    cancelled,
                });
            });
        });
        Ok(started)
    }

    async fn git_remote_arguments(
        &self,
        location: &Location,
        action: &GitRemoteAction,
    ) -> Result<(&'static str, Vec<String>), ApiError> {
        let remotes = remote_names(location).await?;
        let invalid_remote = || invalid_request("unknown remote");
        Ok(match action {
            GitRemoteAction::Fetch { remote, prune, .. } => {
                let mut args = vec!["fetch".to_owned(), "--progress".to_owned()];
                if *prune {
                    args.push("--prune".into());
                }
                match remote {
                    None => args.push("--all".into()),
                    Some(remote) if valid_remote(remote, &remotes) => args.push(remote.clone()),
                    Some(_) => return Err(invalid_remote()),
                }
                ("fetch", args)
            }
            GitRemoteAction::Pull { mode, autostash } => {
                let mut args = vec!["pull".to_owned(), "--progress".to_owned()];
                match mode {
                    GitPullMode::Config => {}
                    GitPullMode::Rebase => args.push("--rebase".into()),
                    GitPullMode::Merge => args.push("--no-rebase".into()),
                }
                if *autostash {
                    args.push("--autostash".into());
                }
                ("pull", args)
            }
            GitRemoteAction::Push {
                remote,
                branch,
                remote_branch,
                set_upstream,
                force_with_lease,
            } => {
                if !valid_remote(remote, &remotes) {
                    return Err(invalid_remote());
                }
                self.git_check_name(location, branch, true).await?;
                self.git_check_name(location, remote_branch, true).await?;
                let mut args = vec!["push".to_owned(), "--progress".to_owned()];
                if *set_upstream {
                    args.push("--set-upstream".into());
                }
                if *force_with_lease {
                    args.extend([
                        "--force-with-lease".to_owned(),
                        "--force-if-includes".to_owned(),
                    ]);
                }
                args.push(remote.clone());
                args.push(format!("refs/heads/{branch}:refs/heads/{remote_branch}"));
                (
                    if *force_with_lease {
                        "push_force"
                    } else {
                        "push"
                    },
                    args,
                )
            }
        })
    }

    /// Runs one operation; `Ok((result, true))` when the user cancelled it.
    #[allow(clippy::too_many_arguments)]
    async fn git_remote_run(
        &self,
        location: &Location,
        key: &str,
        op_id: &str,
        kind: &'static str,
        args: Vec<String>,
        mut cancelled: oneshot::Receiver<()>,
    ) -> Result<(vibe_protocol::GitWriteResult, bool), ApiError> {
        // Pull changes the branch and working tree: it waits for other writes. Fetch and push
        // only touch remote-tracking refs and the remote.
        let lock = (kind == "pull").then(|| self.git.write_lock(&location.toplevel));
        let _guard = match &lock {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        let (scope, environment) = self.git_network_environment(location).await;
        let (sender, mut lines) = mpsc::unbounded_channel();
        let mut run = Box::pin(run_git(
            GitCommand::new(GitAccess::Network, &location.toplevel)
                .map_err(git_error)?
                .environment(environment)
                .budget(GitBudget::NETWORK)
                .progress(sender)
                .args(args),
        ));
        let result = loop {
            tokio::select! {
                result = &mut run => break Some(result),
                Some(line) = lines.recv() => self.git.remote.progress(key, op_id, redact(&line)),
                Ok(()) = &mut cancelled => break None,
            }
        };
        // Dropping the run ends Git with its ssh and credential helpers.
        drop(run);
        drop(scope);
        let stopped = result.is_none();
        let result = result.unwrap_or(Err(GitExecError::TimedOut));
        let mut written = super::write::write_result(result, "")?;
        written.output = redact(&written.output);
        Ok((written, stopped))
    }
}

async fn remote_names(location: &Location) -> Result<Vec<String>, ApiError> {
    let output = run_git(
        GitCommand::new(GitAccess::Read, &location.toplevel)
            .map_err(git_error)?
            .arg("remote"),
    )
    .await
    .map_err(git_error)?;
    if !output.success() {
        return Err(git_error(GitExecError::Unavailable));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn credentials_in_urls_are_redacted() {
        assert_eq!(
            redact("To https://user:ghp_secret@github.com/o/r.git\nfrom ssh://git@host:22/x"),
            "To https://***@github.com/o/r.git\nfrom ssh://***@host:22/x"
        );
        assert_eq!(redact("no urls here"), "no urls here");
        assert_eq!(redact("file:///tmp/a@b"), "file:///tmp/a@b");
    }
}
