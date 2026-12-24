import { describe, expect, it } from "vitest";
import { fuzzyMatch, rankFuzzy } from "./fuzzyMatch";

describe("ADR0449 quick open fuzzy matching", () => {
  it("requires every character in order, ignoring case and spaces", () => {
    expect(fuzzyMatch("sp", "apps/web/src/SessionsPage.tsx")).not.toBeNull();
    expect(fuzzyMatch("S P", "apps/web/src/SessionsPage.tsx")).not.toBeNull();
    expect(fuzzyMatch("zz", "apps/web/src/SessionsPage.tsx")).toBeNull();
    expect(fuzzyMatch("", "a.ts")).toEqual({ score: 0, positions: [] });
  });

  it("highlights word starts in the file name", () => {
    const match = fuzzyMatch("sp", "apps/web/src/features/sessions/SessionsPage.tsx")!;
    const path = "apps/web/src/features/sessions/SessionsPage.tsx";
    expect(match.positions.map(index => path[index]).join("")).toBe("SP");
    expect(match.positions[0]).toBe(path.lastIndexOf("/") + 1);
  });

  it("ranks file-name and consecutive matches above scattered ones", () => {
    const files = ["docs/archive/sessions/plan.md", "src/features/sessions/SessionsPage.tsx", "src/sp.ts", "src/supportPolicy.ts"];
    expect(rankFuzzy("sessionspage", files, path => path, 10).map(row => row.item)[0]).toBe("src/features/sessions/SessionsPage.tsx");
    expect(rankFuzzy("sp", files, path => path, 10).map(row => row.item)[0]).toBe("src/sp.ts");
    expect(rankFuzzy("plan", files, path => path, 10).map(row => row.item)).toEqual(["docs/archive/sessions/plan.md"]);
    expect(rankFuzzy("s", files, path => path, 2)).toHaveLength(2);
  });
});
