import { invoke } from "@tauri-apps/api/core";
import { notifyWorkspaceChanged } from "./changeEvents";
import type { ToolKind } from "../../lib/model";
import type { LaunchRequest, ShellLaunchRequest } from "../projects/projects";

export type TerminalSummary = {
  terminal_id: string; host_generation: string; display_name: string; working_directory: string;
  command: string; connected: boolean; state: "creating" | "running" | "ended" | "unknown"; revision: number; process_id?: number;
};
export type EmbeddedTerminal = {
  current_model_config?: import("../model-configs/modelConfigs").ModelConfigSummary | null;
  terminal: TerminalSummary; tool: ToolKind | null; context_session_id: string | null; linked_session_id?: string | null;
  shell_first?: boolean; active_session_id?: string | null; associated_session_ids?: string[];
  /** ADR0358: context-source hint from the terminal title; never a current-session grant. */
  title_session_id?: string | null;
  /** ADR0566: AI tool now in the foreground, possibly without a session yet; display only. */
  foreground_tool?: ToolKind | null;
  integration?: TerminalIntegration;
};
export type UuidTarget = { session_id: string; terminal_id: string; host_generation: string; runtime_generation: string };
export type UuidActionContext = UuidTarget & { native_turn_id: string | null; expected_revision: number };
export type TerminalIntegration = { route: "legacy" } | {
  route: "codex_post_prompt_v1"; runtime_generation: string;
  capabilities: { recent_observation: boolean; origin_history: boolean; uuid_actions: boolean };
  recent?: { session_id: string; runtime_generation: string; sequence: number; observed_at_ms: number };
  origins?: { session_id: string; runtime_generation: string }[];
};
export const uuidContext = (target: UuidTarget) => invoke<UuidActionContext>("uuid_context", { target });
export const validateUuidTarget = (target: UuidTarget) => invoke("uuid_validate", { target });
export type ExternalTerminal = {
  id: string; tool: ToolKind; working_directory?: string | null; linked_session_id?: string | null;
};
export type WorkspaceList = { terminals: EmbeddedTerminal[]; external_terminals?: ExternalTerminal[] | null };
export type WorkspaceTarget = { kind: "session"; session_id: string; expected_directory: string } | { kind: "terminal"; terminal_id: string; host_generation: string } | { kind: "root"; root_id: string } | { kind: "local_file"; directory: string };
/** ADR0428: a user-added workspace root; the path is only shown locally. */
/** ADR0440: `scratch` marks the built-in, pinned and non-removable scratch folder. */
export type WorkspaceRoot = { id: string; path: string; added_at_ms: number; available: boolean; scratch?: boolean };
export type WorkspaceRoots = { roots: WorkspaceRoot[]; revision: number };
export type WorkspaceRootAddResult = { root: WorkspaceRoot; added: boolean; roots: WorkspaceRoots };
export type WorkspaceOperation = { operation_id: string; state: "pending" | "opened" | "failed" | "outcome_unknown" | "not_found"; terminal: EmbeddedTerminal | null; error?: string | null };
export type FileEntry = { name: string; relative_path: string; directory: boolean; openable: boolean };
export type DirectoryEntries = { entries: FileEntry[]; truncated: boolean; has_more: boolean; snapshot_id?: string };
export type TerminalOutput = { terminal: TerminalSummary; output: { from_sequence: number; to_sequence: number; text: string; gap_before: boolean; /** ADR0565: modes in effect at a gap; absent from older Hosts. */ restore?: string; /** ADR0590: the grid this text was produced for; absent from older Hosts. */ grid?: { rows: number; columns: number }; ended: boolean } };
export type WorkspaceHostStatus = { foreground: "unknown" | "tool" | "shell"; input_ready?: boolean; tool_exit_count: number; foreground_sequence: number };
export type WorkspaceStatus = { terminal_id: string; host_generation: string; shell_first: boolean; host: WorkspaceHostStatus | null };

