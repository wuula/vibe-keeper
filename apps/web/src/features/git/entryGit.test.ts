import { describe, expect, it } from "vitest";
import type { GitRepository, GitStatusEntry } from "./api";
import { entryWritePaths, repoForEntry } from "./entryGit";

const repo = (path: string, scope: GitRepository["scope"] = { kind: "inside" }): GitRepository => ({ repo: path, name: path || "root", scope, linked: false });
const entry = (path: string, index: GitStatusEntry["index"], worktree: GitStatusEntry["worktree"], extra: Partial<GitStatusEntry> = {}): GitStatusEntry => ({ path, index, worktree, ...extra });

describe("repoForEntry", () => {
  it("maps files, folders and repository roots to repository paths", () => {
    const repositories = [repo(""), repo("vendor/lib")];
    expect(repoForEntry(repositories, "src/app.ts")).toEqual({ repository: repositories[0], path: "src/app.ts" });
    expect(repoForEntry(repositories, "")).toEqual({ repository: repositories[0], path: "" });
    expect(repoForEntry(repositories, "vendor/lib")).toEqual({ repository: repositories[1], path: "" });
    expect(repoForEntry(repositories, "vendor/lib/a.c")).toEqual({ repository: repositories[1], path: "a.c" });
    expect(repoForEntry(repositories, "vendor/library")).toEqual({ repository: repositories[0], path: "vendor/library" });
  });

  it("prefixes paths when the workspace root sits inside a larger repository", () => {
    const outer = repo("", { kind: "contains_root", prefix: "apps/web" });
    expect(repoForEntry([outer], "src")).toEqual({ repository: outer, path: "apps/web/src" });
    expect(repoForEntry([outer], "")).toEqual({ repository: outer, path: "apps/web" });
  });

  it("returns null outside every repository", () => {
    expect(repoForEntry([repo("nested")], "other/file.txt")).toBeNull();
    expect(repoForEntry([], "a")).toBeNull();
  });
});

describe("entryWritePaths", () => {
  const status = [
    entry("src/a.ts", "unmodified", "modified"),
    entry("src/b.ts", "added", "unmodified"),
    entry("src/c.ts", "modified", "modified"),
    entry("src/new.ts", "unmodified", "untracked"),
    entry("src/conflict.ts", "modified", "modified", { conflict: "both_modified" }),
    entry("srcx/d.ts", "unmodified", "modified"),
    entry("lib/moved.ts", "renamed", "unmodified", { original_path: "src/old.ts" }),
  ];

  it("picks working-tree changes to stage below a folder, skipping conflicts and sibling prefixes", () => {
    expect(entryWritePaths(status, "src", "stage")).toEqual(["src/a.ts", "src/c.ts", "src/new.ts"]);
  });

  it("picks index changes to unstage and keeps both sides of a rename", () => {
    expect(entryWritePaths(status, "src", "unstage")).toEqual(["src/b.ts", "src/c.ts", "lib/moved.ts", "src/old.ts"]);
  });

  it("rolls back any change for one file or the whole repository", () => {
    expect(entryWritePaths(status, "src/a.ts", "rollback")).toEqual(["src/a.ts"]);
    expect(entryWritePaths(status, "", "rollback")).toHaveLength(7);
    expect(entryWritePaths(status, "docs", "stage")).toEqual([]);
  });
});
