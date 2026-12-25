import { describe, expect, it } from "vitest";
import { terminalEditingKey } from "./terminalEditingKeys";

const press = (key: string, modifiers = {}) => ({ key, ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, isComposing: false, ...modifiers });

describe("terminalEditingKey", () => {
  it("sends the forms the macOS shell binds", () => {
    const sent = (key: string, modifiers = {}) => terminalEditingKey(press(key, modifiers), "macos", false);
    expect(sent("Home")).toBe("\x1bOH");
    expect(sent("End")).toBe("\x1bOF");
    expect(sent("ArrowLeft", { altKey: true })).toBe("\x1bb");
    expect(sent("ArrowRight", { altKey: true })).toBe("\x1bf");
    expect(sent("Delete", { altKey: true })).toBe("\x1bd");
    expect(sent("ArrowLeft", { metaKey: true })).toBe("\x01");
    expect(sent("ArrowRight", { metaKey: true })).toBe("\x05");
  });

  it("leaves every other key to xterm", () => {
    for (const key of ["ArrowLeft", "ArrowRight", "ArrowUp", "Delete", "Backspace", "b"]) expect(terminalEditingKey(press(key), "macos", false)).toBeNull();
    for (const modifier of ["shiftKey", "ctrlKey", "isComposing"]) {
      expect(terminalEditingKey(press("Home", { [modifier]: true }), "macos", false)).toBeNull();
      expect(terminalEditingKey(press("ArrowLeft", { altKey: true, [modifier]: true }), "macos", false)).toBeNull();
    }
    expect(terminalEditingKey(press("ArrowLeft", { altKey: true, metaKey: true }), "macos", false)).toBeNull();
    expect(terminalEditingKey(press("Home"), "windows", false)).toBeNull();
    expect(terminalEditingKey(press("ArrowLeft", { altKey: true }), "windows", false)).toBeNull();
  });

  it("does not send shell keys to full-screen programs", () => {
    expect(terminalEditingKey(press("ArrowLeft", { altKey: true }), "macos", true)).toBeNull();
    expect(terminalEditingKey(press("ArrowLeft", { metaKey: true }), "macos", true)).toBeNull();
    expect(terminalEditingKey(press("Home"), "macos", true)).toBe("\x1bOH");
  });
});
