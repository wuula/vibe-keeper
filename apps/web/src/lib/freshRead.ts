/** How recently an in-flight list read must have started for a manual refresh to join it. */
export const FRESH_READ_REUSE_MS = 1000;

export type InFlightRead = { promise: Promise<void>; startedAt: number };

/**
 * A manual refresh joins a read that started moments ago instead of waiting for it and then
 * reading again; an older read cannot prove it observed what the user expects, so a new read
 * follows it.
 */
export async function freshRead(inFlight: InFlightRead | null, start: () => Promise<void>, now: number, reuseMs = FRESH_READ_REUSE_MS): Promise<void> {
  if (inFlight && now - inFlight.startedAt <= reuseMs) return inFlight.promise;
  if (inFlight) await inFlight.promise.catch(() => undefined);
  return start();
}
