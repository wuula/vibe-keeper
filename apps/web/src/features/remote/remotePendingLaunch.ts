import type { CreatedRemoteLaunch } from "../projects/projects";
import type { RemoteSession } from "./remote";

/** ADR0555: local launching placeholder kept until the real session appears in `/v1/sessions`. */
export type PendingRemoteLaunch = CreatedRemoteLaunch & {
  startedAt: number;
  baselineIds: ReadonlySet<string>;
  slow?: boolean;
};

export const LAUNCH_SLOW_THRESHOLD_MS = 15_000;

export function createPendingRemoteLaunch(
  launch: CreatedRemoteLaunch,
  existingSessions: readonly RemoteSession[],
  now = Date.now(),
): PendingRemoteLaunch {
  return {
    ...launch,
    startedAt: now,
    baselineIds: new Set(existingSessions.map((row) => row.session_id)),
    slow: false,
  };
}

export function reconcilePendingLaunches(
  pending: readonly PendingRemoteLaunch[],
  sessions: readonly RemoteSession[],
): PendingRemoteLaunch[] {
  if (!pending.length) return [];
  const claimed = new Set<string>();
  return pending.filter((item) => {
    if (item.sessionId) {
      const exact = sessions.find((row) => row.session_id === item.sessionId);
      if (exact) {
        claimed.add(exact.session_id);
        return false;
      }
    }
    const matched = sessions.find((row) =>
      !item.baselineIds.has(row.session_id)
      && !claimed.has(row.session_id)
      && row.tool === item.tool
      && (!item.directory || row.working_directory === item.directory),
    );
    if (matched) {
      claimed.add(matched.session_id);
      return false;
    }
    return true;
  });
}

export function syntheticSessionForLaunch(launch: PendingRemoteLaunch): RemoteSession | null {
  if (!launch.sessionId) return null;
  return {
    session_id: launch.sessionId,
    tool: launch.tool,
    working_directory: launch.directory,
    display_name: launch.name,
    preview: "",
    not_started: true,
    embedded_terminal: true,
    status: "idle",
    actions: {
      send: false,
      stop: false,
      fork: false,
      guard: false,
      send_unavailable_reason: "hook_not_ready",
    },
  };
}
