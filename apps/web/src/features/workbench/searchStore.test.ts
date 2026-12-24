import { describe, expect, it } from "vitest";
import { createSearchStore, searchSummary, type SearchOutcome, type SearchRequest } from "./searchStore";

const root = { id: "r1", path: "/p", added_at_ms: 0, available: true };
const outcome = (query: string): SearchOutcome => ({
  roots: [{ root, truncated: query === "many", files: [{ relative_path: `${query}.ts`, matches: [{ line: 1, column: 1, length: query.length, preview: query, preview_start: 0, preview_end: query.length }] }] }],
  rootCount: 1, failed: false, invalid: false,
});

function deferredRunner() {
  const calls: { request: SearchRequest; resolve: (value: SearchOutcome) => void }[] = [];
  const runner = (request: SearchRequest) => new Promise<SearchOutcome>(resolve => { calls.push({ request, resolve }); });
  return { calls, runner };
}
const settle = () => new Promise(resolve => setTimeout(resolve, 0));

describe("workspace search store", () => {
  it("runs one search at a time and keeps only the newest answer", async () => {
    const { calls, runner } = deferredRunner();
    const store = createSearchStore(runner);
    store.edit({ query: "a" }); store.search();
    store.edit({ query: "ab" }); store.search();
    store.edit({ query: "abc" }); store.search();
    expect(calls.map(call => call.request.query)).toEqual(["a"]);
    expect(store.get().busy).toBe(true);
    calls[0].resolve(outcome("a")); await settle();
    // The answer for "a" is stale; only the newest pending query runs next.
    expect(store.get().outcome).toBeNull();
    expect(calls.map(call => call.request.query)).toEqual(["a", "abc"]);
    calls[1].resolve(outcome("abc")); await settle();
    expect(store.get().outcome?.roots[0].files[0].relative_path).toBe("abc.ts");
    expect(store.get().busy).toBe(false);
  });

  it("skips unchanged searches unless forced and clears with an empty query", async () => {
    const { calls, runner } = deferredRunner();
    const store = createSearchStore(runner);
    store.edit({ query: "x" }); store.search();
    calls[0].resolve(outcome("x")); await settle();
    store.search();
    expect(calls).toHaveLength(1);
    store.edit({ options: { match_case: true, whole_word: false, regex: false } }); store.search();
    expect(calls).toHaveLength(2);
    calls[1].resolve(outcome("x")); await settle();
    store.search(true);
    expect(calls).toHaveLength(3);
    // Clearing drops the answer still in flight.
    store.edit({ query: "" }); store.search();
    calls[2].resolve(outcome("x")); await settle();
    expect(store.get().outcome).toBeNull();
    expect(store.get().busy).toBe(false);
  });

  it("reports runner failures and folds files", async () => {
    const store = createSearchStore(() => Promise.reject(new Error("offline")));
    store.edit({ query: "x" }); store.search(); await settle();
    expect(store.get().outcome?.failed).toBe(true);
    store.toggleFile("r1\na.ts");
    expect(store.get().collapsed.has("r1\na.ts")).toBe(true);
    store.toggleFile("r1\na.ts");
    expect(store.get().collapsed.size).toBe(0);
  });

  it("summarises files, matches and truncation", () => {
    expect(searchSummary(outcome("many"))).toEqual({ files: 1, matches: 1, truncated: true });
  });
});
