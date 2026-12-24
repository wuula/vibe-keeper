import { gitRepos, type GitRepoTarget, type GitRepository } from "./api";

/** ADR0453 §7: which repository (and repository path) a workspace file belongs to. */
export type FileRepo = { target: GitRepoTarget; repository: GitRepository; path: string };

/** The deepest repository containing `relative` (a root-relative, `/`-separated path). */
export function repoForFile(repositories: readonly GitRepository[], relative: string): { repository: GitRepository; path: string } | null {
  let best: { repository: GitRepository; path: string } | null = null;
  for (const repository of repositories) {
    if (repository.repo) {
      const prefix = `${repository.repo}/`;
      if (!relative.startsWith(prefix)) continue;
      if (best && best.repository.repo.length >= repository.repo.length) continue;
      best = { repository, path: relative.slice(prefix.length) };
    } else if (!best) {
      best = { repository, path: repository.scope.kind === "contains_root" ? `${repository.scope.prefix}/${relative}` : relative };
    }
  }
  return best && best.path ? best : null;
}

const CACHE_MS = 30_000;
const cache = new Map<string, { at: number; repositories: Promise<GitRepository[]> }>();

/** Repositories of a root, cached briefly so opening files does not list them repeatedly. */
export function rootRepositories(rootId: string, now = Date.now()): Promise<GitRepository[]> {
  const cached = cache.get(rootId);
  if (cached && now - cached.at < CACHE_MS) return cached.repositories;
  const repositories = gitRepos(rootId).then(result => result.supported || result.git_version ? result.repositories : []);
  cache.set(rootId, { at: now, repositories });
  repositories.catch(() => { if (cache.get(rootId)?.repositories === repositories) cache.delete(rootId); });
  return repositories;
}

export async function locateFile(rootId: string, relative: string): Promise<FileRepo | null> {
  const found = repoForFile(await rootRepositories(rootId), relative);
  return found ? { target: { root_id: rootId, repo: found.repository.repo }, ...found } : null;
}

export function forgetRepositories() { cache.clear(); }
