//! ADR0453 §3: user-triggered Git writes (staging, rollback, commit). Each write takes the
//! repository lock and returns the bounded Git output for display only. ADR0467: writes are not
//! recorded and cannot be undone here.
use super::{Location, git_error, status, valid_repo_path};
use crate::{ApiError, ServiceState, invalid_request};
use vibe_platform::{
    GitAccess, GitBudget, GitCommand, GitExecError, GitOutput, literal_pathspec, run_git,
};
use vibe_protocol::{
    ErrorCode, GIT_PATHS_MAX, GitPathsRequest, GitRepoScope, GitRepoTarget, GitWriteOutcome,
    GitWriteResult,
};

const OUTPUT_MAX: usize = 64 * 1024;

fn shown_output(output: &GitOutput) -> String {
    let mut text = String::from_utf8_lossy(&output.stderr).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stdout));
    if text.len() > OUTPUT_MAX {
        let mut end = OUTPUT_MAX;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn state_of(result: &Result<GitOutput, GitExecError>) -> GitWriteOutcome {
    match result {
        Ok(output) if output.success() => GitWriteOutcome::Succeeded,
        Err(GitExecError::TimedOut) => GitWriteOutcome::Unknown,
        _ => GitWriteOutcome::Failed,
    }
}

fn validate_paths(paths: &[String]) -> Result<(), ApiError> {
    if paths.is_empty() || paths.len() > GIT_PATHS_MAX || !paths.iter().all(|p| valid_repo_path(p))
    {
        return Err(invalid_request("invalid repository paths"));
    }
    Ok(())
}

impl ServiceState {
    /// The user's login-shell environment so hooks and filters find their tools (ADR0453 §3).
    pub(crate) fn git_write_environment(&self) -> Vec<(String, String)> {
        let shell = self.terminal_executable.clone();
        if let Some(hit) = self.shell_login_env.lookup_if_valid(&shell) {
            if hit.needs_refresh {
                self.trigger_shell_login_environment_refresh(shell);
            }
            hit.environment.entries().to_vec()
        } else {
            self.trigger_shell_login_environment_refresh(shell);
            Vec::new()
        }
    }

    pub(super) async fn git_write_location(
        &self,
        target: &GitRepoTarget,
    ) -> Result<Location, ApiError> {
        let location = self.git_locate(target).await?;
        if location.scope != GitRepoScope::Inside {
            return Err(ApiError::new(
                ErrorCode::Forbidden,
                "the workspace root is only part of this repository",
                false,
            ));
        }
        Ok(location)
    }

    pub(super) fn git_write_command(&self, location: &Location) -> Result<GitCommand, ApiError> {
        Ok(GitCommand::new(GitAccess::Write, &location.toplevel)
            .map_err(git_error)?
            .environment(self.git_write_environment()))
    }

    /// Runs one write and maps it to its result. The caller holds the repository lock.
    pub(super) async fn git_run_write(&self, run: GitCommand) -> Result<GitWriteResult, ApiError> {
        write_result(run_git(run).await, "")
    }

    pub(super) async fn git_stage_paths(
        &self,
        request: GitPathsRequest,
    ) -> Result<GitWriteResult, ApiError> {
        validate_paths(&request.paths)?;
        let location = self.git_write_location(&request.target).await?;
        let lock = self.git.write_lock(&location.toplevel);
        let _guard = lock.lock().await;
        let run = self
            .git_write_command(&location)?
            .args(["add", "-A", "--"])
            .args(request.paths.iter().map(|path| literal_pathspec(path)));
        self.git_run_write(run).await
    }

    pub(super) async fn git_unstage_paths(
        &self,
        request: GitPathsRequest,
    ) -> Result<GitWriteResult, ApiError> {
        validate_paths(&request.paths)?;
        let location = self.git_write_location(&request.target).await?;
        let lock = self.git.write_lock(&location.toplevel);
        let _guard = lock.lock().await;
        let head = run_git(
            GitCommand::new(GitAccess::Read, &location.toplevel)
                .map_err(git_error)?
                .args(["rev-parse", "-q", "--verify", "HEAD^{commit}"]),
        )
        .await
        .map_err(git_error)?;
        let run = if head.success() {
            self.git_write_command(&location)?
                .args(["restore", "--staged", "--"])
        } else {
            // No commit yet: unstaging removes the paths from the index.
            self.git_write_command(&location)?.args([
                "rm",
                "--cached",
                "-r",
                "-q",
                "--ignore-unmatch",
                "--",
            ])
        };
        let run = run.args(request.paths.iter().map(|path| literal_pathspec(path)));
        self.git_run_write(run).await
    }

    /// Rolls files back to HEAD (index and working tree) after the user confirmed it. Files that
    /// are new to the index or untracked go to the system Trash; nothing else keeps a copy.
    pub(super) async fn git_discard(
        &self,
        request: GitPathsRequest,
    ) -> Result<GitWriteResult, ApiError> {
        validate_paths(&request.paths)?;
        let location = self.git_write_location(&request.target).await?;
        let lock = self.git.write_lock(&location.toplevel);
        let _guard = lock.lock().await;
        let listing = run_git(
            GitCommand::new(GitAccess::Read, &location.toplevel)
                .map_err(git_error)?
                .budget(GitBudget {
                    stdout_bytes: 4 * 1024 * 1024,
                    stderr_bytes: 0,
                    timeout: Some(std::time::Duration::from_secs(10)),
                })
                .args([
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--untracked-files=all",
                    "--",
                ])
                .args(request.paths.iter().map(String::as_str)),
        )
        .await
        .map_err(git_error)?;
        if !listing.success() {
            return Err(git_error(GitExecError::Unavailable));
        }
        let parsed = status::parse(&listing.stdout, listing.stdout_truncated);
        if parsed.truncated {
            return Err(invalid_request("too many changes to roll back at once"));
        }
        let (restore, remove, added) = classify_rollback(&parsed.entries)?;
        if restore.is_empty() && remove.is_empty() {
            return Err(invalid_request("nothing to roll back"));
        }
        let mut output = String::new();
        let mut result: Result<GitOutput, GitExecError> = Ok(empty_output());
        if !restore.is_empty() {
            result = run_git(
                self.git_write_command(&location)?
                    .args(["restore", "--source=HEAD", "--staged", "--worktree", "--"])
                    .args(restore.iter().map(|path| literal_pathspec(path))),
            )
            .await;
        }
        if matches!(&result, Ok(output) if output.success()) && !added.is_empty() {
            result = run_git(
                self.git_write_command(&location)?
                    .args(["rm", "--cached", "-q", "--ignore-unmatch", "--"])
                    .args(added.iter().map(|path| literal_pathspec(path))),
            )
            .await;
        }
        if matches!(&result, Ok(output) if output.success()) {
            for path in &remove {
                if let Err(message) = trash(&location, path).await {
                    output.push_str(&message);
                    output.push('\n');
                }
            }
        }
        write_result(result, &output)
    }
}

/// Moves one rolled-back new file to the system Trash (tests delete it instead).
pub(super) async fn trash(location: &Location, path: &str) -> Result<(), String> {
    let full = vibe_platform::workspace_file_path(&location.toplevel, path)
        .map_err(|_| format!("Skipped (not a plain file inside the repository): {path}"))?;
    let shown = path.to_owned();
    tokio::task::spawn_blocking(move || {
        #[cfg(not(test))]
        let moved = vibe_platform::move_workspace_entry_to_trash(&full).map_err(|_| ());
        #[cfg(test)]
        let moved = std::fs::remove_file(&full).map_err(|_| ());
        moved
    })
    .await
    .map_err(|_| format!("Could not move to the Trash: {shown}"))?
    .map_err(|()| format!("Could not move to the Trash: {shown}"))
}

pub(super) fn empty_output() -> GitOutput {
    GitOutput {
        code: Some(0),
        stdout: Vec::new(),
        stdout_truncated: false,
        stderr: Vec::new(),
        stderr_truncated: false,
        filters_neutralized: false,
    }
}

/// Maps a finished write to its result; `extra` is appended to Git's own output.
pub(super) fn write_result(
    result: Result<GitOutput, GitExecError>,
    extra: &str,
) -> Result<GitWriteResult, ApiError> {
    let outcome = state_of(&result);
    match result {
        Err(GitExecError::Invalid | GitExecError::Unavailable) => {
            Err(git_error(GitExecError::Unavailable))
        }
        Err(GitExecError::TimedOut) => Ok(GitWriteResult {
            outcome,
            output: extra.to_owned(),
        }),
        Ok(output) => Ok(GitWriteResult {
            outcome,
            output: shown_output(&output) + extra,
        }),
    }
}

/// Paths restored from HEAD, paths removed, and the removed paths that first leave the index.
type RollbackPlan = (Vec<String>, Vec<String>, Vec<String>);

/// Splits a rollback into paths restored from HEAD, paths removed (new or untracked) and the
/// subset of removed paths that must first leave the index.
fn classify_rollback(entries: &[vibe_protocol::GitStatusEntry]) -> Result<RollbackPlan, ApiError> {
    use vibe_protocol::GitFileState;
    let (mut restore, mut remove, mut added) = (Vec::new(), Vec::new(), Vec::new());
    for entry in entries {
        if entry.conflict.is_some() || entry.submodule {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "conflicted files and submodules cannot be rolled back here",
                false,
            ));
        }
        if entry.worktree == GitFileState::Untracked || entry.index == GitFileState::Added {
            if entry.index == GitFileState::Added {
                added.push(entry.path.clone());
            }
            remove.push(entry.path.clone());
        } else {
            restore.extend(entry.original_path.iter().cloned());
            restore.push(entry.path.clone());
        }
    }
    Ok((restore, remove, added))
}

