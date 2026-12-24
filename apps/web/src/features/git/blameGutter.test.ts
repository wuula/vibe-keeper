import { describe, expect, it } from "vitest";
import { EditorState } from "@codemirror/state";
import { blameField, blameLabels, setBlame } from "./blameGutter";
import type { GitBlame } from "./api";

const blame: GitBlame = {
  hunks: [{ start: 1, count: 2, oid: "a".repeat(40) }, { start: 3, count: 1, oid: "0".repeat(40) }],
  commits: [{ oid: "a".repeat(40), author: "Alice", time: 0, summary: "first", uncommitted: false }, { oid: "0".repeat(40), author: "Not Committed Yet", time: 0, summary: "", uncommitted: true }],
  truncated: false,
};

describe("blame gutter", () => {
  it("labels the first line of each hunk and follows edits", () => {
    const field = blameField();
    let state = EditorState.create({ doc: "one\ntwo\nthree", extensions: [field] });
    state = state.update({ effects: setBlame.of(blame) }).state;
    const labels = blameLabels(state, field);
    expect(labels.map(([line]) => line)).toEqual([1, 3]);
    expect(labels[0][1]).toMatch(/^Alice · /);
    expect(labels[1][1]).toBe("尚未提交");
    // Inserting a line at the top moves every annotation down by one.
    state = state.update({ changes: { from: 0, insert: "new\n" } }).state;
    expect(blameLabels(state, field).map(([line]) => line)).toEqual([2, 4]);
    expect(blameLabels(state.update({ effects: setBlame.of(null) }).state, field)).toEqual([]);
  });
});
