import { describe, expect, it } from "vitest";
import { terminalClickSequence, terminalHoverSequence } from "./terminalClick";
import type { TerminalMouseMode } from "./terminalSelectionOutput";

const screen = { left: 10, top: 20, width: 800, height: 400, columns: 80, rows: 20 };
const point = { clientX: 25, clientY: 50 };
const sgr: TerminalMouseMode = { tracking: 1000, encoding: "sgr" };

describe("terminal hover encoding", () => {
  it.each([0, 9, 1000, 1002])("does not invent motion tracking for mode %s", tracking => {
    expect(terminalHoverSequence(point, screen, { ...sgr, tracking })).toBeNull();
  });

  it.each([
    ["sgr", "\x1b[<35;2;2M"],
    ["pixels", "\x1b[<35;16;31M"],
    ["default", "\x1b[MC\"\""],
  ] as const)("encodes buttonless motion using %s", (encoding, expected) => {
    expect(terminalHoverSequence(point, screen, { tracking: 1003, encoding })).toBe(expected);
  });

  it("rejects out-of-screen, invalid and unsafe legacy coordinates", () => {
    const mouse: TerminalMouseMode = { tracking: 1003, encoding: "default" };
    expect(terminalHoverSequence({ clientX: 810, clientY: 20 }, screen, mouse)).toBeNull();
    expect(terminalHoverSequence({ clientX: NaN, clientY: 20 }, screen, mouse)).toBeNull();
    expect(terminalHoverSequence(point, { ...screen, rows: 0 }, mouse)).toBeNull();
    expect(terminalHoverSequence({ clientX: 970, clientY: 30 }, { ...screen, width: 1000, columns: 100 }, mouse)).toBeNull();
  });
});

describe("terminal click encoding", () => {
  it.each([1000, 1002, 1003])("combines press and release for tracking mode %s", tracking => {
    expect(terminalClickSequence(point, screen, { ...sgr, tracking })).toBe("\x1b[<0;2;2M\x1b[<0;2;2m");
  });

  it("uses pixel coordinates with SGR release semantics", () => {
    expect(terminalClickSequence(point, screen, { ...sgr, encoding: "pixels" })).toBe("\x1b[<0;16;31M\x1b[<0;16;31m");
  });

  it.each(["sgr", "pixels", "default"] as const)("sends only a press in X10 mode with %s encoding", encoding => {
    const expected = encoding === "sgr" ? "\x1b[<0;2;2M" : encoding === "pixels" ? "\x1b[<0;16;31M" : "\x1b[M \"\"";
    expect(terminalClickSequence(point, screen, { tracking: 9, encoding })).toBe(expected);
  });

  it("uses legacy release button 3 and ASCII-safe coordinates", () => {
    expect(terminalClickSequence(point, screen, { ...sgr, encoding: "default" })).toBe("\x1b[M \"\"\x1b[M#\"\"");
    const large = { ...screen, width: 1000, height: 1000, columns: 100, rows: 100 };
    const mouse = { ...sgr, encoding: "default" as const };
    expect(terminalClickSequence({ clientX: 959, clientY: 969 }, large, mouse)).toBe("\x1b[M \x7f\x7f\x1b[M#\x7f\x7f");
    expect(terminalClickSequence({ clientX: 960, clientY: 969 }, large, mouse)).toBeNull();
    expect(terminalClickSequence({ clientX: 959, clientY: 970 }, large, mouse)).toBeNull();
  });

  it("uses one-based first and last cells and rejects outside edges", () => {
    expect(terminalClickSequence({ clientX: 10, clientY: 20 }, screen, sgr)).toBe("\x1b[<0;1;1M\x1b[<0;1;1m");
    expect(terminalClickSequence({ clientX: 809.9, clientY: 419.9 }, screen, sgr)).toBe("\x1b[<0;80;20M\x1b[<0;80;20m");
    expect(terminalClickSequence({ clientX: 810, clientY: 30 }, screen, sgr)).toBeNull();
    expect(terminalClickSequence({ clientX: 20, clientY: 420 }, screen, sgr)).toBeNull();
  });

  it.each([{ clientX: NaN }, { clientY: Infinity }, { clientX: 0 }, { clientY: -1 }])("rejects invalid points %j", patch => {
    expect(terminalClickSequence({ ...point, ...patch }, screen, sgr)).toBeNull();
  });

  it.each([{ width: 0 }, { height: -1 }, { columns: 0 }, { rows: 1.5 }, { top: NaN }, { width: Infinity }])("rejects invalid geometry %j", patch => {
    expect(terminalClickSequence(point, { ...screen, ...patch }, sgr)).toBeNull();
  });

  it.each([0, 1005, 1006, 1016])("does not invent tracking for mode %s", tracking => {
    expect(terminalClickSequence(point, screen, { ...sgr, tracking })).toBeNull();
  });
});
