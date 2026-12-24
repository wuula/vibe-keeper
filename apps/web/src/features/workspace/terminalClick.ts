import type { Terminal } from "@xterm/xterm";
import type { TerminalMouseMode } from "./terminalSelectionOutput";

type ClickPoint = { clientX: number; clientY: number };
type ClickScreen = { left: number; top: number; width: number; height: number; columns: number; rows: number };

export function terminalClickSequence(point: ClickPoint, screen: ClickScreen, mouse: TerminalMouseMode): string | null {
  if (![9, 1000, 1002, 1003].includes(mouse.tracking)) return null;
  return terminalPointerSequence(point, screen, mouse, 0, mouse.tracking !== 9);
}

export function terminalHoverSequence(point: ClickPoint, screen: ClickScreen, mouse: TerminalMouseMode): string | null {
  return mouse.tracking === 1003 ? terminalPointerSequence(point, screen, mouse, 35, false) : null;
}

function terminalPointerSequence(point: ClickPoint, screen: ClickScreen, mouse: TerminalMouseMode, button: number, release: boolean): string | null {
  if (![point.clientX, point.clientY, screen.left, screen.top, screen.width, screen.height, screen.columns, screen.rows].every(Number.isFinite)) return null;
  if (screen.width <= 0 || screen.height <= 0 || !Number.isInteger(screen.columns) || !Number.isInteger(screen.rows) || screen.columns < 1 || screen.rows < 1) return null;
  const offsetX = point.clientX - screen.left, offsetY = point.clientY - screen.top;
  if (offsetX < 0 || offsetY < 0 || offsetX >= screen.width || offsetY >= screen.height) return null;
  const column = Math.floor(offsetX / screen.width * screen.columns) + 1;
  const row = Math.floor(offsetY / screen.height * screen.rows) + 1;
  if (mouse.encoding === "sgr" || mouse.encoding === "pixels") {
    const horizontal = mouse.encoding === "pixels" ? Math.floor(offsetX) + 1 : column;
    const vertical = mouse.encoding === "pixels" ? Math.floor(offsetY) + 1 : row;
    const press = `\x1b[<${button};${horizontal};${vertical}M`;
    return release ? press + `\x1b[<${button};${horizontal};${vertical}m` : press;
  }
  if (mouse.encoding !== "default" || column > 95 || row > 95) return null;
  const coordinates = String.fromCharCode(column + 32, row + 32);
  const press = `\x1b[M${String.fromCharCode(button + 32)}${coordinates}`;
  return release ? press + `\x1b[M#${coordinates}` : press;
}

