/**
 * ADR0445/ADR0460: editor display & editing preferences shared by every open file and scratch
 * editor. Stored locally and never used to authorize file access.
 */
export type AutoSaveMode = "off" | "afterDelay" | "onFocusChange";

export type EditorPreferences = {
  wrap: boolean;
  autoSave: AutoSaveMode;
  fontSize: number;
  sidebarFontSize: number;
  formatOnSave: boolean;
};

export type PreferenceStorage = Pick<Storage, "getItem" | "setItem">;

export const EDITOR_PREFERENCES_KEY = "vibe.editor.preferences.v1";
/** ADR0505: the delay is no longer a setting; "after a pause" always means one second. */
export const AUTO_SAVE_DELAY_MS = 1000;
export const EDITOR_FONT_SIZE_RANGE = { min: 11, max: 20, default: 12.5 } as const;
export const SIDEBAR_FONT_SIZE_RANGE = { min: 11, max: 16, default: 12.5 } as const;

export const DEFAULT_EDITOR_PREFERENCES: EditorPreferences = {
  wrap: false,
  autoSave: "off",
  fontSize: EDITOR_FONT_SIZE_RANGE.default,
  sidebarFontSize: SIDEBAR_FONT_SIZE_RANGE.default,
  formatOnSave: false,
};

const storage = (): PreferenceStorage | null => { try { return typeof window !== "undefined" ? window.localStorage : null; } catch { return null; } };
const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));
const num = (value: unknown, fallback: number, min: number, max: number) =>
  typeof value === "number" && Number.isFinite(value) ? clamp(value, min, max) : fallback;

/** Fields removed by ADR0505 (line height, font family, whitespace, density, delay) are ignored and dropped on the next save. */
export function loadEditorPreferences(source: PreferenceStorage | null = storage()): EditorPreferences {
  try {
    const raw = source?.getItem(EDITOR_PREFERENCES_KEY);
    const value = raw ? JSON.parse(raw) as Record<string, unknown> : null;
    if (!value || typeof value !== "object") return { ...DEFAULT_EDITOR_PREFERENCES };
    return {
      wrap: typeof value.wrap === "boolean" ? value.wrap : DEFAULT_EDITOR_PREFERENCES.wrap,
      autoSave: value.autoSave === "afterDelay" || value.autoSave === "onFocusChange" ? value.autoSave : "off",
      fontSize: Math.round(num(value.fontSize, EDITOR_FONT_SIZE_RANGE.default, EDITOR_FONT_SIZE_RANGE.min, EDITOR_FONT_SIZE_RANGE.max) * 2) / 2,
      sidebarFontSize: Math.round(num(value.sidebarFontSize, SIDEBAR_FONT_SIZE_RANGE.default, SIDEBAR_FONT_SIZE_RANGE.min, SIDEBAR_FONT_SIZE_RANGE.max) * 2) / 2,
      formatOnSave: value.formatOnSave === true,
    };
  } catch { return { ...DEFAULT_EDITOR_PREFERENCES }; }
}

let current: EditorPreferences | null = null;
const listeners = new Set<() => void>();

export const editorPreferences = () => (current ??= loadEditorPreferences());
export function subscribeEditorPreferences(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; }

/** Applies a change to every open editor; persistence is optional and failures keep it in memory. */
export function setEditorPreferences(change: Partial<EditorPreferences>, target: PreferenceStorage | null = storage()) {
  const merged = { ...editorPreferences(), ...change };
  current = {
    wrap: merged.wrap,
    autoSave: merged.autoSave,
    fontSize: Math.round(clamp(merged.fontSize, EDITOR_FONT_SIZE_RANGE.min, EDITOR_FONT_SIZE_RANGE.max) * 2) / 2,
    sidebarFontSize: Math.round(clamp(merged.sidebarFontSize, SIDEBAR_FONT_SIZE_RANGE.min, SIDEBAR_FONT_SIZE_RANGE.max) * 2) / 2,
    formatOnSave: merged.formatOnSave,
  };
  try { target?.setItem(EDITOR_PREFERENCES_KEY, JSON.stringify(current)); } catch { /* in-memory only */ }
  for (const listener of [...listeners]) listener();
}
/** ADR0587: steps the shared text size by `delta` px; 0 restores the default. */
export const changeEditorFontSize = (delta: number, target: PreferenceStorage | null = storage()) =>
  setEditorPreferences({ fontSize: delta === 0 ? EDITOR_FONT_SIZE_RANGE.default : editorPreferences().fontSize + delta }, target);
export const toggleEditorWrap = () => setEditorPreferences({ wrap: !editorPreferences().wrap });
/**
 * ADR0505: "restore defaults" on the Editor page resets only what that page shows — auto save,
 * format on save and editor font size. Word wrap (editor toolbar) and sidebar font size
 * (General page) are left alone.
 */
export const resetEditorPreferences = (target: PreferenceStorage | null = storage()) => setEditorPreferences({
  autoSave: DEFAULT_EDITOR_PREFERENCES.autoSave,
  formatOnSave: DEFAULT_EDITOR_PREFERENCES.formatOnSave,
  fontSize: DEFAULT_EDITOR_PREFERENCES.fontSize,
}, target);

/** ADR0460 (M12-T06): projects editor & sidebar display preferences onto root CSS variables. */
export function applyWorkbenchDisplayPreferences(prefs: EditorPreferences = editorPreferences(), root: HTMLElement | null = typeof document !== "undefined" ? document.documentElement : null) {
  if (!root) return;
  root.style.setProperty("--editor-font-size", `${prefs.fontSize}px`);
  root.style.setProperty("--sidebar-font-size", `${prefs.sidebarFontSize}px`);
}

/** Test hook: forget the cached value so the next read comes from storage again. */
export const resetEditorPreferencesForTest = () => { current = null; listeners.clear(); };

/**
 * Indentation the file already uses, like VS Code's "detect indentation": a tab when most
 * indented lines start with one, otherwise the most common step between space indents (2, 4 or 8).
 */
export function detectIndent(text: string): { unit: string; label: { kind: "tab" } | { kind: "spaces"; size: number } } {
  let tabs = 0, spaces = 0, previous = 0;
  const steps = new Map<number, number>();
  const lines = text.split(/\r?\n/, 4000);
  for (const line of lines) {
    if (!line.trim()) continue;
    if (line.startsWith("\t")) { tabs += 1; previous = 0; continue; }
    const width = /^ */.exec(line)![0].length;
    if (width) spaces += 1;
    const step = Math.abs(width - previous);
    if (step >= 2 && step <= 8) steps.set(step, (steps.get(step) ?? 0) + 1);
    previous = width;
  }
  if (tabs > spaces) return { unit: "\t", label: { kind: "tab" } };
  let size = 4, best = 0;
  for (const candidate of [2, 4, 8]) {
    const count = steps.get(candidate) ?? 0;
    if (count > best) { best = count; size = candidate; }
  }
  return { unit: " ".repeat(size), label: { kind: "spaces", size } };
}
