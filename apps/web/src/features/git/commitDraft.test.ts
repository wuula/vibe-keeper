import { describe, expect, it } from "vitest";
import { clearDraft, loadDraft, saveDraft } from "./commitDraft";

function memory() {
  const map = new Map<string, string>();
  return { getItem: (key: string) => map.get(key) ?? null, setItem: (key: string, value: string) => { map.set(key, value); }, removeItem: (key: string) => { map.delete(key); }, map };
}

describe("commit drafts", () => {
  it("keeps one draft per repository and drops blank ones", () => {
    const store = memory();
    saveDraft("root:a", "fix: one", store);
    saveDraft("root:b", "feat: two", store);
    expect(loadDraft("root:a", store)).toBe("fix: one");
    expect(loadDraft("root:b", store)).toBe("feat: two");
    saveDraft("root:a", "  \n", store);
    expect(loadDraft("root:a", store)).toBe("");
    clearDraft("root:b", store);
    expect(store.map.size).toBe(0);
  });

  it("bounds drafts and tolerates unavailable storage", () => {
    const store = memory();
    saveDraft("k", "x".repeat(70_000), store);
    expect(loadDraft("k", store)).toHaveLength(64 * 1024);
    const broken = { getItem: () => { throw new Error("denied"); }, setItem: () => { throw new Error("denied"); }, removeItem: () => {} };
    expect(loadDraft("k", broken)).toBe("");
    expect(() => saveDraft("k", "x", broken)).not.toThrow();
  });
});
