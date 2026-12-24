import type { RemoteSession } from "./remote";

/** Service is the authority across reloads and devices; never infer dots from local history. */
export function hasCompletionDot(session: RemoteSession): boolean {
  return session.completion_pending === true && session.status === "completed" && !session.stale;
}
