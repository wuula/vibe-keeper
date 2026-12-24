import { afterEach, describe, expect, it, vi } from "vitest";
import {
  IME_COMMITTED_DEDUP_MS,
  IME_COMPOSITION_FALLBACK_MS,
  IME_GHOST_BACKSPACE_RECOVERY_MS,
  TerminalImeController,
  type TerminalImeTarget,
} from "./terminalIme";

function createHarness(overrides?: { canRefocus?: () => boolean; onBlur?: (target: TerminalImeTarget) => void }) {
  const commits: string[] = [];
  let beforeComposeCount = 0;
  let focused = true;
  let blurCount = 0;
  let focusCalls: (FocusOptions | undefined)[] = [];
  const target: TerminalImeTarget = {
    value: "r",
    blur: () => {
      blurCount += 1;
      focused = false;
      overrides?.onBlur?.(target);
    },
    focus: (options?: FocusOptions) => {
      focusCalls.push(options);
      focused = true;
    },
  };
  const ime = new TerminalImeController({
    onBeforeCompose: () => { beforeComposeCount += 1; },
    onCommit: text => { commits.push(text); },
    canRefocus: () => overrides?.canRefocus ? overrides.canRefocus() : true,
    isFocusedTarget: candidate => focused && candidate === target,
  });
  return {
    ime,
    target,
    commits,
    get beforeComposeCount() { return beforeComposeCount; },
    get blurCount() { return blurCount; },
    get focusCalls() { return focusCalls; },
    setFocused: (value: boolean) => { focused = value; },
  };
}