export const terminalTarget = (terminal: TerminalSummary): WorkspaceTarget => ({ kind: "terminal", terminal_id: terminal.terminal_id, host_generation: terminal.host_generation });
export const terminalKey = (terminal: TerminalSummary) => `${terminal.terminal_id}:${terminal.host_generation}`;
export async function listEmbedded(): Promise<EmbeddedTerminal[]> {
  return (await listWorkspace()).terminals;
}
export async function listWorkspace(): Promise<WorkspaceList> {
  const result = await invoke<WorkspaceList>("workspace_list");
  if (!result || !Array.isArray(result.terminals)) throw new Error("unsupported workspace");
  const external = result.external_terminals;
  return { terminals: result.terminals, external_terminals: Array.isArray(external) && external.every(entry => entry && typeof entry.id === "string" && entry.id.length > 0 && entry.tool === "codex" && (entry.working_directory == null || typeof entry.working_directory === "string") && (entry.linked_session_id == null || typeof entry.linked_session_id === "string")) ? external : null };
}
export const launchEmbedded = (request: LaunchRequest) => invoke<WorkspaceOperation>("workspace_launch", { request });
export const launchEmbeddedShell = (request: ShellLaunchRequest) => invoke<WorkspaceOperation>("workspace_shell_launch", { request });
export const queryEmbedded = (operation_id: string) => invoke<WorkspaceOperation>("workspace_operation", { request: { operation_id } });
/** ADR0583: a file outside every root has a tab "root" standing for its folder; the Service only lets it be viewed. */
const LOCAL_FILE_ROOT = "local:";
export const localFileRoot = (directory: string): WorkspaceRoot => ({ id: `${LOCAL_FILE_ROOT}${directory}`, path: directory, added_at_ms: 0, available: true });
export const isLocalFileRoot = (rootId: string) => rootId.startsWith(LOCAL_FILE_ROOT);
export const rootIdTarget = (rootId: string): WorkspaceTarget => isLocalFileRoot(rootId) ? { kind: "local_file", directory: rootId.slice(LOCAL_FILE_ROOT.length) } : { kind: "root", root_id: rootId };
export const rootTarget = (root: WorkspaceRoot): WorkspaceTarget => rootIdTarget(root.id);
const validRoots = (value: WorkspaceRoots | null | undefined): WorkspaceRoots => {
  if (!value || !Array.isArray(value.roots) || !value.roots.every(root => root && typeof root.id === "string" && typeof root.path === "string" && typeof root.available === "boolean")) throw new Error("Invalid workspace roots");
  return value;
};
export const listWorkspaceRoots = async () => validRoots(await invoke<WorkspaceRoots>("workspace_roots_list"));
/** Opens the system directory picker in Desktop; `null` means the user cancelled. */
export const chooseWorkspaceRoot = async () => { const result = await invoke<WorkspaceRootAddResult | null>("workspace_roots_choose"); if (result) validRoots(result.roots); return result; };
export const addWorkspaceRootFromTarget = async (target: WorkspaceTarget) => { const result = await invoke<WorkspaceRootAddResult>("workspace_roots_add_target", { target }); validRoots(result?.roots); return result; };
export const removeWorkspaceRoot = async (rootId: string) => { const result = await invoke<{ removed: boolean; roots: WorkspaceRoots }>("workspace_roots_remove", { rootId }); validRoots(result?.roots); return result; };
export const workspaceStatus = (terminal: TerminalSummary) => invoke<WorkspaceStatus>("workspace_status", { request: { terminal_id: terminal.terminal_id, host_generation: terminal.host_generation } });
export const FILE_PAGE_SIZE = 200;
export const listFiles = (target: WorkspaceTarget, relative_path: string, offset = 0, limit = FILE_PAGE_SIZE, options: { hide_noise?: boolean; refresh?: boolean; snapshot_id?: string } = {}) => invoke<DirectoryEntries>("workspace_files", { request: { target, relative_path, offset, limit, ...options } });
export const openFile = (target: WorkspaceTarget, relative_path: string) => invoke<{ accepted: boolean }>("workspace_open_file", { request: { target, relative_path } });
/** ADR0584: shows a path in the file manager; never opens or runs it. */
export const revealTerminalPath = (path: string, workingDirectory?: string) => invoke<void>("workspace_reveal_terminal_path", { path, ...(workingDirectory ? { workingDirectory } : {}) });
export const openFileWith = (target: WorkspaceTarget, relative_path: string) => invoke<{ accepted: boolean; cancelled: boolean }>("workspace_open_file_with", { request: { target, relative_path } });
export const revealFile = (target: WorkspaceTarget, relative_path: string) => invoke<{ accepted: boolean }>("workspace_reveal_file", { request: { target, relative_path } });

