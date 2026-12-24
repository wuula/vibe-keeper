// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import { installSelectionDragThreshold, selectionDragStarted } from "./terminalSelectionDrag";

const mouse = (type: string, clientX: number, clientY: number, init: MouseEventInit = {}) =>
  new MouseEvent(type, { bubbles: true, cancelable: true, clientX, clientY, button: 0, buttons: 1, ...init });

describe("terminal selection drag threshold", () => {
  it("starts a drag only beyond 3px from the press point", () => {
    const press = { clientX: 10, clientY: 10 };
    expect(selectionDragStarted(press, { clientX: 13, clientY: 10 })).toBe(false);
    expect(selectionDragStarted(press, { clientX: 12, clientY: 12 })).toBe(false);
    expect(selectionDragStarted(press, { clientX: 13, clientY: 13 })).toBe(true);
    expect(selectionDragStarted(press, { clientX: 6, clientY: 10 })).toBe(true);
  });

  let cleanup: (() => void) | undefined;
  afterEach(() => { cleanup?.(); cleanup = undefined; document.body.replaceChildren(); });

  function setup() {
    const node = document.createElement("div");
    const inner = document.createElement("div");
    const outside = document.createElement("div");
    node.append(inner); document.body.append(node, outside);
    const threshold = installSelectionDragThreshold(node);
    const seen: number[] = [];
    // Stands in for xterm's selection listener, which is added to the document on each mousedown.
    const later = (event: MouseEvent) => seen.push(event.clientX);
    inner.addEventListener("mousedown", () => { document.removeEventListener("mousemove", later); document.addEventListener("mousemove", later); });
    cleanup = () => { threshold.dispose(); document.removeEventListener("mousemove", later); };
    return { node, inner, outside, seen, threshold };
  }

  it("withholds sub-threshold moves from later document listeners, then releases every move", () => {
    const { inner, seen } = setup();
    const capture: number[] = [];
    const onCapture = (event: MouseEvent) => capture.push(event.clientX);
    document.addEventListener("mousemove", onCapture, true);
    inner.dispatchEvent(mouse("mousedown", 10, 10));
    inner.dispatchEvent(mouse("mousemove", 12, 11));
    inner.dispatchEvent(mouse("mousemove", 13, 10));
    expect(seen).toEqual([]);
    inner.dispatchEvent(mouse("mousemove", 15, 10));
    inner.dispatchEvent(mouse("mousemove", 11, 10));
    expect(seen).toEqual([15, 11]);
    expect(capture).toEqual([12, 13, 15, 11]);
    document.removeEventListener("mousemove", onCapture, true);
  });

  it("re-arms on each press and ignores presses outside, non-primary buttons and released buttons", () => {
    const { inner, outside, seen } = setup();
    inner.dispatchEvent(mouse("mousedown", 10, 10));
    inner.dispatchEvent(mouse("mouseup", 10, 10, { buttons: 0 }));
    inner.dispatchEvent(mouse("mousemove", 11, 10, { buttons: 0 }));
    inner.dispatchEvent(mouse("mousedown", 20, 20));
    inner.dispatchEvent(mouse("mousemove", 21, 20));
    expect(seen).toEqual([11]);
    inner.dispatchEvent(mouse("mouseup", 20, 20, { buttons: 0 }));
    inner.dispatchEvent(mouse("mousemove", 22, 20, { buttons: 0 }));
    inner.dispatchEvent(mouse("mousemove", 21, 20));
    expect(seen).toEqual([11, 22, 21]);
    inner.dispatchEvent(mouse("mousedown", 30, 30, { button: 2, buttons: 2 }));
    inner.dispatchEvent(mouse("mousemove", 31, 30, { buttons: 2 }));
    outside.dispatchEvent(mouse("mousedown", 40, 40));
    outside.dispatchEvent(mouse("mousemove", 41, 40));
    expect(seen).toEqual([11, 22, 21, 31, 41]);
  });

  it("M11-T120: a move with the primary button released ends a press whose mouseup was lost", () => {
    const { inner, seen } = setup();
    const ups: { trusted: boolean; x: number; button: number }[] = [];
    const onUp = (event: MouseEvent) => ups.push({ trusted: event.isTrusted, x: event.clientX, button: event.button });
    document.addEventListener("mouseup", onUp);
    inner.dispatchEvent(mouse("mousedown", 10, 10));
    inner.dispatchEvent(mouse("mousemove", 20, 10));
    expect(seen).toEqual([20]);
    // The release never reached the document; the next move reports no button held.
    inner.dispatchEvent(mouse("mousemove", 30, 10, { buttons: 0 }));
    expect(seen).toEqual([20]);
    expect(ups).toEqual([{ trusted: false, x: 30, button: 0 }]);
    // Only once: later plain moves pass through untouched and no further mouseup is made up.
    inner.dispatchEvent(mouse("mousemove", 40, 10, { buttons: 0 }));
    expect(seen).toEqual([20, 40]);
    expect(ups).toHaveLength(1);
    // A press held after a window blur is still ended by the first released move.
    inner.dispatchEvent(mouse("mousedown", 10, 10));
    window.dispatchEvent(new Event("blur"));
    inner.dispatchEvent(mouse("mousemove", 50, 10, { buttons: 0 }));
    expect(ups).toHaveLength(2);
    // A secondary-button press never makes one up.
    inner.dispatchEvent(mouse("mousedown", 10, 10, { button: 2, buttons: 2 }));
    inner.dispatchEvent(mouse("mousemove", 60, 10, { buttons: 0 }));
    expect(ups).toHaveLength(2);
    document.removeEventListener("mouseup", onUp);
  });

  it("stops filtering after blur and dispose", () => {
    const { inner, seen, threshold } = setup();
    inner.dispatchEvent(mouse("mousedown", 10, 10));
    window.dispatchEvent(new Event("blur"));
    inner.dispatchEvent(mouse("mousemove", 11, 10));
    inner.dispatchEvent(mouse("mousedown", 10, 10));
    threshold.dispose();
    inner.dispatchEvent(mouse("mousemove", 11, 10));
    expect(seen).toEqual([11, 11]);
  });
});
