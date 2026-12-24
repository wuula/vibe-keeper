import { beforeEach, describe, expect, it } from "vitest";
import { parseQuickOpenQuery } from "../workbench/QuickOpen";
import {
  BUILTIN_SHORTCUTS,
  SHORTCUT_DEFS,
  SHORTCUTS_STORAGE_KEY,
  chordFromEvent,
  defaultShortcut,
  findShortcutConflicts,
  formatShortcut,
  getShortcut,
  isShortcutCustomized,
  loadShortcutOverrides,
  matchesShortcut,
  normalizeChord,
  replaceShortcutOverride,
  resetAllShortcuts,
  resetShortcutsForTest,
  setShortcutOverride,
  shouldYieldToTerminal,
  toCodeMirrorKey,
  validateShortcutChord,
  type ShortcutStorage,
} from "./shortcuts";

function memoryStorage(initial?: string): ShortcutStorage & { data: Map<string, string> } {
  const data = new Map<string, string>();
  if (initial !== undefined) data.set(SHORTCUTS_STORAGE_KEY, initial);
  return {
    data,
    getItem: key => data.get(key) ?? null,
    setItem: (key, value) => { data.set(key, value); },
  };
}

describe("ADR0459 shortcuts registry", () => {
  beforeEach(() => resetShortcutsForTest());

  it("has zero conflicts across all default shortcuts on both macOS and Windows", () => {
    for (const platform of ["macos", "windows"] as const) {
      for (const def of SHORTCUT_DEFS) {
        const chord = defaultShortcut(def.id, platform);
        expect(normalizeChord(chord)).toBe(chord);
        expect(findShortcutConflicts(def.id, chord, platform, {})).toEqual([]);
      }
    }
  });

  it("normalizes physical codes even when macOS Option alters event.key", () => {
    expect(chordFromEvent({ key: "Ω", code: "KeyZ", ctrlKey: false, altKey: true, shiftKey: false, metaKey: false, isComposing: false })).toBe("Alt+Z");
    expect(chordFromEvent({ key: "ƒ", code: "KeyF", ctrlKey: false, altKey: true, shiftKey: false, metaKey: true, isComposing: false })).toBe("Alt+Meta+F");
    expect(chordFromEvent({ key: "`", code: "Backquote", ctrlKey: true, altKey: false, shiftKey: false, metaKey: false, isComposing: false })).toBe("Ctrl+`");
    expect(chordFromEvent({ key: "Control", code: "ControlLeft", ctrlKey: true, altKey: false, shiftKey: false, metaKey: false, isComposing: false })).toBeNull();
    expect(chordFromEvent({ key: "f", code: "KeyF", ctrlKey: false, altKey: false, shiftKey: false, metaKey: true, isComposing: true })).toBeNull();
  });

  it("formats chords idiomatically per platform and converts to CodeMirror key strings", () => {
    expect(formatShortcut("Shift+Meta+F", "macos")).toBe("⇧⌘F");
    expect(formatShortcut("Alt+Meta+F", "macos")).toBe("⌥⌘F");
    expect(formatShortcut("Ctrl+Shift+G", "macos")).toBe("⌃⇧G");
    expect(formatShortcut("Ctrl+Shift+G", "windows")).toBe("Ctrl+Shift+G");
    expect(formatShortcut("Ctrl+Alt+B", "windows")).toBe("Ctrl+Alt+B");
    expect(toCodeMirrorKey("Alt+Meta+F")).toBe("Alt-Cmd-f");
    expect(toCodeMirrorKey("Shift+F7")).toBe("Shift-F7");
    expect(toCodeMirrorKey("Ctrl+H")).toBe("Ctrl-h");
  });

  it("yields plain Ctrl+key chords to the terminal while keeping Ctrl+Shift and Ctrl+`", () => {
    expect(shouldYieldToTerminal("Ctrl+P")).toBe(true);
    expect(shouldYieldToTerminal("Ctrl+W")).toBe(true);
    expect(shouldYieldToTerminal("Ctrl+B")).toBe(true);
    expect(shouldYieldToTerminal("Ctrl+N")).toBe(true);
    expect(shouldYieldToTerminal("Ctrl+\\")).toBe(true);
    expect(shouldYieldToTerminal("Ctrl+Shift+F")).toBe(false);
    expect(shouldYieldToTerminal("Ctrl+Shift+T")).toBe(false);
    expect(shouldYieldToTerminal("Ctrl+Shift+G")).toBe(false);
    expect(shouldYieldToTerminal("Ctrl+Alt+B")).toBe(false);
    expect(shouldYieldToTerminal("Ctrl+`")).toBe(false);
    expect(shouldYieldToTerminal("Meta+P")).toBe(false);
  });

  it("validates recorded chords and rejects bare keys and OS-reserved shortcuts", () => {
    expect(validateShortcutChord("A", "macos")).toEqual({ ok: false, reason: "modifier" });
    expect(validateShortcutChord("Shift+A", "windows")).toEqual({ ok: false, reason: "modifier" });
    expect(validateShortcutChord("F8", "macos")).toEqual({ ok: true, chord: "F8" });
    expect(validateShortcutChord("Meta+Q", "macos")).toEqual({ ok: false, reason: "reserved" });
    expect(validateShortcutChord("Alt+F4", "windows")).toEqual({ ok: false, reason: "reserved" });
    expect(validateShortcutChord("Ctrl+Tab", "macos")).toEqual({ ok: false, reason: "reserved" });
    expect(validateShortcutChord("Meta+K", "macos")).toEqual({ ok: true, chord: "Meta+K" });
  });

  it("detects scope-aware conflicts while allowing editorFind and terminalFind to share a key", () => {
    expect(findShortcutConflicts("editorFind", "Meta+F", "macos", {})).toEqual([]);
    expect(findShortcutConflicts("terminalFind", "Meta+F", "macos", {})).toEqual([]);
    expect(findShortcutConflicts("quickOpen", "Meta+W", "macos", {}).map(def => def.id)).toEqual(["closeTab"]);
    expect(findShortcutConflicts("openSettings", "Meta+F", "macos", {}).map(def => def.id)).toEqual(["editorFind", "terminalFind"]);
    expect(findShortcutConflicts("searchFiles", "Ctrl+F", "windows", {}).map(def => def.id)).toEqual(["editorFind"]);
  });

  it("persists overrides, clears, replaces conflicts, resets and recovers from corrupt storage", () => {
    const store = memoryStorage("{bad json");
    expect(loadShortcutOverrides(store)).toEqual({});

    setShortcutOverride("quickOpen", "Meta+K", "macos", store);
    expect(getShortcut("quickOpen", "macos")).toBe("Meta+K");
    expect(isShortcutCustomized("quickOpen", "macos")).toBe(true);
    expect(matchesShortcut({ key: "k", code: "KeyK", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false, isComposing: false }, "quickOpen", "macos")).toBe(true);

    replaceShortcutOverride("quickOpen", "Meta+W", ["closeTab"], "macos", store);
    expect(getShortcut("quickOpen", "macos")).toBe("Meta+W");
    expect(getShortcut("closeTab", "macos")).toBe("");

    setShortcutOverride("quickOpen", null, "macos", store);
    expect(getShortcut("quickOpen", "macos")).toBe("Meta+P");

    resetAllShortcuts(store);
    expect(getShortcut("closeTab", "macos")).toBe("Meta+W");
    expect(loadShortcutOverrides(store)).toEqual({});
  });

  it("parses QuickOpen :line[:col] and file:line[:col] queries and exposes built-in shortcuts", () => {
    expect(parseQuickOpenQuery(":")).toEqual({ kind: "line", line: null });
    expect(parseQuickOpenQuery(":42")).toEqual({ kind: "line", line: 42 });
    expect(parseQuickOpenQuery(":42:10")).toEqual({ kind: "line", line: 42, column: 10 });
    expect(parseQuickOpenQuery(":0")).toEqual({ kind: "line", line: null, invalid: true });
    expect(parseQuickOpenQuery("app.tsx:18")).toEqual({ kind: "file", query: "app.tsx", position: { line: 18 } });
    expect(parseQuickOpenQuery("app.tsx:18:5")).toEqual({ kind: "file", query: "app.tsx", position: { line: 18, column: 5 } });
    expect(parseQuickOpenQuery("readme")).toEqual({ kind: "file", query: "readme" });
    expect(shouldYieldToTerminal("Ctrl+G")).toBe(true);
    expect(shouldYieldToTerminal("Ctrl+Shift+`")).toBe(false);
    expect(BUILTIN_SHORTCUTS.length).toBeGreaterThanOrEqual(8);
  });
});
