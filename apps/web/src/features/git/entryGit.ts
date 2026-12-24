import { gitDiscard, gitStagePaths, gitStatus, gitUnstagePaths, type GitRepoTarget, type GitRepository, type GitStatusEntry, type GitWriteResult } from "./api";
import { rootRepositories } from "./fileRepo";

/**
 * ADR0466 (M11-T40): Git actions on a file-tree entry or an open file, like IDEA's Git context menu.
 * `path` is repository-relative; `""` means the whole repository (the entry is the repository root).
 */
export type GitEntry = { target: GitRepoTarget; repository: GitRepository; path: string };
export type GitEntryWrite = "stage" | "unstage" | "rollback";

/** The deepest repository containing a root-relative entry; the entry may be the repository root. */
export function repoForEntry(repositories: readonly GitRepository[], relative: string): { repository: GitRepository; path: string } | null {
  let best: { repository: GitRepository; path: string } | null = null;
  for (const repository of repositories) {
    if (repository.repo) {
      if (relative !== repository.repo && !relative.startsWith(`${repository.repo}/`)) continue;
      if (best && best.repository.repo.length >= repository.repo.length) continue;
      best = { repository, path: relative === repository.repo ? "" : relative.slice(repository.repo.length + 1) };
    } else if (!best) {
      const prefix = repository.scope.kind === "contains_root" ? repository.scope.prefix : "";
      best = { repository, path: [prefix, relative].filter(Boolean).join("/") };
    }
  }
  return best;
}

export async function locateEntry(rootId: string, relative: string): Promise<GitEntry | null> {
  const found = repoForEntry(await rootRepositories(rootId), relative);
  return found ? { target: { root_id: rootId, repo: found.repository.repo }, ...found } : null;
}

const under = (path: string, candidate: string) => !path || candidate === path || candidate.startsWith(`${path}/`);

/**
 * Status paths a write touches below `path`: stage takes working-tree changes (including untracked),
 * unstage takes index changes, rollback takes any change. Conflicts and submodules are left to the Git view.
 */
export function entryWritePaths(entries: readonly GitStatusEntry[], path: string, kind: GitEntryWrite): string[] {
  const paths: string[] = [];
  for (const entry of entries) {
    if (entry.conflict || entry.submodule) continue;
    if (!under(path, entry.path) && !(entry.original_path && under(path, entry.original_path))) continue;
    const wanted = kind === "stage" ? entry.worktree !== "unmodified"
      : kind === "unstage" ? entry.index !== "unmodified"
      : entry.worktree !== "unmodified" || entry.index !== "unmodified";
    if (!wanted) continue;
    paths.push(entry.path);
    if (entry.original_path) paths.push(entry.original_path);
  }
  return [...new Set(paths)];
}

/** Runs one write for the entry; `null` result means there was nothing to do. */
export async function runEntryWrite(entry: GitEntry, kind: GitEntryWrite): Promise<{ result: GitWriteResult | null; count: number }> {
  const status = await gitStatus(entry.target);
  const paths = entryWritePaths(status.entries, entry.path, kind);
  if (!paths.length) return { result: null, count: 0 };
  const write = kind === "stage" ? gitStagePaths : kind === "unstage" ? gitUnstagePaths : gitDiscard;
  return { result: await write(entry.target, paths), count: paths.length };
}