/** ADR0429: built-in viewer content, read in chunks through one Service snapshot. */
export type FileChunk = {
  kind: "text" | "image" | "binary" | "too_large"; size: number; revision: string; mime?: string;
  encoding?: "utf8" | "utf8_bom"; eol?: "lf" | "crlf" | "mixed" | "none";
  snapshot_id?: string; offset: number; content_length: number; data_base64: string; has_more: boolean;
};
export type LoadedFile =
  | { kind: "text"; text: string; bytes: number; size: number; revision: string; encoding: "utf8" | "utf8_bom"; eol: "lf" | "crlf" | "mixed" | "none" }
  | { kind: "image"; dataUrl: string; bytes: number; size: number; revision: string; mime: string }
  | { kind: "binary" | "too_large"; bytes: 0; size: number; revision: string };
export const FILE_READ_CHUNK_BYTES = 384 * 1024;
const readChunk = (request: { target: WorkspaceTarget; relative_path: string; offset?: number; snapshot_id?: string }) => invoke<FileChunk>("workspace_read_file", { request });

/** Reads a whole workspace file; every chunk must belong to the first chunk's snapshot. */
export async function readWorkspaceFile(target: WorkspaceTarget, relative_path: string, current: () => boolean = () => true): Promise<LoadedFile | null> {
  const first = await readChunk({ target, relative_path });
  if (!current()) return null;
  const valid = (chunk: FileChunk) => chunk && ["text", "image", "binary", "too_large"].includes(chunk.kind) && typeof chunk.data_base64 === "string" && Number.isSafeInteger(chunk.content_length) && chunk.content_length >= 0;
  if (!valid(first) || first.offset !== 0) throw new Error("Invalid file chunk");
  if (first.kind === "binary" || first.kind === "too_large") return { kind: first.kind, bytes: 0, size: first.size, revision: first.revision };
  const parts = [first.data_base64];
  let chunk = first;
  for (let requests = 0; chunk.has_more; requests += 1) {
    if (!chunk.snapshot_id || requests > Math.ceil(first.content_length / FILE_READ_CHUNK_BYTES)) throw new Error("File pagination made no progress");
    const offset = chunk.offset + FILE_READ_CHUNK_BYTES;
    const next = await readChunk({ target, relative_path, offset, snapshot_id: chunk.snapshot_id });
    if (!current()) return null;
    if (!valid(next) || next.offset !== offset || next.snapshot_id !== chunk.snapshot_id || next.revision !== first.revision) throw new Error("Invalid file chunk");
    parts.push(next.data_base64);
    chunk = next;
  }
  const base64 = parts.join("");
  if (first.kind === "image") {
    if (!first.mime || !/^image\/(png|jpeg|gif|webp|svg\+xml)$/.test(first.mime)) throw new Error("Invalid image type");
    return { kind: "image", dataUrl: `data:${first.mime};base64,${base64}`, bytes: base64.length, size: first.size, revision: first.revision, mime: first.mime };
  }
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  if (bytes.length !== first.content_length) throw new Error("Incomplete file content");
  const text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
  return { kind: "text", text, bytes: bytes.length, size: first.size, revision: first.revision, encoding: first.encoding ?? "utf8", eol: first.eol ?? "none" };
}

/** ADR0430: create one empty file or folder in a workspace root; never replaces an entry. */
export type EntryKind = "file" | "directory";
export const createEntry = (target: WorkspaceTarget, parent_relative_path: string, name: string, kind: EntryKind) =>
  changed(invoke<{ relative_path: string; kind: EntryKind }>("workspace_create_entry", { request: { target, parent_relative_path, name, kind } }));
/** ADR0444: move an entry below a root to the system Trash/Recycle Bin, or rename it in place. */
export const deleteEntry = (target: WorkspaceTarget, relative_path: string) =>
  changed(invoke<{ relative_path: string }>("workspace_delete_entry", { request: { target, relative_path } }));
