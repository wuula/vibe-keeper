import { describe, expect, it } from "vitest";
import { TerminalOutputFrames } from "./terminalOutputFrames";

describe("terminal parser checkpoints", () => {
  it.each(["\x1b[?1006h", "\x1b[38;2;10;20;30m", "\x1b]2;标题\x07", "\x1b]2;标题\x1b\\", "\x1bP$qm\x1b\\", "\x1b(0"])("holds incomplete sequences across every restore boundary: %j", (sequence) => {
    for (let i = 1; i < sequence.length; i++) {
      const before = new TerminalOutputFrames();
      expect(before.feed("ready" + sequence.slice(0, i))).toBe("ready");
      const restored = new TerminalOutputFrames(before.snapshot());
      expect(restored.feed(sequence.slice(i) + "done")).toBe(sequence + "done");
    }
  });
  it("bounds unfinished control strings and discards until their terminator", () => {
    const frames = new TerminalOutputFrames();
    expect(frames.feed("\x1b]2;" + "x".repeat(100_000))).toBe("");
    expect(frames.snapshot().pending.length).toBeLessThanOrEqual(65536);
    expect(new TerminalOutputFrames(frames.snapshot()).feed("ignored\x07ready")).toBe("ready");
  });
  it("cancellation and a new escape sequence recover without exposing held parameters", () => {
    const frames = new TerminalOutputFrames();
    frames.feed("\x1b[?100");
    expect(frames.feed("\x18ready")).toBe("ready");
    frames.feed("\x1b[?100");
    expect(frames.feed("\x1b[31mred")).toBe("\x1b[31mred");
  });
});
