import { afterEach, expect, test, vi } from "vitest";
import { ReadPoller } from "./readPoller";
import { remoteRequest, RemoteTimeoutError } from "../features/remote/remote";

afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

function visibility() { return Object.assign(new EventTarget(), { hidden: false }); }

test("invalidation during an in-flight read queues exactly one subsequent snapshot", async () => {
  vi.useFakeTimers();
  let release!: () => void;
  const read = vi.fn(() => new Promise<void>(resolve => { release = resolve; }));
  const poller = new ReadPoller(read, () => 30_000, visibility());
  const first = poller.refresh(); await Promise.resolve();
  poller.invalidate(); poller.invalidate(); poller.invalidate();
  expect(read).toHaveBeenCalledTimes(1);
  release(); await first;
  await vi.advanceTimersByTimeAsync(0);
  expect(read).toHaveBeenCalledTimes(2);
  release(); await vi.advanceTimersByTimeAsync(0);
  expect(read).toHaveBeenCalledTimes(2);
  poller.dispose();
});

test("manual, visibility and timer share one read and one next timer", async () => {
  vi.useFakeTimers();
  const visible = visibility();
  let release!: () => void;
  const read = vi.fn(() => new Promise<void>((resolve) => { release = resolve; }));
  const poller = new ReadPoller(read, () => 2000, visible);
  const first = poller.refresh();
  await Promise.resolve();
  expect(poller.refresh()).toBe(first);
  visible.dispatchEvent(new Event("visibilitychange"));
  await vi.advanceTimersByTimeAsync(10_000);
  expect(read).toHaveBeenCalledTimes(1);
  release(); await first;
  expect(vi.getTimerCount()).toBe(1);
  visible.hidden = true; visible.dispatchEvent(new Event("visibilitychange"));
  await vi.advanceTimersByTimeAsync(10_000);
  expect(read).toHaveBeenCalledTimes(1);
  visible.hidden = false; visible.dispatchEvent(new Event("visibilitychange"));
  await Promise.resolve();
  expect(read).toHaveBeenCalledTimes(2);
  poller.dispose();
  release(); await Promise.resolve();
  expect(vi.getTimerCount()).toBe(0);
});

test("credential changes cancel old reads and force a fresh read; disposal stops recovery", async () => {
  vi.useFakeTimers();
  const signals: AbortSignal[] = [];
  const read = vi.fn((signal: AbortSignal) => { signals.push(signal); return new Promise<void>((resolve) => signal.addEventListener("abort", () => resolve())); });
  const poller = new ReadPoller(read, () => 5000, visibility());
  void poller.refresh(); await Promise.resolve();
  poller.pause();
  expect(signals[0].aborted).toBe(true);
  const resumed = poller.resume();
  await vi.advanceTimersByTimeAsync(0);
  expect(read).toHaveBeenCalledTimes(2);
  poller.dispose(); await resumed;
  await vi.advanceTimersByTimeAsync(30_000);
  expect(read).toHaveBeenCalledTimes(2);
  expect(vi.getTimerCount()).toBe(0);
});

test("a failed read schedules the next attempt without stacking concurrent reads", async () => {
  vi.useFakeTimers();
  const visible = visibility();
  let attempt = 0;
  const read = vi.fn(() => { attempt += 1; return attempt === 1 ? Promise.reject(new Error("service unavailable")) : Promise.resolve(); });
  const poller = new ReadPoller(read, () => 5000, visible);
  await poller.refresh();
  expect(read).toHaveBeenCalledTimes(1);
  expect(vi.getTimerCount()).toBe(1);
  await vi.advanceTimersByTimeAsync(5000);
  expect(read).toHaveBeenCalledTimes(2);
  await vi.advanceTimersByTimeAsync(5000);
  expect(read).toHaveBeenCalledTimes(3);
  poller.dispose();
  await vi.advanceTimersByTimeAsync(30_000);
  expect(read).toHaveBeenCalledTimes(3);
  expect(vi.getTimerCount()).toBe(0);
});

function stalledFetch() {
  const fetcher = vi.fn((_path: string, init: RequestInit) => new Promise<Response>((_resolve, reject) => {
    if (init.signal?.aborted) reject(init.signal.reason);
    else init.signal?.addEventListener("abort", () => reject(init.signal?.reason));
  }));
  vi.stubGlobal("fetch", fetcher);
  return fetcher;
}

test("read deadline is 20 seconds; mutation deadline is unknown and never replays", async () => {
  vi.useFakeTimers();
  const fetcher = stalledFetch();
  const read = remoteRequest("/v1/sessions");
  const readCheck = expect(read).rejects.toMatchObject({ mutation: false });
  await vi.advanceTimersByTimeAsync(20_000); await readCheck;
  const send = remoteRequest("/v1/sessions/a/messages", { text: "retained draft" });
  const sendCheck = expect(send).rejects.toEqual(new RemoteTimeoutError(true));
  await vi.advanceTimersByTimeAsync(34_999);
  expect(fetcher.mock.calls[1][1].signal?.aborted).toBe(false);
  await vi.advanceTimersByTimeAsync(1); await sendCheck;
  await vi.advanceTimersByTimeAsync(60_000);
  expect(fetcher).toHaveBeenCalledTimes(2);
  expect(vi.getTimerCount()).toBe(0);
});

test("caller cancellation stays cancellation and releases the deadline", async () => {
  vi.useFakeTimers(); stalledFetch();
  const controller = new AbortController();
  const request = remoteRequest("/v1/sessions", undefined, controller.signal);
  const check = expect(request).rejects.toMatchObject({ name: "AbortError" });
  controller.abort(); await check;
  expect(vi.getTimerCount()).toBe(0);
});
