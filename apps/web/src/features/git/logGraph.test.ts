import { describe, expect, it } from "vitest";
import { emptyGraph, layoutGraph, type GraphCommit } from "./logGraph";

const c = (oid: string, ...parents: string[]): GraphCommit => ({ oid, parents });

describe("commit graph layout", () => {
  it("keeps a linear history in one lane", () => {
    const { rows } = layoutGraph([c("c3", "c2"), c("c2", "c1"), c("c1")]);
    expect(rows.map(row => row.lane)).toEqual([0, 0, 0]);
    expect(rows[2].edges).toEqual([{ kind: "in", from: 0, to: 0, color: 0 }]);
    expect(rows.every(row => row.width === 1)).toBe(true);
  });

  it("opens a lane for a merge's second parent and converges at the fork point", () => {
    // M merges B into A; both come from C.
    const { rows, state } = layoutGraph([c("M", "A", "B"), c("B", "C"), c("A", "C"), c("C")]);
    expect(rows.map(row => row.lane)).toEqual([0, 1, 0, 0]);
    expect(rows[0].edges.filter(edge => edge.kind === "out").map(edge => edge.to)).toEqual([0, 1]);
    // At C, lane 1 joins into lane 0.
    expect(rows[3].edges.filter(edge => edge.kind === "in").map(edge => edge.from).sort()).toEqual([0, 1]);
    expect(state.lanes).toEqual([]);
  });

  it("gives separate branch tips their own lanes", () => {
    const { rows } = layoutGraph([c("x2", "x1"), c("y1", "base"), c("x1", "base"), c("base")]);
    expect(rows.map(row => row.lane)).toEqual([0, 1, 0, 0]);
    expect(rows[1].edges.some(edge => edge.kind === "pass" && edge.from === 0)).toBe(true);
    expect(new Set(rows.slice(0, 2).map(row => row.color)).size).toBe(2);
  });

  it("produces the same rows when laid out page by page", () => {
    const commits = [c("m", "a", "b"), c("b", "b0"), c("a", "a0"), c("b0", "r"), c("a0", "r"), c("r")];
    const whole = layoutGraph(commits).rows;
    const first = layoutGraph(commits.slice(0, 2));
    const second = layoutGraph(commits.slice(2), first.state);
    expect([...first.rows, ...second.rows]).toEqual(whole);
  });

  it("handles roots and an empty page", () => {
    const { rows, state } = layoutGraph([c("solo")], emptyGraph());
    expect(rows[0]).toEqual({ lane: 0, color: 0, edges: [], width: 1 });
    expect(layoutGraph([], state).rows).toEqual([]);
  });

  it("lays out ten thousand commits quickly", () => {
    const commits: GraphCommit[] = [];
    for (let index = 10_000; index > 0; index -= 1) commits.push(index % 100 === 0 ? c(`n${index}`, `n${index - 1}`, `s${index}`) : c(`n${index}`, `n${index - 1}`));
    for (let index = 10_000; index > 0; index -= 100) commits.push(c(`s${index}`, `n${index - 50}`));
    const started = performance.now();
    const { rows } = layoutGraph(commits);
    expect(performance.now() - started).toBeLessThan(500);
    expect(rows).toHaveLength(commits.length);
  });
});
