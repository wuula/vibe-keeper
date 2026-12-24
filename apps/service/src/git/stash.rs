//! ADR0453 §5.18 / ADR0467: stash list, save, apply, pop and drop (no undo; dropping is
//! confirmed in the UI).
use super::git_error;
use crate::{ApiError, ServiceState, invalid_request};
use vibe_platform::{GitAccess, GitBudget, GitCommand, run_git};
use vibe_protocol::{
    ErrorCode, GitStashAction, GitStashEntry, GitStashRequest, GitStashes, GitWriteResult,
};

const FIELD: char = '\u{1f}';

fn is_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn parse_stashes(bytes: &[u8]) -> Vec<GitStashEntry> {
    bytes
        .split(|b| *b == 0)
        .filter(|r| !r.is_empty())
        .enumerate()
        .filter_map(|(index, record)| {
            let text = String::from_utf8_lossy(record);
            let fields: Vec<&str> = text.trim_start_matches('\n').split(FIELD).collect();
            let [oid, time, message] = fields[..] else {
                return None;
            };
            is_oid(oid).then(|| GitStashEntry {
                index: u32::try_from(index).unwrap_or(u32::MAX),
                oid: oid.to_owned(),
                time: time.parse().unwrap_or(0),
                message: message.chars().take(300).collect(),
            })
        })
        .take(1000)
        .collect()
}

/// Git arguments of one stash action (`reference` is `stash@{n}`).
fn stash_args(action: &GitStashAction, reference: &str) -> Result<Vec<String>, ApiError> {
    Ok(match action {
        GitStashAction::Save {
            message,
            include_untracked,
        } => {
            if message
                .as_ref()
                .is_some_and(|m| m.len() > 1024 || m.chars().any(char::is_control))
            {
                return Err(invalid_request("invalid stash message"));
            }
            let mut args = vec!["stash".into(), "push".into()];
            if *include_untracked {
                args.push("--include-untracked".into());
            }
            if let Some(message) = message.as_ref().filter(|m| !m.trim().is_empty()) {
                args.extend(["-m".into(), message.clone()]);
            }
            args
        }
        GitStashAction::Apply { .. } => vec![
            "stash".into(),
            "apply".into(),
            "--index".into(),
            reference.to_owned(),
        ],
        GitStashAction::Pop { .. } => vec![
            "stash".into(),
            "pop".into(),
            "--index".into(),
            reference.to_owned(),
        ],
        GitStashAction::Drop { .. } => vec!["stash".into(), "drop".into(), reference.to_owned()],
    })
}

impl ServiceState {
    pub(super) async fn git_stashes(
        &self,
        target: &vibe_protocol::GitRepoTarget,
    ) -> Result<GitStashes, ApiError> {
        let location = self.git_locate(target).await?;
        let output = run_git(
            GitCommand::new(GitAccess::Read, &location.toplevel)
                .map_err(git_error)?
                .budget(GitBudget {
                    stdout_bytes: 1024 * 1024,
                    ..GitBudget::QUERY
                })
                .args(["stash", "list", "-z", "--format=%H%x1f%ct%x1f%gs"]),
        )
        .await
        .map_err(git_error)?;
        Ok(GitStashes {
            entries: if output.success() {
                parse_stashes(&output.stdout)
            } else {
                Vec::new()
            },
        })
    }

    pub(super) async fn git_stash(
        &self,
        request: GitStashRequest,
    ) -> Result<GitWriteResult, ApiError> {
        let location = self.git_write_location(&request.target).await?;
        let lock = self.git.write_lock(&location.toplevel);
        let _guard = lock.lock().await;
        // Index-addressed actions must still point at the commit the user saw.
        let (index, oid) = match &request.action {
            GitStashAction::Save { .. } => (None, None),
            GitStashAction::Apply { index, oid }
            | GitStashAction::Pop { index, oid }
            | GitStashAction::Drop { index, oid } => (Some(*index), Some(oid.clone())),
        };
        if let (Some(index), Some(oid)) = (index, &oid) {
            let listed = self.git_stashes(&request.target).await?;
            if !is_oid(oid)
                || listed
                    .entries
                    .get(index as usize)
                    .is_none_or(|entry| &entry.oid != oid)
            {
                return Err(ApiError::new(
                    ErrorCode::StaleTarget,
                    "the stash list changed; refresh and try again",
                    false,
                ));
            }
        }
        let reference = index
            .map(|index| format!("stash@{{{index}}}"))
            .unwrap_or_default();
        let args = stash_args(&request.action, &reference)?;
        self.git_run_write(self.git_write_command(&location)?.args(args))
            .await
    }
}
