//! ADR0453 (M11): Git workbench methods (`git.*`). Local business clients only; the Desktop
//! bridge further restricts them to the main window. Every request re-resolves the user-added
//! workspace root (ADR0428) and the repository inside it.
mod askpass;
mod history;
mod integrate;
mod log;
mod refs;
mod remote;
mod runtime;
mod stash;
mod status;
mod toplevels;
mod write;

pub(crate) use runtime::GitRuntime;
#[cfg(test)]
mod tests;

use super::{
    ApiError, Hello, ServiceState, decode_params, internal_error, invalid_request,
    require_business_client, serialize_result,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use vibe_platform::{GitAccess, GitBudget, GitCommand, GitExecError, GitVersion, run_git};
use vibe_protocol::{
    ErrorCode, GIT_REPOS_MAX, GIT_REPOS_MAX_DEPTH, GitMetaStamp, GitOperationState, GitRepoScope,
    GitRepoTarget, GitRepos, GitReposRequest, GitRepository, GitStatus, GitTargetRequest, Request,
    Response, SCRATCH_ROOT_ID, WorkspaceRootId,
};

const STATUS_BUDGET: GitBudget = GitBudget {
    stdout_bytes: 8 * 1024 * 1024,
    stderr_bytes: 0,
    timeout: Some(std::time::Duration::from_secs(10)),
};
const LOCATION_CACHE_MAX: usize = 128;

#[allow(clippy::too_many_lines)] // One local registry of Git methods.
pub(super) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_business_client(peer, "use Git") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "git.repos" => match decode_params::<GitReposRequest>(request) {
            Ok(params) => state
                .git_repos(params.root_id)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.toplevels" => match decode_params::<vibe_protocol::GitToplevelsRequest>(request) {
            Ok(params) => toplevels::resolve(params.paths)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.meta_stamps" => match decode_params::<GitTargetRequest>(request) {
            Ok(params) => state
                .git_meta_stamps(&params.target)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.blob" => match decode_params::<vibe_protocol::GitBlobRequest>(request) {
            Ok(params) => state.git_blob(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.stage_paths" => match decode_params::<vibe_protocol::GitPathsRequest>(request) {
            Ok(params) => state
                .git_stage_paths(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.unstage_paths" => match decode_params::<vibe_protocol::GitPathsRequest>(request) {
            Ok(params) => state
                .git_unstage_paths(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.discard" => match decode_params::<vibe_protocol::GitPathsRequest>(request) {
            Ok(params) => state.git_discard(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.commit" => match decode_params::<vibe_protocol::GitCommitRequest>(request) {
            Ok(params) => state.git_commit(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.refs" => match decode_params::<GitTargetRequest>(request) {
            Ok(params) => state
                .git_refs(&params.target)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.branch" => match decode_params::<vibe_protocol::GitBranchRequest>(request) {
            Ok(params) => state.git_branch(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.log" => match decode_params::<vibe_protocol::GitLogRequest>(request) {
            Ok(params) => state.git_log(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.commit_detail" => {
            match decode_params::<vibe_protocol::GitCommitDetailRequest>(request) {
                Ok(params) => state
                    .git_commit_detail(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "git.history_action" => match decode_params::<vibe_protocol::GitHistoryRequest>(request) {
            Ok(params) => state
                .git_history_action(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.blame" => match decode_params::<vibe_protocol::GitBlameRequest>(request) {
            Ok(params) => state.git_blame(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.integrate" => match decode_params::<vibe_protocol::GitIntegrateRequest>(request) {
            Ok(params) => state.git_integrate(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.merge_file" => match decode_params::<vibe_protocol::GitMergeFileRequest>(request) {
            Ok(params) => state
                .git_merge_file(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.stashes" => match decode_params::<GitTargetRequest>(request) {
            Ok(params) => state
                .git_stashes(&params.target)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.stash" => match decode_params::<vibe_protocol::GitStashRequest>(request) {
            Ok(params) => state.git_stash(params).await.and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.remotes" => match decode_params::<GitTargetRequest>(request) {
            Ok(params) => state
                .git_remotes(&params.target)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.remote.start" => match decode_params::<vibe_protocol::GitRemoteRequest>(request) {
            Ok(params) => state
                .git_remote_start(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "git.remote.status" => match decode_params::<GitTargetRequest>(request) {
            Ok(params) => match state.git_locate(&params.target).await {
                Ok(location) => serialize_result(state.git_remote_status(&location)),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        },
        "git.remote.cancel" => {
            match decode_params::<vibe_protocol::GitRemoteCancelRequest>(request) {
                Ok(params) => match state.git_locate(&params.target).await {
                    Ok(location) => Ok(
                        serde_json::json!({ "cancelled": state.git_remote_cancel(&location, &params.op_id) }),
                    ),
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            }
        }
        "git.prompt.pending" => match decode_params::<GitTargetRequest>(request) {
            Ok(params) => match state.git_locate(&params.target).await {
                Ok(location) => serialize_result(vibe_protocol::GitPendingPrompt {
                    prompt: state.git.prompts.pending(&runtime::repo_key(&location)),
                }),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        },
        "git.prompt.answer" => {
            match decode_params::<vibe_protocol::GitPromptAnswerRequest>(request) {
                Ok(params) => match state.git_locate(&params.target).await {
                    Ok(location) => {
                        let accepted = state.git.prompts.answer(
                            &runtime::repo_key(&location),
                            &params.id,
                            params.answer,
                        );
                        Ok(serde_json::json!({ "accepted": accepted }))
                    }
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            }
        }
        // Only the askpass helper (a CLI peer holding the operation's token) asks questions.
        "git.helper.askpass" => match (
            peer.map(|hello| hello.component),
            decode_params::<vibe_protocol::GitHelperAskpassRequest>(request),
        ) {
            (Some(vibe_protocol::ComponentKind::Cli), Ok(params)) => state
                .git
                .prompts
                .ask(&params.token, &params.prompt)
                .await
                .and_then(|answer| serialize_result(vibe_protocol::GitHelperAnswer { answer })),
            (_, Err(error)) => Err(error),
            _ => Err(ApiError::new(
                ErrorCode::Forbidden,
                "only the Git helper may ask",
                false,
            )),
        },
        "git.status" => match decode_params::<GitTargetRequest>(request) {
            Ok(params) => state
                .git_status(&params.target)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        _ => Err(invalid_request("unknown Git method")),
    };
    match result {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

fn git_error(error: GitExecError) -> ApiError {
    match error {
        GitExecError::Invalid => invalid_request("invalid Git request"),
        GitExecError::Unavailable => {
            ApiError::new(ErrorCode::CapabilityUnavailable, "Git is unavailable", true)
        }
        GitExecError::TimedOut => {
            ApiError::new(ErrorCode::OutcomeUnknown, "Git operation timed out", false)
        }
    }
}

/// A repository-relative path as Git reports it: `/`-separated, relative, no `.`/`..` parts.
/// ADR0467: interactive rebase was removed. Its private todo/message directories under
/// `state_root/git-rebase` are deleted once they are over a day old (a rebase stopped just
/// before the upgrade may still run their exec lines). Links are never followed and failures
/// never block startup.
pub(crate) fn remove_retired_rebase_files(state_root: &Path) {
    let parent = state_root.join("git-rebase");
    if !std::fs::symlink_metadata(&parent).is_ok_and(|metadata| metadata.file_type().is_dir()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&parent) else {
        return;
    };
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    for entry in entries.flatten() {
        let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let old = metadata
            .modified()
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age > day);
        if metadata.file_type().is_dir() && old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    let _ = std::fs::remove_dir(&parent);
}

pub(super) fn valid_repo_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn not_a_repository() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "not a Git repository", false)
}

/// A repository resolved for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Location {
    pub root: PathBuf,
    pub toplevel: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub scope: GitRepoScope,
}

impl Location {
    /// Pathspec limiting reads to the authorized part of the repository.
    fn scope_pathspec(&self) -> Option<&str> {
        match &self.scope {
            GitRepoScope::Inside => None,
            GitRepoScope::ContainsRoot { prefix } => Some(prefix),
        }
    }
}

fn location_cache() -> &'static Mutex<HashMap<(WorkspaceRootId, String), Location>> {
    static CACHE: OnceLock<Mutex<HashMap<(WorkspaceRootId, String), Location>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Validates a root-relative repository directory (`""` for the root).
fn valid_repo(repo: &str) -> bool {
    repo.is_empty()
        || repo.len() <= 4096
            && !repo.contains(['\\', ':'])
            && !repo.chars().any(char::is_control)
            && Path::new(repo)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
}

fn slash_path(path: &Path) -> Option<String> {
    let parts = path
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some(parts.join("/"))
}

fn canonical_line(line: Option<&str>) -> Result<PathBuf, ApiError> {
    let line = line
        .filter(|line| !line.is_empty())
        .ok_or_else(not_a_repository)?;
    PathBuf::from(line)
        .canonicalize()
        .map_err(|_| not_a_repository())
}

/// Opaque marker of one metadata path: missing, or kind:modified-nanoseconds:size.
fn path_stamp(path: &Path) -> String {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_nanos());
            let kind = if metadata.is_dir() { 'd' } else { 'f' };
            format!("{kind}{modified}:{}", metadata.len())
        }
        Err(_) => "-".into(),
    }
}

/// Metadata whose change means status, branches or operation state may have changed.
fn meta_stamp(location: &Location) -> String {
    let own = [
        "HEAD",
        "index",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "REBASE_HEAD",
        "BISECT_LOG",
        "FETCH_HEAD",
        "rebase-merge",
        "rebase-apply",
        "logs/HEAD",
    ];
    let shared = [
        "packed-refs",
        "refs/heads",
        "refs/remotes",
        "refs/tags",
        "refs/stash",
        "logs/refs/stash",
        "reftable/tables.list",
    ];
    own.iter()
        .map(|name| path_stamp(&location.git_dir.join(name)))
        .chain(
            shared
                .iter()
                .map(|name| path_stamp(&location.common_dir.join(name))),
        )
        .collect::<Vec<_>>()
        .join(";")
}

pub(super) fn operation_state(git_dir: &Path) -> Option<GitOperationState> {
    let has = |name: &str| git_dir.join(name).exists();
    if has("rebase-merge") || has("rebase-apply") {
        Some(GitOperationState::Rebase)
    } else if has("MERGE_HEAD") {
        Some(GitOperationState::Merge)
    } else if has("CHERRY_PICK_HEAD") {
        Some(GitOperationState::CherryPick)
    } else if has("REVERT_HEAD") {
        Some(GitOperationState::Revert)
    } else if has("BISECT_LOG") {
        Some(GitOperationState::Bisect)
    } else {
        None
    }
}

/// Bounded walk for nested repository candidates (`.git` directories or files), never following
/// links and never entering dot directories such as `.claude` or `.venv` (ADR-0490). Candidates
/// still have to be confirmed by Git before they are listed.
fn discover_nested(root: &Path) -> (Vec<GitRepository>, bool) {
    let mut found = Vec::new();
    let mut truncated = false;
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0usize)]);
    while let Some((directory, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut children = Vec::new();
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            if name == ".git" {
                if directory != root && (kind.is_dir() || kind.is_file()) {
                    let Some(repo) = directory.strip_prefix(root).ok().and_then(slash_path) else {
                        continue;
                    };
                    if found.len() == GIT_REPOS_MAX {
                        truncated = true;
                        break;
                    }
                    found.push(GitRepository {
                        name: directory
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        repo,
                        scope: GitRepoScope::Inside,
                        linked: kind.is_file(),
                    });
                }
                continue;
            }
            let Some(text) = name.to_str() else { continue };
            if kind.is_dir()
                && depth < GIT_REPOS_MAX_DEPTH
                && !text.starts_with('.')
                && !crate::workspace::NOISE_DIRECTORIES.contains(&text)
            {
                children.push(entry.path());
            }
        }
        children.sort();
        queue.extend(children.into_iter().map(|child| (child, depth + 1)));
        if truncated {
            break;
        }
    }
    found.sort_by(|a, b| a.repo.cmp(&b.repo));
    (found, truncated)
}

impl ServiceState {
    fn git_root(&self, root_id: WorkspaceRootId) -> Result<PathBuf, ApiError> {
        if root_id == SCRATCH_ROOT_ID {
            return Err(not_a_repository());
        }
        self.workspace_root_path(root_id)?
            .canonicalize()
            .map_err(|_| ApiError::new(ErrorCode::StaleTarget, "workspace root changed", false))
    }

    /// Resolves the repository through `git rev-parse`, checking it against the root.
    async fn git_locate(&self, target: &GitRepoTarget) -> Result<Location, ApiError> {
        if !valid_repo(&target.repo) {
            return Err(invalid_request("invalid repository path"));
        }
        let root = self.git_root(target.root_id)?;
        let directory = if target.repo.is_empty() {
            root.clone()
        } else {
            let path = vibe_platform::workspace_file_path(&root, &target.repo)
                .map_err(|_| invalid_request("repository is outside the workspace root"))?;
            path.canonicalize().map_err(|_| not_a_repository())?
        };
        let output = run_git(
            GitCommand::new(GitAccess::Read, &directory)
                .map_err(git_error)?
                .args([
                    "rev-parse",
                    "--path-format=absolute",
                    "--show-toplevel",
                    "--git-dir",
                    "--git-common-dir",
                ]),
        )
        .await
        .map_err(git_error)?;
        if !output.success() || output.stdout_truncated {
            return Err(not_a_repository());
        }
        let text = String::from_utf8(output.stdout).map_err(|_| not_a_repository())?;
        let mut lines = text.lines();
        let toplevel = canonical_line(lines.next())?;
        let git_dir = canonical_line(lines.next())?;
        let common_dir = canonical_line(lines.next())?;
        let scope = if toplevel == directory {
            GitRepoScope::Inside
        } else if target.repo.is_empty() && root.starts_with(&toplevel) {
            let prefix = root
                .strip_prefix(&toplevel)
                .ok()
                .and_then(slash_path)
                .ok_or_else(not_a_repository)?;
            GitRepoScope::ContainsRoot { prefix }
        } else {
            // A nested directory that is not itself a repository top level.
            return Err(not_a_repository());
        };
        let location = Location {
            root,
            toplevel,
            git_dir,
            common_dir,
            scope,
        };
        if let Ok(mut cache) = location_cache().lock() {
            if cache.len() >= LOCATION_CACHE_MAX {
                cache.clear();
            }
            cache.insert((target.root_id, target.repo.clone()), location.clone());
        }
        Ok(location)
    }

    pub(super) async fn git_repos(&self, root_id: WorkspaceRootId) -> Result<GitRepos, ApiError> {
        let version = vibe_platform::git_version().await.ok();
        let root = self.git_root(root_id)?;
        let mut repositories = Vec::new();
        if version.is_some()
            && let Ok(location) = self
                .git_locate(&GitRepoTarget {
                    root_id,
                    repo: String::new(),
                })
                .await
        {
            repositories.push(GitRepository {
                repo: String::new(),
                name: location
                    .toplevel
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                scope: location.scope,
                linked: location.toplevel.join(".git").is_file(),
            });
        }
        let walk_root = root.clone();
        let (nested, mut truncated) =
            tokio::task::spawn_blocking(move || discover_nested(&walk_root))
                .await
                .map_err(|_| internal_error())?;
        // Only candidates that Git itself resolves as a top level are listed: stale worktree
        // leftovers and broken `.git` entries are dropped (ADR-0490).
        let confirmed =
            futures_util::future::join_all(nested.into_iter().map(|repository| async {
                let target = GitRepoTarget {
                    root_id,
                    repo: repository.repo.clone(),
                };
                self.git_locate(&target).await.ok().map(|_| repository)
            }))
            .await;
        for repository in confirmed.into_iter().flatten() {
            if repositories.len() == GIT_REPOS_MAX {
                truncated = true;
                break;
            }
            repositories.push(repository);
        }
        Ok(GitRepos {
            repositories,
            truncated,
            git_version: version.map(|v| format!("{}.{}.{}", v.major, v.minor, v.patch)),
            supported: version.is_some_and(|v| v.supports(GitVersion::WORKBENCH)),
        })
    }

    /// Cheap polling marker: uses the cached location while the root still resolves to the same
    /// directory and the Git directory exists; otherwise resolves again.
    pub(super) async fn git_meta_stamps(
        &self,
        target: &GitRepoTarget,
    ) -> Result<GitMetaStamp, ApiError> {
        let cached = location_cache()
            .lock()
            .ok()
            .and_then(|cache| cache.get(&(target.root_id, target.repo.clone())).cloned());
        let location = match cached {
            Some(location)
                if self.git_root(target.root_id).ok().as_ref() == Some(&location.root)
                    && location.git_dir.is_dir() =>
            {
                location
            }
            _ => self.git_locate(target).await?,
        };
        tokio::task::spawn_blocking(move || GitMetaStamp {
            stamp: meta_stamp(&location),
        })
        .await
        .map_err(|_| internal_error())
    }

    /// ADR0453 §6: one stored version of a file through `cat-file` (no filters or textconv).
    pub(super) async fn git_blob(
        &self,
        request: vibe_protocol::GitBlobRequest,
    ) -> Result<vibe_protocol::GitBlob, ApiError> {
        use base64::Engine as _;
        use vibe_protocol::{GIT_BLOB_MAX_BYTES, GitBlob, GitBlobSource};
        if !valid_repo_path(&request.path) {
            return Err(invalid_request("invalid repository path"));
        }
        let location = self.git_locate(&request.target).await?;
        if let Some(prefix) = location.scope_pathspec()
            && !request.path.starts_with(&format!("{prefix}/"))
        {
            return Err(invalid_request("path is outside the workspace root"));
        }
        let spec = match &request.source {
            GitBlobSource::Head => format!("HEAD:{}", request.path),
            GitBlobSource::Index => format!(":0:{}", request.path),
            GitBlobSource::Stage { stage } if (1..=3).contains(stage) => {
                format!(":{stage}:{}", request.path)
            }
            GitBlobSource::Stage { .. } => return Err(invalid_request("invalid conflict stage")),
            GitBlobSource::Commit { oid }
                if (4..=64).contains(&oid.len()) && oid.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                format!("{oid}:{}", request.path)
            }
            GitBlobSource::Commit { .. } => return Err(invalid_request("invalid commit id")),
        };
        let missing = GitBlob {
            exists: false,
            oid: None,
            size: 0,
            binary: false,
            too_large: false,
            content_base64: None,
        };
        // One `--batch-check` gives object id, type and size ("<spec> missing" otherwise).
        let check = run_git(
            GitCommand::new(GitAccess::Read, &location.toplevel)
                .map_err(git_error)?
                .stdin(format!("{spec}\n").into_bytes())
                .args(["cat-file", "--batch-check"]),
        )
        .await
        .map_err(git_error)?;
        if !check.success() {
            return Err(git_error(GitExecError::Unavailable));
        }
        let line = String::from_utf8_lossy(&check.stdout).trim().to_owned();
        let mut fields = line.split(' ');
        let (Some(oid), Some("blob"), Some(size), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Ok(missing);
        };
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(missing);
        }
        let oid = oid.to_owned();
        let size: u64 = size
            .parse()
            .map_err(|_| git_error(GitExecError::Unavailable))?;
        if size > GIT_BLOB_MAX_BYTES {
            return Ok(GitBlob {
                exists: true,
                oid: Some(oid),
                size,
                too_large: true,
                ..missing
            });
        }
        let output = run_git(
            GitCommand::new(GitAccess::Read, &location.toplevel)
                .map_err(git_error)?
                .budget(GitBudget {
                    stdout_bytes: usize::try_from(GIT_BLOB_MAX_BYTES).unwrap_or(usize::MAX),
                    stderr_bytes: 0,
                    timeout: Some(std::time::Duration::from_secs(5)),
                })
                .args(["cat-file", "blob", &oid]),
        )
        .await
        .map_err(git_error)?;
        if !output.success() || output.stdout_truncated {
            return Err(git_error(GitExecError::Unavailable));
        }
        let binary = output.stdout.iter().take(8000).any(|byte| *byte == 0);
        Ok(GitBlob {
            exists: true,
            oid: Some(oid),
            size,
            binary,
            too_large: false,
            content_base64: (!binary)
                .then(|| base64::engine::general_purpose::STANDARD.encode(&output.stdout)),
        })
    }

    pub(super) async fn git_status(&self, target: &GitRepoTarget) -> Result<GitStatus, ApiError> {
        let location = self.git_locate(target).await?;
        let mut command = GitCommand::new(GitAccess::Read, &location.toplevel)
            .map_err(git_error)?
            .budget(STATUS_BUDGET)
            .args([
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--untracked-files=all",
            ]);
        if let Some(prefix) = location.scope_pathspec() {
            command = command.args(["--", prefix]);
        }
        let output = run_git(command).await.map_err(git_error)?;
        if !output.success() {
            return Err(git_error(GitExecError::Unavailable));
        }
        let parsed = status::parse(&output.stdout, output.stdout_truncated);
        let git_dir = location.git_dir.clone();
        let operation = tokio::task::spawn_blocking(move || operation_state(&git_dir))
            .await
            .map_err(|_| internal_error())?;
        Ok(GitStatus {
            head: parsed.head(),
            upstream: parsed.upstream.clone(),
            operation,
            truncated: parsed.truncated,
            entries: parsed.entries,
            filter_uncertain: output.filters_neutralized,
        })
    }
}
