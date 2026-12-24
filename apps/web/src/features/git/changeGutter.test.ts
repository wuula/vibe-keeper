import { describe, expect, it } from "vitest";
import { EditorState } from "@codemirror/state";
import { changeField, changeIndexAt, changeSummary, revertChangeSpec, setChangeBase } from "./changeGutter";

function state(text: string, base: string) {
  const initial = EditorState.create({ doc: text, extensions: [changeField] });
  return initial.update({ effects: setChangeBase.of(base) }).state;
}

describe("change gutter", () => {
  it("classifies added, modified and deleted lines against HEAD", () => {
    const base = "a\nb\nc\nd\ne\nf\ng\nh\ni\n";
    const current = state("a\nB\nc\nd\ne\nnew\nf\ng\nh\n", base);
    expect(changeSummary(current)).toEqual([
      { kind: "modified", fromLine: 2, toLine: 2 },
      { kind: "added", fromLine: 6, toLine: 6 },
      { kind: "deleted", fromLine: 10, toLine: 10 },
    ]);
  });

  it("finds the change under the cursor line for the editor context menu", () => {
    const current = state("a\nB\nc\nd\ne\nnew\nf\ng\nh\n", "a\nb\nc\nd\ne\nf\ng\nh\ni\n");
    const lineStart = (n: number) => current.doc.line(n).from;
    expect(changeIndexAt(current, lineStart(2) + 1)).toBe(0);
    expect(changeIndexAt(current, lineStart(6))).toBe(1);
    expect(changeIndexAt(current, lineStart(1))).toBe(-1);
    expect(changeIndexAt(current, lineStart(4))).toBe(-1);
    expect(changeIndexAt(EditorState.create({ doc: "x" }), 0)).toBe(-1);
  });

  it("updates incrementally as the buffer changes", () => {
    let current = state("a\nb\nc\n", "a\nb\nc\n");
    expect(changeSummary(current)).toEqual([]);
    current = current.update({ changes: { from: 2, to: 3, insert: "X" } }).state;
    expect(changeSummary(current)).toEqual([{ kind: "modified", fromLine: 2, toLine: 2 }]);
    current = current.update({ changes: { from: 2, to: 3, insert: "b" } }).state;
    expect(changeSummary(current)).toEqual([]);
  });

  it("reverts one change in the buffer and leaves the others", () => {
    const base = "one\ntwo\nthree\nfour\n";
    let current = state("ONE\ntwo\nthree\nfour\nfive\n", base);
    expect(changeSummary(current).map(row => row.kind)).toEqual(["modified", "added"]);
    current = current.update(revertChangeSpec(current, 0)!).state;
    expect(current.doc.toString()).toBe("one\ntwo\nthree\nfour\nfive\n");
    current = current.update(revertChangeSpec(current, 0)!).state;
    expect(current.doc.toString()).toBe(base);
    expect(changeSummary(current)).toEqual([]);
  });

  it("restores deleted lines, including at the end without a trailing newline", () => {
    let current = state("a\nc", "a\nb\nc");
    current = current.update(revertChangeSpec(current, 0)!).state;
    expect(current.doc.toString()).toBe("a\nb\nc");
    let tail = state("a\nb", "a\nb\nc");
    tail = tail.update(revertChangeSpec(tail, 0)!).state;
    expect(tail.doc.toString()).toBe("a\nb\nc");
    let added = state("a\nb\nc", "a\nb");
    added = added.update(revertChangeSpec(added, 0)!).state;
    expect(added.doc.toString()).toBe("a\nb");
  });

  it("treats CRLF bases like the editor's line model and clears with a null base", () => {
    const current = state("a\nb\n", "a\r\nb\r\n");
    expect(changeSummary(current)).toEqual([]);
    expect(changeSummary(current.update({ effects: setChangeBase.of(null) }).state)).toEqual([]);
  });
});
