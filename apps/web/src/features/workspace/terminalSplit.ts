/**
 * ADR0461 (M12-T09): pure state helpers for the side-by-side dual terminal split in the bottom pane.
 */
export type TerminalSplitState = {
  secondaryKey: string | null;
  focused: "primary" | "secondary";
  ratio: number;
};

export const TERMINAL_SPLIT_MIN_RATIO = 0.25;
export const TERMINAL_SPLIT_MAX_RATIO = 0.75;

export function initialTerminalSplit(): TerminalSplitState {
  return { secondaryKey: null, focused: "primary", ratio: 0.5 };
}

export function pickSecondaryTerminal(primaryKey: string, allKeys: readonly string[]): string | null {
  return allKeys.find(key => key !== primaryKey) ?? null;
}

export function reconcileTerminalSplit(state: TerminalSplitState, primaryKey: string, allKeys: readonly string[]): TerminalSplitState {
  if (!state.secondaryKey) return state.focused === "primary" ? state : { ...state, focused: "primary" };
  if (state.secondaryKey === primaryKey || !allKeys.includes(state.secondaryKey)) {
    const replacement = pickSecondaryTerminal(primaryKey, allKeys);
    if (!replacement) return { ...state, secondaryKey: null, focused: "primary" };
    return { ...state, secondaryKey: replacement };
  }
  return state;
}

export function clampTerminalSplitRatio(ratio: number): number {
  return Math.max(TERMINAL_SPLIT_MIN_RATIO, Math.min(TERMINAL_SPLIT_MAX_RATIO, ratio));
}
