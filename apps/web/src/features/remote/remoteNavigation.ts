import type { RemoteSession } from "./remote";

export type SessionFilter = { query: string; tool: string; status: string; page: number; collapsedProjects?: string[] };
export const initialSessionFilter: SessionFilter = { query: "", tool: "all", status: "all", page: 1 };
export const REMOTE_PAGE_SIZE = 40;

export function filterRemoteSessions(sessions: RemoteSession[], filter: SessionFilter): RemoteSession[] {
  const query = filter.query.trim().toLocaleLowerCase();
  return sessions.filter((session) => (filter.tool === "all" || session.tool === filter.tool) && (filter.status === "all" || (filter.status === "stale" ? session.stale : !session.stale && session.status === filter.status)) && (!query || `${session.display_name ?? ""} ${session.working_directory} ${session.session_id}`.toLocaleLowerCase().includes(query)));
}

/** Page-lifetime reading state. Status changes and stale discovery cannot create unread messages. */
export class RemoteReadTracker {
  private seen = new Map<string, string | undefined>();
  private initialized = false;
  observe(sessions: RemoteSession[]) {
    for (const session of sessions) {
      if (session.stale) continue;
      if (!this.seen.has(session.session_id) && this.seen.size < 4096) this.seen.set(session.session_id, this.initialized ? undefined : session.latest_message_id);
    }
    if (sessions.some((session) => !session.stale)) this.initialized = true;
    const live = new Set(sessions.map((session) => session.session_id));
    for (const id of this.seen.keys()) if (!live.has(id)) this.seen.delete(id);
    // Discovery itself is bounded; retain no abandoned browsing identities.
  }
  markRead(id: string, latest?: string) { if (latest && (this.seen.has(id) || this.seen.size < 4096)) this.seen.set(id, latest); }
  unread(session: RemoteSession) { return this.seen.has(session.session_id) && !session.stale && !!session.latest_message_id && this.seen.get(session.session_id) !== session.latest_message_id; }
}
