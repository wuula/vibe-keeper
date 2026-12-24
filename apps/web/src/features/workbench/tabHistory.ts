import type { EditorGroups } from "./editorGroups";

/**
 * ADR0452: page-memory tab history. Closed file and scratch tabs can be reopened (⌘⇧T) at their
 * former group and position; the most-recently-used order drives ⌃Tab switching.
 */
export const CLOSED_TABS_MAX = 20;
export type ClosedTab = ({ kind: "file"; rootId: string; rootPath: string; relative: string } | { kind: "scratch"; index: number })
  & { key: string; groupId: string; position: number };

/** Adds tabs closed together (in closing order) to the front; a reopened key is never listed twice. */
export function rememberClosed(stack: readonly ClosedTab[], closed: readonly ClosedTab[], max = CLOSED_TABS_MAX): ClosedTab[] {
  const keys = new Set(closed.map(row => row.key));
  return [...[...closed].reverse(), ...stack.filter(row => !keys.has(row.key))].slice(0, max);
}

/** Moves `key` to the front of the most-recently-used order and drops keys that are no longer open. */
export function touchRecent(order: readonly string[], key: string | null, open: readonly string[]): string[] {
  const present = new Set(open);
  const kept = order.filter(row => row !== key && present.has(row));
  // Open tabs never activated yet go last, in strip order.
  const missing = open.filter(row => row !== key && !kept.includes(row));
  return [...(key && present.has(key) ? [key] : []), ...kept, ...missing];
}

/** Next index of the ⌃Tab switcher; the first press starts on the previous tab (or the last with ⇧). */
export function switcherIndex(length: number, current: number | null, backwards: boolean): number {
  if (length < 1) return 0;
  if (current === null) return backwards ? length - 1 : Math.min(1, length - 1);
  return (current + (backwards ? -1 : 1) + length) % length;
}

/** Tabs to the right of `key` in its group. */
export function keysToRight(groups: EditorGroups, key: string): string[] {
  const group = groups.groups.find(row => row.keys.includes(key));
  return group ? group.keys.slice(group.keys.indexOf(key) + 1) : [];
}

/** Tabs of a group that close without losing anything: not dirty and not scratch texts. */
export function savedKeys(groups: EditorGroups, groupId: string, dirty: ReadonlySet<string>, isScratch: (key: string) => boolean): string[] {
  return (groups.groups.find(row => row.id === groupId)?.keys ?? []).filter(key => !dirty.has(key) && !isScratch(key));
}
