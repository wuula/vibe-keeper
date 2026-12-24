import { describe, expect, it } from "vitest";
import type { EditorGroups } from "./editorGroups";
import { fileTabKey, type FileTab } from "./fileTabs";
import { WORKBENCH_TABS_KEY, loadWorkbenchTabs, parseWorkbenchTabs, restoreWorkbenchTabs, saveWorkbenchTabs, serializeWorkbenchTabs, type TabsStorage } from "./workbenchTabs";

const file = (rootId: string, relative: string): FileTab => ({ key: fileTabKey(rootId, relative), rootId, rootPath: `/roots/${rootId}`, relative, name: relative.split("/").pop()!, touched: 1 });
function memory(initial: Record<string, string> = {}): TabsStorage & { values: Record<string, string> } {
  const values = { ...initial };
  return { values, getItem: key => values[key] ?? null, setItem: (key, value) => { values[key] = value; }, removeItem: key => { delete values[key]; } };
}

describe("ADR0447 workbench tabs across restarts", () => {
  const a = file("r1", "src/a.ts"), b = file("r1", "README.md"), c = file("r2", "x.rs");
  const state: EditorGroups = { groups: [
    { id: "g1", keys: ["session:s1", a.key, "scratch:2"], active: "scratch:2" },
    { id: "g2", keys: ["session:s2"], active: "session:s2" },
    { id: "g3", keys: [b.key, c.key], active: c.key },
  ], focused: "g3", ratios: [0.5, 0.2, 0.3] };

  it("keeps file and scratch tabs with their groups, active tab and focus, but no records", () => {
    const saved = serializeWorkbenchTabs(state, [a, b, c]);
    expect(saved.groups).toEqual([
      { tabs: [{ kind: "file", rootId: "r1", rootPath: "/roots/r1", relative: "src/a.ts" }, { kind: "scratch", index: 2 }], active: 1 },
      { tabs: [{ kind: "file", rootId: "r1", rootPath: "/roots/r1", relative: "README.md" }, { kind: "file", rootId: "r2", rootPath: "/roots/r2", relative: "x.rs" }], active: 1 },
    ]);
    expect(saved.focused).toBe(1);
    expect(saved.ratios[0]).toBeCloseTo(0.625);
    expect(parseWorkbenchTabs(JSON.parse(JSON.stringify(saved)))).toEqual(saved);
  });

  it("restores only tabs that are still valid, with fresh group ids", () => {
    const saved = serializeWorkbenchTabs(state, [a, b, c]);
    let id = 0;
    const restored = restoreWorkbenchTabs(saved, tab => tab.kind === "scratch" || tab.rootId === "r1", () => `new-${++id}`, 100)!;
    expect(restored.groups).toEqual({ groups: [{ id: "new-1", keys: [a.key, "scratch:2"], active: "scratch:2" }, { id: "new-2", keys: [b.key], active: b.key }], focused: "new-2", ratios: [expect.closeTo(0.625), expect.closeTo(0.375)] });
    expect(restored.files.map(tab => tab.key)).toEqual([a.key, b.key]);
    expect(restored.scratch).toEqual([2]);
    expect(restoreWorkbenchTabs(saved, () => false, () => "x", 0)).toBeNull();
  });

  it("drops malformed, unsafe or duplicate entries", () => {
    expect(parseWorkbenchTabs({ version: 2, groups: [] })).toBeNull();
    expect(parseWorkbenchTabs({ version: 1, groups: [{ tabs: [] }] })).toBeNull();
    const parsed = parseWorkbenchTabs({ version: 1, focused: 9, ratios: [1, 2], groups: [{ active: 7, tabs: [
      { kind: "file", rootId: "r", rootPath: "/r", relative: "../etc/passwd" },
      { kind: "file", rootId: "r", rootPath: "/r", relative: "/abs" },
      { kind: "file", rootId: "r", rootPath: "/r", relative: "ok.ts" },
      { kind: "file", rootId: "r", rootPath: "/r", relative: "ok.ts" },
      { kind: "scratch", index: 0 }, { kind: "scratch", index: 3 }, { kind: "other" },
    ] }] });
    expect(parsed).toEqual({ version: 1, focused: 0, ratios: [1], groups: [{ active: 0, tabs: [{ kind: "file", rootId: "r", rootPath: "/r", relative: "ok.ts" }, { kind: "scratch", index: 3 }] }] });
  });

  it("stores and clears through storage, ignoring broken values", () => {
    const store = memory({ [WORKBENCH_TABS_KEY]: "{" });
    expect(loadWorkbenchTabs(store)).toBeNull();
    const saved = serializeWorkbenchTabs(state, [a, b, c]);
    saveWorkbenchTabs(store, saved);
    expect(loadWorkbenchTabs(store)).toEqual(saved);
    saveWorkbenchTabs(store, serializeWorkbenchTabs({ groups: [{ id: "g", keys: [], active: null }], focused: "g", ratios: [1] }, []));
    expect(store.values[WORKBENCH_TABS_KEY]).toBeUndefined();
  });
});
