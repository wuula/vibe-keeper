use crate::WorkspaceTarget;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitDiffRequest {
    pub target: WorkspaceTarget,
    pub relative_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GitChangedFile {
    pub path: String,
    pub status: String,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct GitDiff {
    pub root: PathBuf,
    pub files: Vec<GitChangedFile>,
    pub patch: String,
    pub truncated: bool,
}
impl std::fmt::Debug for GitDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitDiff")
            .field("files", &self.files.len())
            .field("patch", &"[REDACTED]")
            .field("truncated", &self.truncated)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------------------------
// ADR0453 (M11): Git workbench. Local main-window methods only; never part of the remote API.
// ---------------------------------------------------------------------------------------------

use crate::WorkspaceRootId;

/// Every local Git workbench method. The Desktop bridge forwards exactly these from the main
/// window, and a Service test checks each one is dispatched.
pub const GIT_METHODS: &[&str] = &[
    "git.repos",
    "git.meta_stamps",
    "git.status",
    "git.blob",
    "git.stage_paths",
    "git.unstage_paths",
    "git.discard",
    "git.commit",
    "git.refs",
    "git.branch",
    "git.log",
    "git.commit_detail",
    "git.history_action",
    "git.blame",
    "git.integrate",
    "git.merge_file",
    "git.stashes",
    "git.stash",
    "git.prompt.pending",
    "git.prompt.answer",
    "git.remotes",
    "git.remote.start",
    "git.remote.status",
    "git.remote.cancel",
    "git.toplevels",
];

/// ADR0513: at most this many session paths are resolved by one `git.toplevels` request.
pub const GIT_TOPLEVELS_MAX: usize = 256;

/// ADR0513: absolute session directories whose enclosing repository top levels are wanted, for
/// grouping the session list only. Read-only: the Service looks for `.git` in each path and its
/// ancestors, stopping at the user's home directory and the file system root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitToplevelsRequest {
    pub paths: Vec<String>,
}

/// One entry per requested path, in order; `None` when no repository encloses it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitToplevels {
    pub toplevels: Vec<Option<String>>,
}

/// At most this many repositories are listed for one workspace root.
pub const GIT_REPOS_MAX: usize = 32;
/// Nested repositories are discovered at most this many directory levels below the root.
pub const GIT_REPOS_MAX_DEPTH: usize = 3;
/// At most this many status entries are returned; the rest is reported as `truncated`.
pub const GIT_STATUS_MAX_ENTRIES: usize = 5000;

/// A repository addressed through a user-added workspace root (ADR0428), re-resolved on every
/// request. `repo` is the repository directory relative to the root (`/`-separated); `""` is the
/// root itself or the repository that contains the root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitRepoTarget {
    pub root_id: WorkspaceRootId,
    pub repo: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitReposRequest {
    pub root_id: WorkspaceRootId,
}

