// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import { FOCUS_MODALITY_ATTRIBUTE, modalityForKey, startFocusModality } from "./focusModality";

let stop: (() => void) | undefined;
afterEach(() => { stop?.(); stop = undefined; document.documentElement.removeAttribute(FOCUS_MODALITY_ATTRIBUTE); });

describe("focus modality", () => {
  it("only focus-moving keys and control activation switch to keyboard", () => {
    const button = document.createElement("button"), field = document.createElement("textarea");
    const key = (value: string, target: EventTarget | null = button, metaKey = false) => modalityForKey({ key: value, metaKey, ctrlKey: false, altKey: false, target });
    expect(key("Tab")).toBe("keyboard");
    expect(key("ArrowDown")).toBe("keyboard");
    expect(key("Enter")).toBe("keyboard");
    expect(key(" ")).toBe("keyboard");
    expect(key("Enter", field)).toBeNull();
    expect(key(" ", field)).toBeNull();
    expect(key("Escape")).toBeNull();
    expect(key("a")).toBeNull();
    expect(key("Tab", button, true)).toBeNull();
  });

  it("tracks pointer and keyboard input on the root", () => {
    stop = startFocusModality();
    const root = document.documentElement;
    // No interaction yet: startup focus moves must not draw a ring.
    expect(root.getAttribute(FOCUS_MODALITY_ATTRIBUTE)).toBe("pointer");
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true }));
    expect(root.getAttribute(FOCUS_MODALITY_ATTRIBUTE)).toBe("keyboard");
    document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(root.getAttribute(FOCUS_MODALITY_ATTRIBUTE)).toBe("pointer");
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(root.getAttribute(FOCUS_MODALITY_ATTRIBUTE)).toBe("pointer");
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true }));
    expect(root.getAttribute(FOCUS_MODALITY_ATTRIBUTE)).toBe("keyboard");
    stop(); stop = undefined;
    document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(root.getAttribute(FOCUS_MODALITY_ATTRIBUTE)).toBe("keyboard");
  });
});
