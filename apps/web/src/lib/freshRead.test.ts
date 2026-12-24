import { describe, expect, it, vi } from "vitest";
import { freshRead } from "./freshRead";

describe("freshRead", () => {
  it("joins a read that started within the reuse window", async () => {
    const start = vi.fn(async () => undefined);
    let finish!: () => void;
    const promise = new Promise<void>((resolve) => { finish = resolve; });
    const joined = freshRead({ promise, startedAt: 1000 }, start, 1800, 1000);
    finish();
    await joined;
    expect(start).not.toHaveBeenCalled();
  });

  it("waits for an older read and then starts a fresh one", async () => {
    const order: string[] = [];
    let finish!: () => void;
    const promise = new Promise<void>((resolve) => { finish = resolve; }).then(() => { order.push("old"); });
    const start = vi.fn(async () => { order.push("fresh"); });
    const read = freshRead({ promise, startedAt: 0 }, start, 1500, 1000);
    expect(start).not.toHaveBeenCalled();
    finish();
    await read;
    expect(order).toEqual(["old", "fresh"]);
  });

  it("starts a read when none is in flight or the old one failed", async () => {
    const start = vi.fn(async () => undefined);
    await freshRead(null, start, 0);
    await freshRead({ promise: Promise.reject(new Error("failed")), startedAt: 0 }, start, 5000, 1000);
    expect(start).toHaveBeenCalledTimes(2);
  });
});
