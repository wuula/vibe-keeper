import { afterEach, expect, test, vi } from "vitest";
import { acceptEvents, RemoteEvents, type EventBatch } from "./remoteEvents";
import { RemoteHttpError } from "./remote";

const generation = "00000000-0000-4000-8000-000000000021";
const batch = (from = 0, to = 1): EventBatch => ({ generation, from_sequence: from, to_sequence: to, gap: false,
  events: Array.from({ length: Math.max(0, to - from) }, (_, i) => ({ sequence: from + i + 1, kind: "sessions_changed" })) });
afterEach(() => vi.useRealTimers());

test("first, duplicate, restart, gaps and out-of-order events never silently skip recovery", () => {
  const first = acceptEvents(undefined, batch());
  expect(first.recover).toBe(true);
  expect(acceptEvents(first.cursor, batch()).changed).toBe(false);
  expect(acceptEvents(first.cursor, batch(1, 2)).recover).toBe(false);
  expect(acceptEvents(first.cursor, { ...batch(1, 3), events: [] }).recover).toBe(true);
  expect(acceptEvents(first.cursor, { ...batch(1, 1), gap: true }).recover).toBe(true);
  expect(acceptEvents(first.cursor, { ...batch(), generation: generation.replace("021", "022") }).recover).toBe(true);
  const old = acceptEvents(first.cursor, batch(0, 0));
  expect(old.recover).toBe(true); expect(old.cursor).toEqual(first.cursor);
  expect(() => acceptEvents(first.cursor, { ...batch(), to_sequence: NaN })).toThrow();
});

function fixture(read: (path: string, signal: AbortSignal) => Promise<EventBatch>) {
  const visibility = Object.assign(new EventTarget(), { hidden: false });
  const network = new EventTarget();
  const callbacks = { invalidate: vi.fn(), live: vi.fn(), unauthorized: vi.fn() };
  const feed = new RemoteEvents(callbacks, { visibility, network }, read);
  return { feed, visibility, network, callbacks };
}

test("one request, background abort, foreground snapshot and disposal", async () => {
  vi.useFakeTimers();
  const signals: AbortSignal[] = [];
  const read = vi.fn((_path: string, signal: AbortSignal) => {
    signals.push(signal);
    return signals.length === 1 ? Promise.resolve({ ...batch(0, 0), gap: true })
      : new Promise<EventBatch>((_resolve, reject) => signal.addEventListener("abort", () => reject(new Error("abort"))));
  });
  const f = fixture(read);
  await vi.advanceTimersByTimeAsync(100);
  expect(read).toHaveBeenCalledTimes(2);
  expect(read.mock.calls[1][0]).toContain(`generation=${generation}&after=0`);
  await vi.advanceTimersByTimeAsync(5000);
  expect(read).toHaveBeenCalledTimes(2);
  f.visibility.hidden = true; f.visibility.dispatchEvent(new Event("visibilitychange"));
  expect(signals[1].aborted).toBe(true);
  await vi.advanceTimersByTimeAsync(30_000);
  expect(read).toHaveBeenCalledTimes(2);
  f.visibility.hidden = false; f.visibility.dispatchEvent(new Event("visibilitychange"));
  expect(read).toHaveBeenCalledTimes(3);
  expect(f.callbacks.invalidate).toHaveBeenLastCalledWith(true);
  f.feed.dispose(); await vi.advanceTimersByTimeAsync(60_000);
  expect(signals[2].aborted).toBe(true); expect(read).toHaveBeenCalledTimes(3);
});

test("transient errors back off; successful reconnect requests a snapshot", async () => {
  vi.useFakeTimers();
  const read = vi.fn().mockRejectedValueOnce(new Error("offline")).mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValue({ ...batch(0, 0), gap: true });
  const f = fixture(read);
  await vi.advanceTimersByTimeAsync(999); expect(read).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(1); expect(read).toHaveBeenCalledTimes(2);
  await vi.advanceTimersByTimeAsync(2000); expect(read).toHaveBeenCalledTimes(3);
  expect(f.callbacks.invalidate).toHaveBeenLastCalledWith(true);
  f.feed.dispose();
});

test("old Services fall back without retry loops, still recover on foreground; unauthorized stops", async () => {
  vi.useFakeTimers();
  const read = vi.fn().mockRejectedValue(new RemoteHttpError(404));
  const f = fixture(read);
  await vi.advanceTimersByTimeAsync(60_000);
  expect(read).toHaveBeenCalledTimes(1);
  f.network.dispatchEvent(new Event("online"));
  expect(f.callbacks.invalidate).toHaveBeenCalledWith(true); expect(read).toHaveBeenCalledTimes(1);
  f.feed.dispose();
  const revoked = fixture(vi.fn().mockRejectedValue(new RemoteHttpError(401)));
  await vi.advanceTimersByTimeAsync(60_000);
  expect(revoked.callbacks.unauthorized).toHaveBeenCalledTimes(1);
  revoked.feed.dispose();
});
