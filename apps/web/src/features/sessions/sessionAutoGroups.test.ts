import { describe, expect, it } from "vitest";
import { AUTO_GROUPS_KEY, autoGroupPath, loadAutoGroups, pathsNeedingToplevel, saveAutoGroups, workspaceGroup } from "./sessionAutoGroups";

const memory = (initial: Record<string, string> = {}) => {
  const values = new Map(Object.entries(initial));
  let writes = 0;
  return { getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => { writes += 1; values.set(key, value); }, writes: () => writes };
};

describe("ADR0513 session auto groups", () => {
  it("picks the deepest workspace root containing the directory, by whole path segments", () => {
    const roots = ["/work/mono", "/work/mono/apps/web", "/work/other"];
    expect(workspaceGroup("/work/mono", roots)).toBe("/work/mono");
    expect(workspaceGroup("/work/mono/docs", roots)).toBe("/work/mono");
    expect(workspaceGroup("/work/mono/apps/web/src", roots)).toBe("/work/mono/apps/web");
    expect(workspaceGroup("/work/mono-tools", roots)).toBeNull();
    expect(workspaceGroup("/work", roots)).toBeNull();
    expect(workspaceGroup("", roots)).toBeNull();
  });

  it("treats both separators alike, ignores trailing separators and drive letter case", () => {
    expect(workspaceGroup("C:\\Work\\Repo\\src", ["c:/work/repo/"])).toBe("c:/work/repo/");
    expect(workspaceGroup("/work/repo/", ["/work/repo"])).toBe("/work/repo");
    expect(workspaceGroup("/Work/Repo/src", ["/work/repo"])).toBeNull();
    expect(workspaceGroup("/anything", ["/"])).toBe("/");
  });

  it("orders workspace root, Git top level, then the directory itself", () => {
    const toplevels = new Map<string, string | null>([["/code/app/src", "/code/app"], ["/code/inside/x", "/code"], ["/tmp/notes", null]]);
    const roots = ["/code/inside"];
    expect(autoGroupPath("/code/app/src", roots, toplevels)).toBe("/code/app");
    expect(autoGroupPath("/code/inside/x", roots, toplevels)).toBe("/code/inside");
    expect(autoGroupPath("/tmp/notes", roots, toplevels)).toBe("/tmp/notes");
    expect(autoGroupPath("/unknown", roots, toplevels)).toBe("/unknown");
    expect(autoGroupPath("", roots, toplevels)).toBe("");
  });

  it("asks the Service only for distinct directories outside every workspace root", () => {
    expect(pathsNeedingToplevel(["/a/x", "/a/x", "/b", "", "/a"], ["/a"])).toEqual(["/b"]);
  });

  it("stores groups for the mini window, writes only on change and rejects bad data", () => {
    const storage = memory();
    expect(saveAutoGroups(storage, { "/r/src": "/r" })).toBe(true);
    expect(saveAutoGroups(storage, { "/r/src": "/r" })).toBe(true);
    expect(storage.writes()).toBe(1);
    expect(loadAutoGroups(storage)).toEqual({ "/r/src": "/r" });
    expect(loadAutoGroups(memory({ [AUTO_GROUPS_KEY]: "{" }))).toEqual({});
    expect(loadAutoGroups(memory({ [AUTO_GROUPS_KEY]: JSON.stringify({ version: 2, groups: {} }) }))).toEqual({});
    expect(loadAutoGroups(memory({ [AUTO_GROUPS_KEY]: JSON.stringify({ version: 1, groups: { a: 1 } }) }))).toEqual({});
    const many = Object.fromEntries(Array.from({ length: 4097 }, (_, index) => [`/p/${index}`, "/p"]));
    expect(saveAutoGroups(storage, many)).toBe(false);
    expect(saveAutoGroups(storage, { [`/${"x".repeat(8000)}`]: "/" })).toBe(true);
  });
});
