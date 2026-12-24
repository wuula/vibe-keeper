//! ADR0453 §5.7: finishing an operation that stopped on conflicts. Each step re-checks which
//! operation is in progress and runs with the user's configuration.
use super::{operation_state, valid_repo_path};
use crate::{ApiError, ServiceState, invalid_request};
use vibe_platform::{GitBudget, GitExecError, literal_pathspec, run_git};
use vibe_protocol::{
    ErrorCode, GitIntegrateAction, GitIntegrateRequest, GitOperationState, GitWriteResult,
};

fn operation_name(state: GitOperationState) -> &'static str {
    match state {
        GitOperationState::Merge => "merge",
        GitOperationState::Rebase => "rebase",
        GitOperationState::CherryPick => "cherry-pick",
        GitOperationState::Revert => "revert",
        GitOperationState::Bisect => "bisect",
    }
}

impl ServiceState {
    pub(super) async fn git_integrate(
        &self,
        request: GitIntegrateRequest,
    ) -> Result<GitWriteResult, ApiError> {
        let location = self.git_write_location(&request.target).await?;
        let lock = self.git.write_lock(&location.toplevel);
        let _guard = lock.lock().await;
        let git_dir = location.git_dir.clone();
        let operation = tokio::task::spawn_blocking(move || operation_state(&git_dir))
            .await
            .map_err(|_| crate::internal_error())?;
        let paths_ok = |paths: &Vec<String>| {
            !paths.is_empty()
                && paths.len() <= vibe_protocol::GIT_PATHS_MAX
                && paths.iter().all(|p| valid_repo_path(p))
        };
        let none = || {
            ApiError::new(
                ErrorCode::Conflict,
                "no merge, rebase, cherry-pick or revert is in progress",
                false,
            )
        };
        let steps: Vec<Vec<String>> = match (&request.action, operation) {
            (_, None | Some(GitOperationState::Bisect)) => return Err(none()),
            (GitIntegrateAction::Continue, Some(GitOperationState::Merge)) => {
                vec![vec!["commit".into(), "--no-edit".into()]]
            }
            (GitIntegrateAction::Continue, Some(state)) => {
                vec![vec![operation_name(state).into(), "--continue".into()]]
            }
            (GitIntegrateAction::Abort, Some(state)) => {
                vec![vec![operation_name(state).into(), "--abort".into()]]
            }
            (
                GitIntegrateAction::Skip,
                Some(state @ (GitOperationState::Rebase | GitOperationState::CherryPick)),
            ) => {
                vec![vec![operation_name(state).into(), "--skip".into()]]
            }
            (GitIntegrateAction::Skip, Some(_)) => {
                return Err(invalid_request("this operation cannot skip a commit"));
            }
            (
                GitIntegrateAction::TakeOurs { paths } | GitIntegrateAction::TakeTheirs { paths },
                Some(_),
            ) if paths_ok(paths) => {
                let side = if matches!(request.action, GitIntegrateAction::TakeOurs { .. }) {
                    "--ours"
                } else {
                    "--theirs"
                };
                let pathspecs: Vec<String> = paths.iter().map(|p| literal_pathspec(p)).collect();
                let mut checkout = vec!["checkout".to_owned(), side.to_owned(), "--".to_owned()];
                checkout.extend(pathspecs.iter().cloned());
                let mut add = vec!["add".to_owned(), "--".to_owned()];
                add.extend(pathspecs);
                vec![checkout, add]
            }
            (GitIntegrateAction::MarkResolved { paths }, Some(_)) if paths_ok(paths) => {
                let mut add = vec!["add".to_owned(), "--".to_owned()];
                add.extend(paths.iter().map(|p| literal_pathspec(p)));
                vec![add]
            }
            _ => return Err(invalid_request("invalid paths")),
        };
        let environment = self.git_hook_environment_now().await;
        let mut result: Result<vibe_platform::GitOutput, GitExecError> =
            Ok(super::write::empty_output());
        for step in steps {
            result = run_git(
                self.git_write_command(&location)?
                    .environment(environment.clone())
                    .budget(GitBudget {
                        timeout: Some(std::time::Duration::from_secs(600)),
                        ..GitBudget::WRITE
                    })
                    .args(step),
            )
            .await;
            if !matches!(&result, Ok(output) if output.success()) {
                break;
            }
        }
        super::write::write_result(result, "")
    }
}

/// Budgeted read-only Git command in the repository.
async fn read_git(
    location: &super::Location,
    args: Vec<String>,
    stdout: usize,
) -> Result<vibe_platform::GitOutput, ApiError> {
    let command =
        vibe_platform::GitCommand::new(vibe_platform::GitAccess::Read, &location.toplevel)
            .map_err(super::git_error)?
            .budget(GitBudget {
                stdout_bytes: stdout,
                stderr_bytes: 0,
                timeout: Some(std::time::Duration::from_secs(10)),
            })
            .args(args);
    run_git(command).await.map_err(super::git_error)
}

