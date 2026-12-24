import type { SessionSummary } from "../../lib/model";
import { terminalKey, type EmbeddedTerminal } from "../workspace/api";

export type CloseTarget = { kind: "native"; session: SessionSummary } | { kind: "embedded"; entry: EmbeddedTerminal };
export const closeKey = (target: CloseTarget): string => target.kind === "native" ? `native:${target.session.id}` : `embedded:${terminalKey(target.entry.terminal)}`;
type Closure = { key: string; target: CloseTarget; state: "pending" | "closed" | "failed"; settledAt: number };
type CloseState = { records: readonly Closure[]; issues: readonly { key: string; target: CloseTarget }[] };

// Owned by App, so leaving a page never cancels an explicitly confirmed close.
// Nothing is persisted: a new application only reads reality and never resends.
export class BackgroundClosures {
  private clock = 0;
  private acceptedReads = { native: 0, embedded: 0 };
  private listeners = new Set<() => void>();
  private state: CloseState = { records: [], issues: [] };
  getSnapshot = (): CloseState => this.state;
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  private publish(state: CloseState) { this.state = state; this.listeners.forEach(listener => listener()); }
  beginRead = () => ++this.clock;

  // Only a read started after settlement can release a tombstone. Reject older
  // reads even after release, otherwise their captured rows could resurrect it.
  observe(kind: CloseTarget["kind"], keys: readonly string[], startedAt: number, authoritative = true): boolean {
    if (startedAt < this.acceptedReads[kind]) return false;
    this.acceptedReads[kind] = startedAt;
    if (!authoritative) return true;
    const present = new Set(keys);
    const records = this.state.records.filter(record => record.target.kind !== kind || record.state === "pending" || record.settledAt >= startedAt || (record.state === "closed" && present.has(record.key)));
    if (records.length !== this.state.records.length) this.publish({ ...this.state, records });
    return true;
  }

  dismiss(key: string) { this.publish({ ...this.state, issues: this.state.issues.filter(issue => issue.key !== key) }); }

  start(target: CloseTarget, operation: () => Promise<unknown>, reconcile: () => void | Promise<unknown>): boolean {
    const key = closeKey(target);
    if (this.state.records.some(record => record.key === key && record.state !== "failed")) return false;
    this.publish({ records: [...this.state.records.filter(record => record.key !== key), { key, target, state: "pending", settledAt: 0 }], issues: this.state.issues.filter(issue => issue.key !== key) });
    void (async () => {
      let failed = false;
      try { await operation(); } catch { failed = true; }
      const settledAt = ++this.clock;
      this.publish({
        records: this.state.records.map(record => record.key === key ? { ...record, state: failed ? "failed" : "closed", settledAt } : record),
        issues: failed ? [...this.state.issues, { key, target }] : this.state.issues,
      });
      // Refresh errors do not change the operation's result or cause a retry.
      try { await reconcile(); } catch { /* Keep the last known rows and result. */ }
    })();
    return true;
  }
}
