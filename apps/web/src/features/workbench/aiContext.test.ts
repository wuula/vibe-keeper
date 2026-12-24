import { describe, expect, it } from "vitest";
import { AI_CONTEXT_SNIPPET_MAX_CHARS, formatTerminalContext } from "./aiContext";

describe("aiContext", () => {
  it("caps oversized terminal snippets cleanly", () => {
    const huge = "x".repeat(AI_CONTEXT_SNIPPET_MAX_CHARS + 500);
    const term = formatTerminalContext(huge);
    expect(term.startsWith("```text\n")).toBe(true);
    expect(term).toContain("…");
    expect(formatTerminalContext("   \n  ")).toBe("");
  });
});