/// How a repository relates to the authorized root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GitRepoScope {
    /// The repository top level is the root or a directory inside it; writes are allowed.
    Inside,
    /// The root is the subdirectory `prefix` of a larger repository. Status is limited to
    /// `prefix` and repository-wide writes are refused (ADR0453 §6).
    ContainsRoot { prefix: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRepository {
    pub repo: String,
    /// Display name: the repository directory name.
    pub name: String,
    pub scope: GitRepoScope,
    /// `.git` is a file (linked worktree or submodule checkout).
    pub linked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRepos {
    pub repositories: Vec<GitRepository>,
    pub truncated: bool,
    /// Installed Git version (`2.54.0`), `None` when Git is unavailable.
    pub git_version: Option<String>,
    /// Git is at least 2.38 (ADR0453 §2); older versions disable dependent features.
    pub supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitTargetRequest {
    pub target: GitRepoTarget,
}

/// One opaque marker over the repository metadata files (HEAD, index, refs, reflog, operation
/// state); it changes whenever any of them does. Only file metadata is read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitMetaStamp {
    pub stamp: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GitHead {
    Branch {
        name: String,
        oid: String,
    },
    /// No commit yet on `name`.
    Unborn {
        name: String,
    },
    Detached {
        oid: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitOperationState {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Bisect,
}

/// One side of a status entry (index against HEAD, or worktree against index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitFileState {
    Unmodified,
    Modified,
    TypeChanged,
    Added,
    Deleted,
    Renamed,
    Copied,
    Untracked,
}

/// Unmerged entry kinds from `git status` (`DD`, `AU`, `UD`, `UA`, `DU`, `AA`, `UU`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitConflict {
    BothDeleted,
    AddedByUs,
    DeletedByThem,
    AddedByThem,
    DeletedByUs,
    BothAdded,
    BothModified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitStatusEntry {
    /// Path relative to the repository top level, `/`-separated.
    pub path: String,
    /// Source path of a staged rename or copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_path: Option<String>,
    pub index: GitFileState,
    pub worktree: GitFileState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<GitConflict>,
    /// The entry is a submodule.
    #[serde(skip_serializing_if = "is_false")]
    pub submodule: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference.
fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitUpstream {
    pub name: String,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitStatus {
    pub head: GitHead,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<GitUpstream>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<GitOperationState>,
    pub entries: Vec<GitStatusEntry>,
    pub truncated: bool,
    /// The repository configures clean/smudge filters, which background reads neutralize; listed
    /// changes may be stale until a user-triggered precise refresh (ADR0453 T02 note).
    pub filter_uncertain: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitWriteOutcome {
    Succeeded,
    Failed,
    /// Timed out or interrupted; the repository was re-read and nothing was retried.
    Unknown,
}

/// Largest blob returned by `git.blob`; larger files report `too_large` without content.
pub const GIT_BLOB_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Which stored version of a file to read (working-tree content uses `workspace.read_file`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitBlobSource {
    Head,
    /// The staged version (index stage 0).
    Index,
    /// A conflict stage: 1 base, 2 ours, 3 theirs.
    Stage {
        stage: u8,
    },
    /// A commit (full or abbreviated object id).
    Commit {
        oid: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitBlobRequest {
    pub target: GitRepoTarget,
    /// Path relative to the repository top level, `/`-separated.
    pub path: String,
    pub source: GitBlobSource,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitBlob {
    /// The file does not exist in that version.
    pub exists: bool,
    /// Blob object id; for the index it is the precondition of `git.stage_content`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oid: Option<String>,
    pub size: u64,
    pub binary: bool,
    pub too_large: bool,
    /// Present for existing, non-binary blobs within the size limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
}

impl std::fmt::Debug for GitBlob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitBlob")
            .field("exists", &self.exists)
            .field("size", &self.size)
            .field("binary", &self.binary)
            .field("too_large", &self.too_large)
            .finish_non_exhaustive()
    }
}

/// At most this many paths per staging request.
pub const GIT_PATHS_MAX: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitPathsRequest {
    pub target: GitRepoTarget,
    /// Repository-relative paths, `/`-separated.
    pub paths: Vec<String>,
}

/// Result of a Git write. `output` is the bounded Git/hook output shown to the user (never
/// stored). ADR0467: writes are not recorded and cannot be undone here.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitWriteResult {
    pub outcome: GitWriteOutcome,
    pub output: String,
}

impl std::fmt::Debug for GitWriteResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitWriteResult")
            .field("outcome", &self.outcome)
            .finish_non_exhaustive()
    }
}

/// Largest commit message accepted by `git.commit`.
pub const GIT_MESSAGE_MAX_BYTES: usize = 64 * 1024;

/// Commits the staged changes with the user's hooks and signing configuration (ADR0453 §3).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitCommitRequest {
    pub target: GitRepoTarget,
    /// Passed on standard input (`git commit -F -`), never on the command line.
    pub message: String,
}

impl std::fmt::Debug for GitCommitRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitCommitRequest")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// At most this many references are listed by `git.refs`.
pub const GIT_REFS_MAX: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitBranch {
    /// Short name (`main`, `origin/main`).
    pub name: String,
    pub oid: String,
    /// The checked-out branch.
    #[serde(skip_serializing_if = "is_false")]
    pub current: bool,
    /// Local branches only: the upstream and how far ahead/behind it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<GitUpstream>,
    /// Committer time of the tip, seconds since the epoch.
    pub time: i64,
    /// Subject line of the tip commit.
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRefs {
    pub local: Vec<GitBranch>,
    pub remote: Vec<GitBranch>,
    pub tags: Vec<GitBranch>,
    pub truncated: bool,
}

/// One branch or tag change (ADR0453 §2). Names are validated with `git check-ref-format`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitBranchAction {
    /// Switch to a local branch, or create a tracking branch for a remote one.
    Checkout {
        name: String,
        remote: bool,
    },
    /// `start` is a branch, tag or commit; `checkout` switches to the new branch.
    Create {
        name: String,
        start: Option<String>,
        checkout: bool,
    },
    Rename {
        from: String,
        to: String,
    },
    /// `force` deletes a branch that is not merged.
    Delete {
        name: String,
        force: bool,
    },
    /// Annotated when `message` is given.
    CreateTag {
        name: String,
        start: Option<String>,
        message: Option<String>,
    },
    DeleteTag {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitBranchRequest {
    pub target: GitRepoTarget,
    pub action: GitBranchAction,
}

/// Commits per `git.log` page.
pub const GIT_LOG_PAGE_MAX: u32 = 300;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitLogFilter {
    /// A branch, tag or commit to start from instead of all references.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Case-insensitive match on the commit message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Repository-relative path; `follow` tracks renames of a single file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub follow: bool,
    /// `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitLogRequest {
    pub target: GitRepoTarget,
    #[serde(default)]
    pub filter: GitLogFilter,
    /// Starting commits returned by the first page; pass them back to keep pages consistent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tips: Option<Vec<String>>,
    #[serde(default)]
    pub skip: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitLogCommit {
    pub oid: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Author time, seconds since the epoch.
    pub time: i64,
    /// Decorations such as `HEAD -> main`, `origin/main`, `tag: v1`.
    pub refs: Vec<String>,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitLog {
    pub commits: Vec<GitLogCommit>,
    pub tips: Vec<String>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitCommitDetailRequest {
    pub target: GitRepoTarget,
    pub oid: String,
    /// Compare against this commit instead of the first parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitChangedPath {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_path: Option<String>,
    /// `A`, `M`, `D`, `R`, `C` or `T`.
    pub status: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitCommitDetail {
    pub oid: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub author_time: i64,
    pub committer: String,
    pub committer_time: i64,
    /// Full message, bounded to 64 KiB.
    pub message: String,
    /// The commit the files are compared with (`None` for a root commit).
    pub base: Option<String>,
    pub files: Vec<GitChangedPath>,
    pub truncated: bool,
}

impl std::fmt::Debug for GitCommitDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitCommitDetail")
            .field("oid", &self.oid)
            .field("files", &self.files.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitResetMode {
    Soft,
    Mixed,
    /// Discards working-tree changes; a snapshot is recorded first (ADR0455).
    Hard,
}

/// Actions started from a commit in the Log (ADR0453 §5.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitHistoryAction {
    /// Detached checkout of a commit.
    Checkout {
        oid: String,
    },
    CherryPick {
        oid: String,
    },
    Revert {
        oid: String,
    },
    Reset {
        oid: String,
        mode: GitResetMode,
    },
    /// Merge a branch, tag or commit into the current branch.
    Merge {
        revision: String,
    },
    /// Rebase the current branch onto a branch, tag or commit.
    Rebase {
        onto: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitHistoryRequest {
    pub target: GitRepoTarget,
    pub action: GitHistoryAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitBlameRequest {
    pub target: GitRepoTarget,
    pub path: String,
    /// Blame this commit's version; the working-tree file when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

/// Consecutive lines (1-based `start`, `count`) last changed by `oid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitBlameHunk {
    pub start: u32,
    pub count: u32,
    pub oid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitBlameCommit {
    pub oid: String,
    pub author: String,
    pub time: i64,
    pub summary: String,
    /// Lines not committed yet (all-zero id).
    pub uncommitted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitBlame {
    pub hunks: Vec<GitBlameHunk>,
    pub commits: Vec<GitBlameCommit>,
    pub truncated: bool,
}

/// Steps of an operation that stopped (ADR0453 §5.7): conflicts are resolved file by file,
/// then the operation continues, is skipped (rebase/cherry-pick) or aborted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitIntegrateAction {
    Continue,
    Abort,
    Skip,
    /// Resolve with our side (`checkout --ours`) and stage.
    TakeOurs {
        paths: Vec<String>,
    },
    /// Resolve with their side (`checkout --theirs`) and stage.
    TakeTheirs {
        paths: Vec<String>,
    },
    /// Stage the working-tree content as resolved.
    MarkResolved {
        paths: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitIntegrateRequest {
    pub target: GitRepoTarget,
    pub action: GitIntegrateAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitMergeFileRequest {
    pub target: GitRepoTarget,
    pub path: String,
}

/// The three versions of a conflicted file and Git's own merge of them (ADR0454).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitMergeFile {
    /// Base (stage 1), ours (stage 2) and theirs (stage 3); `None` when that side has no file
    /// (added on one side, or deleted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ours_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theirs_base64: Option<String>,
    /// `git merge-file -p --diff3` output with `ours`/`base`/`theirs` labels, when both sides
    /// exist and are text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_base64: Option<String>,
    pub conflicts: u32,
    pub binary: bool,
    pub too_large: bool,
}

impl std::fmt::Debug for GitMergeFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitMergeFile")
            .field("conflicts", &self.conflicts)
            .field("binary", &self.binary)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitStashEntry {
    /// Position in the stash list (`stash@{index}`).
    pub index: u32,
    pub oid: String,
    pub time: i64,
    /// Git's description, e.g. `WIP on main: 1234567 subject` or `On main: message`.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitStashes {
    pub entries: Vec<GitStashEntry>,
}

/// Stash entries are addressed by index and checked against their commit id first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitStashAction {
    Save {
        message: Option<String>,
        include_untracked: bool,
    },
    Apply {
        index: u32,
        oid: String,
    },
    Pop {
        index: u32,
        oid: String,
    },
    Drop {
        index: u32,
        oid: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitStashRequest {
    pub target: GitRepoTarget,
    pub action: GitStashAction,
}

/// A question Git or ssh asked during a network operation (ADR0457 §1).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitPrompt {
    pub id: String,
    pub text: String,
    /// Passwords, passphrases and tokens are entered without echo.
    pub secret: bool,
}

impl std::fmt::Debug for GitPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitPrompt")
            .field("id", &self.id)
            .field("secret", &self.secret)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitPendingPrompt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<GitPrompt>,
}

/// `answer: None` cancels (Git then fails the operation).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitPromptAnswerRequest {
    pub target: GitRepoTarget,
    pub id: String,
    pub answer: Option<String>,
}

impl std::fmt::Debug for GitPromptAnswerRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitPromptAnswerRequest")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// From the `vibe-keeper` askpass helper only (CLI peer, one-time token of the operation).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitHelperAskpassRequest {
    pub token: String,
    pub prompt: String,
}

impl std::fmt::Debug for GitHelperAskpassRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHelperAskpassRequest")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitHelperAnswer {
    pub answer: Option<String>,
}

impl std::fmt::Debug for GitHelperAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHelperAnswer").finish_non_exhaustive()
    }
}

/// How `git pull` integrates the upstream; `config` follows `pull.rebase`/`pull.ff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitPullMode {
    Config,
    Rebase,
    Merge,
}

/// A network operation (ADR0457 §1). Remotes must be configured ones; branch names are
/// validated with `git check-ref-format`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitRemoteAction {
    /// `remote: None` fetches every remote.
    Fetch { remote: Option<String>, prune: bool },
    /// Pulls the upstream of the checked-out branch.
    Pull { mode: GitPullMode, autostash: bool },
    /// Force only as `--force-with-lease --force-if-includes`.
    Push {
        remote: String,
        branch: String,
        remote_branch: String,
        set_upstream: bool,
        force_with_lease: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitRemoteRequest {
    pub target: GitRepoTarget,
    pub action: GitRemoteAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRemoteStarted {
    pub op_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitRemoteCancelRequest {
    pub target: GitRepoTarget,
    pub op_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRemoteRunning {
    pub op_id: String,
    pub command: String,
    /// Latest progress lines (at most 50, credentials in URLs redacted).
    pub progress: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRemoteFinished {
    pub op_id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<GitWriteResult>,
    /// Set when the operation could not run (validation, Git unavailable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Ended by the user; the outcome is unknown and the repository is re-read.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cancelled: bool,
}

impl std::fmt::Debug for GitRemoteFinished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitRemoteFinished")
            .field("op_id", &self.op_id)
            .field("cancelled", &self.cancelled)
            .finish_non_exhaustive()
    }
}

/// The running or most recently finished network operation of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRemoteStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<GitRemoteRunning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<GitRemoteFinished>,
}

/// Configured remote names (URLs are not listed: they may carry credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRemotes {
    pub names: Vec<String>,
}
