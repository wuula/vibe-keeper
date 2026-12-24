import { describe, expect, it } from "vitest";
import { keysToRight, rememberClosed, savedKeys, switcherIndex, touchRecent, type ClosedTab } from "./tabHistory";
import type { EditorGroups } from "./editorGroups";

const file = (relative: string, position = 0): ClosedTab => ({ kind: "file", key: `file:r:${relative}`, rootId: "r", rootPath: "/p", relative, groupId: "g1", position });
const groups: EditorGroups = { groups: [{ id: "g1", keys: ["a", "scratch:1", "b", "c"], active: "a" }, { id: "g2", keys: ["d"], active: "d" }], focused: "g1", ratios: [0.5, 0.5] };

describe("tab history", () => {
  it("remembers closed tabs newest first without duplicates and within the limit", () => {
    let stack = rememberClosed([], [file("one")]);
    stack = rememberClosed(stack, [file("two", 1), file("three", 2)]);
    expect(stack.map(row => row.key)).toEqual(["file:r:three", "file:r:two", "file:r:one"]);
    stack = rememberClosed(stack, [file("one", 4)]);
    expect(stack.map(row => row.key)).toEqual(["file:r:one", "file:r:three", "file:r:two"]);
    expect(stack[0].position).toBe(4);
    expect(rememberClosed(stack, [file("four")], 2).map(row => row.key)).toEqual(["file:r:four", "file:r:one"]);
  });

  it("keeps the most recently used order of open tabs", () => {
    let order = touchRecent([], "a", ["a", "b", "c"]);
    expect(order).toEqual(["a", "b", "c"]);
    order = touchRecent(order, "c", ["a", "b", "c"]);
    expect(order).toEqual(["c", "a", "b"]);
    // Closed tabs drop out; new ones join at the end until used.
    expect(touchRecent(order, "a", ["a", "c", "d"])).toEqual(["a", "c", "d"]);
    expect(touchRecent(order, null, ["b"])).toEqual(["b"]);
  });

  it("cycles the switcher forwards and backwards", () => {
    expect(switcherIndex(3, null, false)).toBe(1);
    expect(switcherIndex(3, null, true)).toBe(2);
    expect(switcherIndex(3, 2, false)).toBe(0);
    expect(switcherIndex(3, 0, true)).toBe(2);
    expect(switcherIndex(1, null, false)).toBe(0);
  });

  it("finds tabs to the right and saved tabs of a group", () => {
    expect(keysToRight(groups, "scratch:1")).toEqual(["b", "c"]);
    expect(keysToRight(groups, "c")).toEqual([]);
    expect(keysToRight(groups, "missing")).toEqual([]);
    expect(savedKeys(groups, "g1", new Set(["b"]), key => key.startsWith("scratch:"))).toEqual(["a", "c"]);
    expect(savedKeys(groups, "gone", new Set(), () => false)).toEqual([]);
  });
});
