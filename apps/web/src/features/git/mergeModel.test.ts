import { describe, expect, it } from "vitest";
import { autoResolve, choose, conflictsOf, joinResult, parseMerged } from "./mergeModel";

const merged = "TOP\nmiddle\n<<<<<<< ours\nbottom ours\n||||||| base\nbottom\n=======\nbottom theirs\n>>>>>>> theirs\ntail\n";

describe("merge model", () => {
  it("parses clean text and diff3 conflicts", () => {
    const segments = parseMerged(merged);
    expect(segments).toEqual([
      { kind: "clean", text: "TOP\nmiddle\n" },
      { kind: "conflict", ours: "bottom ours\n", base: "bottom\n", theirs: "bottom theirs\n" },
      { kind: "clean", text: "tail\n" },
    ]);
  });

  it("applies choices and joins the result", () => {
    const segments = parseMerged(merged);
    const [conflict] = conflictsOf(segments);
    expect(choose(conflict, "theirs")).toBe("bottom theirs\n");
    expect(choose(conflict, "ours_then_theirs")).toBe("bottom ours\nbottom theirs\n");
    expect(choose(conflict, "theirs_then_ours")).toBe("bottom theirs\nbottom ours\n");
    expect(choose(conflict, "base")).toBe("bottom\n");
    expect(joinResult(segments, ["mine\n"])).toBe("TOP\nmiddle\nmine\ntail\n");
    // Unresolved conflicts fall back to the base text.
    expect(joinResult(segments, [])).toBe("TOP\nmiddle\nbottom\ntail\n");
  });

  it("keeps CRLF endings, handles missing base sections and empty sides", () => {
    const crlf = "a\r\n<<<<<<< ours\r\nx\r\n=======\r\ny\r\n>>>>>>> theirs\r\n";
    const segments = parseMerged(crlf);
    expect(segments[1]).toEqual({ kind: "conflict", ours: "x\r\n", base: "", theirs: "y\r\n" });
    expect(joinResult(segments, ["x\r\n"])).toBe("a\r\nx\r\n");
    const deleted = parseMerged("<<<<<<< ours\n||||||| base\nold\n=======\nnew\n>>>>>>> theirs\n");
    expect(choose(conflictsOf(deleted)[0], "ours_then_theirs")).toBe("new\n");
  });

  it("treats a file without markers as one clean segment", () => {
    expect(parseMerged("plain\ntext")).toEqual([{ kind: "clean", text: "plain\ntext" }]);
    expect(conflictsOf(parseMerged(""))).toEqual([]);
  });
});

describe("magic wand", () => {
  const conflict = (ours: string, base: string, theirs: string) => ({ kind: "conflict" as const, ours, base, theirs });
  it("resolves identical and whitespace-only differences", () => {
    expect(autoResolve(conflict("a\n", "x\n", "a\n"))).toEqual({ text: "a\n", reason: "identical" });
    expect(autoResolve(conflict("f(a,  b)\n", "x\n", "f(a, b)\n"))).toEqual({ text: "f(a,  b)\n", reason: "whitespace" });
    expect(autoResolve(conflict("  old\n", "old\n", "new\n"))).toEqual({ text: "new\n", reason: "one_side" });
  });
  it("unions import-only additions and keeps real conflicts", () => {
    const merged = autoResolve(conflict("import a from 'a';\nimport b from 'b';\n", "import a from 'a';\n", "import a from 'a';\nimport c from 'c';\n"));
    expect(merged).toEqual({ text: "import a from 'a';\nimport b from 'b';\nimport c from 'c';\n", reason: "imports" });
    expect(autoResolve(conflict("use std::fs;\n", "", "use std::io;\n"))?.text).toBe("use std::fs;\nuse std::io;\n");
    expect(autoResolve(conflict("x = 1\n", "x = 0\n", "x = 2\n"))).toBeNull();
    // Removing a base import is not an "only adds" change.
    expect(autoResolve(conflict("import b from 'b';\n", "import a from 'a';\n", "import a from 'a';\nimport c from 'c';\n"))).toBeNull();
  });
});
