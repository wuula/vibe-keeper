import { invoke } from "@tauri-apps/api/core";

/** ADR0453: Git workbench types, mirroring `vibe_protocol` (`git_workspace.rs`). */
export type GitRepoTarget = { root_id: string; repo: string };
export type GitRepoScope = { kind: "inside" } | { kind: "contains_root"; prefix: string };
export type GitRepository = { repo: string; name: string; scope: GitRepoScope; linked: boolean };
export type GitRepos = { repositories: GitRepository[]; truncated: boolean; git_version: string | null; supported: boolean };
export type GitHead = { kind: "branch"; name: string; oid: string } | { kind: "unborn"; name: string } | { kind: "detached"; oid: string };
export type GitOperationState = "merge" | "rebase" | "cherry_pick" | "revert" | "bisect";
export type GitFileState = "unmodified" | "modified" | "type_changed" | "added" | "deleted" | "renamed" | "copied" | "untracked";
export type GitConflict = "both_deleted" | "added_by_us" | "deleted_by_them" | "added_by_them" | "deleted_by_us" | "both_added" | "both_modified";
export type GitStatusEntry = { path: string; original_path?: string; index: GitFileState; worktree: GitFileState; conflict?: GitConflict; submodule?: boolean };
export type GitStatus = { head: GitHead; upstream?: { name: string; ahead: number; behind: number }; operation?: GitOperationState; entries: GitStatusEntry[]; truncated: boolean; filter_uncertain: boolean };

/** Every Git method goes through one main-window bridge command with an allow-list. */
const call = <T>(method: string, params: unknown) => invoke<T>("git_invoke", { method, params });

export const gitRepos = (rootId: string) => call<GitRepos>("git.repos", { root_id: rootId });
export const gitMetaStamp = (target: GitRepoTarget) => call<{ stamp: string }>("git.meta_stamps", { target });
export const gitStatus = (target: GitRepoTarget) => call<GitStatus>("git.status", { target });
/** ADR0513: repository top level enclosing each absolute directory (same order), for session groups. */
export const gitToplevels = (paths: string[]) => call<{ toplevels: (string | null)[] } | null>("git.toplevels", { paths });

export const repoKey = (target: GitRepoTarget) => `${target.root_id}:${target.repo}`;
export const shortOid = (oid: string) => oid.slice(0, 7);

export type GitBlobSource = { kind: "head" } | { kind: "index" } | { kind: "stage"; stage: 1 | 2 | 3 } | { kind: "commit"; oid: string };
export type GitBlob = { exists: boolean; oid?: string; size: number; binary: boolean; too_large: boolean; content_base64?: string };
export const gitBlob = (target: GitRepoTarget, path: string, source: GitBlobSource) => call<GitBlob>("git.blob", { target, path, source });

/** ADR0453/ADR0467: user-triggered writes (not recorded, no undo). `output` is Git's bounded output, shown only. */
export type GitWriteResult = { outcome: "succeeded" | "failed" | "unknown"; output: string };
export const gitStagePaths = (target: GitRepoTarget, paths: string[]) => call<GitWriteResult>("git.stage_paths", { target, paths });
export const gitUnstagePaths = (target: GitRepoTarget, paths: string[]) => call<GitWriteResult>("git.unstage_paths", { target, paths });
/** Roll files back to HEAD after confirmation; new and untracked files go to the Trash (ADR0467: no undo). */
export const gitDiscard = (target: GitRepoTarget, paths: string[]) => call<GitWriteResult>("git.discard", { target, paths });

export type GitBranch = { name: string; oid: string; current?: boolean; upstream?: { name: string; ahead: number; behind: number }; time: number; subject: string };
export type GitRefs = { local: GitBranch[]; remote: GitBranch[]; tags: GitBranch[]; truncated: boolean };
export type GitBranchAction =
  | { kind: "checkout"; name: string; remote: boolean }
  | { kind: "create"; name: string; start: string | null; checkout: boolean }
  | { kind: "rename"; from: string; to: string }
  | { kind: "delete"; name: string; force: boolean }
  | { kind: "create_tag"; name: string; start: string | null; message: string | null }
  | { kind: "delete_tag"; name: string };
export const gitRefs = (target: GitRepoTarget) => call<GitRefs>("git.refs", { target });
export const gitBranch = (target: GitRepoTarget, action: GitBranchAction) => call<GitWriteResult>("git.branch", { target, action });
/** ADR0453 §3: commits the index; the message travels on standard input. */
export const gitCommit = (target: GitRepoTarget, message: string) => call<GitWriteResult>("git.commit", { target, message });

