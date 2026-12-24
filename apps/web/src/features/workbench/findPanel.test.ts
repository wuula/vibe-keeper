import { describe, expect, it } from "vitest";
import { EditorSelection, EditorState } from "@codemirror/state";
import { SearchQuery } from "@codemirror/search";
import { countMatches, matchFrom } from "./findPanel";

const state = (doc: string, from = 0, to = from) => EditorState.create({ doc, selection: EditorSelection.single(from, to) });

describe("editor find box", () => {
  it("counts matches and finds the one the selection covers", () => {
    const query = new SearchQuery({ search: "ab", literal: true });
    expect(countMatches(state("ab AB ab"), query)).toEqual({ total: 3, current: 0, more: false });
    expect(countMatches(state("ab AB ab", 3, 5), query)).toEqual({ total: 3, current: 2, more: false });
    expect(countMatches(state("ab AB ab"), new SearchQuery({ search: "ab", caseSensitive: true, literal: true }))).toEqual({ total: 2, current: 0, more: false });
    expect(countMatches(state("aaaa"), new SearchQuery({ search: "a", literal: true }), 3)).toEqual({ total: 3, current: 0, more: true });
    expect(countMatches(state("x"), new SearchQuery({ search: "(", regexp: true })).total).toBe(0);
    expect(countMatches(state("x"), new SearchQuery({ search: "" })).total).toBe(0);
  });

  it("keeps a literal search literal", () => {
    expect(countMatches(state("a\\nb"), new SearchQuery({ search: "\\n", literal: true })).total).toBe(1);
  });

  it("starts at the given position and wraps around", () => {
    const query = new SearchQuery({ search: "x", literal: true });
    expect(matchFrom(state("x.x.x"), query, 1)).toMatchObject({ from: 2, to: 3 });
    expect(matchFrom(state("x.x.x"), query, 5)).toMatchObject({ from: 0, to: 1 });
    expect(matchFrom(state("abc"), query, 0)).toBeNull();
  });
});