/// Blob ids of the base, ours and theirs stages of one path.
async fn conflict_stages(
    location: &super::Location,
    path: &str,
) -> Result<[Option<String>; 3], ApiError> {
    let listing = read_git(
        location,
        vec![
            "ls-files".into(),
            "-u".into(),
            "-z".into(),
            "--".into(),
            path.to_owned(),
        ],
        64 * 1024,
    )
    .await?;
    let mut stages: [Option<String>; 3] = [None, None, None];
    for record in listing.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let text = String::from_utf8_lossy(record);
        let Some((meta, listed)) = text.split_once('\t') else {
            continue;
        };
        if listed != path {
            continue;
        }
        let fields: Vec<&str> = meta.split(' ').collect();
        if let [_, oid, stage] = fields[..]
            && let Ok(stage @ 1..=3) = stage.parse::<usize>()
        {
            stages[stage - 1] = Some(oid.to_owned());
        }
    }
    Ok(stages)
}

/// `git merge-file -p --diff3` on private copies; `(conflicts, output)` or `None` when too large.
async fn merge_copies(
    location: &super::Location,
    contents: &[Option<Vec<u8>>; 3],
    limit: usize,
) -> Result<Option<(u32, Vec<u8>)>, ApiError> {
    let directory = tempfile::tempdir().map_err(|_| crate::internal_error())?;
    let names = ["base", "ours", "theirs"];
    for (index, name) in names.iter().enumerate() {
        std::fs::write(
            directory.path().join(name),
            contents[index].as_deref().unwrap_or_default(),
        )
        .map_err(|_| crate::internal_error())?;
    }
    let path = |name: &str| directory.path().join(name).to_string_lossy().into_owned();
    let mut args: Vec<String> = [
        "merge-file",
        "-p",
        "--diff3",
        "-L",
        "ours",
        "-L",
        "base",
        "-L",
        "theirs",
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect();
    args.extend([path("ours"), path("base"), path("theirs")]);
    let merged = read_git(location, args, 2 * limit).await?;
    // Exit status is the number of conflicts (negative on error).
    Ok(match merged.code {
        Some(code) if (0..=127).contains(&code) && !merged.stdout_truncated => {
            Some((u32::try_from(code).unwrap_or(0), merged.stdout))
        }
        _ => None,
    })
}

impl ServiceState {
    /// ADR0454: the three stages of a conflicted file and Git's diff3 merge of them. The merge
    /// runs on private temporary copies, so it works with any Git version and writes nothing
    /// to the repository.
    pub(super) async fn git_merge_file(
        &self,
        request: vibe_protocol::GitMergeFileRequest,
    ) -> Result<vibe_protocol::GitMergeFile, ApiError> {
        use base64::Engine as _;
        use vibe_protocol::GIT_BLOB_MAX_BYTES;
        if !valid_repo_path(&request.path) {
            return Err(invalid_request("invalid repository path"));
        }
        let location = self.git_locate(&request.target).await?;
        let stages = conflict_stages(&location, &request.path).await?;
        if stages.iter().all(Option::is_none) {
            return Err(ApiError::new(
                ErrorCode::NotFound,
                "the file has no conflict",
                false,
            ));
        }
        let limit = usize::try_from(GIT_BLOB_MAX_BYTES).unwrap_or(usize::MAX);
        let mut contents: [Option<Vec<u8>>; 3] = [None, None, None];
        let mut too_large = false;
        for (index, oid) in stages.iter().enumerate() {
            let Some(oid) = oid else { continue };
            let blob = read_git(
                &location,
                vec!["cat-file".into(), "blob".into(), oid.clone()],
                limit,
            )
            .await?;
            too_large |= blob.stdout_truncated;
            contents[index] = Some(blob.stdout);
        }
        let binary = contents
            .iter()
            .flatten()
            .any(|bytes| bytes.iter().take(8000).any(|b| *b == 0));
        let encode = |bytes: &Option<Vec<u8>>| {
            (!binary && !too_large)
                .then(|| {
                    bytes
                        .as_ref()
                        .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
                })
                .flatten()
        };
        let mut result = vibe_protocol::GitMergeFile {
            base_base64: encode(&contents[0]),
            ours_base64: encode(&contents[1]),
            theirs_base64: encode(&contents[2]),
            merged_base64: None,
            conflicts: 0,
            binary,
            too_large,
        };
        if binary || too_large || contents[1].is_none() || contents[2].is_none() {
            return Ok(result);
        }
        match merge_copies(&location, &contents, limit).await? {
            Some((conflicts, merged)) => {
                result.conflicts = conflicts;
                result.merged_base64 =
                    Some(base64::engine::general_purpose::STANDARD.encode(merged));
            }
            None => result.too_large = true,
        }
        Ok(result)
    }
}
