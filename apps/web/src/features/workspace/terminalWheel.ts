import type { TerminalMouseMode } from "./terminalSelectionOutput";

export const MAX_WHEEL_STEPS = 32;
type WheelGesture = Pick<WheelEvent, "deltaY" | "deltaX" | "deltaMode" | "clientX" | "clientY">;
type WheelScreen = { left: number; top: number; width: number; height: number; columns: number; rows: number; alternate: boolean; applicationCursor: boolean };

export class TerminalWheelNavigation {
  private remainder = 0;
  private modeKey = "";

  reset() { this.remainder = 0; this.modeKey = ""; }

  sequence(event: WheelGesture, screen: WheelScreen, mouse: TerminalMouseMode): string | null {
    const reportsMouse = [1000, 1002, 1003].includes(mouse.tracking);
    if (!reportsMouse && !screen.alternate) { this.reset(); return null; }
    const key = `${mouse.tracking}:${mouse.encoding}:${screen.alternate}:${screen.applicationCursor}`;
    if (key !== this.modeKey) { this.reset(); this.modeKey = key; }
    if (!Number.isFinite(event.deltaY) || !Number.isFinite(event.deltaX) || Math.abs(event.deltaX) > Math.abs(event.deltaY) || !event.deltaY) { this.reset(); return ""; }
    if (screen.width <= 0 || screen.height <= 0 || screen.rows < 1 || screen.columns < 1) { this.reset(); return ""; }
    const pixelsX = Math.floor(event.clientX - screen.left) + 1;
    const pixelsY = Math.floor(event.clientY - screen.top) + 1;
    if (!Number.isFinite(pixelsX) || !Number.isFinite(pixelsY) || pixelsX < 1 || pixelsY < 1 || pixelsX > screen.width || pixelsY > screen.height) { this.reset(); return ""; }
    const amount = event.deltaMode === 1 ? event.deltaY : event.deltaMode === 2 ? event.deltaY * screen.rows : event.deltaY / (screen.height / screen.rows);
    if (Math.sign(amount) !== Math.sign(this.remainder)) this.remainder = 0;
    const total = this.remainder + amount;
    this.remainder = total % 1;
    const steps = Math.min(MAX_WHEEL_STEPS, Math.floor(Math.abs(total)));
    if (!steps) return "";
    const up = total < 0;
    if (!reportsMouse) return `\x1b${screen.applicationCursor ? "O" : "["}${up ? "A" : "B"}`.repeat(steps);
    const button = up ? 64 : 65;
    const column = Math.min(screen.columns, Math.floor((event.clientX - screen.left) / screen.width * screen.columns) + 1);
    const row = Math.min(screen.rows, Math.floor((event.clientY - screen.top) / screen.height * screen.rows) + 1);
    if (mouse.encoding === "pixels") return `\x1b[<${button};${pixelsX};${pixelsY}M`.repeat(steps);
    if (mouse.encoding === "sgr") return `\x1b[<${button};${Math.max(1, column)};${Math.max(1, row)}M`.repeat(steps);
    if (column > 95 || row > 95) return "";
    return `\x1b[M${String.fromCharCode(button + 32, Math.max(1, column) + 32, Math.max(1, row) + 32)}`.repeat(steps);
  }
}
