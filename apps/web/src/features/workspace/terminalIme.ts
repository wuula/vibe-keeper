export type TerminalImeState = "idle" | "composing" | "committed";

export const IME_COMPOSITION_FALLBACK_MS = 2000;
export const IME_COMMITTED_DEDUP_MS = 50;
export const IME_GHOST_BACKSPACE_RECOVERY_MS = 30;

export interface TerminalImeTarget {
  value: string;
  blur: () => void;
  focus: (options?: FocusOptions) => void;
}

export interface TerminalImeOptions<T extends TerminalImeTarget = TerminalImeTarget> {
  onBeforeCompose: () => void;
  onCommit: (text: string) => void;
  canRefocus: () => boolean;
  isFocusedTarget: (target: T) => boolean;
}

/**
 * Manages trusted IME composition commits and recovers from WebKit/WKWebView
 * dropping `compositionend` after backspacing the final composing character
 * (ADR0557).
 */
export class TerminalImeController<T extends TerminalImeTarget = TerminalImeTarget> {
  private currentState: TerminalImeState = "idle";
  private committedComposition = "";
  private compositionChanged = false;
  private resettingGhost = false;
  private compositionTimer: ReturnType<typeof setTimeout> | undefined;
  private committedTimer: ReturnType<typeof setTimeout> | undefined;
  private ghostTimer: ReturnType<typeof setTimeout> | undefined;

  constructor(private readonly options: TerminalImeOptions<T>) {}

  get state(): TerminalImeState {
    return this.currentState;
  }

  compositionStart(event: Pick<CompositionEvent, "isTrusted">): void {
    if (!event.isTrusted) return;
    this.resettingGhost = false;
    this.clearGhostTimer();
    this.options.onBeforeCompose();
    this.currentState = "composing";
    this.committedComposition = "";
    this.compositionChanged = true;
    this.clearCommittedTimer();
    this.armCompositionTimer();
  }

  compositionUpdate(event: Pick<CompositionEvent, "isTrusted">): void {
    if (!event.isTrusted) return;
    this.compositionChanged = true;
    this.clearGhostTimer();
    if (this.currentState === "composing") this.armCompositionTimer();
  }

  compositionEnd(event: Pick<CompositionEvent, "isTrusted" | "data">): void {
    if (!event.isTrusted) return;
    this.compositionChanged = true;
    this.clearGhostTimer();
    this.clearCompositionTimer();
    if (this.resettingGhost) {
      this.currentState = "idle";
      this.committedComposition = "";
      this.clearCommittedTimer();
      return;
    }
    const text = event.data ?? "";
    this.currentState = "committed";
    this.committedComposition = text;
    this.clearCommittedTimer();
    this.committedTimer = setTimeout(() => {
      this.currentState = "idle";
      this.committedComposition = "";
      this.committedTimer = undefined;
    }, IME_COMMITTED_DEDUP_MS);
    if (text) this.options.onCommit(text);
  }

  input(event: Pick<InputEvent, "isTrusted" | "isComposing" | "data">): void {
    if (!event.isTrusted || this.resettingGhost) return;
    if (event.isComposing || this.currentState === "composing") return;
    const text = event.data;
    if (!text) return;
    if (this.currentState === "committed") {
      const duplicate = text === this.committedComposition;
      this.currentState = "idle";
      this.committedComposition = "";
      this.clearCommittedTimer();
      if (duplicate) return;
    }
    this.options.onCommit(text);
  }

  keyDown(
    event: Pick<KeyboardEvent, "isTrusted" | "key" | "keyCode" | "isComposing">,
    target: T | null,
  ): void {
    if (!event.isTrusted) return;
    const changedBeforeKey = this.compositionChanged;
    this.compositionChanged = false;
    const composingKey = event.isComposing || event.keyCode === 229;
    if (event.key !== "Backspace" || !composingKey || !target || changedBeforeKey) {
      this.clearGhostTimer();
      return;
    }
    // Keep the first timer running so holding or rapidly tapping Backspace
    // cannot postpone recovery indefinitely.
    if (this.ghostTimer !== undefined) return;
    this.ghostTimer = setTimeout(() => {
      this.ghostTimer = undefined;
      if (this.compositionChanged || !this.options.isFocusedTarget(target)) return;
      this.resettingGhost = true;
      this.clearCompositionTimer();
      this.clearCommittedTimer();
      this.currentState = "idle";
      this.committedComposition = "";
      try {
        target.blur();
        target.value = "";
        if (this.options.canRefocus()) target.focus({ preventScroll: true });
      } finally {
        this.resettingGhost = false;
      }
    }, IME_GHOST_BACKSPACE_RECOVERY_MS);
  }

  reset(): void {
    this.clearCompositionTimer();
    this.clearCommittedTimer();
    this.clearGhostTimer();
    this.currentState = "idle";
    this.committedComposition = "";
    this.compositionChanged = false;
    this.resettingGhost = false;
  }

  private armCompositionTimer(): void {
    this.clearCompositionTimer();
    this.compositionTimer = setTimeout(() => {
      this.currentState = "idle";
      this.committedComposition = "";
      this.compositionTimer = undefined;
    }, IME_COMPOSITION_FALLBACK_MS);
  }

  private clearCompositionTimer(): void {
    clearTimeout(this.compositionTimer);
    this.compositionTimer = undefined;
  }

  private clearCommittedTimer(): void {
    clearTimeout(this.committedTimer);
    this.committedTimer = undefined;
  }

  private clearGhostTimer(): void {
    clearTimeout(this.ghostTimer);
    this.ghostTimer = undefined;
  }
}
