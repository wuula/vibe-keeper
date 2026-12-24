import type { RemoteSessionRead, RemoteSessionHistory } from "./remote";
export const MAX_LOADED_MESSAGES = 2000;
export function mergeHistory(older: RemoteSessionHistory, newer: RemoteSessionHistory): RemoteSessionHistory {
  const updates = new Map(newer.messages.map(message => [message.id, message]));
  const known = new Set(older.messages.map(message => message.id));
  const diagnostics = new Map([...(older.diagnostics ?? []), ...(newer.diagnostics ?? [])].map(item => [item.id, item]));
  return { messages: [...older.messages.map(item => updates.get(item.id) ?? item), ...newer.messages.filter(item => !known.has(item.id))].slice(-MAX_LOADED_MESSAGES),
    diagnostics: [...diagnostics.values()].slice(-128), truncated: older.truncated || newer.truncated };
}
export function mergeLatestRead(previous: RemoteSessionRead | null, next: RemoteSessionRead, loadedEarlier: boolean): RemoteSessionRead {
  if (!loadedEarlier || !previous?.history || !next.history) return next;
  if (previous.conversation.session_id !== next.conversation.session_id) return next;
  const known = new Set(previous.history.messages.map(message => message.id));
  if (next.history.messages.length && previous.history.messages.length && !next.history.messages.some(message => known.has(message.id))) return next;
  return { ...next, history: mergeHistory(previous.history, next.history), next_cursor: previous.next_cursor, source_truncated: previous.source_truncated || next.source_truncated };
}
