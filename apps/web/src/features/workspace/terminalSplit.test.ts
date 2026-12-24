import { describe, expect, it } from "vitest";
import { clampTerminalSplitRatio, initialTerminalSplit, pickSecondaryTerminal, reconcileTerminalSplit } from "./terminalSplit";

describe("ADR0461 terminal split state", () => {
  it("picks the first other terminal and clears split when none remain", () => {
    expect(pickSecondaryTerminal("a", ["a"])).toBeNull();
    expect(pickSecondaryTerminal("a", ["a", "b", "c"])).toBe("b");
    const open = { ...initialTerminalSplit(), secondaryKey: "b", focused: "secondary" as const };
    expect(reconcileTerminalSplit(open, "a", ["a", "b"])).toEqual(open);
    expect(reconcileTerminalSplit(open, "b", ["a", "b"]).secondaryKey).toBe("a");
    expect(reconcileTerminalSplit(open, "b", ["b"])).toEqual({ secondaryKey: null, focused: "primary", ratio: 0.5 });
  });

  it("clamps split ratio within safe bounds", () => {
    expect(clampTerminalSplitRatio(0.05)).toBe(0.25);
    expect(clampTerminalSplitRatio(0.95)).toBe(0.75);
    expect(clampTerminalSplitRatio(0.6)).toBe(0.6);
  });
});
