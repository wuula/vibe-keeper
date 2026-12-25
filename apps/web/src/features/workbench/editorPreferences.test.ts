import { afterEach, describe, expect, it } from "vitest";
import { EditorState, EditorSelection } from "@codemirror/state";
import { cursorOf } from "./codeView";
import { changeEditorFontSize, DEFAULT_EDITOR_PREFERENCES, EDITOR_PREFERENCES_KEY, detectIndent, editorPreferences, loadEditorPreferences, resetEditorPreferences, resetEditorPreferencesForTest, setEditorPreferences, subscribeEditorPreferences, type PreferenceStorage } from "./editorPreferences";

function memory(initial: Record<string, string> = {}): PreferenceStorage & { values: Record<string, string> } {
  const values = { ...initial };
  return { values, getItem: key => values[key] ?? null, setItem: (key, value) => { values[key] = value; } };
}

describe("ADR0445/ADR0460 editor preferences", () => {
  afterEach(() => resetEditorPreferencesForTest());

  it("defaults safely and ignores malformed stored values", () => {
    expect(loadEditorPreferences(memory())).toEqual(DEFAULT_EDITOR_PREFERENCES);
    expect(loadEditorPreferences(memory({ [EDITOR_PREFERENCES_KEY]: "{" }))).toEqual(DEFAULT_EDITOR_PREFERENCES);
    expect(loadEditorPreferences(memory({ [EDITOR_PREFERENCES_KEY]: JSON.stringify({ wrap: "yes", autoSave: "bogus", fontSize: 999 }) }))).toEqual({ ...DEFAULT_EDITOR_PREFERENCES, fontSize: 20 });
    // ADR0505: removed fields from older builds are ignored and not carried forward.
    const legacy = loadEditorPreferences(memory({ [EDITOR_PREFERENCES_KEY]: JSON.stringify({ wrap: true, autoSave: "afterDelay", autoSaveDelayMs: 2500, uiDensity: "compact", sidebarFontSize: 14, renderWhitespace: "all", lineHeight: 1.8, fontFamily: "Fira Code" }) }));
    expect(legacy).toEqual({ ...DEFAULT_EDITOR_PREFERENCES, wrap: true, autoSave: "afterDelay", sidebarFontSize: 14 });
    expect(Object.keys(legacy).sort()).toEqual(["autoSave", "fontSize", "formatOnSave", "sidebarFontSize", "wrap"]);
  });

  it("restores only the Editor page's own settings (ADR0505)", () => {
    const store = memory();
    setEditorPreferences({ wrap: true, autoSave: "onFocusChange", formatOnSave: true, fontSize: 16, sidebarFontSize: 15 }, store);
    resetEditorPreferences(store);
    const expected = { ...DEFAULT_EDITOR_PREFERENCES, wrap: true, sidebarFontSize: 15 };
    expect(editorPreferences()).toEqual(expected);
    expect(JSON.parse(store.values[EDITOR_PREFERENCES_KEY])).toEqual(expected);
  });

  it("notifies every open editor and keeps the change when storage fails", () => {
    const store = memory();
    let calls = 0;
    const stop = subscribeEditorPreferences(() => { calls += 1; });
    setEditorPreferences({ wrap: true, autoSave: "onFocusChange" }, store);
    expect(editorPreferences().wrap).toBe(true);
    expect(editorPreferences().autoSave).toBe("onFocusChange");
    expect(JSON.parse(store.values[EDITOR_PREFERENCES_KEY]).autoSave).toBe("onFocusChange");
    setEditorPreferences({ wrap: false }, { getItem: () => null, setItem: () => { throw new Error("quota"); } });
    expect(editorPreferences().wrap).toBe(false);
    expect(calls).toBe(2);
    stop();
    setEditorPreferences({ wrap: true }, store);
    expect(calls).toBe(2);
  });

  it("detects the indentation a file already uses", () => {
    expect(detectIndent("{\n  \"a\": {\n    \"b\": 1\n  }\n}\n")).toEqual({ unit: "  ", label: { kind: "spaces", size: 2 } });
    expect(detectIndent("fn main() {\n    let a = 1;\n    if a {\n        b();\n    }\n}\n")).toEqual({ unit: "    ", label: { kind: "spaces", size: 4 } });
    expect(detectIndent("func main() {\n\tif a {\n\t\tb()\n\t}\n}\n")).toEqual({ unit: "\t", label: { kind: "tab" } });
    expect(detectIndent("one\ntwo\n")).toEqual({ unit: "    ", label: { kind: "spaces", size: 4 } });
  });

  it("ADR0587 steps the shared text size within its range and resets it", () => {
    const store = memory();
    changeEditorFontSize(1, store);
    expect(loadEditorPreferences(store).fontSize).toBe(13.5);
    changeEditorFontSize(50, store);
    expect(editorPreferences().fontSize).toBe(20);
    changeEditorFontSize(-50, store);
    expect(editorPreferences().fontSize).toBe(11);
    changeEditorFontSize(0, store);
    expect(loadEditorPreferences(store).fontSize).toBe(12.5);
  });

  it("reports the cursor as 1-based line and column with the number of cursors", () => {
    const doc = "first\nsecond line\n";
    expect(cursorOf(EditorState.create({ doc, selection: { anchor: 9 } }))).toEqual({ line: 2, column: 4, selections: 1 });
    const multi = EditorState.create({ doc, extensions: EditorState.allowMultipleSelections.of(true), selection: EditorSelection.create([EditorSelection.cursor(1), EditorSelection.cursor(8)]) });
    expect(cursorOf(multi)).toEqual({ line: 1, column: 2, selections: 2 });
  });
});
