import type { SessionSummary, ToolKind } from "../../lib/model";
import { terminalTarget, type EmbeddedTerminal, type WorkspaceTarget } from "../workspace/api";

export type NewSessionPreset = { compatibilityHelp?: boolean; directory: string; tool?: ToolKind | null; configSource?: WorkspaceTarget; continuationSource?: import("./continuation").ContinuationSource;
  /** How the source was found (ADR0358): exact current association or terminal-title hint. */
  sourceOrigin?: "active" | "title";
  /** Display name of the selected source session, for confirmation only. */
  sourceName?: string;
  /** The embedded window this request started from; only it may be offered for closing. */
  originTerminal?: EmbeddedTerminal["terminal"];
  /** ADR0559: an external session being switched into a built-in terminal; context is carried by default. */
  externalSession?: boolean;
  /** ADR0541: only a folder picked in the workspace ("open in terminal"); there is no source terminal or session. */
  folderOnly?: boolean };
export type NewSessionRequest = { sequence: number; preset?: NewSessionPreset };
export function embeddedSessionPreset(entry: EmbeddedTerminal, sessions: SessionSummary[]): NewSessionPreset {
  const session = sessions.find(row => row.id === entry.linked_session_id && !row.stale && row.project === entry.terminal.working_directory);
  const active = sessions.find(row => row.id === entry.active_session_id && !row.stale && row.project === entry.terminal.working_directory);
  const foreground = active ? undefined : entry.foreground_tool;
  // ADR0358: a unique title match only selects which context to carry into a new window.
  const titled = active || (foreground && foreground !== "codex") ? undefined : sessions.find(row => row.id === entry.title_session_id && !row.stale && row.tool === "codex");
  const source = active ?? titled;
  const tool = session?.tool ?? source?.tool ?? entry.tool;
  // ADR0566: another tool now runs here without a session; the previous tool's session and config are not its source.
  if (foreground && foreground !== tool) return { directory: entry.terminal.working_directory, tool: foreground, originTerminal: entry.terminal };
  return { directory: titled?.project || entry.terminal.working_directory, tool, originTerminal: entry.terminal,
    ...(source ? { sourceOrigin: active ? "active" as const : "title" as const, sourceName: source.name, continuationSource: { runtime_generation: active && entry.integration?.route === "codex_post_prompt_v1" ? entry.integration.runtime_generation : null, session_id: source.id, terminal: { terminal_id: entry.terminal.terminal_id, host_generation: entry.terminal.host_generation } } } : {}),
    ...(tool ? { configSource: session && entry.integration?.route !== "codex_post_prompt_v1" ? { kind: "session" as const, session_id: session.id, expected_directory: session.project } : terminalTarget(entry.terminal) } : {}) };
}
const RECENT_DIRECTORIES = "vibe.session.recentDirectories";
const MAX_RECENT_DIRECTORIES = 20;

function validDirectory(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 32768 && !/[\u0000-\u001f\u007f]/u.test(value);
}

/** ADR0368: one folder, one entry — the macOS picker's trailing separator is not a different directory. */
export function normalizeRecentDirectory(directory: string): string {
  const trimmed = directory.replace(/[\\/]+$/u, "");
  return !trimmed || /^[A-Za-z]:$/u.test(trimmed) ? directory.slice(0, trimmed.length + 1) : trimmed;
}

/** Merge local history with the Service's canonical recent list without listing a folder twice. */
export function mergeRecentDirectories(...lists: readonly (readonly string[])[]): string[] {
  return [...new Set(lists.flat().filter(validDirectory).map(normalizeRecentDirectory))].slice(0, MAX_RECENT_DIRECTORIES);
}

export function readRecentDirectories(storage?: Pick<Storage, "getItem">): string[] {
  try {
    const value: unknown = JSON.parse((storage ?? localStorage).getItem(RECENT_DIRECTORIES) ?? "[]");
    return Array.isArray(value) ? mergeRecentDirectories(value) : [];
  } catch { return []; }
}

export function rememberDirectory(selected: string, storage?: Pick<Storage, "getItem" | "setItem">): string[] {
  const previous = readRecentDirectories(storage);
  if (!validDirectory(selected)) return previous;
  const directory = normalizeRecentDirectory(selected);
  const next = [directory, ...previous.filter(path => path !== directory)].slice(0, MAX_RECENT_DIRECTORIES);
  try { (storage ?? localStorage).setItem(RECENT_DIRECTORIES, JSON.stringify(next)); } catch {}
  return next;
}

export function clearRecentDirectories(storage?: Pick<Storage, "removeItem">): void {
  try { (storage ?? localStorage).removeItem(RECENT_DIRECTORIES); } catch {}
}

export function removeRecentDirectory(directory: string, storage?: Pick<Storage, "getItem" | "setItem" | "removeItem">): string[] {
  const next = readRecentDirectories(storage).filter(path => path !== directory);
  try {
    const target = storage ?? localStorage;
    if (next.length) target.setItem(RECENT_DIRECTORIES, JSON.stringify(next));
    else target.removeItem(RECENT_DIRECTORIES);
  } catch {}
  return next;
}
