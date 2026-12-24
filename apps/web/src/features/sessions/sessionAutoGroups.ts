/**
 * ADR0513: the session list's automatic groups. A row's group is, in order: its manual move
 * (catalog preferences), the deepest workspace root containing its directory, the Git
 * repository top level the Service found for it, or the directory itself.
 */
export const AUTO_GROUPS_KEY = "vibe-keeper.session-auto-groups.v1";
/** Directory → automatic group path, only for directories whose group differs from themselves. */
export type AutoGroups = Record<string, string>;
const MAX_ENTRIES = 4096;
const MAX_BYTES = 256 * 1024;

/** `/` and `\` are the same separator; paths with a drive letter compare without case. */
function comparable(path: string): string {
  const slashed = path.replace(/\\/g, "/");
  const trimmed = slashed.replace(/(?<=.)\/+$/, "");
  return /^[A-Za-z]:/.test(trimmed) ? trimmed.toLowerCase() : trimmed;
}

/** The deepest root that is `path` or one of its ancestors; `null` when none is. */
export function workspaceGroup(path: string, roots: readonly string[]): string | null {
  if (!path) return null;
  const target = comparable(path);
  let best: string | null = null;
  let length = -1;
  for (const root of roots) {
    const base = comparable(root);
    if (!base || base.length <= length) continue;
    const prefix = base.endsWith("/") ? base : `${base}/`;
    if (target === base || target.startsWith(prefix)) { best = root; length = base.length; }
  }
  return best;
}

export function autoGroupPath(path: string, roots: readonly string[], toplevels: ReadonlyMap<string, string | null>): string {
  if (!path) return path;
  return workspaceGroup(path, roots) ?? toplevels.get(path) ?? path;
}

/** Directories that still need a repository lookup: not inside a workspace root. */
export function pathsNeedingToplevel(paths: Iterable<string>, roots: readonly string[]): string[] {
  return [...new Set(paths)].filter(path => !!path && !workspaceGroup(path, roots));
}

const validGroups = (value: unknown): value is AutoGroups =>
  !!value && typeof value === "object" && !Array.isArray(value)
  && Object.keys(value).length <= MAX_ENTRIES
  && Object.entries(value).every(([key, group]) => key.length <= 8192 && typeof group === "string" && group.length <= 8192);

export function loadAutoGroups(storage: Pick<Storage, "getItem">): AutoGroups {
  try {
    const raw = storage.getItem(AUTO_GROUPS_KEY);
    if (!raw || raw.length > MAX_BYTES) return {};
    const value = JSON.parse(raw);
    return value?.version === 1 && validGroups(value.groups) ? value.groups : {};
  } catch { return {}; }
}

/** Shares the main window's groups with the mini window. Writes only when they changed. */
export function saveAutoGroups(storage: Pick<Storage, "getItem" | "setItem">, groups: AutoGroups): boolean {
  try {
    if (!validGroups(groups)) return false;
    const raw = JSON.stringify({ version: 1, groups });
    if (new TextEncoder().encode(raw).length > MAX_BYTES) return false;
    if (storage.getItem(AUTO_GROUPS_KEY) !== raw) storage.setItem(AUTO_GROUPS_KEY, raw);
    return true;
  } catch { return false; }
}
