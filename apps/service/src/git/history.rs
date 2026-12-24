//! ADR0453 §5.10: commit-level actions from the Log (ADR0467: no undo; a hard reset is only
//! confirmed in the UI).
use super::git_error;
use crate::{ApiError, ServiceState, invalid_request};
use vibe_platform::{GitAccess, GitBudget, GitCommand, run_git};
use vibe_protocol::{GitHistoryAction, GitHistoryRequest, GitResetMode, GitWriteResult};

fn is_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn plain(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 255
        && !text.starts_with('-')
        && !text.chars().any(|c| c.is_control() || c.is_whitespace())
}

impl ServiceState {
    pub(super) async fn git_history_action(
        &self,
        request: GitHistoryRequest,
    ) -> Result<GitWriteResult, ApiError> {
        let location = self.git_write_location(&request.target).await?;
        let lock = self.git.write_lock(&location.toplevel);
        let _guard = lock.lock().await;
        let args: Vec<String> = match &request.action {
            GitHistoryAction::Checkout { oid } if is_oid(oid) => {
                vec!["switch".into(), "--detach".into(), oid.clone()]
            }
            GitHistoryAction::CherryPick { oid } if is_oid(oid) => {
                vec!["cherry-pick".into(), oid.clone()]
            }
            GitHistoryAction::Revert { oid } if is_oid(oid) => {
                vec!["revert".into(), "--no-edit".into(), oid.clone()]
            }
            GitHistoryAction::Reset { oid, mode } if is_oid(oid) => {
                let flag = match mode {
                    GitResetMode::Soft => "--soft",
                    GitResetMode::Mixed => "--mixed",
                    GitResetMode::Hard => "--hard",
                };
                vec!["reset".into(), flag.into(), oid.clone()]
            }
            GitHistoryAction::Merge { revision } if plain(revision) => {
                vec!["merge".into(), "--no-edit".into(), revision.clone()]
            }
            GitHistoryAction::Rebase { onto } if plain(onto) => {
                vec!["rebase".into(), onto.clone()]
            }
            _ => return Err(invalid_request("invalid history action")),
        };
        let run = GitCommand::new(GitAccess::Write, &location.toplevel)
            .map_err(git_error)?
            .environment(self.git_hook_environment_now().await)
            .budget(GitBudget {
                timeout: Some(std::time::Duration::from_secs(600)),
                ..GitBudget::WRITE
            })
            .args(args);
        super::write::write_result(run_git(run).await, "")
    }
}
