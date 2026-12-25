import { isLocalFileRoot } from "../workspace/api";
import { EDITOR_GROUPS_MAX, type EditorGroups } from "./editorGroups";
import { FILE_TABS_MAX, fileTabKey, type FileTab } from "./fileTabs";
import { scratchIndex, scratchKey } from "./scratchTexts";

/**
 * ADR0447: the workbench's open file and scratch tabs, kept across restarts. Only locations and
 * grouping are stored (never contents or unsaved edits); every restored file is checked against
 * the current workspace roots and read again through the Service.
 */
export type SavedTab = { kind: "file"; rootId: string; rootPath: string; relative: string } | { kind: "scratch"; index: number };
export type SavedGroup = { tabs: SavedTab[]; active: number | null };
export type SavedWorkbenchTabs = { version: 1; groups: SavedGroup[]; focused: number; ratios: number[] };
export type TabsStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;

export const WORKBENCH_TABS_KEY = "vibe.workbench.tabs.v1";
const SCRATCH_TABS_MAX = 64;
const TEXT_MAX = 4096;

const text = (value: unknown): value is string => typeof value === "string" && value.length > 0 && value.length <= TEXT_MAX;
const relativePath = (value: unknown): value is string => text(value) && !value.startsWith("/") && !value.includes("\\") && !value.split("/").some(part => !part || part === "." || part === "..");

/** Records (session tabs) are not kept; groups left without a kept tab are dropped. */
export function serializeWorkbenchTabs(state: EditorGroups, files: readonly FileTab[]): SavedWorkbenchTabs {
  const byKey = new Map(files.map(file => [file.key, file]));
  const toSaved = (key: string): SavedTab | null => {
    const file = byKey.get(key);
    // ADR0583: files outside the roots are not brought back after a restart.
    if (file && isLocalFileRoot(file.rootId)) return null;
    if (file) return { kind: "file", rootId: file.rootId, rootPath: file.rootPath, relative: file.relative };
    const index = scratchIndex(key);
    return index === null ? null : { kind: "scratch", index };
  };
  const rows = state.groups.map((group, position) => {
    const kept = group.keys.map(key => ({ key, saved: toSaved(key) })).filter((row): row is { key: string; saved: SavedTab } => row.saved !== null);
    const active = kept.findIndex(row => row.key === group.active);
    return { id: group.id, ratio: state.ratios[position] ?? 0, group: { tabs: kept.map(row => row.saved), active: active < 0 ? (kept.length ? 0 : null) : active } };
  }).filter(row => row.group.tabs.length);
  const total = rows.reduce((sum, row) => sum + row.ratio, 0);
  const focused = Math.max(0, rows.findIndex(row => row.id === state.focused));
  return { version: 1, groups: rows.map(row => row.group), focused, ratios: rows.map(row => total > 0 ? row.ratio / total : 1 / rows.length) };
}