/** ADR0453 §5.10: paged history. Pass `tips` from the first page back to keep pages consistent. */
export type GitLogFilter = { revision?: string; author?: string; text?: string; path?: string; follow?: boolean; since?: string };
export type GitLogCommit = { oid: string; parents: string[]; author: string; email: string; time: number; refs: string[]; subject: string };
export type GitLogPage = { commits: GitLogCommit[]; tips: string[]; has_more: boolean };
export const GIT_LOG_PAGE = 300;
export const gitLog = (target: GitRepoTarget, filter: GitLogFilter, tips: string[] | null, skip: number, limit = GIT_LOG_PAGE) =>
  call<GitLogPage>("git.log", { target, filter, ...(tips ? { tips } : {}), skip, limit });

export type GitChangedPath = { path: string; original_path?: string; status: string };
export type GitCommitDetail = { oid: string; parents: string[]; author: string; email: string; author_time: number; committer: string; committer_time: number; message: string; base: string | null; files: GitChangedPath[]; truncated: boolean };
export const gitCommitDetail = (target: GitRepoTarget, oid: string, base?: string) => call<GitCommitDetail>("git.commit_detail", { target, oid, ...(base ? { base } : {}) });

export type GitHistoryAction =
  | { kind: "checkout"; oid: string }
  | { kind: "cherry_pick"; oid: string }
  | { kind: "revert"; oid: string }
  | { kind: "reset"; oid: string; mode: "soft" | "mixed" | "hard" }
  | { kind: "merge"; revision: string }
  | { kind: "rebase"; onto: string };
export const gitHistoryAction = (target: GitRepoTarget, action: GitHistoryAction) => call<GitWriteResult>("git.history_action", { target, action });

export type GitBlame = { hunks: { start: number; count: number; oid: string }[]; commits: { oid: string; author: string; time: number; summary: string; uncommitted: boolean }[]; truncated: boolean };
export const gitBlame = (target: GitRepoTarget, path: string, revision?: string) => call<GitBlame>("git.blame", { target, path, ...(revision ? { revision } : {}) });

export type GitIntegrateAction = { kind: "continue" } | { kind: "abort" } | { kind: "skip" } | { kind: "take_ours"; paths: string[] } | { kind: "take_theirs"; paths: string[] } | { kind: "mark_resolved"; paths: string[] };
export const gitIntegrate = (target: GitRepoTarget, action: GitIntegrateAction) => call<GitWriteResult>("git.integrate", { target, action });

export type GitMergeFile = { base_base64?: string; ours_base64?: string; theirs_base64?: string; merged_base64?: string; conflicts: number; binary: boolean; too_large: boolean };
export const gitMergeFile = (target: GitRepoTarget, path: string) => call<GitMergeFile>("git.merge_file", { target, path });

export type GitStashEntry = { index: number; oid: string; time: number; message: string };
export type GitStashAction =
  | { kind: "save"; message: string | null; include_untracked: boolean }
  | { kind: "apply"; index: number; oid: string }
  | { kind: "pop"; index: number; oid: string }
  | { kind: "drop"; index: number; oid: string };
export const gitStashes = (target: GitRepoTarget) => call<{ entries: GitStashEntry[] }>("git.stashes", { target });
export const gitStash = (target: GitRepoTarget, action: GitStashAction) => call<GitWriteResult>("git.stash", { target, action });


/** ADR0457 §1: a question Git/ssh asked during a network operation; answers are never stored. */
export type GitPrompt = { id: string; text: string; secret: boolean };
export const gitPromptPending = (target: GitRepoTarget) => call<{ prompt?: GitPrompt }>("git.prompt.pending", { target });
export const gitPromptAnswer = (target: GitRepoTarget, id: string, answer: string | null) =>
  call<{ accepted: boolean }>("git.prompt.answer", { target, id, answer });

/** M11-T23 / ADR0457: fetch, pull and push run in the Service; the view polls their progress. */
export type GitRemoteAction =
  | { kind: "fetch"; remote: string | null; prune: boolean }
  | { kind: "pull"; mode: "config" | "rebase" | "merge"; autostash: boolean }
  | { kind: "push"; remote: string; branch: string; remote_branch: string; set_upstream: boolean; force_with_lease: boolean };
export type GitRemoteRunning = { op_id: string; command: string; progress: string[] };
export type GitRemoteFinished = { op_id: string; command: string; result?: GitWriteResult; error?: string; cancelled?: boolean };
export const gitRemotes = (target: GitRepoTarget) => call<{ names: string[] }>("git.remotes", { target });
export const gitRemoteStart = (target: GitRepoTarget, action: GitRemoteAction) => call<{ op_id: string }>("git.remote.start", { target, action });
export const gitRemoteStatus = (target: GitRepoTarget) => call<{ running?: GitRemoteRunning; finished?: GitRemoteFinished }>("git.remote.status", { target });
export const gitRemoteCancel = (target: GitRepoTarget, opId: string) => call<{ cancelled: boolean }>("git.remote.cancel", { target, op_id: opId });

