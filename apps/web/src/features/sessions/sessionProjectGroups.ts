export type SessionProjectGroup<T> = { path: string; sessions: T[] };
export type SessionProjectPage<T> = SessionProjectGroup<T> & { total: number };

export function toggleCollapsedProject(paths: readonly string[], path: string): string[] {
  return paths.includes(path) ? paths.filter((value) => value !== path) : [...paths, path];
}

/** Preserve the Service's creation order, both within groups and at their first appearance. */
export function groupSessionsByProject<T>(sessions: readonly T[], projectPath: (session: T) => string | null | undefined): SessionProjectGroup<T>[] {
  const groups = new Map<string, SessionProjectGroup<T>>();
  for (const session of sessions) {
    const path = projectPath(session) ?? "";
    const group = groups.get(path);
    if (group) group.sessions.push(session);
    else groups.set(path, { path, sessions: [session] });
  }
  return [...groups.values()];
}

/** Paginate sessions, not projects, so a large project cannot exceed the card limit. */
export function pageSessionGroups<T>(groups: readonly SessionProjectGroup<T>[], start: number, pageSize: number): SessionProjectPage<T>[] {
  const visible: SessionProjectPage<T>[] = [];
  const end = start + pageSize;
  let offset = 0;
  for (const group of groups) {
    const next = offset + group.sessions.length;
    if (next > start && offset < end) {
      visible.push({
        path: group.path,
        total: group.sessions.length,
        sessions: group.sessions.slice(Math.max(0, start - offset), end - offset),
      });
    }
    offset = next;
    if (offset >= end) break;
  }
  return visible;
}