/** Strict reader for the stored value; anything unexpected is dropped rather than repaired. */
export function parseWorkbenchTabs(raw: unknown): SavedWorkbenchTabs | null {
  if (!raw || typeof raw !== "object") return null;
  const value = raw as { version?: unknown; groups?: unknown; focused?: unknown; ratios?: unknown };
  if (value.version !== 1 || !Array.isArray(value.groups) || value.groups.length > EDITOR_GROUPS_MAX) return null;
  let files = 0, scratches = 0;
  const seen = new Set<string>();
  const groups: SavedGroup[] = [];
  for (const candidate of value.groups as unknown[]) {
    const group = candidate as { tabs?: unknown; active?: unknown };
    if (!group || !Array.isArray(group.tabs)) return null;
    const tabs: SavedTab[] = [];
    for (const tab of group.tabs as unknown[]) {
      const row = tab as Record<string, unknown>;
      if (row?.kind === "file" && text(row.rootId) && text(row.rootPath) && relativePath(row.relative)) {
        const key = fileTabKey(row.rootId, row.relative);
        if (seen.has(key) || ++files > FILE_TABS_MAX) continue;
        seen.add(key); tabs.push({ kind: "file", rootId: row.rootId, rootPath: row.rootPath, relative: row.relative });
      } else if (row?.kind === "scratch" && Number.isInteger(row.index) && (row.index as number) >= 1 && (row.index as number) <= 1000) {
        const key = scratchKey(row.index as number);
        if (seen.has(key) || ++scratches > SCRATCH_TABS_MAX) continue;
        seen.add(key); tabs.push({ kind: "scratch", index: row.index as number });
      }
    }
    const active = Number.isInteger(group.active) && (group.active as number) >= 0 && (group.active as number) < tabs.length ? group.active as number : tabs.length ? 0 : null;
    if (tabs.length) groups.push({ tabs, active });
  }
  if (!groups.length) return null;
  const ratios = Array.isArray(value.ratios) && value.ratios.length === groups.length && value.ratios.every(ratio => typeof ratio === "number" && Number.isFinite(ratio) && ratio > 0)
    ? value.ratios as number[] : groups.map(() => 1 / groups.length);
  const total = ratios.reduce((sum, ratio) => sum + ratio, 0);
  const focused = Number.isInteger(value.focused) && (value.focused as number) >= 0 && (value.focused as number) < groups.length ? value.focused as number : 0;
  return { version: 1, groups, focused, ratios: ratios.map(ratio => ratio / total) };
}

export function loadWorkbenchTabs(storage: TabsStorage | null | undefined): SavedWorkbenchTabs | null {
  try { const raw = storage?.getItem(WORKBENCH_TABS_KEY); return raw ? parseWorkbenchTabs(JSON.parse(raw)) : null; } catch { return null; }
}
export function saveWorkbenchTabs(storage: TabsStorage | null | undefined, saved: SavedWorkbenchTabs) {
  try {
    if (!saved.groups.length) storage?.removeItem(WORKBENCH_TABS_KEY);
    else storage?.setItem(WORKBENCH_TABS_KEY, JSON.stringify(saved));
  } catch { /* optional persistence */ }
}

/**
 * Rebuilds groups from the saved value, keeping only tabs `keep` accepts (root still present,
 * scratch file still stored). New group ids come from `newGroupId`.
 */
export function restoreWorkbenchTabs(saved: SavedWorkbenchTabs, keep: (tab: SavedTab) => boolean, newGroupId: () => string, now: number): { groups: EditorGroups; files: FileTab[]; scratch: number[] } | null {
  const files: FileTab[] = [];
  const scratch: number[] = [];
  const rows: { id: string; keys: string[]; active: string | null; ratio: number; focused: boolean }[] = [];
  saved.groups.forEach((group, position) => {
    const keys: string[] = [];
    let active: string | null = null;
    group.tabs.forEach((tab, index) => {
      if (!keep(tab)) return;
      const key = tab.kind === "file" ? fileTabKey(tab.rootId, tab.relative) : scratchKey(tab.index);
      if (tab.kind === "file") files.push({ key, rootId: tab.rootId, rootPath: tab.rootPath, relative: tab.relative, name: tab.relative.split("/").pop() || tab.relative, touched: now - files.length });
      else scratch.push(tab.index);
      keys.push(key);
      if (index === group.active) active = key;
    });
    if (keys.length) rows.push({ id: newGroupId(), keys, active: active ?? keys[0], ratio: saved.ratios[position] ?? 0, focused: position === saved.focused });
  });
  if (!rows.length) return null;
  const total = rows.reduce((sum, row) => sum + row.ratio, 0);
  return {
    groups: { groups: rows.map(row => ({ id: row.id, keys: row.keys, active: row.active })), focused: (rows.find(row => row.focused) ?? rows[0]).id, ratios: rows.map(row => total > 0 ? row.ratio / total : 1 / rows.length) },
    files, scratch,
  };
}
