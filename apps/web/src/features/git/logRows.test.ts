import { describe, expect, it } from "vitest";
import { edgePath, laneX, refBadges } from "./logRows";

describe("log rows", () => {
  it("draws straight lines for passing lanes and curves between lanes", () => {
    expect(edgePath({ kind: "pass", from: 1, to: 1, color: 0 })).toBe(`M${laneX(1)} 0V24`);
    expect(edgePath({ kind: "in", from: 0, to: 0, color: 0 })).toBe(`M${laneX(0)} 0V12`);
    expect(edgePath({ kind: "out", from: 0, to: 2, color: 0 })).toMatch(new RegExp(`^M${laneX(0)} 12C`));
    expect(edgePath({ kind: "out", from: 0, to: 2, color: 0 }).endsWith(`${laneX(2)} 24`)).toBe(true);
  });

  it("turns decorations into badges", () => {
    expect(refBadges(["HEAD -> main", "origin/main", "origin/HEAD", "tag: v1.0", "feature/x"])).toEqual([
      { label: "main", kind: "head" },
      { label: "origin/main", kind: "remote" },
      { label: "v1.0", kind: "tag" },
      { label: "feature/x", kind: "branch" },
    ]);
    expect(refBadges(["HEAD"])).toEqual([{ label: "HEAD", kind: "head" }]);
  });
});