export function installTerminalClick(terminal: Terminal, node: HTMLElement, options: {
  mouse: () => TerminalMouseMode;
  revision: () => number;
  canInteract: () => boolean;
  send: (text: string) => void;
  hover: (read: () => string | null) => void;
  /** ADR0562: the click opens a link in Vibe Keeper, so the application must not also act on it. */
  handledByLink?: () => boolean;
}) {
  let gesture: { point: ClickPoint; snapshot: string; text: string } | null = null;
  let hoverPending: { point: ClickPoint; snapshot: string } | null = null;
  let hoverFrame: number | undefined;
  let hoverGeneration = 0;
  let lastHover = "";
  let disposed = false;
  let pressed = false;
  let pressAllowed = false;
  const clearHover = () => {
    if (hoverFrame !== undefined) cancelAnimationFrame(hoverFrame);
    hoverFrame = undefined; hoverPending = null; lastHover = ""; hoverGeneration++;
  };
  const cancel = () => { gesture = null; pressed = false; pressAllowed = false; clearHover(); };
  const snapshot = (point: ClickPoint, hover = false) => {
    if (disposed || !options.canInteract() || terminal.hasSelection() || document.hidden || !document.hasFocus()) return null;
    const buffer = terminal.buffer.active;
    if (buffer.viewportY !== buffer.baseY) return null;
    const rect = node.querySelector(".xterm-screen")?.getBoundingClientRect();
    if (!rect) return null;
    const screen = { left: rect.left, top: rect.top, width: rect.width, height: rect.height, columns: terminal.cols, rows: terminal.rows };
    const mouse = options.mouse();
    const text = hover ? terminalHoverSequence(point, screen, mouse) : terminalClickSequence(point, screen, mouse);
    if (!text) return null;
    const row = Math.floor((point.clientY - rect.top) / rect.height * terminal.rows);
    const line = buffer.getLine(buffer.baseY + row);
    if (!hover && !line) return null;
    return { text, snapshot: JSON.stringify([screen, buffer.type, buffer.baseY, mouse.tracking, mouse.encoding, options.revision(), text, hover ? null : line!.translateToString(false)]) };
  };
  const unmodified = (event: MouseEvent) => !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey;
  const plainLeft = (event: MouseEvent) => event.isTrusted && event.button === 0 && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey;
  const startPress = (event: PointerEvent) => {
    cancel();
    pressAllowed = event.isTrusted && event.target instanceof Node && node.contains(event.target) && options.canInteract() && !terminal.hasSelection();
  };
  const down = (event: MouseEvent) => {
    const allowed = pressAllowed;
    cancel();
    if (!allowed || !plainLeft(event) || event.detail !== 1) return;
    const point = { clientX: event.clientX, clientY: event.clientY };
    const current = snapshot(point);
    if (current) { gesture = { point, ...current }; pressed = true; }
  };
  const move = (event: MouseEvent) => {
    if (gesture && pressed) {
      if (Math.hypot(event.clientX - gesture.point.clientX, event.clientY - gesture.point.clientY) > 3 || snapshot(event)?.text !== gesture.text) cancel();
      return;
    }
    if (!event.isTrusted || event.buttons !== 0 || !unmodified(event) || !(event.target instanceof Node) || !node.querySelector(".xterm-screen")?.contains(event.target)) { clearHover(); return; }
    const current = snapshot(event, true);
    if (!current) { clearHover(); return; }
    if (hoverPending?.snapshot === current.snapshot) return;
    hoverPending = { point: { clientX: event.clientX, clientY: event.clientY }, snapshot: current.snapshot };
    hoverGeneration++;
    if (hoverFrame !== undefined) return;
    hoverFrame = requestAnimationFrame(() => {
      hoverFrame = undefined;
      const pending = hoverPending;
      const generation = hoverGeneration;
      if (!pending) return;
      options.hover(() => {
        if (generation !== hoverGeneration) return null;
        const latest = snapshot(pending.point, true);
        if (!latest || latest.snapshot !== pending.snapshot || latest.snapshot === lastHover) return null;
        lastHover = latest.snapshot;
        return latest.text;
      });
    });
  };
  const up = (event: MouseEvent) => {
    if (!gesture) return;
    const pending = gesture;
    pressed = false;
    if (!plainLeft(event) || event.detail !== 1 || Math.hypot(event.clientX - pending.point.clientX, event.clientY - pending.point.clientY) > 3 || snapshot(event)?.snapshot !== pending.snapshot) { cancel(); return; }
    cancel();
    if (options.handledByLink?.()) return;
    options.send(pending.text);
  };
  const focusOut = (event: FocusEvent) => { if (!(event.relatedTarget instanceof Node) || !node.contains(event.relatedTarget)) cancel(); };
  const subscriptions = [terminal.onSelectionChange(cancel), terminal.onResize(cancel), terminal.onScroll(cancel), terminal.buffer.onBufferChange(cancel), terminal.onWriteParsed(() => {
    if (gesture && snapshot(gesture.point)?.snapshot !== gesture.snapshot) cancel();
    if (hoverPending && snapshot(hoverPending.point, true)?.snapshot !== hoverPending.snapshot) clearHover();
  })];
  document.addEventListener("pointerdown", startPress, true);
  document.addEventListener("pointercancel", cancel, true);
  node.addEventListener("mousedown", down, true);
  document.addEventListener("mousemove", move, true);
  document.addEventListener("mouseup", up, true);
  document.addEventListener("wheel", cancel, true);
  document.addEventListener("keydown", cancel, true);
  node.addEventListener("input", cancel, true);
  node.addEventListener("compositionstart", cancel, true);
  node.addEventListener("paste", cancel, true);
  node.addEventListener("focusout", focusOut);
  node.addEventListener("mouseleave", clearHover);
  window.addEventListener("blur", cancel);
  document.addEventListener("visibilitychange", cancel);
  return {
    cancel,
    dispose() {
      disposed = true; cancel(); subscriptions.forEach(subscription => subscription.dispose());
      document.removeEventListener("pointerdown", startPress, true);
      document.removeEventListener("pointercancel", cancel, true);
      node.removeEventListener("mousedown", down, true);
      document.removeEventListener("mousemove", move, true);
      document.removeEventListener("mouseup", up, true);
      document.removeEventListener("wheel", cancel, true);
      document.removeEventListener("keydown", cancel, true);
      node.removeEventListener("input", cancel, true);
      node.removeEventListener("compositionstart", cancel, true);
      node.removeEventListener("paste", cancel, true);
      node.removeEventListener("focusout", focusOut);
      node.removeEventListener("mouseleave", clearHover);
      window.removeEventListener("blur", cancel);
      document.removeEventListener("visibilitychange", cancel);
    },
  };
}
