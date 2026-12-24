// ADR0372: xterm.js starts a selection on the first mousemove after a press and snaps the end to
// half-cell boundaries, so a click with a pixel of hand jitter selects one character (and auto-copies
// it). A selection must start only once the pointer has moved past a small drag threshold, matching
// native terminals; the same 3px bound already separates clicks from drags in terminalClick.
export const SELECTION_DRAG_THRESHOLD = 3;

type Point = { clientX: number; clientY: number };

export function selectionDragStarted(press: Point, point: Point, threshold = SELECTION_DRAG_THRESHOLD): boolean {
  return Math.hypot(point.clientX - press.clientX, point.clientY - press.clientY) > threshold;
}

/**
 * Withholds sub-threshold mousemove events of a primary-button press inside `node` from xterm's
 * selection drag listener. xterm adds that listener to the document (bubble phase) on every
 * mousedown, so this listener, registered once at install time, always runs before it and can stop
 * it without affecting capture-phase or element listeners. Once the threshold is crossed the press
 * is released and xterm sees every later move; it computes the end point from absolute coordinates,
 * so the selection still starts at the press point.
 *
 * M11-T120: xterm ends its drag only on a `mouseup` reaching the document. When that event is lost
 * (for example a release swallowed by the system while the window activates, or one outside the
 * webview), every later plain mouse movement kept extending the selection. A move that reports the
 * primary button already released therefore ends the press: it is withheld from xterm and a
 * synthetic `mouseup` at that point is dispatched to the document so xterm removes its drag
 * listeners. Untrusted, it does not trigger copy-on-select or terminal clicks.
 */
export function installSelectionDragThreshold(node: HTMLElement) {
  const document = node.ownerDocument;
  const window = document.defaultView;
  let press: Point | null = null;
  // A primary press inside `node` whose release has not reached the document yet.
  let held = false;
  const reset = () => { press = null; };
  const release = () => { press = null; held = false; };
  const down = (event: MouseEvent) => {
    const inside = event.button === 0 && event.target instanceof Node && node.contains(event.target);
    press = inside ? { clientX: event.clientX, clientY: event.clientY } : null;
    held = inside;
  };
  const move = (event: MouseEvent) => {
    if (held && typeof event.buttons === "number" && (event.buttons & 1) === 0) {
      release();
      event.stopImmediatePropagation();
      document.dispatchEvent(new MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0, buttons: event.buttons, clientX: event.clientX, clientY: event.clientY, screenX: event.screenX, screenY: event.screenY }));
      return;
    }
    if (!press) return;
    if ((event.buttons & 1) === 0 || selectionDragStarted(press, event)) { press = null; return; }
    event.stopImmediatePropagation();
  };
  node.addEventListener("mousedown", down, true);
  document.addEventListener("mousemove", move);
  document.addEventListener("mouseup", release, true);
  window?.addEventListener("blur", reset);
  return {
    dispose() {
      release();
      node.removeEventListener("mousedown", down, true);
      document.removeEventListener("mousemove", move);
      document.removeEventListener("mouseup", release, true);
      window?.removeEventListener("blur", reset);
    },
  };
}
