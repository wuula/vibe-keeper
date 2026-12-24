//! ADR0453: branches and tags — listing and user-triggered changes (ADR0467: no undo).
use super::{Location, git_error};
use crate::{ApiError, ServiceState, invalid_request};
use vibe_platform::{GitAccess, GitBudget, GitCommand, GitExecError, run_git};
use vibe_protocol::{
    GIT_REFS_MAX, GitBranch, GitBranchAction, GitBranchRequest, GitRefs, GitRepoTarget,
    GitUpstream, GitWriteResult,
};

fn parse_track(track: &str) -> (u32, u32) {
    let (mut ahead, mut behind) = (0, 0);
    for part in track.split(", ") {
        if let Some(n) = part.strip_prefix("ahead ") {
            ahead = n.parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            behind = n.parse().unwrap_or(0);
        }
    }
    (ahead, behind)
}

/// Parses `for-each-ref` records of NUL-separated fields, one per line.
pub(super) fn parse_refs(text: &str) -> GitRefs {
    let mut refs = GitRefs {
        local: Vec::new(),
        remote: Vec::new(),
        tags: Vec::new(),
        truncated: false,
    };
    for (index, line) in text.lines().enumerate() {
        if index >= GIT_REFS_MAX {
            refs.truncated = true;
            break;
        }
        let fields: Vec<&str> = line.split('\0').collect();
        let [refname, oid, upstream, track, head, time, subject, ..] = fields[..] else {
            continue;
        };
        let branch = |name: &str| GitBranch {
            name: name.to_owned(),
            oid: oid.to_owned(),
            current: head == "*",
            upstream: (!upstream.is_empty()).then(|| {
                let (ahead, behind) = parse_track(track);
                GitUpstream {
                    name: upstream.to_owned(),
                    ahead,
                    behind,
                }
            }),
            time: time.parse().unwrap_or(0),
            subject: subject.chars().take(200).collect(),
        };
        if let Some(name) = refname.strip_prefix("refs/heads/") {
            refs.local.push(branch(name));
        } else if let Some(name) = refname.strip_prefix("refs/remotes/") {
            if !name.ends_with("/HEAD") {
                refs.remote.push(branch(name));
            }
        } else if let Some(name) = refname.strip_prefix("refs/tags/") {
            refs.tags.push(branch(name));
        }
    }
    refs
}

/// Ref names a user may type: bounded, printable, no option-like or revision syntax.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('-')
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}

impl ServiceState {
    pub(super) async fn git_refs(&self, target: &GitRepoTarget) -> Result<GitRefs, ApiError> {
        let location = self.git_locate(target).await?;
        let output = run_git(
            GitCommand::new(GitAccess::Read, &location.toplevel)
                .map_err(git_error)?
                .budget(GitBudget {
                    stdout_bytes: 4 * 1024 * 1024,
                    stderr_bytes: 0,
                    timeout: Some(std::time::Duration::from_secs(5)),
                })
                .args([
                    "for-each-ref",
                    "--sort=-committerdate",
                    "--format=%(refname)%00%(objectname)%00%(upstream:short)%00%(upstream:track,nobracket)%00%(HEAD)%00%(committerdate:unix)%00%(contents:subject)",
                    "refs/heads",
                    "refs/remotes",
                    "refs/tags",
                ]),
        )
        .await
        .map_err(git_error)?;
        if !output.success() {
            return Err(git_error(GitExecError::Unavailable));
        }
        let mut refs = parse_refs(&String::from_utf8_lossy(&output.stdout));
        refs.truncated |= output.stdout_truncated;
        Ok(refs)
    }

    pub(super) async fn git_check_name(
        &self,
        location: &Location,
        name: &str,
        branch: bool,
    ) -> Result<(), ApiError> {
        if !plain_name(name) {
            return Err(invalid_request("invalid branch or tag name"));
        }
        let mut command = GitCommand::new(GitAccess::Read, &location.toplevel)
            .map_err(git_error)?
            .arg("check-ref-format");
        command = if branch {
            command.args(["--branch", name])
        } else {
            command.arg(format!("refs/tags/{name}"))
        };
        let output = run_git(command).await.map_err(git_error)?;
        if output.success() {
            Ok(())
        } else {
            Err(invalid_request("invalid branch or tag name"))
        }
    }

    pub(super) async fn git_branch(
        &self,
        request: GitBranchRequest,
    ) -> Result<GitWriteResult, ApiError> {
        let location = self.git_write_location(&request.target).await?;
        let lock = self.git.write_lock(&location.toplevel);
        let _guard = lock.lock().await;
        let start_ok = |start: &Option<String>| start.as_deref().is_none_or(plain_name);
        let args: Vec<String> = match &request.action {
            GitBranchAction::Checkout { name, remote } => {
                self.git_check_name(&location, name, !remote).await?;
                if *remote {
                    vec!["switch".into(), "--track".into(), name.clone()]
                } else {
                    vec!["switch".into(), name.clone()]
                }
            }
            GitBranchAction::Create {
                name,
                start,
                checkout,
            } => {
                self.git_check_name(&location, name, true).await?;
                if !start_ok(start) {
                    return Err(invalid_request("invalid start point"));
                }
                let mut args: Vec<String> = if *checkout {
                    vec!["switch".into(), "-c".into(), name.clone()]
                } else {
                    vec!["branch".into(), name.clone()]
                };
                args.extend(start.iter().cloned());
                args
            }
            GitBranchAction::Rename { from, to } => {
                self.git_check_name(&location, from, true).await?;
                self.git_check_name(&location, to, true).await?;
                vec!["branch".into(), "-m".into(), from.clone(), to.clone()]
            }
            GitBranchAction::Delete { name, force } => {
                self.git_check_name(&location, name, true).await?;
                let flag = if *force { "-D" } else { "-d" };
                vec!["branch".into(), flag.into(), name.clone()]
            }
            GitBranchAction::CreateTag {
                name,
                start,
                message,
            } => {
                self.git_check_name(&location, name, false).await?;
                if !start_ok(start)
                    || message
                        .as_ref()
                        .is_some_and(|m| m.len() > 64 * 1024 || m.contains('\0'))
                {
                    return Err(invalid_request("invalid tag"));
                }
                let mut args: Vec<String> = vec!["tag".into()];
                if message.is_some() {
                    args.extend(["-a".into(), "-F".into(), "-".into()]);
                }
                args.push(name.clone());
                args.extend(start.iter().cloned());
                args
            }
            GitBranchAction::DeleteTag { name } => {
                self.git_check_name(&location, name, false).await?;
                vec!["tag".into(), "-d".into(), name.clone()]
            }
        };
        let mut run = self.git_write_command(&location)?.args(args);
        if let GitBranchAction::CreateTag {
            message: Some(message),
            ..
        } = &request.action
        {
            run = run.stdin(message.clone().into_bytes());
        }
        self.git_run_write(run).await
    }
}
