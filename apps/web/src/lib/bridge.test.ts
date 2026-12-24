import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn().mockResolvedValue(undefined));

vi.mock("@tauri-apps/api/core", () => ({ invoke }));

describe("native workspace bridge", () => {
  beforeEach(() => {
    vi.resetModules();
    invoke.mockClear();
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: { __TAURI_INTERNALS__: {} },
    });
  });

  afterEach(() => {
    Reflect.deleteProperty(globalThis, "window");
  });

  it("maps conversation, guard, and access actions to exact native commands", async () => {
    const bridge = await import("./bridge");
    await bridge.configureGuard("codex:012345abcdef:00000000-0000-4000-8000-000000000001", false);
    invoke.mockResolvedValueOnce({ process: { process_id: 42, started_at: "123456789" } });
    const process = await bridge.previewConversationTermination("codex:012345abcdef:00000000-0000-4000-8000-000000000001");
    await bridge.terminateConversation("codex:012345abcdef:00000000-0000-4000-8000-000000000001", process);
    await bridge.reviewGuard("codex:012345abcdef:00000000-0000-4000-8000-000000000001");
    await bridge.configureAccess(true);
    invoke.mockResolvedValueOnce({ code: "PAIR-CODE", expires_in_seconds: 300 });
    await expect(bridge.pairAccess()).resolves.toEqual({ code: "PAIR-CODE", expires_in_seconds: 300 });
    await bridge.revokeAccess("device-id", 2);
    expect(invoke.mock.calls.map(([command]) => command)).toEqual([
      "guard_configure",
      "conversation_terminate_preview",
      "conversation_terminate",
      "guard_review",
      "access_configure",
      "access_pair",
      "access_revoke",
    ]);
  });
});
