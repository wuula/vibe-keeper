import { afterEach, describe, expect, it, vi } from "vitest";
import { InputCoalescer } from "./inputCoalescer";

describe("InputCoalescer", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("merges rapid input into a single delivery", () => {
    vi.useFakeTimers();
    const delivered: string[] = [];
    const coalescer = new InputCoalescer(text => delivered.push(text), 12);
    coalescer.push("a");
    coalescer.push("b");
    coalescer.push("中");
    expect(delivered).toEqual([]);
    vi.advanceTimersByTime(11);
    expect(delivered).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(delivered).toEqual(["ab中"]);
  });

  it("flushes immediately when pending bytes exceed the bound", () => {
    vi.useFakeTimers();
    const delivered: string[] = [];
    const coalescer = new InputCoalescer(text => delivered.push(text), 12, 4);
    coalescer.push("abc");
    coalescer.push("de");
    expect(delivered).toEqual(["abc"]);
    vi.runAllTimers();
    expect(delivered).toEqual(["abc", "de"]);
  });

  it("clear drops pending text without delivering", () => {
    vi.useFakeTimers();
    const delivered: string[] = [];
    const coalescer = new InputCoalescer(text => delivered.push(text));
    coalescer.push("x");
    coalescer.clear();
    vi.runAllTimers();
    expect(delivered).toEqual([]);
  });
});
