import { expect, test } from "vitest";
import { EDITOR_GROUPS_MAX, EDITOR_GROUP_MIN_RATIO, allKeys, canSplit, closeTabs, emptyEditorGroups, focusGroup, focusedTab, moveTab, openSplitCopy, openTab, reorderTab, resizeGroups, selectTab, sortPinnedInGroup, splitRight } from "./editorGroups";

const opened = (...keys: string[]) => keys.reduce((state, key) => openTab(state, key), emptyEditorGroups());

test("tabs open after the active tab of the focused group and an open tab is focused, not duplicated", () => {
  let state = opened("a", "b");
  state = selectTab(state, "a");
  state = openTab(state, "c");
  expect(state.groups[0].keys).toEqual(["a", "c", "b"]);
  state = openTab(state, "b");
  expect(state.groups[0]).toMatchObject({ keys: ["a", "c", "b"], active: "b" });
});

test("split right moves the tab into a new group beside it, up to the group limit", () => {
  let state = opened("a", "b", "c", "d");
  expect(canSplit(opened("only"), "only")).toBe(false);
  state = splitRight(state, "d");
  expect(state.groups.map(group => group.keys)).toEqual([["a", "b", "c"], ["d"]]);
  expect(state.ratios).toEqual([0.5, 0.5]);
  expect(state.focused).toBe(state.groups[1].id);
  expect(state.groups[0].active).toBe("c");
  // New files open in the focused group.
  state = openTab(state, "e");
  expect(state.groups[1].keys).toEqual(["d", "e"]);
  state = splitRight(state, "a");
  expect(state.groups).toHaveLength(EDITOR_GROUPS_MAX);
  expect(state.groups.map(group => group.keys)).toEqual([["b", "c"], ["a"], ["d", "e"]]);
  expect(canSplit(state, "b")).toBe(false);
});

test("moving or closing the last tab of a group removes the group and keeps the focus valid", () => {
  let state = splitRight(opened("a", "b"), "b");
  const [left, right] = state.groups;
  state = moveTab(state, "b", left.id, 0);
  expect(state.groups).toHaveLength(1);
  expect(state.groups[0]).toMatchObject({ id: left.id, keys: ["b", "a"], active: "b" });
  expect(state.ratios).toEqual([1]);
  state = splitRight(state, "a");
  state = closeTabs(state, new Set(["a"]));
  expect(state.groups.map(group => group.id)).toEqual([left.id]);
  expect(state.focused).toBe(left.id);
  expect(right.id).not.toBe(left.id);
  state = closeTabs(state, new Set(["b"]));
  expect(state.groups).toHaveLength(1);
  expect(focusedTab(state)).toBeNull();
});

test("closing the active tab activates its neighbour and focus follows clicks", () => {
  let state = opened("a", "b", "c");
  state = selectTab(state, "b");
  state = closeTabs(state, new Set(["b"]));
  expect(state.groups[0].active).toBe("c");
  state = splitRight(state, "c");
  state = focusGroup(state, state.groups[0].id);
  expect(focusedTab(state)).toBe("a");
  state = reorderTab(splitRight(openTab(state, "x"), "x"), "x", 0);
  expect(allKeys(state).sort()).toEqual(["a", "c", "x"]);
});

test("group widths stay above the minimum share", () => {
  const grown = resizeGroups([0.5, 0.5], 0, 0.2);
  expect(grown[0]).toBeCloseTo(0.7);
  expect(grown[1]).toBeCloseTo(0.3);
  const squeezed = resizeGroups([0.5, 0.5], 0, -1);
  expect(squeezed[0]).toBe(EDITOR_GROUP_MIN_RATIO);
  expect(squeezed[0] + squeezed[1]).toBeCloseTo(1);
  expect(resizeGroups([1], 0, 0.3)).toEqual([1]);
});

test("ADR0461 split copy opens beside source and pinned tabs group left", () => {
  let state = opened("a", "b", "c");
  state = sortPinnedInGroup(state, "c", new Set(["c"]));
  expect(state.groups[0].keys).toEqual(["c", "a", "b"]);
  state = openSplitCopy(state, "a", "a#split-1");
  expect(state.groups).toHaveLength(2);
  expect(state.groups[1].keys).toEqual(["a#split-1"]);
  expect(focusedTab(state)).toBe("a#split-1");
});
