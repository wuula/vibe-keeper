import { beforeEach, expect, test, vi } from "vitest";
import { listEmbedded, listWorkspace } from "./api";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
beforeEach(() => { invoke.mockReset(); });

test("process probe missing null and malformed values stay unavailable", async () => {
  for (const external_terminals of [undefined, null, {}, [{ id: "process", tool: "codex", working_directory: 42 }], [{ id: "", tool: "codex" }], [{ id: "process", tool: "unknown" }]]) {
    invoke.mockResolvedValue({ terminals: [], external_terminals });
    expect((await listWorkspace()).external_terminals).toBeNull();
    expect(await listEmbedded()).toEqual([]);
  }
});

test("verified empty and unassociated process evidence survive the bridge", async () => {
  for (const external_terminals of [[], [{ id: "opaque-start-token", tool: "codex", working_directory: null, linked_session_id: null }]]) {
    invoke.mockResolvedValue({ terminals: [], external_terminals });
    expect((await listWorkspace()).external_terminals).toEqual(external_terminals);
  }
  invoke.mockRejectedValue(new Error("permission denied"));
  await expect(listWorkspace()).rejects.toThrow("permission denied");
});
