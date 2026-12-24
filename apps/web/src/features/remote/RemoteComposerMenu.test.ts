import { expect, test } from "vitest";
import { appendPrompt, compactAvailability } from "./RemoteComposerMenu";
import type { RemoteSession } from "./remote";

const session = (patch: Partial<RemoteSession> = {}): RemoteSession => ({ session_id: "codex:a:b", tool: "codex", working_directory: "/p", preview: "", status: "idle", actions: { send: true, stop: false, fork: false, guard: false }, ...patch });

test("ADR0577 compaction is offered only where the result can be confirmed", () => {
  expect(compactAvailability(session(), true)).toEqual({});
  expect(compactAvailability(session({ tool: "pi", status: "completed" }), true)).toEqual({});
  expect(compactAvailability(session({ tool: "claude", embedded_terminal: true }), true)).toEqual({});
  expect(compactAvailability(session({ tool: "antigravity" }), true)).toBeNull();
  expect(compactAvailability(session({ tool: "claude" }), true)?.reason).toBeTruthy();
  expect(compactAvailability(session({ status: "in_progress" }), true)?.reason).toBeTruthy();
  expect(compactAvailability(session({ stale: true }), true)?.reason).toBeTruthy();
  expect(compactAvailability(session(), false)?.reason).toBeTruthy();
});

test("ADR0577 quick prompts never replace an existing draft", () => {
  expect(appendPrompt("  ", "提示")).toBe("提示");
  expect(appendPrompt("草稿\n", "提示")).toBe("草稿\n提示");
});
