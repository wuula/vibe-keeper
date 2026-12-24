import type { GitLogFilter } from "./api";

/**
 * ADR0453 §5.10: a Log tab's filters and selection survive switching tabs (only the active tab
 * of a group is mounted). Small module so the page can forget a tab without loading the Log.
 */
export type LogMemory = { draft: GitLogFilter; filter: GitLogFilter; selected: string | null };
const remembered = new Map<string, LogMemory>();
export const recallLogTab = (key: string) => remembered.get(key);
export const rememberLogTab = (key: string, memory: LogMemory) => { remembered.set(key, memory); };
export const forgetLogTab = (key: string) => { remembered.delete(key); };
