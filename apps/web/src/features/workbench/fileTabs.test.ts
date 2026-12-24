import { expect, test } from "vitest";
import { cachedFileContent, dropFileContent, fileDraft, keepFileDraft, markFileOpen, FILE_CONTENT_MAX_BYTES, FILE_TABS_MAX, fileTabKey, openFileTab, storeFileContent, type FileTab } from "./fileTabs";

const request = (relative: string) => ({ rootId: "root", rootPath: "/project", relative });

test("every open is a regular tab and reopening touches the existing one", () => {
  let tabs: FileTab[] = openFileTab([], request("a.ts"), 1);
  expect(tabs).toMatchObject([{ key: fileTabKey("root", "a.ts"), name: "a.ts", touched: 1 }]);
  tabs = openFileTab(tabs, request("src/b.ts"), 2);
  tabs = openFileTab(tabs, request("a.ts"), 3);
  expect(tabs.map(tab => [tab.name, tab.touched])).toEqual([["a.ts", 3], ["b.ts", 2]]);
});

test("opening beyond the limit closes the least recently used other tab", () => {
  let tabs: FileTab[] = [];
  for (let index = 0; index < FILE_TABS_MAX; index += 1) tabs = openFileTab(tabs, request(`f${index}`), index);
  tabs = openFileTab(tabs, request("f0"), 100);
  tabs = openFileTab(tabs, request("new"), 101);
  expect(tabs).toHaveLength(FILE_TABS_MAX);
  expect(tabs.map(tab => tab.name)).toContain("f0");
  expect(tabs.map(tab => tab.name)).not.toContain("f1");
});

test("open file content is bounded in total and dropped with its tab", () => {
  const big = { kind: "text" as const, text: "", bytes: FILE_CONTENT_MAX_BYTES - 10, size: 0, revision: "r", encoding: "utf8" as const, eol: "none" as const };
  expect(storeFileContent("one", big)).toBe(true);
  expect(storeFileContent("two", { ...big, bytes: 11 })).toBe(false);
  expect(storeFileContent("one", { ...big, bytes: FILE_CONTENT_MAX_BYTES })).toBe(true);
  dropFileContent("one");
  expect(cachedFileContent("one")).toBeUndefined();
  expect(storeFileContent("two", { ...big, bytes: 11 })).toBe(true);
  dropFileContent("two");
});

test("tabs with unsaved edits are never closed for room", () => {
  let tabs: FileTab[] = openFileTab([], request("edited.ts"), 1);
  const dirty = new Set([fileTabKey("root", "edited.ts")]);
  for (let index = 0; index < FILE_TABS_MAX + 2; index += 1) tabs = openFileTab(tabs, request(`f${index}`), 10 + index, dirty);
  expect(tabs).toHaveLength(FILE_TABS_MAX);
  expect(tabs.map(tab => tab.name)).toContain("edited.ts");
});

test("a draft cannot be revived by an editor that unmounts after its tab closed", () => {
  keepFileDraft("draft", "edited");
  expect(fileDraft("draft")).toBe("edited");
  dropFileContent("draft");
  keepFileDraft("draft", "late unmount");
  expect(fileDraft("draft")).toBeUndefined();
  markFileOpen("draft");
  keepFileDraft("draft", "reopened");
  expect(fileDraft("draft")).toBe("reopened");
  dropFileContent("draft");
});
