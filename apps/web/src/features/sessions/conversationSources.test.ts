import { expect, it } from "vitest";
import { mergeConversationSources } from "./conversationSources";

it("retains only failed sources, distinguishes successful empty results and recovers", () => {
  const old = [{ id: "codex:home:a", stale: false }, { id: "claude:home:b", stale: false }];
  const sources = [{ tool: "codex" as const, source_id: "codex:home", available: false }, { tool: "claude" as const, source_id: "claude:home", available: true }];
  const failed = mergeConversationSources(old, [], sources, (row) => row.id);
  expect(failed).toEqual([{ id: "codex:home:a", stale: true }]);
  expect(mergeConversationSources(failed, [], sources.map((source) => ({ ...source, available: true })), (row) => row.id)).toEqual([]);
  expect(mergeConversationSources(old, [], undefined, (row) => row.id)).toEqual([]);
});
