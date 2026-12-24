import { describe, expect, it } from "vitest";
import { catalogGroupName, catalogGroupPath, emptyCatalogPreferences, loadCatalogPreferences, saveCatalogPreferences } from "./catalogPreferences";

describe("local display groups", () => {
  it("keeps exact identities, independent paths and names across reload", () => {
    let raw = "";
    const storage = { getItem: () => raw, setItem: (_key: string, value: string) => { raw = value; } };
    const value = { ...emptyCatalogPreferences(), names: { "/a/project": "Work" }, groups: { "embedded:id:g1": "/a/project" } };
    expect(saveCatalogPreferences(storage, value)).toBe(true);
    const reloaded = loadCatalogPreferences(storage);
    expect(catalogGroupName("/a/project", reloaded)).toBe("Work");
    expect(catalogGroupName("/b/project", reloaded)).toBe("project");
    expect(catalogGroupPath("embedded:id:g1", "/original", reloaded)).toBe("/a/project");
    expect(catalogGroupPath("embedded:id:g2", "/original", reloaded)).toBe("/original");
    expect(catalogGroupPath("__proto__", "/original", reloaded)).toBe("/original");
  });
  it("rejects corrupt, future, oversized and unsafe values and reports write failure", () => {
    for (const raw of ["{", "null", JSON.stringify({ ...emptyCatalogPreferences(), version: 2 }), JSON.stringify({ ...emptyCatalogPreferences(), groups: [] }), JSON.stringify({ ...emptyCatalogPreferences(), names: { a: "\n" } })]) {
      expect(loadCatalogPreferences({ getItem: () => raw })).toEqual(emptyCatalogPreferences());
    }
    expect(saveCatalogPreferences({ setItem: () => { throw new Error("quota"); } }, emptyCatalogPreferences())).toBe(false);
    expect(saveCatalogPreferences({ setItem: () => { throw new Error("must not write"); } }, { ...emptyCatalogPreferences(), groups: Object.fromEntries(Array.from({ length: 4097 }, (_, i) => [String(i), "p"])) })).toBe(false);
  });
});
