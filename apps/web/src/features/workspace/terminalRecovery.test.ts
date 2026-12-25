import { expect, test } from "vitest";
import { TerminalRecovery, type ScreenCheckpoint } from "./terminalRecovery";

const screen = (data: string): ScreenCheckpoint => ({ data, rows: 24, columns: 80, sequence: data.length, mouse: { tracking: 0, encoding: "default" } as ScreenCheckpoint["mouse"], frames: { state: "ground", pending: "", stringEscape: false, dropping: false }, ended: false, gap: false, repaint: false });
const tick = () => new Promise<void>(resolve => queueMicrotask(resolve));

test("screen count and aggregate memory include incomplete control strings", async () => {
  const cache = new TerminalRecovery(2, 24, 24);
  cache.rememberScreen("a", Promise.resolve(screen("12345")));
  cache.rememberScreen("b", Promise.resolve(screen("12345")));
  await tick();
  const next = screen("123"); next.frames.pending = "456";
  cache.rememberScreen("c", Promise.resolve(next));
  await tick();
  expect(cache.screen("a")).toBeUndefined();
  expect(await cache.screen("b")).not.toBeNull();
  cache.rememberScreen("d", Promise.resolve(screen("x".repeat(13))));
  await tick();
  expect(cache.screen("d")).toBeUndefined();
});

test("closing or replacing a pending snapshot prevents late resurrection", async () => {
  const cache = new TerminalRecovery();
  let resolve!: (value: ScreenCheckpoint) => void;
  cache.rememberScreen("a", new Promise(done => { resolve = done; }));
  const saved = cache.screen("a");
  cache.forget("a");
  resolve(screen("late"));
  expect(await saved).toBeNull();
  expect(cache.screen("a")).toBeUndefined();
});

test("unknown input survives view eviction and capacity never silently unlocks another terminal", async () => {
  const cache = new TerminalRecovery(8, 100, 100, 1);
  const lease = cache.acquire("a")!;
  cache.rememberInput("a", "possibly delivered");
  let resolve!: () => void;
  const pending = new Promise<void>(done => { resolve = done; });
  cache.track("a", pending); lease.release();
  expect(cache.acquire("b")).toBeNull();
  expect(cache.discardInput("a")).toBe(false);
  const remount = cache.acquire("a")!;
  expect(cache.input("a")).toBe("possibly delivered");
  resolve(); await pending;
  expect(cache.pending("a")).toBeUndefined();
  expect(cache.discardInput("a")).toBe(true);
  remount.release();
  expect(cache.acquire("b")).not.toBeNull();
});

test("healthy unmounts release input reservations and pending cleanup is identity-bound", async () => {
  const cache = new TerminalRecovery(8, 100, 100, 1);
  cache.acquire("a")!.release();
  expect(cache.acquire("b")).not.toBeNull();
  let resolve!: () => void;
  const old = new Promise<void>(done => { resolve = done; });
  cache.track("b", old); cache.forget("b");
  cache.acquire("b"); cache.rememberInput("b", "new");
  resolve(); await old;
  expect(cache.input("b")).toBe("new");
});
