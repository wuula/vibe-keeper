import { FILE_WRITE_MAX_BYTES, SCRATCH_MAX_ITEMS, scratchWrite, utf8Base64 } from "../workspace/api";

/**
 * ADR0439: in-memory state of open scratch texts and their auto-save. The Service keeps the
 * file (`untitled-<index>.txt` in its application directory); this module only debounces writes
 * and remembers what was last written or saved elsewhere.
 */
export const SCRATCH_SAVE_DELAY_MS = 500;
export type ScratchStatus = "saved" | "pending" | "saving" | "failed" | "too_large";
type Entry = {
  text: string | null; // null until loaded
  written: string | null; // last text the Service confirmed; null when no file exists yet
  savedAs: string | null; // text at the last successful "save as"
  status: ScratchStatus;
  timer?: ReturnType<typeof setTimeout>;
  writing?: Promise<void>;
};

const entries = new Map<number, Entry>();
const listeners = new Set<() => void>();
const notify = () => { for (const listener of listeners) listener(); };
/** ADR0440: bumps when a scratch file appears or disappears, so the pinned folder refreshes. */
let filesVersion = 0;
export const scratchFilesVersion = () => filesVersion;
export const scratchFilesChanged = () => { filesVersion += 1; notify(); };
const entry = (index: number) => {
  let value = entries.get(index);
  if (!value) { value = { text: null, written: null, savedAs: null, status: "saved" }; entries.set(index, value); }
  return value;
};

export const scratchKey = (index: number) => `scratch:${index}`;
export const scratchIndex = (key: string) => /^scratch:\d+$/.test(key) ? Number(key.slice(8)) : null;
export function nextScratchIndex(used: readonly number[]) {
  for (let index = 1; index <= SCRATCH_MAX_ITEMS; index += 1) if (!used.includes(index)) return index;
  return null;
}
export const subscribeScratch = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; };
export const scratchText = (index: number) => entries.get(index)?.text ?? null;
export const scratchStatus = (index: number): ScratchStatus => entries.get(index)?.status ?? "saved";
/** A scratch text listed by the Service exists on disk; its content loads when the tab mounts. */
export const markScratchStored = (index: number) => { const value = entry(index); value.written ??= ""; };
export const scratchStored = (index: number) => entries.get(index)?.written !== null && entries.has(index);
export function loadedScratch(index: number, text: string) {
  const value = entry(index);
  value.text = text; value.written = text; value.status = "saved";
  notify();
}

async function write(index: number) {
  const value = entries.get(index);
  if (!value || value.text === null) return;
  const text = value.text;
  if (text === (value.written ?? "")) { value.status = "saved"; notify(); return; }
  const encoded = utf8Base64(text);
  if (encoded.bytes > FILE_WRITE_MAX_BYTES) { value.status = "too_large"; notify(); return; }
  value.status = "saving"; notify();
  try {
    await scratchWrite(index, encoded.base64);
    if (entries.get(index) !== value) return;
    if (value.written === null) filesVersion += 1; // the file was just created
    value.written = text;
    value.status = value.text === text ? "saved" : "pending";
  } catch {
    if (entries.get(index) === value) value.status = "failed";
  }
  notify();
}

/** Records an edit and writes it after a short pause. */
export function editScratch(index: number, text: string) {
  const value = entry(index);
  value.text = text;
  if (value.timer) clearTimeout(value.timer);
  value.status = "pending"; notify();
  value.timer = setTimeout(() => { value.timer = undefined; void flushScratch(index); }, SCRATCH_SAVE_DELAY_MS);
}

/** Writes pending text now (switching away, blur, close, "save as"). */
export async function flushScratch(index: number) {
  const value = entries.get(index);
  if (!value) return;
  if (value.timer) { clearTimeout(value.timer); value.timer = undefined; }
  while (value.writing) await value.writing;
  if (value.text === null || value.text === (value.written ?? "")) return;
  value.writing = write(index).finally(() => { value.writing = undefined; });
  await value.writing;
}

export const markScratchSavedAs = (index: number, text: string) => { entry(index).savedAs = text; };
/** ADR0440: whether a scratch file exists on disk (written or listed by the Service). */
export const scratchHasFile = (index: number) => entries.get(index)?.written != null;
export function forgetScratch(index: number) {
  const value = entries.get(index);
  if (value?.timer) clearTimeout(value.timer);
  entries.delete(index);
  notify();
}
