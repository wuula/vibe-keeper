import { describe, expect, it } from "vitest";
import type { GitStatusEntry } from "./api";
import { changeRows, rootRelative, stageState, statusLetter, visibleRange } from "./changeList";

const entry = (path: string, index: GitStatusEntry["index"], worktree: GitStatusEntry["worktree"], extra: Partial<GitStatusEntry> = {}): GitStatusEntry => ({ path, index, worktree, ...extra });

describe("change list", () => {
  it("groups conflicts, changes and untracked files in order", () => {
    const rows = changeRows([
      entry("z.txt", "unmodified", "untracked"),
      entry("src/b.ts", "unmodified", "modified"),
      entry("a.ts", "modified", "unmodified"),
      entry("c.txt", "unmodified", "modified", { conflict: "both_modified" }),
    ]);
    expect(rows.map(row => row.kind === "section" ? `#${row.section}:${row.count}` : row.entry.path)).toEqual(["#conflicts:1", "c.txt", "#changes:2", "a.ts", "src/b.ts", "#untracked:1", "z.txt"]);
    const file = rows.find(row => row.kind === "file" && row.entry.path === "src/b.ts");
    expect(file).toMatchObject({ name: "b.ts", folder: "src", letter: "M", stage: "unstaged" });
  });

  it("ADR0473 lists files flat, sorted by file name and then by folder", () => {
    const rows = changeRows([
      entry("backend/app/services.py", "unmodified", "modified"),
      entry("README.md", "unmodified", "modified"),
      entry("frontend/src/App.vue", "unmodified", "modified"),
      entry("backend/tests/unit/test_a.py", "unmodified", "modified"),
      entry("docs/app.vue", "unmodified", "modified"),
      entry("backend/app/security.py", "unmodified", "modified"),
    ]);
    expect(rows.map(row => row.kind === "section" ? `#${row.count}` : `${row.name}|${row.folder}`)).toEqual([
      "#6",
      "app.vue|docs",
      "App.vue|frontend/src",
      "README.md|",
      "security.py|backend/app",
      "services.py|backend/app",
      "test_a.py|backend/tests/unit",
    ]);
  });

  it("hides the files of collapsed sections but keeps their headers", () => {
    const rows = changeRows([entry("a", "modified", "unmodified"), entry("b", "unmodified", "untracked")], new Set(["changes"]));
    expect(rows.map(row => row.kind === "section" ? `#${row.section}:${row.collapsed}` : row.kind === "file" ? row.entry.path : "")).toEqual(["#changes:true", "#untracked:false", "b"]);
  });

  it("derives index checkbox states and letters", () => {
    expect(stageState(entry("a", "modified", "unmodified"))).toBe("staged");
    expect(stageState(entry("a", "modified", "modified"))).toBe("partial");
    expect(stageState(entry("a", "unmodified", "deleted"))).toBe("unstaged");
    expect(stageState(entry("a", "unmodified", "untracked"))).toBe("unstaged");
    expect(statusLetter(entry("a", "added", "modified"))).toBe("A");
    expect(statusLetter(entry("a", "renamed", "unmodified", { original_path: "b" }))).toBe("R");
    expect(statusLetter(entry("a", "unmodified", "deleted"))).toBe("D");
    expect(statusLetter(entry("a", "type_changed", "unmodified"))).toBe("T");
    expect(statusLetter(entry("a", "unmodified", "modified", { conflict: "both_added" }))).toBe("!");
    expect(statusLetter(entry("a", "unmodified", "untracked"))).toBe("U");
  });

  it("maps repository paths below the workspace root", () => {
    expect(rootRelative("", { kind: "inside" }, "src/a.ts")).toBe("src/a.ts");
    expect(rootRelative("libs/inner", { kind: "inside" }, "a.ts")).toBe("libs/inner/a.ts");
    expect(rootRelative("", { kind: "contains_root", prefix: "docs" }, "docs/guide.md")).toBe("guide.md");
    expect(rootRelative("", { kind: "contains_root", prefix: "docs" }, "other/x.md")).toBeNull();
    expect(rootRelative("", { kind: "contains_root", prefix: "docs" }, "docs2/x.md")).toBeNull();
  });

  it("computes the visible window of a fixed-height list", () => {
    expect(visibleRange(1000, 24, 0, 240, 2)).toEqual({ start: 0, end: 12 });
    expect(visibleRange(1000, 24, 2400, 240, 2)).toEqual({ start: 98, end: 112 });
    expect(visibleRange(5, 24, 0, 240, 2)).toEqual({ start: 0, end: 5 });
  });
});
