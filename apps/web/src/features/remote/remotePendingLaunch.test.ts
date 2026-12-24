import { describe, expect, it } from "vitest";
import type { RemoteSession } from "./remote";
import { createPendingRemoteLaunch, reconcilePendingLaunches, syntheticSessionForLaunch } from "./remotePendingLaunch";

const session = (id: string, overrides: Partial<RemoteSession> = {}): RemoteSession => ({
  session_id: id,
  tool: "codex",
  working_directory: "/workspace/alpha",
  preview: "",
  status: "idle",
  embedded_terminal: true,
  actions: { send: true, stop: false, fork: false, guard: true },
  ...overrides,
});

describe("remotePendingLaunch (ADR0555)", () => {
  it("reconciles by exact session_id when returned at launch time", () => {
    const existing = [session("antigravity:home:old", { tool: "antigravity" })];
    const pending = [createPendingRemoteLaunch({
      operationId: "op-1",
      directory: "/workspace/alpha",
      name: "alpha",
      tool: "antigravity",
      terminalId: "term-1",
      sessionId: "antigravity:home:new-1",
    }, existing, 1000)];

    expect(reconcilePendingLaunches(pending, existing)).toHaveLength(1);
    const next = [...existing, session("antigravity:home:new-1", { tool: "antigravity", not_started: true })];
    expect(reconcilePendingLaunches(pending, next)).toHaveLength(0);
  });

  it("reconciles by newly appeared tool and directory without colliding with baseline sessions", () => {
    const existing = [session("codex:home:old")];
    const pending = [createPendingRemoteLaunch({
      operationId: "op-2",
      directory: "/workspace/alpha",
      name: "alpha",
      tool: "codex",
      terminalId: "term-2",
    }, existing, 1000)];

    // Baseline session in same directory and tool must not clear the new launch placeholder.
    expect(reconcilePendingLaunches(pending, existing)).toHaveLength(1);
    // Different directory does not clear it either.
    expect(reconcilePendingLaunches(pending, [...existing, session("codex:home:other", { working_directory: "/workspace/beta" })])).toHaveLength(1);
    // New session in matching directory and tool clears it.
    expect(reconcilePendingLaunches(pending, [...existing, session("codex:home:fresh")])).toHaveLength(0);
  });

  it("builds a synthetic unstarted built-in session only when sessionId is known", () => {
    const withId = createPendingRemoteLaunch({
      operationId: "op-3",
      directory: "/workspace/alpha",
      name: "alpha",
      tool: "antigravity",
      terminalId: "term-3",
      sessionId: "antigravity:home:term-3",
    }, [], 1000);
    const withoutId = createPendingRemoteLaunch({
      operationId: "op-4",
      directory: "/workspace/alpha",
      name: "alpha",
      tool: "codex",
      terminalId: "term-4",
    }, [], 1000);

    expect(syntheticSessionForLaunch(withoutId)).toBeNull();
    expect(syntheticSessionForLaunch(withId)).toMatchObject({
      session_id: "antigravity:home:term-3",
      not_started: true,
      embedded_terminal: true,
      actions: { send: false, send_unavailable_reason: "hook_not_ready" },
    });
  });
});
