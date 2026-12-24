import { describe, expect, it, vi } from "vitest";
import { browserPreview } from "../../lib/model";
import type { EmbeddedTerminal } from "../workspace/api";
import { BackgroundClosures, closeKey, type CloseTarget } from "./backgroundClosures";

const native = (): CloseTarget => ({ kind: "native", session: browserPreview().sessions[0] });
const embedded = (generation: string): CloseTarget => ({ kind: "embedded", entry: { terminal: { terminal_id: "terminal", host_generation: generation } } as EmbeddedTerminal });
function gate() {
  let resolve!: () => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<void>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const settle = async () => { await Promise.resolve(); await Promise.resolve(); };

describe("application background closes", () => {
  it("hides synchronously, deduplicates one target and allows another Host generation", async () => {
    const closes = new BackgroundClosures();
    const first = gate();
    const operation = vi.fn(() => first.promise);
    expect(closes.start(embedded("old"), operation, () => undefined)).toBe(true);
    expect(closes.getSnapshot().records[0].state).toBe("pending");
    expect(closes.start(embedded("old"), operation, () => undefined)).toBe(false);
    expect(closes.start(embedded("new"), async () => undefined, () => undefined)).toBe(true);
    await settle();
    expect(closes.getSnapshot().records.map(record => record.state)).toEqual(["pending", "closed"]);
    expect(operation).toHaveBeenCalledTimes(1);
    first.resolve();
    await settle();
  });

  it("does not release pending hidden targets on transient absence then reappearance", async () => {
    const closes = new BackgroundClosures();
    const pending = gate();
    closes.start(native(), () => pending.promise, () => undefined);
    closes.observe("native", [], closes.beginRead());
    closes.observe("native", [closeKey(native())], closes.beginRead());
    expect(closes.getSnapshot().records[0].state).toBe("pending");
    pending.resolve();
    await settle();
  });

  it("releases success only on a newer authoritative absence, then rejects late old rows", async () => {
    const closes = new BackgroundClosures();
    const pending = gate();
    closes.start(native(), () => pending.promise, () => undefined);
    const oldRead = closes.beginRead();
    pending.resolve();
    await settle();
    closes.observe("native", [], oldRead);
    closes.observe("native", [], closes.beginRead(), false);
    expect(closes.getSnapshot().records).toHaveLength(1);
    const lateRead = closes.beginRead();
    closes.observe("native", [], closes.beginRead());
    expect(closes.getSnapshot().records).toHaveLength(0);
    expect(closes.observe("native", [closeKey(native())], lateRead)).toBe(false);
  });

  it("restores failures and keeps their notice through reconciliation without automatic resends", async () => {
    const closes = new BackgroundClosures();
    const pending = gate();
    const operation = vi.fn(() => pending.promise);
    const refresh = vi.fn(async () => { throw new Error("read unavailable"); });
    closes.start(native(), operation, refresh);
    pending.reject(new Error("outcome unknown"));
    await settle();
    expect(closes.getSnapshot().records[0].state).toBe("failed");
    expect(closes.getSnapshot().issues.map(issue => issue.key)).toEqual([closeKey(native())]);
    closes.observe("native", [closeKey(native())], closes.beginRead());
    expect(closes.getSnapshot().records).toHaveLength(0);
    expect(closes.getSnapshot().issues).toHaveLength(1);
    expect(operation).toHaveBeenCalledTimes(1);
    expect(refresh).toHaveBeenCalledTimes(1);
    closes.dismiss(closeKey(native()));
    expect(closes.getSnapshot().issues).toHaveLength(0);
    expect(operation).toHaveBeenCalledTimes(1);
  });
});
