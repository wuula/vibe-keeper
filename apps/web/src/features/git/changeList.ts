import type { GitRepoScope, GitStatusEntry } from "./api";

/** ADR0453 §4: the checkbox shows (and from T09 sets) the index state. ADR0473: within each
 *  section the files are listed flat, IDEA style (file name, then its folder in grey). */
export type ChangeSection = "conflicts" | "changes" | "untracked";
export type StageState = "staged" | "partial" | "unstaged";
export type ChangeRow =
  | { kind: "section"; section: ChangeSection; count: number; collapsed: boolean }
  | { kind: "file"; section: ChangeSection; entry: GitStatusEntry; name: string; folder: string; letter: string; stage: StageState };

const byName = (a: string, b: string) => a.localeCompare(b);

export const SECTION_ORDER: ChangeSection[] = ["conflicts", "changes", "untracked"];

export function sectionOf(entry: GitStatusEntry): ChangeSection {
  if (entry.conflict) return "conflicts";
  if (entry.worktree === "untracked") return "untracked";
  return "changes";
}

export function stageState(entry: GitStatusEntry): StageState {
  if (entry.conflict || entry.worktree === "untracked") return "unstaged";
  const staged = entry.index !== "unmodified";
  const unstaged = entry.worktree !== "unmodified";
  return staged && unstaged ? "partial" : staged ? "staged" : "unstaged";
}

/** Single-letter badge: conflict `!`, untracked `U`, otherwise the most significant change. */
export function statusLetter(entry: GitStatusEntry): string {
  if (entry.conflict) return "!";
  if (entry.worktree === "untracked") return "U";
  const states = [entry.index, entry.worktree];
  if (states.includes("deleted")) return "D";
  if (entry.index === "added") return "A";
  if (states.includes("renamed")) return "R";
  if (states.includes("copied")) return "C";
  if (states.includes("type_changed")) return "T";
  return "M";
}

export function splitPath(path: string) {
  const slash = path.lastIndexOf("/");
  return { name: path.slice(slash + 1), folder: slash > 0 ? path.slice(0, slash) : "" };
}

/** `collapsed` holds section names. Files are sorted by name, then by folder (ADR0473). */
export function changeRows(entries: GitStatusEntry[], collapsed: ReadonlySet<string> = new Set()): ChangeRow[] {
  const grouped = new Map<ChangeSection, GitStatusEntry[]>(SECTION_ORDER.map(section => [section, []]));
  for (const entry of entries) grouped.get(sectionOf(entry))!.push(entry);
  const rows: ChangeRow[] = [];
  for (const section of SECTION_ORDER) {
    const list = grouped.get(section)!;
    if (!list.length) continue;
    const isCollapsed = collapsed.has(section);
    rows.push({ kind: "section", section, count: list.length, collapsed: isCollapsed });
    if (isCollapsed) continue;
    const files = list.map(entry => ({ entry, ...splitPath(entry.path) }))
      .sort((a, b) => byName(a.name, b.name) || byName(a.folder, b.folder));
    for (const { entry, name, folder } of files)
      rows.push({ kind: "file", section, entry, name, folder, letter: statusLetter(entry), stage: stageState(entry) });
  }
  return rows;
}

/** Path below the workspace root for a repository-relative path, or `null` outside the root. */
export function rootRelative(repo: string, scope: GitRepoScope, path: string): string | null {
  if (scope.kind === "contains_root") {
    const prefix = `${scope.prefix}/`;
    return path.startsWith(prefix) ? path.slice(prefix.length) : null;
  }
  return repo ? `${repo}/${path}` : path;
}

/** Rows visible in a fixed-height list: `[start, end)` with `overscan` extra rows each side. */
export function visibleRange(count: number, rowHeight: number, scrollTop: number, viewport: number, overscan = 8) {
  const start = Math.max(0, Math.floor(scrollTop / rowHeight) - overscan);
  const end = Math.min(count, Math.ceil((scrollTop + viewport) / rowHeight) + overscan);
  return { start, end: Math.max(start, end) };
}
