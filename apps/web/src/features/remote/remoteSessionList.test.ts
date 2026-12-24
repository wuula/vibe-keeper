import { describe, expect, it } from "vitest";
import type { RemoteSession } from "./remote";
import { filterRemoteSessions, initialSessionFilter, RemoteReadTracker } from "./remoteNavigation";

const row: RemoteSession = { session_id: "codex:home:id", tool: "codex", display_name: "修复登录", working_directory: "/project/demo", preview: "question", status: "in_progress", latest_message_id: "message-1", actions: { send: true, stop: false, fork: false, guard: false } };
describe("remote session navigation", () => {
  it("searches all summaries and combines tool/status filters without reordering", () => {
    const sessions = Array.from({ length: 1000 }, (_, index) => ({ ...row, session_id: `session-${index}`, display_name: `name-${index}` }));
    expect(filterRemoteSessions(sessions, { ...initialSessionFilter, query: "name-999" })).toEqual([sessions[999]]);
    expect(filterRemoteSessions([row], { ...initialSessionFilter, query: "修复", tool: "claude" })).toEqual([]);
    expect(filterRemoteSessions([row], { ...initialSessionFilter, query: "demo", status: "in_progress" })).toEqual([row]);
    expect(filterRemoteSessions([{ ...row, stale: true }], { ...initialSessionFilter, status: "completed" })).toEqual([]);
  });
  it("marks only new confirmed message identities unread and clears them after reading", () => {
    const tracker = new RemoteReadTracker();
    tracker.observe([row]);
    expect(tracker.unread(row)).toBe(false);
    expect(tracker.unread({ ...row, status: "completed" })).toBe(false);
    const next = { ...row, latest_message_id: "message-2" };
    tracker.observe([next]);
    expect(tracker.unread(next)).toBe(true);
    expect(tracker.unread({ ...next, stale: true })).toBe(false);
    tracker.markRead(next.session_id, next.latest_message_id);
    expect(tracker.unread(next)).toBe(false);
    expect(new RemoteReadTracker().unread({ ...row, latest_message_id: undefined })).toBe(false);
  });
});
