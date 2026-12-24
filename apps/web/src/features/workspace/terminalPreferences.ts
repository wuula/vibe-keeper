export type TerminalPreferences = { fontSize: number; lineHeight: number; previewMultilinePaste?: boolean; copyOnSelection?: boolean; rightClickBehavior?: "default" | "menu" | "copyPaste"; notepadButton?: boolean; selectionTranslate?: boolean };
export const TERMINAL_SCROLLBACK = 10000;

// ADR0434: defaults match VS Code's integrated terminal (12px, line height 1, Menlo first).
export const DEFAULT_TERMINAL_PREFERENCES: TerminalPreferences = { fontSize: 12, lineHeight: 1, previewMultilinePaste: true, copyOnSelection: false, rightClickBehavior: "default", notepadButton: true, selectionTranslate: true };
export const TERMINAL_FONT_FAMILY = "Menlo, Monaco, Consolas, 'Courier New', monospace";
/** Stored records without this version kept the ADR0216 defaults (17px/1.5) whenever any preference was saved. */
const STORAGE_VERSION = 2;
const LEGACY_DEFAULT = { fontSize: 17, lineHeight: 1.5 };
export const TERMINAL_FONT_SIZE = { min: 11, max: 28, step: 1 } as const;
export const TERMINAL_LINE_HEIGHT = { min: 1, max: 2, step: 0.1 } as const;

const STORAGE_KEY = "vibe.terminal.preferences";

export type PreferenceStorage = {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
};

const round = (value: number, digits = 0) => {
  const scale = 10 ** digits;
  return Math.round(value * scale) / scale;
};

const finite = (value: unknown, fallback: number) => typeof value === "number" && Number.isFinite(value) ? value : fallback;

export function clampTerminalPreferences(value: Partial<TerminalPreferences> | null | undefined): TerminalPreferences {
  const fontSize = finite(value?.fontSize, DEFAULT_TERMINAL_PREFERENCES.fontSize);
  const lineHeight = finite(value?.lineHeight, DEFAULT_TERMINAL_PREFERENCES.lineHeight);
  return {
    fontSize: Math.min(TERMINAL_FONT_SIZE.max, Math.max(TERMINAL_FONT_SIZE.min, Math.round(fontSize))),
    lineHeight: round(Math.min(TERMINAL_LINE_HEIGHT.max, Math.max(TERMINAL_LINE_HEIGHT.min, lineHeight)), 1),
    previewMultilinePaste: typeof value?.previewMultilinePaste === "boolean" ? value.previewMultilinePaste : true,
    copyOnSelection: value?.copyOnSelection === true,
    rightClickBehavior: value?.rightClickBehavior === "menu" || value?.rightClickBehavior === "copyPaste" ? value.rightClickBehavior : "default",
    // ADR0380: the AI terminal notepad button is shown unless explicitly turned off.
    notepadButton: value?.notepadButton !== false,
    // ADR0573: the translate button beside a mouse selection, likewise.
    selectionTranslate: value?.selectionTranslate !== false,
  };
}

export function adjustTerminalPreferences(current: TerminalPreferences, change: Partial<TerminalPreferences>): TerminalPreferences {
  return clampTerminalPreferences({
    fontSize: current.fontSize + (change.fontSize ?? 0),
    lineHeight: current.lineHeight + (change.lineHeight ?? 0),
    previewMultilinePaste: change.previewMultilinePaste ?? current.previewMultilinePaste,
    copyOnSelection: change.copyOnSelection ?? current.copyOnSelection,
    rightClickBehavior: change.rightClickBehavior ?? current.rightClickBehavior,
    notepadButton: change.notepadButton ?? current.notepadButton,
    selectionTranslate: change.selectionTranslate ?? current.selectionTranslate,
  });
}

export function resetTerminalDisplayPreferences(current: TerminalPreferences): TerminalPreferences {
  return clampTerminalPreferences({ ...current, fontSize: DEFAULT_TERMINAL_PREFERENCES.fontSize, lineHeight: DEFAULT_TERMINAL_PREFERENCES.lineHeight });
}

export function loadTerminalPreferences(storage?: PreferenceStorage | null): TerminalPreferences {
  const target = storage ?? (typeof window !== "undefined" ? window.localStorage : null);
  if (!target) return { ...DEFAULT_TERMINAL_PREFERENCES };
  try {
    const raw = target.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_TERMINAL_PREFERENCES };
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return { ...DEFAULT_TERMINAL_PREFERENCES };
    const stored = parsed as Partial<TerminalPreferences> & { version?: unknown };
    // A record saved before ADR0434 that still holds the old defaults follows the new defaults;
    // sizes the user chose themselves are kept.
    if (stored.version !== STORAGE_VERSION && stored.fontSize === LEGACY_DEFAULT.fontSize && stored.lineHeight === LEGACY_DEFAULT.lineHeight) {
      return clampTerminalPreferences({ ...stored, fontSize: DEFAULT_TERMINAL_PREFERENCES.fontSize, lineHeight: DEFAULT_TERMINAL_PREFERENCES.lineHeight });
    }
    return clampTerminalPreferences(stored);
  } catch {
    return { ...DEFAULT_TERMINAL_PREFERENCES };
  }
}

export function saveTerminalPreferences(storage: PreferenceStorage | null | undefined, preferences: TerminalPreferences): void {
  const target = storage ?? (typeof window !== "undefined" ? window.localStorage : null);
  if (!target) return;
  try {
    target.setItem(STORAGE_KEY, JSON.stringify({ ...clampTerminalPreferences(preferences), version: STORAGE_VERSION }));
  } catch {
    // Preference persistence is optional; the current session keeps the in-memory value.
  }
}