export const renameEntry = (target: WorkspaceTarget, relative_path: string, new_name: string) =>
  changed(invoke<{ relative_path: string }>("workspace_rename_entry", { request: { target, relative_path, new_name } }));
/** ADR0461 (M12-T12): move or copy an entry below the same workspace root without overwriting. */
export const moveEntry = (target: WorkspaceTarget, relative_path: string, destination_dir: string, new_name?: string) =>
  changed(invoke<{ relative_path: string }>("workspace_move_entry", { request: { target, relative_path, destination_dir, ...(new_name ? { new_name } : {}) } }));
export const copyEntry = (target: WorkspaceTarget, relative_path: string, destination_dir: string, new_name?: string) =>
  changed(invoke<{ relative_path: string }>("workspace_copy_entry", { request: { target, relative_path, destination_dir, ...(new_name ? { new_name } : {}) } }));
/** ADR0449: regular files below one root for quick open (noise folders and links skipped). */
export const findFiles = (target: WorkspaceTarget) =>
  invoke<{ files: string[]; truncated: boolean }>("workspace_find_files", { request: { target } });
/** ADR0451/ADR0461: matching lines of the text files below one root (UTF-16 columns, bounded preview). */
export type TextSearchOptions = {
  match_case: boolean;
  whole_word: boolean;
  regex: boolean;
  include_glob?: string;
  exclude_glob?: string;
  relative_dir?: string;
};
export type TextMatch = { line: number; column: number; length: number; preview: string; preview_start: number; preview_end: number };
export type TextFileMatches = { relative_path: string; matches: TextMatch[] };
export const searchText = (target: WorkspaceTarget, query: string, options: TextSearchOptions) => {
  const request: Record<string, unknown> = {
    target,
    query,
    match_case: options.match_case,
    whole_word: options.whole_word,
    regex: options.regex,
  };
  if (options.include_glob?.trim()) request.include_glob = options.include_glob.trim();
  if (options.exclude_glob?.trim()) request.exclude_glob = options.exclude_glob.trim();
  if (options.relative_dir?.trim()) request.relative_dir = options.relative_dir.trim();
  return invoke<{ files: TextFileMatches[]; truncated: boolean }>("workspace_search_text", { request });
};
/** ADR0461 (M12-T08): atomic multi-file text replace + single-step CAS undo. */
export type ReplaceFileResult = { relative_path: string; replacements: number; before_revision: string; after_revision: string };
export type ReplaceTextResult = { undo_token?: string; files_changed: number; total_replacements: number; files: ReplaceFileResult[]; skipped?: string[] };
export const replaceText = (target: WorkspaceTarget, query: string, replacement: string, options: Pick<TextSearchOptions, "match_case" | "whole_word" | "regex">, relative_paths: string[]) =>
  changed(invoke<ReplaceTextResult>("workspace_replace_text", { request: { target, query, replacement, ...options, relative_paths } }));
export const undoReplace = (target: WorkspaceTarget, undo_token: string) =>
  changed(invoke<{ restored_files: number; skipped?: string[] }>("workspace_undo_replace", { request: { target, undo_token } }));
/**
 * ADR0448: cheap change markers (modification time and size) for directories and files below one
 * root, polled while they are visible so the tree and open files follow outside changes.
 */
export const WORKSPACE_STAMPS_MAX_PATHS = 128;
export const WORKSPACE_POLL_MS = 2500;
export const pathStamps = (target: WorkspaceTarget, relative_paths: string[]) =>
  invoke<{ stamps: (string | null)[] }>("workspace_path_stamps", { request: { target, relative_paths } });
