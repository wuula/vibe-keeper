import type { ToolKind } from "../../lib/model";
export type ConversationSource = { tool: ToolKind; source_id: string; available: boolean; error_code?: string };
export const sessionSource = (id: string) => id.split(":").slice(0, 2).join(":");

/** Only failed configured sources retain old rows. Successful empty sources remove old rows. */
export function mergeConversationSources<T extends { stale?: boolean }>(previous: T[], incoming: T[], sources: ConversationSource[] | undefined, id: (row: T) => string): T[] {
  if (!sources?.length) return incoming.map((row) => ({ ...row, stale: false }));
  const failed = new Set(sources.filter((source) => !source.available).map((source) => source.source_id));
  const fresh = incoming.filter((row) => !failed.has(sessionSource(id(row)))).map((row) => ({ ...row, stale: false }));
  const retained = previous.filter((row) => failed.has(sessionSource(id(row)))).map((row) => ({ ...row, stale: true }));
  return [...fresh, ...retained];
}
