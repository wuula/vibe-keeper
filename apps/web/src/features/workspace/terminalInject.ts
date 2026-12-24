/**
 * ADR0460 (M12-T02): lightweight pub-sub to route user-initiated context snippets into the active
 * built-in terminal paste pipeline (never auto-submitting Enter).
 */
export type TerminalInsertTarget = "terminal" | "notepad";
export type TerminalInsertRequest = { text: string; target: TerminalInsertTarget; terminalKey?: string };
type Listener = (request: TerminalInsertRequest) => boolean | void;

const listeners = new Set<Listener>();

export function subscribeTerminalInsert(listener: Listener): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

/** Dispatches a text insert; returns true if an active terminal accepted it. */
export function requestTerminalInsert(text: string, target: TerminalInsertTarget = "terminal", terminalKey?: string): boolean {
  if (!text) return false;
  let accepted = false;
  for (const listener of [...listeners]) {
    if (listener({ text, target, terminalKey }) === true) accepted = true;
  }
  return accepted;
}
