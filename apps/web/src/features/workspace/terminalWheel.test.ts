import { describe, expect, it } from "vitest";
import { MAX_WHEEL_STEPS, TerminalWheelNavigation } from "./terminalWheel";
import type { TerminalMouseMode } from "./terminalSelectionOutput";

const screen = { left: 10, top: 20, width: 800, height: 400, columns: 80, rows: 20, alternate: true, applicationCursor: false };
const gesture = { deltaX: 0, deltaY: -20, deltaMode: 0, clientX: 25, clientY: 50 };
const noMouse: TerminalMouseMode = { tracking: 0, encoding: "default" };
const sgr: TerminalMouseMode = { tracking: 1000, encoding: "sgr" };

describe("terminal wheel navigation", () => {
  it("leaves normal history to xterm without generating input", () => {
    expect(new TerminalWheelNavigation().sequence(gesture, { ...screen, alternate: false }, noMouse)).toBeNull();
  });

  it("matches normal and application cursor modes in the alternate screen", () => {
    const wheel = new TerminalWheelNavigation();
    expect(wheel.sequence(gesture, screen, noMouse)).toBe("\x1b[A");
    expect(wheel.sequence({ ...gesture, deltaY: 40 }, { ...screen, applicationCursor: true }, noMouse)).toBe("\x1bOB\x1bOB");
  });

  it.each([1000, 1002, 1003])("reports only wheel buttons for requested mode %s in either buffer", tracking => {
    const wheel = new TerminalWheelNavigation();
    expect(wheel.sequence(gesture, screen, { ...sgr, tracking })).toBe("\x1b[<64;2;2M");
    expect(wheel.sequence({ ...gesture, deltaY: 20 }, { ...screen, alternate: false }, { ...sgr, tracking })).toBe("\x1b[<65;2;2M");
  });

  it("matches legacy bytes only where UTF-8 text transport preserves them as single bytes", () => {
    const wheel = new TerminalWheelNavigation();
    const mouse = { ...noMouse, tracking: 1002 };
    expect(wheel.sequence(gesture, screen, mouse)).toBe("\x1b[M" + String.fromCharCode(96, 34, 34));
    expect(wheel.sequence({ ...gesture, clientX: 960 }, { ...screen, width: 1000, columns: 100 }, mouse)).toBe("");
    expect(wheel.sequence({ ...gesture, clientX: 959 }, { ...screen, width: 1000, columns: 100 }, mouse)).toBe("\x1b[M" + String.fromCharCode(96, 127, 34));
    expect(wheel.sequence({ ...gesture, clientX: 2400 }, { ...screen, width: 3000, columns: 300 }, mouse)).toBe("");
  });

  it("supports pixel mouse encoding and exact cell boundaries", () => {
    const wheel = new TerminalWheelNavigation();
    expect(wheel.sequence(gesture, screen, { ...sgr, encoding: "pixels" })).toBe("\x1b[<64;16;31M");
    expect(wheel.sequence({ ...gesture, clientX: 20, clientY: 40 }, screen, sgr)).toBe("\x1b[<64;2;2M");
  });

  it("accumulates trackpad sub-line deltas and drops reversal leftovers", () => {
    const wheel = new TerminalWheelNavigation();
    const fragment = { ...gesture, deltaY: -5 };
    for (let index = 0; index < 3; index++) expect(wheel.sequence(fragment, screen, sgr)).toBe("");
    expect(wheel.sequence(fragment, screen, sgr)).toBe("\x1b[<64;2;2M");
    expect(wheel.sequence(fragment, screen, sgr)).toBe("");
    expect(wheel.sequence({ ...fragment, deltaY: 20 }, screen, sgr)).toBe("\x1b[<65;2;2M");
  });

  it("normalizes line and page units and bounds huge gestures without queuing a remainder", () => {
    const wheel = new TerminalWheelNavigation();
    expect(wheel.sequence({ ...gesture, deltaMode: 1, deltaY: -2 }, screen, noMouse)).toBe("\x1b[A".repeat(2));
    expect(wheel.sequence({ ...gesture, deltaMode: 2, deltaY: 1 }, screen, noMouse)).toBe("\x1b[B".repeat(20));
    expect(wheel.sequence({ ...gesture, deltaY: -1e9 }, screen, noMouse)).toBe("\x1b[A".repeat(MAX_WHEEL_STEPS));
    expect(wheel.sequence({ ...gesture, deltaY: -1 }, screen, noMouse)).toBe("");
  });

  it("never treats X10 as wheel-reporting mode", () => {
    expect(new TerminalWheelNavigation().sequence(gesture, { ...screen, alternate: false }, { ...sgr, tracking: 9 })).toBeNull();
  });

  it("discards fragments on reset, buffer changes and mode changes", () => {
    const wheel = new TerminalWheelNavigation();
    const fragment = { ...gesture, deltaY: -10 };
    expect(wheel.sequence(fragment, screen, sgr)).toBe("");
    wheel.reset();
    expect(wheel.sequence(fragment, screen, sgr)).toBe("");
    expect(wheel.sequence(fragment, screen, { ...sgr, tracking: 1003 })).toBe("");
    expect(wheel.sequence(fragment, { ...screen, alternate: false }, sgr)).toBe("");
  });

  it.each([
    { deltaY: 0 }, { deltaY: NaN }, { deltaY: Infinity }, { deltaX: 500 },
    { clientX: 0 }, { clientY: 500 }, { clientY: NaN },
  ])("ignores nonvertical or invalid gestures %j", patch => {
    expect(new TerminalWheelNavigation().sequence({ ...gesture, ...patch }, screen, sgr)).toBe("");
  });
});
