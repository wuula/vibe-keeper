/**
 * ADR0548: mirrors mobile remote navigation layers (`home` -> `session` -> `file`) in
 * `window.history.state` without altering `location.href` (preserving both direct `/remote`
 * URLs and Cloudflare relay `#vk1.<key>` fragments).
 */
export type RemoteHistoryState =
  | { vibeRemote: "home" }
  | { vibeRemote: "session"; sessionId: string }
  | { vibeRemote: "file"; sessionId: string };

export type RemoteHistoryLike = Pick<History, "state" | "replaceState" | "pushState" | "back">;

export function readRemoteHistoryState(state: unknown): RemoteHistoryState | null {
  if (!state || typeof state !== "object") return null;
  const record = state as Record<string, unknown>;
  if (record.vibeRemote === "home") return { vibeRemote: "home" };
  if ((record.vibeRemote === "session" || record.vibeRemote === "file")
    && typeof record.sessionId === "string" && record.sessionId.length > 0) {
    return { vibeRemote: record.vibeRemote, sessionId: record.sessionId };
  }
  return null;
}

export function withRemoteHistoryState(existing: unknown, next: RemoteHistoryState): Record<string, unknown> {
  const base = existing && typeof existing === "object" && !Array.isArray(existing)
    ? { ...(existing as Record<string, unknown>) }
    : {};
  if (next.vibeRemote === "home") {
    delete base.sessionId;
    return { ...base, vibeRemote: "home" };
  }
  return { ...base, vibeRemote: next.vibeRemote, sessionId: next.sessionId };
}

export function replaceRemoteHistory(
  history: Pick<History, "state" | "replaceState">,
  next: RemoteHistoryState,
  url: string,
): void {
  try {
    history.replaceState(withRemoteHistoryState(history.state, next), "", url);
  } catch { /* Restricted browsing contexts keep working with in-memory state. */ }
}

export function pushRemoteHistory(
  history: Pick<History, "state" | "pushState">,
  next: RemoteHistoryState,
  url: string,
): void {
  try {
    history.pushState(withRemoteHistoryState(history.state, next), "", url);
  } catch { /* Restricted browsing contexts keep working with in-memory state. */ }
}

/**
 * Ensures browser history matches the initial view after mount or recovery restore:
 * - On home: stamps `{ vibeRemote: "home" }` in place.
 * - On recovered session: reuses an existing `session` entry (after reload), unwinds a stale
 *   unpersisted `file` entry back to `session`, or establishes `[home, session]` when a new tab
 *   auto-restores from local storage so pressing Back still lands on home.
 */
export function syncInitialRemoteHistory(history: RemoteHistoryLike, sessionId: string | null, url: string): void {
  const current = readRemoteHistoryState(history.state);
  if (!sessionId) {
    if (current?.vibeRemote !== "home") replaceRemoteHistory(history, { vibeRemote: "home" }, url);
    return;
  }
  if (current?.vibeRemote === "file") {
    if (current.sessionId === sessionId) {
      try { history.back(); } catch { replaceRemoteHistory(history, { vibeRemote: "session", sessionId }, url); }
    } else {
      replaceRemoteHistory(history, { vibeRemote: "session", sessionId }, url);
    }
    return;
  }
  if (current?.vibeRemote === "session") {
    if (current.sessionId !== sessionId) replaceRemoteHistory(history, { vibeRemote: "session", sessionId }, url);
    return;
  }
  replaceRemoteHistory(history, { vibeRemote: "home" }, url);
  pushRemoteHistory(history, { vibeRemote: "session", sessionId }, url);
}
