import { expect, test } from "vitest";
import { directoryNeedsRefresh, fileBrowserKey, fileBrowserState, fullFilePath, NO_SELECTION, retainRootStates, storeDirectory } from "./projectFilesState";

test("browser keys ignore object property order but isolate target generations and roots", () => {
  const target = { kind: "terminal" as const, terminal_id: "one", host_generation: "generation" };
  expect(fileBrowserKey(target, "/project")).toBe(fileBrowserKey({ host_generation: "generation", terminal_id: "one", kind: "terminal" }, "/project"));
  expect(fileBrowserKey(target, "/project")).not.toBe(fileBrowserKey({ ...target, host_generation: "other" }, "/project"));
  expect(fileBrowserKey(target, "/project")).not.toBe(fileBrowserKey(target, "/other"));
});

test("browser state keeps only eight targets in LRU order", () => {
  const prefix = crypto.randomUUID();
  const first = fileBrowserState(`${prefix}:first`);
  first.selected = "kept";
  for (let index = 0; index < 7; index += 1) fileBrowserState(`${prefix}:${index}`);
  expect(fileBrowserState(`${prefix}:first`)).toBe(first);
  for (let index = 7; index < 15; index += 1) fileBrowserState(`${prefix}:${index}`);
  expect(fileBrowserState(`${prefix}:first`).selected).toBe("");
});

test("directory cache bounds directory count entry count and path bytes", () => {
  const state = fileBrowserState(crypto.randomUUID());
  const empty = { entries: [], truncated: false, has_more: false };
  for (let index = 0; index < 32; index += 1) expect(storeDirectory(state, `${index}`, empty)).toBe(true);
  expect(storeDirectory(state, "excess", empty)).toBe(false);
  const entry = { name: "file", relative_path: "file", directory: false, openable: true };
  expect(storeDirectory(state, "0", { ...empty, entries: Array.from({ length: 4001 }, () => entry) })).toBe(false);
  expect(storeDirectory(state, "0", { ...empty, entries: [{ ...entry, name: "x".repeat(1024 * 1024 + 1) }] })).toBe(false);
  expect(state.directories.get("0")?.entries).toEqual([]);
});

test("full paths preserve platform separators and root paths without shell escaping", () => {
  expect(fullFilePath("/", "src/a ' $.ts")).toBe("/src/a ' $.ts");
  expect(fullFilePath("/project/", "src/main.ts")).toBe("/project/src/main.ts");
  expect(fullFilePath("C:\\", "src/main.ts")).toBe("C:\\src\\main.ts");
  expect(fullFilePath("\\\\server\\share", "src/main.ts")).toBe("\\\\server\\share\\src\\main.ts");
});

test("directory freshness expires at fifteen seconds and treats clock rollback as stale", () => {
  const state = fileBrowserState(crypto.randomUUID());
  storeDirectory(state, "", { entries: [], truncated: false, has_more: false }, 20_000);
  const page = state.directories.get("")!;
  expect(directoryNeedsRefresh(page, 34_999)).toBe(false);
  expect(directoryNeedsRefresh(page, 35_000)).toBe(true);
  expect(directoryNeedsRefresh(page, 19_999)).toBe(true);
});

test("ADR0428 workspace roots start collapsed and unselected, outlive the target LRU and drop when removed", () => {
  const root = { kind: "root" as const, root_id: crypto.randomUUID() };
  const key = fileBrowserKey(root, "/project");
  expect(key).not.toBe(fileBrowserKey({ kind: "root", root_id: crypto.randomUUID() }, "/project"));
  const state = fileBrowserState(key, { root: true });
  expect(state.rootExpanded).toBe(false);
  expect(state.selected).toBe(NO_SELECTION);
  state.expanded.add("src");
  for (let index = 0; index < 20; index += 1) fileBrowserState(`${crypto.randomUUID()}:terminal`);
  expect(fileBrowserState(key, { root: true })).toBe(state);
  retainRootStates([]);
  expect(fileBrowserState(key, { root: true })).not.toBe(state);
});

test("a root's full path is the directory itself", () => {
  expect(fullFilePath("/project", "")).toBe("/project");
  expect(fullFilePath("C:\\project\\", "src/a.ts")).toBe("C:\\project\\src\\a.ts");
});
