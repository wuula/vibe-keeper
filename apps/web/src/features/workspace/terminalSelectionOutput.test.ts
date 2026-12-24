import { describe, expect, it } from "vitest";
import { MAX_SELECTION_CSI, TerminalSelectionOutput } from "./terminalSelectionOutput";

const cases = [
  ["\x1b[?9h", "\x1b[?0h"],
  ["\x1b[?1000h", "\x1b[?0h"],
  ["\x1b[?1002h", "\x1b[?0h"],
  ["\x1b[?1003h", "\x1b[?0h"],
  ["\x1b[?1049;1002;2004;25h", "\x1b[?1049;0;2004;25h"],
  ["\x1b[?0001000;1002:1;25:1000;1006h", "\x1b[?0;0:1;25:1000;1006h"],
  ["\x9b?1003h中文🙂", "\x9b?0h中文🙂"],
  ["\x1b[?1000l", "\x1b[?1000l"],
  ["\x1b[?1000$p", "\x1b[?1000$p"],
  ["\x1b[?1000 h", "\x1b[?1000 h"],
  ["\x1b[38;2;9;1000;1002mcolor\x1b[0m", "\x1b[38;2;9;1000;1002mcolor\x1b[0m"],
  ["\x1b]52;c;[?1000h\x07", "\x1b]52;c;[?1000h\x07"],
  ["\x1bPq[?1000h\x1b\\", "\x1bPq[?1000h\x1b\\"],
  ["\x1b [text", "\x1b [text"],
  ["\x1b[?1000?25h", "\x1b[?1000?25h"],
];

describe("terminal local selection output", () => {
  it("retains requested wheel modes across chunks without enabling click reports", () => {
    const filter = new TerminalSelectionOutput();
    expect(filter.feed("\x1b[?1049;100")).toBe("\x1b[");
    expect(filter.mouse).toEqual({ tracking: 0, encoding: "default" });
    expect(filter.feed("2;1006h")).toBe("?1049;0;1006h");
    expect(filter.mouse).toEqual({ tracking: 1002, encoding: "sgr" });
    filter.feed("\x1b[?1003;1016h");
    expect(filter.mouse).toEqual({ tracking: 1003, encoding: "pixels" });
    filter.feed("\x1b[?1000;1006l");
    expect(filter.mouse).toEqual({ tracking: 0, encoding: "default" });
  });

  it("does not activate modes beyond the xterm parameter budget or inside cancelled CSI", () => {
    const filter = new TerminalSelectionOutput();
    filter.feed(`\x1b[?${Array(32).fill("25").concat("1000", "1006").join(";")}h`);
    expect(filter.mouse).toEqual({ tracking: 0, encoding: "default" });
    filter.feed("\x1b[?1000\x18h");
    expect(filter.mouse.tracking).toBe(0);
  });

  it("clears wheel modes on RIS and output gaps but not ordinary CSI termination", () => {
    const filter = new TerminalSelectionOutput();
    filter.feed("\x1b[?1000;1006h\x1b[31mred\x1b[0m");
    expect(filter.mouse).toEqual({ tracking: 1000, encoding: "sgr" });
    filter.feed("\x1b"); filter.feed("c");
    expect(filter.mouse).toEqual({ tracking: 0, encoding: "default" });
    filter.feed("\x1b[?1000;1006h"); filter.reset();
    expect(filter.mouse).toEqual({ tracking: 0, encoding: "default" });
  });

  it.each(cases)("preserves non-mouse modes across every split of %j", (input, expected) => {
    for (let split = 0; split <= input.length; split += 1) {
      const filter = new TerminalSelectionOutput();
      expect(filter.feed(input.slice(0, split)) + filter.feed(input.slice(split))).toBe(expected);
    }
    const filter = new TerminalSelectionOutput();
    expect([...input].map(character => filter.feed(character)).join("")).toBe(expected);
  });

  it("does not shift parameters past xterm's parameter budget", () => {
    const parameters = Array(32).fill("1000").concat("2004");
    const output = new TerminalSelectionOutput().feed(`\x1b[?${parameters.join(";")}h`);
    expect(output).toBe(`\x1b[?${Array(32).fill("0").concat("2004").join(";")}h`);
  });

  it("executes embedded controls without allowing them to bypass mode filtering", () => {
    expect(new TerminalSelectionOutput().feed("\x1b\n[?10\b00\x7fh")).toBe("\x1b\n[\b\x7f?0h");
  });

  it("honors cancelled or restarted control sequences and resets at a gap", () => {
    const filter = new TerminalSelectionOutput();
    expect(filter.feed("\x1b[?1000\x18ready")).toBe("\x1b[\x18ready");
    expect(filter.feed("\x1b[?1000\x1b[?1003h")).toBe("\x1b[\x1b[?0h");
    expect(filter.feed("\x1b[?100")).toBe("\x1b[");
    filter.reset();
    expect(filter.feed("ready")).toBe("ready");
  });

  it("bounds private CSI memory and recovers after cancellation or termination", () => {
    const filter = new TerminalSelectionOutput();
    expect(filter.feed("\x1b[?" + "0".repeat(MAX_SELECTION_CSI))).toBe("\x1b[\x18");
    expect(filter.feed("0".repeat(100000) + "1000hready")).toBe("ready");
    expect(filter.feed("\x1b[?1002h")).toBe("\x1b[?0h");
    expect(filter.feed("\x1b[?" + "0".repeat(MAX_SELECTION_CSI) + "\x1b[31mred")).toBe("\x1b[\x18\x1b[31mred");
  });

  it("does not buffer or impose the private mode budget on ordinary SGR", () => {
    const text = "\x1b[" + "0;".repeat(MAX_SELECTION_CSI) + "31mred";
    expect(new TerminalSelectionOutput().feed(text)).toBe(text);
  });

  it("invalidates pending clicks even when mouse modes change back within one output chunk", () => {
    const filter = new TerminalSelectionOutput();
    filter.feed("\x1b[?1000;1006h");
    const revision = filter.mouseRevision;
    filter.feed("\x1b[?1000l\x1b[?1000h");
    expect(filter.mouse).toEqual({ tracking: 1000, encoding: "sgr" });
    expect(filter.mouseRevision).toBeGreaterThan(revision);
    const unchanged = filter.mouseRevision;
    filter.feed("spinner\x1b[31mupdated\x1b[?1000;1006h");
    expect(filter.mouseRevision).toBe(unchanged);
    filter.feed("\x1bc");
    expect(filter.mouseRevision).toBeGreaterThan(unchanged);
    const reset = filter.mouseRevision;
    filter.reset();
    expect(filter.mouseRevision).toBeGreaterThan(reset);
  });
});
