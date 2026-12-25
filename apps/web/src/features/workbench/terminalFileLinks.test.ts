import { describe, expect, it } from "vitest";
import { filesEndingWith, rootFileForLink, splitLocalFile } from "./terminalFileLinks";

const root = (id: string, path: string, extra: { available?: boolean; scratch?: boolean } = {}) => ({ id, path, available: extra.available ?? true, ...(extra.scratch ? { scratch: true } : {}) });

describe("ADR0446 terminal file links to workspace roots", () => {
  it("resolves a path relative to the terminal directory inside a root", () => {
    const roots = [root("a", "/Users/dev/workspace")];
    expect(rootFileForLink(roots, "/Users/dev/workspace", "src/main.ts")).toEqual({ root: roots[0], relative: "src/main.ts" });
    expect(rootFileForLink(roots, "/Users/dev/workspace/apps/", "web/a.ts")).toEqual({ root: roots[0], relative: "apps/web/a.ts" });
    // The terminal may sit above the root when the link enters it.
    expect(rootFileForLink([root("b", "/Users/dev/workspace/apps")], "/Users/dev/workspace", "apps/web/a.ts")?.relative).toBe("web/a.ts");
  });

  it("prefers the deepest root and ignores unavailable, scratch and unrelated roots", () => {
    const outer = root("outer", "/w"), inner = root("inner", "/w/pkg/");
    expect(rootFileForLink([outer, inner], "/w", "pkg/x.rs")).toEqual({ root: inner, relative: "x.rs" });
    expect(rootFileForLink([root("off", "/w", { available: false })], "/w", "x.rs")).toBeNull();
    expect(rootFileForLink([root("s", "/w", { scratch: true })], "/w", "x.rs")).toBeNull();
    // A sibling folder that only shares a name prefix is not inside the root.
    expect(rootFileForLink([root("a", "/w/app")], "/w", "application/x.rs")).toBeNull();
    expect(rootFileForLink([root("a", "/")], "/etc", "hosts.txt")?.relative).toBe("etc/hosts.txt");
  });

  it("matches Windows paths case-insensitively with either separator", () => {
    const roots = [root("w", "C:\\Users\\Dev\\Proj")];
    expect(rootFileForLink(roots, "c:\\users\\dev\\proj\\src", "lib/x.ts")).toEqual({ root: roots[0], relative: "src/lib/x.ts" });
    expect(rootFileForLink(roots, "/Users/dev/proj", "x.ts")).toBeNull();
  });

  it("matches absolute paths inside a root (including the root itself) and rejects outside or home paths", () => {
    const outer = root("outer", "/Users/dev/workspace"), inner = root("inner", "/Users/dev/workspace/apps");
    expect(rootFileForLink([outer, inner], "/tmp", "/Users/dev/workspace/apps/web/a.ts")).toEqual({ root: inner, relative: "web/a.ts" });
    expect(rootFileForLink([outer, inner], "/tmp", "/Users/dev/workspace/apps")).toEqual({ root: inner, relative: "" });
    expect(rootFileForLink([root("w", "C:\\Users\\Dev\\Proj")], "D:\\other", "c:/users/dev/proj/src/a.ts")).toEqual({ root: root("w", "C:\\Users\\Dev\\Proj"), relative: "src/a.ts" });
    expect(rootFileForLink([outer], "/Users/dev/workspace", "~/Desktop/a.ts")).toBeNull();
    expect(rootFileForLink([outer], "/Users/dev/workspace", "/Users/dev/workspace/../secret.ts")).toBeNull();
  });

  it("refuses links that could leave the directory", () => {
    const roots = [root("a", "/w")];
    for (const link of ["/etc/hosts", "../w/x.ts", "a/../x.ts", "a//x.ts", "./x.ts", ""]) expect(rootFileForLink(roots, "/w", link)).toBeNull();
  });
});

describe("ADR0583 bare file names", () => {
  it("splits files outside the roots into a folder and a name", () => {
    expect(splitLocalFile("/w", "~/Desktop/a.md")).toEqual({ directory: "~/Desktop", name: "a.md" });
    expect(splitLocalFile("/w", "~/a.md")).toEqual({ directory: "~/", name: "a.md" });
    expect(splitLocalFile("/w", "/a.md")).toEqual({ directory: "/", name: "a.md" });
    expect(splitLocalFile("/w/", "x/a.md")).toEqual({ directory: "/w/x", name: "a.md" });
    expect(splitLocalFile("C:\\w", "D:\\x\\a.md")).toEqual({ directory: "D:\\x", name: "a.md" });
    for (const link of ["../a.md", "/w/../a.md", "//host/a.md", "\\\\host\\a.md"]) expect(splitLocalFile("/w", link)).toBeNull();
  });

  it("matches whole path segments of a listing", () => {
    expect(filesEndingWith(["a.ts", "x/a.ts", "x/ba.ts", "x/a.ts/b"], "a.ts")).toEqual(["a.ts", "x/a.ts"]);
  });
});
