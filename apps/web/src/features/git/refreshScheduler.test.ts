import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createRefreshScheduler, fallbackDelay } from "./refreshScheduler";

describe("refresh scheduler", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it("debounces triggers into one refresh", async () => {
    const run = vi.fn(async () => {});
    const scheduler = createRefreshScheduler({ run, fallbackMs: null });
    scheduler.trigger(); scheduler.trigger(); scheduler.trigger();
    await vi.advanceTimersByTimeAsync(299);
    expect(run).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(run).toHaveBeenCalledTimes(1);
    scheduler.dispose();
  });

  it("never runs concurrently and follows a busy trigger with exactly one more run", async () => {
    let release!: () => void;
    let active = 0, peak = 0;
    const run = vi.fn(() => { active += 1; peak = Math.max(peak, active); return new Promise<void>(resolve => { release = () => { active -= 1; resolve(); }; }); });
    const scheduler = createRefreshScheduler({ run, fallbackMs: null });
    const first = scheduler.now();
    scheduler.trigger(); scheduler.trigger(); void scheduler.now();
    expect(run).toHaveBeenCalledTimes(1);
    release();
    await vi.advanceTimersByTimeAsync(0);
    expect(run).toHaveBeenCalledTimes(2);
    release();
    await first;
    expect(run).toHaveBeenCalledTimes(2);
    expect(peak).toBe(1);
    scheduler.dispose();
  });

  it("falls back proportionally to the last duration and only while visible", async () => {
    let clock = 0;
    let visible = true;
    const run = vi.fn(async () => { clock += 1_000; });
    const scheduler = createRefreshScheduler({ run, now: () => clock, isVisible: () => visible });
    await scheduler.now();
    expect(scheduler.lastDurationMs).toBe(1_000);
    await vi.advanceTimersByTimeAsync(9_999);
    expect(run).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(301);
    expect(run).toHaveBeenCalledTimes(2);
    visible = false;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(run).toHaveBeenCalledTimes(2);
    visible = true;
    await vi.advanceTimersByTimeAsync(10_300);
    expect(run).toHaveBeenCalledTimes(3);
    scheduler.dispose();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(run).toHaveBeenCalledTimes(3);
  });

  it("keeps a failing refresh from stopping later ones", async () => {
    const run = vi.fn().mockRejectedValueOnce(new Error("busy")).mockResolvedValue(undefined);
    const scheduler = createRefreshScheduler({ run, fallbackMs: null });
    await scheduler.now();
    await scheduler.now();
    expect(run).toHaveBeenCalledTimes(2);
    scheduler.dispose();
  });

  it("computes the fallback delay", () => {
    expect(fallbackDelay(100)).toBe(3_000);
    expect(fallbackDelay(800)).toBe(8_000);
    expect(fallbackDelay(10, 2_000)).toBe(2_000);
  });
});
