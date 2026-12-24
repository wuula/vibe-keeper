import { describe, expect, it } from "vitest";
import { decodeBase64Text, defaultDiffMode, lineChanges, normalizeNewlines } from "./diffModel";

describe("diff model", () => {
  it("defaults to HEAD against the working tree unless only the index changed", () => {
    expect(defaultDiffMode({ index: "unmodified", worktree: "modified" })).toBe("head_worktree");
    expect(defaultDiffMode({ index: "modified", worktree: "modified" })).toBe("head_worktree");
    expect(defaultDiffMode({ index: "added", worktree: "unmodified" })).toBe("head_index");
    expect(defaultDiffMode({ index: "unmodified", worktree: "untracked" })).toBe("head_worktree");
  });

  it("decodes UTF-8 blobs and drops a byte-order mark", () => {
    const base64 = btoa(String.fromCharCode(...new TextEncoder().encode("﻿你好\r\nworld")));
    expect(decodeBase64Text(base64)).toBe("你好\r\nworld");
    expect(normalizeNewlines("a\r\nb\r\n")).toBe("a\nb\n");
  });

  it("ignores whitespace-only edits and maps changes to original offsets", () => {
    const a = "one\n  two\nthree\nfour";
    const b = "one\ntwo   \nTHREE\nfour";
    const changes = lineChanges(a, b)!;
    expect(changes).toHaveLength(1);
    const [change] = changes;
    expect(a.slice(change.fromA, change.toA)).toBe("three\n");
    expect(b.slice(change.fromB, change.toB)).toBe("THREE\n");
  });

  it("handles insertions at the end and empty sides", () => {
    const added = lineChanges("a\nb", "a\nb\nc")!;
    expect(added).toHaveLength(1);
    expect("a\nb\nc".slice(added[0].fromB, added[0].toB)).toContain("c");
    const fromEmpty = lineChanges("", "x\ny")!;
    expect(fromEmpty.length).toBeGreaterThan(0);
    expect(lineChanges("same\n", "same\n")).toEqual([]);
  });

  it("stays fast on ten thousand lines", () => {
    const base = Array.from({ length: 10_000 }, (_, i) => `line ${i} value_${i % 97}`);
    const edited = base.map((line, i) => i % 50 === 0 ? `${line} // edited` : i % 7 === 0 ? `  ${line}` : line);
    const started = performance.now();
    const changes = lineChanges(base.join("\n"), edited.join("\n"))!;
    expect(performance.now() - started).toBeLessThan(1_000);
    expect(changes).toHaveLength(200);
  });
});