/** Error code of a write-side workspace command (`conflict`, `invalid_request`, `stale_target`, …). */
/** ADR0453: writes below a root tell listeners (the Git view) to refresh. */
function changed<T>(work: Promise<T>): Promise<T> {
  return work.then(result => { notifyWorkspaceChanged(); return result; });
}
export const workspaceErrorCode = (error: unknown) => (error && typeof error === "object" && typeof (error as { code?: unknown }).code === "string" ? (error as { code: string }).code : "unknown");
/** Same rules as the platform check (ADR0430), so obvious mistakes never reach the Service. */
export function entryNameProblem(name: string): string | null {
  if (!name || new TextEncoder().encode(name).length > 255) return "length";
  if (name === "." || name === "..") return "dot";
  if (/[\u0000-\u001f\u007f-\u009f/\\:*?"<>|]/u.test(name)) return "character";
  if (name.startsWith(" ") || name.endsWith(" ") || name.endsWith(".")) return "edge";
  const stem = name.split(".")[0].trimEnd().toUpperCase();
  if (["CON", "PRN", "AUX", "NUL"].includes(stem) || /^(COM|LPT)[1-9]$/.test(stem)) return "reserved";
  return null;
}

/** ADR0431: save edited text only if the file still has the revision the edit began from. */
export const FILE_WRITE_MAX_BYTES = 2 * 1024 * 1024;
export function utf8Base64(text: string) {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (let index = 0; index < bytes.length; index += 0x8000) binary += String.fromCharCode(...bytes.subarray(index, index + 0x8000));
  return { base64: btoa(binary), bytes: bytes.length };
}
export const writeFile = (target: WorkspaceTarget, relative_path: string, expected_revision: string, content_base64: string, encoding: "utf8" | "utf8_bom") =>
  changed(invoke<{ revision: string; size: number }>("workspace_write_file", { request: { target, relative_path, expected_revision, content_base64, encoding } }));
export const fileStat = (target: WorkspaceTarget, relative_path: string) => invoke<{ revision: string; size: number }>("workspace_file_stat", { request: { target, relative_path } });
/** ADR0462 (M12-T16): pre-save local history snapshots for a workspace file. */
/** ADR0462 (M12-T17): format UTF-8 content via local project/system formatter. */
export const formatWorkspaceFile = (target: WorkspaceTarget, relative_path: string, content_base64: string) =>
  invoke<{ content_base64: string; formatter: string; changed: boolean }>("workspace_format_file", { request: { target, relative_path, content_base64 } });
/** ADR0462 (M12-T18): streaming window reader and server-side line search for large files. */
export type FileWindow = { size: number; start_line: number; end_line: number; lines: string[]; has_more: boolean; binary: boolean };
export type FileLineMatch = { line: number; column: number; preview: string };
export const readFileWindow = (target: WorkspaceTarget, relative_path: string, start_line: number, max_lines = 300) =>
  invoke<FileWindow>("workspace_read_file_window", { request: { target, relative_path, start_line, max_lines } });
export const searchFileLines = (target: WorkspaceTarget, relative_path: string, query: string, match_case: boolean, regex: boolean, max_matches = 200) =>
  invoke<{ matches: FileLineMatch[]; truncated: boolean }>("workspace_search_file_lines", { request: { target, relative_path, query, match_case, regex, max_matches } });
export const setUnsavedEdits = (unsaved: boolean) => invoke("workspace_set_unsaved", { unsaved });

/** ADR0439: scratch texts kept by the Service in its application directory. */
export const SCRATCH_MAX_ITEMS = 1000;
export type ScratchItem = { index: number; size: number };
export const scratchList = () => invoke<{ items: ScratchItem[] } | null>("scratch_list");
export const scratchRead = (index: number) => invoke<{ index: number; content_base64: string }>("scratch_read", { request: { index } });
export const scratchWrite = (index: number, content_base64: string) => invoke<{ size: number }>("scratch_write", { request: { index, content_base64 } });
export const scratchDelete = (index: number) => invoke<{ deleted: boolean }>("scratch_delete", { request: { index } });
/** ADR0439: the Desktop opens the system save panel; `null` means the user cancelled. */
export const saveTextAs = (suggestedName: string, contentBase64: string) =>
  invoke<{ path: string; size: number } | null>("workspace_save_as", { suggestedName, contentBase64 });
export function base64Utf8(base64: string) {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
}
export const closeDiscardingEdits = () => invoke("workspace_close_discarding");
export const UNSAVED_CLOSE_EVENT = "vibe://workspace-unsaved-close";
/** ADR0442: the system menu bar's "Save As…" (macOS File menu). */
export const SAVE_AS_EVENT = "vibe://menu-save-as";
