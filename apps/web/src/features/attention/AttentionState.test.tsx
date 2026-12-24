import { describe, expect, it } from "vitest";
import { hasCompletionDot, type AttentionSnapshot } from "./AttentionState";

describe("completion dot projection", () => {
  const snapshot: AttentionSnapshot = { completion_session_ids: ["codex:a"], events: [{ id: 1, session_id: "codex:a", kind: "completed", at_ms: 1, read: true }], pending_notifications: [], muted: true, degraded: false, last_observed_at_ms: 1 };
  it("uses independent activity state even when history is read or evicted and delivery is off", () => {
    expect(hasCompletionDot(snapshot, "codex:a")).toBe(true);
    expect(hasCompletionDot({ ...snapshot, events: [] }, "codex:a")).toBe(true);
    expect(hasCompletionDot(snapshot, "codex:b")).toBe(false);
    expect(hasCompletionDot({ ...snapshot, completion_session_ids: [] }, "codex:a")).toBe(false);
  });
  it("does not infer a dot from legacy snapshots without activity evidence", () => {
    expect(hasCompletionDot({ ...snapshot, completion_session_ids: undefined }, "codex:a")).toBe(false);
  });
});
