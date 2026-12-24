import { describe, expect, it } from "vitest";
import type { GitRepository } from "./api";
import { repoForFile } from "./fileRepo";

const repo = (path: string, scope: GitRepository["scope"] = { kind: "inside" }): GitRepository => ({ repo: path, name: path || "root", scope, linked: false });

describe("file to repository mapping", () => {
  it("picks the deepest repository that contains the file", () => {
    const repositories = [repo(""), repo("libs/inner"), repo("libs")];
    expect(repoForFile(repositories, "src/a.ts")).toMatchObject({ path: "src/a.ts", repository: { repo: "" } });
    expect(repoForFile(repositories, "libs/inner/x.ts")).toMatchObject({ path: "x.ts", repository: { repo: "libs/inner" } });
    expect(repoForFile(repositories, "libs/y.ts")).toMatchObject({ path: "y.ts", repository: { repo: "libs" } });
    expect(repoForFile(repositories, "libs/innerx/z.ts")).toMatchObject({ path: "innerx/z.ts", repository: { repo: "libs" } });
  });

  it("prefixes paths when the root is part of a larger repository", () => {
    expect(repoForFile([repo("", { kind: "contains_root", prefix: "docs" })], "guide.md")).toMatchObject({ path: "docs/guide.md" });
  });

  it("returns nothing outside every repository", () => {
    expect(repoForFile([repo("libs")], "src/a.ts")).toBeNull();
    expect(repoForFile([], "a.ts")).toBeNull();
  });
});
