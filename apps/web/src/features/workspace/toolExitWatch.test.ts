import { describe, expect, it } from "vitest";
import { TOOL_EXIT_INTENT_WINDOW_MS, ToolExitWatch } from "./toolExitWatch";

describe("ToolExitWatch", () => {
  it("reports exiting only after an exit key and a bracketed paste release while the tool is foreground", () => {
    const watch = new ToolExitWatch();
    expect(watch.observe("tool", true, 0)).toBe(false);
    watch.input("\x03", 100);
    expect(watch.observe("tool", true, 150)).toBe(false);
    expect(watch.observe("tool", false, 700)).toBe(true);
    expect(watch.observe("tool", false, 900)).toBe(true);
    expect(watch.exiting).toBe(true);
  });

  it("ignores a release without recent exit intent", () => {
    const watch = new ToolExitWatch();
    watch.observe("tool", true, 0);
    expect(watch.observe("tool", false, 50)).toBe(false);
    watch.input("\x04", 100);
    watch.observe("tool", true, 200);
    expect(watch.observe("tool", false, 200 + TOOL_EXIT_INTENT_WINDOW_MS)).toBe(false);
  });

  it("requires the tool to have enabled bracketed paste before releasing it", () => {
    const watch = new ToolExitWatch();
    watch.input("\x03", 0);
    expect(watch.observe("tool", false, 10)).toBe(false);
    expect(watch.observe("tool", true, 20)).toBe(false);
    expect(watch.observe("tool", false, 30)).toBe(true);
  });

  it("treats a submitted /exit or /quit line as exit intent but not other text", () => {
    const watch = new ToolExitWatch();
    watch.observe("tool", true, 0);
    watch.input("/exits", 10); watch.input("\r", 20);
    expect(watch.observe("tool", false, 30)).toBe(false);
    watch.observe("tool", true, 40);
    watch.input("/exix\x7ft", 50); watch.input("\r", 60);
    expect(watch.observe("tool", false, 70)).toBe(true);
    const quit = new ToolExitWatch();
    quit.observe("tool", true, 0);
    quit.input("/quit \r", 10);
    expect(quit.observe("tool", false, 20)).toBe(true);
  });

  it("clears when bracketed paste returns, the foreground changes or the watch resets", () => {
    const watch = new ToolExitWatch();
    watch.observe("tool", true, 0); watch.input("\x03", 0);
    expect(watch.observe("tool", false, 10)).toBe(true);
    expect(watch.observe("tool", true, 20)).toBe(false);
    expect(watch.observe("tool", false, 30)).toBe(true);
    expect(watch.observe("shell", false, 40)).toBe(false);
    expect(watch.observe("tool", false, 50)).toBe(false);
    watch.observe("tool", true, 60);
    watch.reset();
    expect(watch.observe("tool", false, 70)).toBe(false);
  });

  it("never reports exiting for a shell or unknown foreground", () => {
    const watch = new ToolExitWatch();
    watch.input("\x03", 0);
    for (const foreground of ["shell", "unknown"] as const) {
      expect(watch.observe(foreground, true, 1)).toBe(false);
      expect(watch.observe(foreground, false, 2)).toBe(false);
    }
  });
});