describe("TerminalImeController", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("commits normal IME text once and deduplicates the trailing input event", () => {
    vi.useFakeTimers();
    const h = createHarness();
    h.ime.compositionStart({ isTrusted: true });
    expect(h.beforeComposeCount).toBe(1);
    expect(h.ime.state).toBe("composing");

    h.ime.compositionUpdate({ isTrusted: true });
    h.ime.input({ isTrusted: true, isComposing: true, data: "ni" });
    h.ime.keyDown({ isTrusted: true, key: "n", keyCode: 229, isComposing: true }, h.target);
    expect(h.commits).toEqual([]);

    h.ime.compositionEnd({ isTrusted: true, data: "你" });
    expect(h.ime.state).toBe("committed");
    expect(h.commits).toEqual(["你"]);

    h.ime.input({ isTrusted: true, isComposing: false, data: "你" });
    expect(h.commits).toEqual(["你"]);
    expect(h.ime.state).toBe("idle");

    // A later distinct committed text is still forwarded.
    h.ime.input({ isTrusted: true, isComposing: false, data: "好" });
    expect(h.commits).toEqual(["你", "好"]);
    vi.advanceTimersByTime(IME_COMMITTED_DEDUP_MS);
    expect(h.blurCount).toBe(0);
  });

  it("does not interrupt valid multi-character Backspace when compositionupdate precedes keydown (WebKit order)", () => {
    vi.useFakeTimers();
    const h = createHarness();
    h.ime.compositionStart({ isTrusted: true });
    h.ime.compositionUpdate({ isTrusted: true });
    h.ime.keyDown({ isTrusted: true, key: "a", keyCode: 229, isComposing: true }, h.target);

    // macOS WKWebView emits compositionupdate 2-3ms before keydown on multi-char Backspace.
    h.ime.compositionUpdate({ isTrusted: true });
    h.ime.keyDown({ isTrusted: true, key: "Backspace", keyCode: 229, isComposing: true }, h.target);

    vi.advanceTimersByTime(IME_GHOST_BACKSPACE_RECOVERY_MS + 20);
    expect(h.blurCount).toBe(0);
    expect(h.ime.state).toBe("composing");
  });

  it("does not interrupt valid Backspace when compositionupdate or compositionend follows keydown (Chromium order)", () => {
    vi.useFakeTimers();
    const h = createHarness();
    h.ime.compositionStart({ isTrusted: true });
    h.ime.compositionUpdate({ isTrusted: true });
    h.ime.keyDown({ isTrusted: true, key: "a", keyCode: 229, isComposing: true }, h.target);

    h.ime.keyDown({ isTrusted: true, key: "Backspace", keyCode: 229, isComposing: true }, h.target);
    vi.advanceTimersByTime(5);
    h.ime.compositionUpdate({ isTrusted: true });
    vi.advanceTimersByTime(IME_GHOST_BACKSPACE_RECOVERY_MS + 20);
    expect(h.blurCount).toBe(0);

    h.ime.keyDown({ isTrusted: true, key: "Backspace", keyCode: 229, isComposing: true }, h.target);
    vi.advanceTimersByTime(5);
    h.ime.compositionEnd({ isTrusted: true, data: "" });
    vi.advanceTimersByTime(IME_GHOST_BACKSPACE_RECOVERY_MS + 20);
    expect(h.blurCount).toBe(0);
  });

  it("recovers from a stuck WebKit ghost composition after backspacing the final char and suppresses leaked commit text", () => {
    vi.useFakeTimers();
    let h!: ReturnType<typeof createHarness>;
    h = createHarness({
      onBlur: () => {
        // Even if WebKit/IME emits the stale char during forced blur, it must never reach the PTY.
        h.ime.input({ isTrusted: true, isComposing: false, data: "r" });
        h.ime.compositionEnd({ isTrusted: true, data: "r" });
      },
    });

    h.ime.compositionStart({ isTrusted: true });
    h.ime.compositionUpdate({ isTrusted: true });
    h.ime.keyDown({ isTrusted: true, key: "r", keyCode: 229, isComposing: true }, h.target);

    // Backspace deletes the 1-char composition in the IME, but WebKit drops compositionend.
    h.ime.keyDown({ isTrusted: true, key: "Backspace", keyCode: 229, isComposing: true }, h.target);
    vi.advanceTimersByTime(IME_GHOST_BACKSPACE_RECOVERY_MS);

    expect(h.blurCount).toBe(1);
    expect(h.target.value).toBe("");
    expect(h.focusCalls).toEqual([{ preventScroll: true }]);
    expect(h.ime.state).toBe("idle");
    expect(h.commits).toEqual([]);
  });

  it("does not postpone ghost recovery while holding or rapidly repeating Backspace", () => {
    vi.useFakeTimers();
    const h = createHarness();
    h.ime.compositionStart({ isTrusted: true });
    h.ime.compositionUpdate({ isTrusted: true });
    h.ime.keyDown({ isTrusted: true, key: "r", keyCode: 229, isComposing: true }, h.target);

    h.ime.keyDown({ isTrusted: true, key: "Backspace", keyCode: 229, isComposing: true }, h.target);
    vi.advanceTimersByTime(15);
    h.ime.keyDown({ isTrusted: true, key: "Backspace", keyCode: 229, isComposing: true }, h.target);
    vi.advanceTimersByTime(15);

    expect(h.blurCount).toBe(1);
    expect(h.target.value).toBe("");
    expect(h.ime.state).toBe("idle");
  });

  it("recovers even if the 2s JS fallback already reset state while native isComposing stays stuck", () => {
    vi.useFakeTimers();
    const h = createHarness();
    h.ime.compositionStart({ isTrusted: true });
    h.ime.compositionUpdate({ isTrusted: true });
    h.ime.keyDown({ isTrusted: true, key: "r", keyCode: 229, isComposing: true }, h.target);
    vi.advanceTimersByTime(IME_COMPOSITION_FALLBACK_MS);
    expect(h.ime.state).toBe("idle");

    h.ime.keyDown({ isTrusted: true, key: "Backspace", keyCode: 229, isComposing: true }, h.target);
    vi.advanceTimersByTime(IME_GHOST_BACKSPACE_RECOVERY_MS);
    expect(h.blurCount).toBe(1);
  });

  it("does not steal focus if the textarea lost focus or the terminal became inactive before recovery fires", () => {
    vi.useFakeTimers();
    let active = true;
    const h = createHarness({ canRefocus: () => active });
    h.ime.compositionStart({ isTrusted: true });
    h.ime.compositionUpdate({ isTrusted: true });
    h.ime.keyDown({ isTrusted: true, key: "r", keyCode: 229, isComposing: true }, h.target);
    h.ime.keyDown({ isTrusted: true, key: "Backspace", keyCode: 229, isComposing: true }, h.target);

    h.setFocused(false);
    vi.advanceTimersByTime(IME_GHOST_BACKSPACE_RECOVERY_MS);
    expect(h.blurCount).toBe(0);
    expect(h.focusCalls).toEqual([]);

    // Focused, but terminal became inactive/modal opened before blur completes.
    h.setFocused(true);
    active = false;
    h.ime.keyDown({ isTrusted: true, key: "Backspace", keyCode: 229, isComposing: true }, h.target);
    vi.advanceTimersByTime(IME_GHOST_BACKSPACE_RECOVERY_MS);
    expect(h.blurCount).toBe(1);
    expect(h.focusCalls).toEqual([]);
  });

  it("ignores untrusted events", () => {
    vi.useFakeTimers();
    const h = createHarness();
    h.ime.compositionStart({ isTrusted: false });
    h.ime.compositionEnd({ isTrusted: false, data: "x" });
    h.ime.input({ isTrusted: false, isComposing: false, data: "x" });
    h.ime.keyDown({ isTrusted: false, key: "Backspace", keyCode: 229, isComposing: true }, h.target);
    vi.advanceTimersByTime(IME_GHOST_BACKSPACE_RECOVERY_MS + 10);
    expect(h.beforeComposeCount).toBe(0);
    expect(h.commits).toEqual([]);
    expect(h.blurCount).toBe(0);
  });
});
