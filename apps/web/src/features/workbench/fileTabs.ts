import type { LoadedFile } from "../workspace/api";

/** ADR0429/ADR0433: a workspace file opened in the workbench tab area (always a regular tab). */
export type FileTab = { key: string; rootId: string; rootPath: string; relative: string; name: string; touched: number };
export type FileTabRequest = { rootId: string; rootPath: string; relative: string };

export const FILE_TABS_MAX = 32;
export const FILE_CONTENT_MAX_BYTES = 16 * 1024 * 1024;

export const fileTabKey = (rootId: string, relative: string) => `file:${rootId}:${relative}`;

/**
 * Opens or touches a file tab. Beyond the limit the least recently used other tab closes; tabs
 * with unsaved edits (`keep`) are never closed to make room.
 */
export function openFileTab(tabs: FileTab[], request: FileTabRequest, now: number, keep: ReadonlySet<string> = new Set()): FileTab[] {
  const key = fileTabKey(request.rootId, request.relative);
  const name = request.relative.split("/").pop() || request.relative;
  let next = tabs.some(tab => tab.key === key)
    ? tabs.map(tab => tab.key === key ? { ...tab, touched: now } : tab)
    : [...tabs, { key, rootId: request.rootId, rootPath: request.rootPath, relative: request.relative, name, touched: now }];
  while (next.length > FILE_TABS_MAX) {
    const candidates = next.filter(tab => tab.key !== key && !keep.has(tab.key));
    if (!candidates.length) break;
    const oldest = candidates.reduce((a, b) => (b.touched < a.touched ? b : a));
    next = next.filter(tab => tab.key !== oldest.key);
  }
  return next;
}

/** In-memory content of open file tabs, bounded in total and dropped when a tab closes. */
const contents = new Map<string, LoadedFile>();
export const cachedFileContent = (key: string) => contents.get(key);
export function storeFileContent(key: string, file: LoadedFile): boolean {
  const others = [...contents].filter(([cached]) => cached !== key).reduce((total, [, value]) => total + value.bytes, 0);
  if (others + file.bytes > FILE_CONTENT_MAX_BYTES) return false;
  contents.set(key, file);
  return true;
}
/** Closing a tab drops its content and draft; an editor unmounting afterwards cannot revive it. */
export const dropFileContent = (key: string) => { contents.delete(key); drafts.delete(key); revealed.delete(key); closed.add(key); };
export const markFileOpen = (key: string) => { closed.delete(key); };

/** ADR0431: unsaved editor text kept while its tab is not the active one. */
const drafts = new Map<string, string>();
const closed = new Set<string>();
export const fileDraft = (key: string) => drafts.get(key);
export const keepFileDraft = (key: string, text: string | null) => {
  if (text === null) drafts.delete(key);
  else if (!closed.has(key)) drafts.set(key, text);
};

/** ADR0442: current editor text of mounted file tabs, for "Save As…" from the system menu. */
const liveTexts = new Map<string, () => string>();
export const registerLiveText = (key: string, read: () => string) => { liveTexts.set(key, read); return () => { if (liveTexts.get(key) === read) liveTexts.delete(key); }; };
/** Live editor text, else the kept draft, else the loaded text; null for non-text files. */
export function fileTextForSaveAs(key: string): string | null {
  const live = liveTexts.get(key);
  if (live) return live();
  const draft = drafts.get(key);
  if (draft !== undefined) return draft;
  const loaded = contents.get(key);
  return loaded?.kind === "text" ? loaded.text : null;
}

/** ADR0446: last terminal-link position each tab has shown, so a remount never jumps again. */
const revealed = new Map<string, number>();
export const revealShown = (key: string, token: number) => revealed.get(key) === token;
export const markRevealShown = (key: string, token: number) => { revealed.set(key, token); };