impl ServiceState {
    /// Login environment for hooks: waits for a first snapshot in the real Service, where the
    /// warm-up is enabled, so `pre-commit` finds node/python like in the user's terminal.
    pub(super) async fn git_hook_environment_now(&self) -> Vec<(String, String)> {
        self.git_hook_environment().await
    }

    async fn git_hook_environment(&self) -> Vec<(String, String)> {
        let environment = self.git_write_environment();
        if !environment.is_empty() || !self.shell_login_env_warmup {
            return environment;
        }
        self.refresh_shell_login_environment(self.terminal_executable.clone())
            .await;
        self.git_write_environment()
    }

    /// ADR0453 §3: commits the index. The message goes through standard input; hooks and
    /// signing run as configured, and their bounded output is returned for display.
    pub(super) async fn git_commit(
        &self,
        request: vibe_protocol::GitCommitRequest,
    ) -> Result<GitWriteResult, ApiError> {
        if request.message.trim().is_empty()
            || request.message.len() > vibe_protocol::GIT_MESSAGE_MAX_BYTES
            || request.message.contains('\0')
        {
            return Err(invalid_request("invalid commit message"));
        }
        let location = self.git_write_location(&request.target).await?;
        let environment = self.git_hook_environment().await;
        let lock = self.git.write_lock(&location.toplevel);
        let _guard = lock.lock().await;
        let run = GitCommand::new(GitAccess::Write, &location.toplevel)
            .map_err(git_error)?
            .environment(environment)
            .budget(GitBudget {
                timeout: Some(std::time::Duration::from_secs(600)),
                ..GitBudget::WRITE
            })
            .stdin(request.message.into_bytes())
            .args(["commit", "--cleanup=strip", "-F", "-"]);
        self.git_run_write(run).await
    }
}
