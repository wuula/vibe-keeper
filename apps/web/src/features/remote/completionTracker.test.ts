import { describe, expect, it } from "vitest";
import { hasCompletionDot } from "./completionTracker";
import type { RemoteSession } from "./remote";
const row: RemoteSession = { session_id: "claude:home:id", tool: "claude", working_directory: "/project", preview: "", status: "completed", native_turn_id: "a", actions: { send: false, stop: false, fork: false, guard: false } };
describe("Service completion projection", () => {
  it("shows a confirmed dot on first load and after reload for both tools", () => {
    for (const tool of ["codex", "claude"] as const) {
      const value = { ...row, tool, completion_pending: true };
      expect(hasCompletionDot(value)).toBe(true);
      expect(hasCompletionDot(JSON.parse(JSON.stringify(value)))).toBe(true);
    }
  });
  it("does not guess completion for older Services or cleared states", () => {
    expect(hasCompletionDot(row)).toBe(false);
    expect(hasCompletionDot({ ...row, completion_pending: false })).toBe(false);
  });
  it("hides stale and noncompleted rows even with a cached pending flag", () => {
    expect(hasCompletionDot({ ...row, completion_pending: true, stale: true })).toBe(false);
    for (const status of ["in_progress", "idle", "unknown", "failed", "closed"] as const)
      expect(hasCompletionDot({ ...row, completion_pending: true, status })).toBe(false);
  });
  it("ordinary preview changes do not acknowledge the Service dot", () => {
    expect(hasCompletionDot({ ...row, completion_pending: true, preview: "log output", updated_at: "later" })).toBe(true);
  });
});
