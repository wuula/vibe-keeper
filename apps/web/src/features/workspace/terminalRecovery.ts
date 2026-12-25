import type { OutputFrameCheckpoint } from "./terminalOutputFrames";
import type { TerminalMouseMode } from "./terminalSelectionOutput";

export type ScreenCheckpoint = { data: string; rows: number; columns: number; sequence: number; mouse: TerminalMouseMode; frames: OutputFrameCheckpoint; ended: boolean; gap: boolean; /** ADR0590: a full redraw was still to be requested. */ repaint: boolean };
type Slot = { input: string; pending?: Promise<unknown>; mounts: number };

/** Volatile state belongs to the exact Host generation, including across view remounts. */
export class TerminalRecovery {
  private screens = new Map<string, { promise: Promise<ScreenCheckpoint | null>; bytes: number; forgotten: boolean }>();
  private inputs = new Map<string, Slot>();
  constructor(private maxScreens = 8, private maxBytes = 16 * 1024 * 1024, private maxScreenBytes = 4 * 1024 * 1024, private maxInputs = 64) {}

  screen(key: string) { return this.screens.get(key)?.promise; }
  rememberScreen(key: string, promise: Promise<ScreenCheckpoint | null>) {
    const entry = { promise: Promise.resolve<ScreenCheckpoint | null>(null), bytes: 0, forgotten: false };
    entry.promise = promise.then(screen => {
      if (entry.forgotten) return null;
      const bytes = screen ? 2 * (screen.data.length + screen.frames.pending.length) : 0;
      if (!screen || bytes > this.maxScreenBytes || bytes > this.maxBytes) { if (this.screens.get(key) === entry) this.screens.delete(key); return null; }
      if (this.screens.get(key) === entry) { entry.bytes = bytes; this.trimScreens(); }
      // An in-progress remount may hold this promise while replacing the cache slot.
      return screen;
    }, () => { if (this.screens.get(key) === entry) this.screens.delete(key); return null; });
    this.screens.delete(key);
    this.screens.set(key, entry);
    this.trimScreens();
  }
  private trimScreens() {
    let bytes = [...this.screens.values()].reduce((sum, entry) => sum + entry.bytes, 0);
    while (this.screens.size > this.maxScreens || bytes > this.maxBytes) {
      const oldest = this.screens.keys().next().value!;
      bytes -= this.screens.get(oldest)!.bytes;
      this.screens.delete(oldest);
    }
  }
  acquire(key: string): { release: () => void; valid: () => boolean } | null {
    let slot = this.inputs.get(key);
    if (!slot) {
      if (this.inputs.size >= this.maxInputs) return null;
      slot = { input: "", mounts: 0 }; this.inputs.set(key, slot);
    }
    slot.mounts++;
    const identity = slot;
    const release = () => {
      if (this.inputs.get(key) !== identity) return;
      identity.mounts--; this.prune(key, identity);
    };
    return { release, valid: () => this.inputs.get(key) === identity };
  }
  private prune(key: string, slot: Slot) {
    if (!slot.mounts && !slot.input && !slot.pending && this.inputs.get(key) === slot) this.inputs.delete(key);
  }
  input(key: string) { return this.inputs.get(key)?.input ?? ""; }
  rememberInput(key: string, text: string) {
    const slot = this.inputs.get(key);
    if (slot && text) slot.input = text.slice(0, 65536);
  }
  discardInput(key: string) {
    const slot = this.inputs.get(key);
    if (!slot || slot.pending) return false;
    slot.input = ""; this.prune(key, slot); return true;
  }
  pending(key: string) { return this.inputs.get(key)?.pending; }
  track(key: string, pending: Promise<unknown>) {
    const slot = this.inputs.get(key);
    if (!slot) throw new Error("Missing terminal input reservation");
    slot.pending = pending;
    const settled = () => { if (this.inputs.get(key) === slot && slot.pending === pending) { slot.pending = undefined; this.prune(key, slot); } };
    void pending.then(settled, settled);
  }
  forget(key: string) {
    const entry = this.screens.get(key);
    if (entry) entry.forgotten = true;
    this.screens.delete(key); this.inputs.delete(key);
  }
}

export const terminalRecovery = new TerminalRecovery();
export const forgetTerminalRecovery = (terminal: { terminal_id: string; host_generation: string }) =>
  terminalRecovery.forget(`${terminal.terminal_id}:${terminal.host_generation}`);
