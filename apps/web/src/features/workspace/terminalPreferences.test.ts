import { describe, expect, it } from "vitest";
import {
  DEFAULT_TERMINAL_PREFERENCES,
  adjustTerminalPreferences,
  clampTerminalPreferences,
  loadTerminalPreferences,
  resetTerminalDisplayPreferences,
  saveTerminalPreferences,
  type PreferenceStorage,
} from "./terminalPreferences";

function memoryStorage(initial: Record<string, string> = {}): PreferenceStorage & { values: Record<string, string> } {
  const values = { ...initial };
  return {
    values,
    getItem: key => values[key] ?? null,
    setItem: (key, value) => { values[key] = value; },
  };
}

describe("terminal preferences", () => {
  it("restores only display defaults and preserves clipboard choices", () => {
    const current = { fontSize: 28, lineHeight: 2, previewMultilinePaste: false, copyOnSelection: true, rightClickBehavior: "menu" as const, notepadButton: false, selectionTranslate: false };
    const restored = resetTerminalDisplayPreferences(current);
    expect(restored).toEqual({ ...current, fontSize: 12, lineHeight: 1 });
    expect(current.fontSize).toBe(28);
    const storage = memoryStorage();
    saveTerminalPreferences(storage, restored);
    expect(loadTerminalPreferences(storage)).toEqual(restored);
    expect(resetTerminalDisplayPreferences({ fontSize: 11, lineHeight: 1 })).toEqual(DEFAULT_TERMINAL_PREFERENCES);
  });

  it("clamps and rounds values into supported ranges", () => {
    expect(clampTerminalPreferences({ fontSize: 99, lineHeight: 5 })).toEqual({ fontSize: 28, lineHeight: 2, previewMultilinePaste: true, copyOnSelection: false, rightClickBehavior: "default", notepadButton: true, selectionTranslate: true });
    expect(clampTerminalPreferences({ fontSize: 1, lineHeight: 0 })).toEqual({ fontSize: 11, lineHeight: 1, previewMultilinePaste: true, copyOnSelection: false, rightClickBehavior: "default", notepadButton: true, selectionTranslate: true });
    expect(clampTerminalPreferences({ fontSize: 18.6, lineHeight: 1.44 })).toEqual({ fontSize: 19, lineHeight: 1.4, previewMultilinePaste: true, copyOnSelection: false, rightClickBehavior: "default", notepadButton: true, selectionTranslate: true });
  });

  it("falls back to defaults for malformed storage", () => {
    expect(loadTerminalPreferences(memoryStorage({ "vibe.terminal.preferences": "{bad" }))).toEqual(DEFAULT_TERMINAL_PREFERENCES);
    expect(loadTerminalPreferences(memoryStorage())).toEqual(DEFAULT_TERMINAL_PREFERENCES);
    expect(loadTerminalPreferences(null)).toEqual(DEFAULT_TERMINAL_PREFERENCES);
  });

  it("persists clamped preferences and restores them", () => {
    const storage = memoryStorage();
    saveTerminalPreferences(storage, { fontSize: 30, lineHeight: 0.5 });
    expect(JSON.parse(storage.values["vibe.terminal.preferences"])).toEqual({ fontSize: 28, lineHeight: 1, previewMultilinePaste: true, copyOnSelection: false, rightClickBehavior: "default", notepadButton: true, selectionTranslate: true, version: 2 });
    expect(loadTerminalPreferences(storage)).toEqual({ fontSize: 28, lineHeight: 1, previewMultilinePaste: true, copyOnSelection: false, rightClickBehavior: "default", notepadButton: true, selectionTranslate: true });
  });

  it("ADR0434 defaults match VS Code and records still holding the old defaults follow them", () => {
    expect(DEFAULT_TERMINAL_PREFERENCES).toMatchObject({ fontSize: 12, lineHeight: 1 });
    const legacy = memoryStorage({ "vibe.terminal.preferences": JSON.stringify({ fontSize: 17, lineHeight: 1.5, copyOnSelection: true }) });
    expect(loadTerminalPreferences(legacy)).toMatchObject({ fontSize: 12, lineHeight: 1, copyOnSelection: true });
    // Sizes chosen by the user are kept, including an explicit 17/1.5 saved after the change.
    expect(loadTerminalPreferences(memoryStorage({ "vibe.terminal.preferences": JSON.stringify({ fontSize: 15, lineHeight: 1.5 }) }))).toMatchObject({ fontSize: 15, lineHeight: 1.5 });
    const chosen = memoryStorage();
    saveTerminalPreferences(chosen, { fontSize: 17, lineHeight: 1.5 });
    expect(loadTerminalPreferences(chosen)).toMatchObject({ fontSize: 17, lineHeight: 1.5 });
  });

  it("adjusts within bounds", () => {
    expect(adjustTerminalPreferences({ fontSize: 17, lineHeight: 1.5 }, { fontSize: 1, lineHeight: 0.1 })).toEqual({ fontSize: 18, lineHeight: 1.6, previewMultilinePaste: true, copyOnSelection: false, rightClickBehavior: "default", notepadButton: true, selectionTranslate: true });
    expect(adjustTerminalPreferences({ fontSize: 28, lineHeight: 2 }, { fontSize: 1, lineHeight: 0.1 })).toEqual({ fontSize: 28, lineHeight: 2, previewMultilinePaste: true, copyOnSelection: false, rightClickBehavior: "default", notepadButton: true, selectionTranslate: true });
  });

  it("persists selection copying and right-click behavior without changing paste safety", () => {
    const storage = memoryStorage();
    const preferences = adjustTerminalPreferences(DEFAULT_TERMINAL_PREFERENCES, { copyOnSelection: true, rightClickBehavior: "menu" });
    saveTerminalPreferences(storage, preferences);
    expect(loadTerminalPreferences(storage)).toMatchObject({ copyOnSelection: true, rightClickBehavior: "menu", previewMultilinePaste: true });
    expect(adjustTerminalPreferences(preferences, { fontSize: 1 }).copyOnSelection).toBe(true);
    expect(adjustTerminalPreferences(preferences, { rightClickBehavior: "copyPaste" }).rightClickBehavior).toBe("copyPaste");
    expect(clampTerminalPreferences({ copyOnSelection: "true" as unknown as boolean, rightClickBehavior: "unsafe" as never })).toMatchObject({ copyOnSelection: false, rightClickBehavior: "default", notepadButton: true, selectionTranslate: true });
  });

  it("defaults old preferences safely and preserves the explicit paste choice", () => {
    const storage = memoryStorage({ "vibe.terminal.preferences": JSON.stringify({ fontSize: 16, lineHeight: 1.2 }) });
    expect(loadTerminalPreferences(storage).previewMultilinePaste).toBe(true);
    const preferences = adjustTerminalPreferences(loadTerminalPreferences(storage), { previewMultilinePaste: false });
    saveTerminalPreferences(storage, preferences);
    expect(loadTerminalPreferences(storage).previewMultilinePaste).toBe(false);
    expect(adjustTerminalPreferences(preferences, { fontSize: 1 }).previewMultilinePaste).toBe(false);
    expect(clampTerminalPreferences({ previewMultilinePaste: "false" as unknown as boolean }).previewMultilinePaste).toBe(true);
  });

  it("shows the notepad button unless it was explicitly turned off", () => {
    expect(clampTerminalPreferences({}).notepadButton).toBe(true);
    expect(clampTerminalPreferences({ notepadButton: "no" as unknown as boolean }).notepadButton).toBe(true);
    expect(adjustTerminalPreferences(DEFAULT_TERMINAL_PREFERENCES, { notepadButton: false, selectionTranslate: false }).notepadButton).toBe(false);
    const storage = memoryStorage();
    saveTerminalPreferences(storage, adjustTerminalPreferences(DEFAULT_TERMINAL_PREFERENCES, { notepadButton: false, selectionTranslate: false }));
    expect(loadTerminalPreferences(storage).notepadButton).toBe(false);
    expect(resetTerminalDisplayPreferences(loadTerminalPreferences(storage)).notepadButton).toBe(false);
  });
});
