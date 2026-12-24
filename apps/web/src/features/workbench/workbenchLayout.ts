/**
 * ADR0427: single-layer AI session workbench layout. Display-only local preference;
 * it never authorizes terminal input, file access or session actions.
 */
export type WorkbenchLayout = {
  left: { open: boolean; width: number };
  right: { open: boolean; width: number };
  /** `ratio` is the share of the centre column height used by the tab area. */
  top: { open: boolean; ratio: number };
  bottom: { open: boolean };
};
export type LayoutStorage = Pick<Storage, "getItem" | "setItem">;
export type SideBounds = { min: number; max: number; preferred: number };

export const WORKBENCH_LAYOUT_KEY = "vibe.workbench.layout.v1";
export const LEFT_BOUNDS: SideBounds = { min: 180, max: 480, preferred: 260 };
export const RIGHT_BOUNDS: SideBounds = { min: 180, max: 640, preferred: 320 };
export const CENTER_MIN = 480;
/** ADR0500: panes float with this gap between them and around the body edge (matches `.workbench-body`). */
export const PANE_GAP = 8;
export const TOP_MIN = 160;
export const BOTTOM_MIN = 120;
/** ADR0540: the terminal takes the lower half of the centre by default. */
export const DEFAULT_TOP_RATIO = 0.5;
/** The default before ADR0540; a saved layout still holding it was never dragged and moves to the new default. */
const LEGACY_DEFAULT_TOP_RATIO = 0.55;
/** Below this content width the workspace column starts hidden by default. */
export const LEFT_DEFAULT_OPEN_MIN = 1100;
/** Below this content width side panes float over the centre instead of taking columns. */
export const OVERLAY_BELOW = 900;

const finite = (value: unknown, fallback: number) => typeof value === "number" && Number.isFinite(value) ? value : fallback;
const bool = (value: unknown, fallback: boolean) => typeof value === "boolean" ? value : fallback;
const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

export function defaultWorkbenchLayout(viewportWidth: number): WorkbenchLayout {
  return {
    left: { open: viewportWidth >= LEFT_DEFAULT_OPEN_MIN, width: LEFT_BOUNDS.preferred },
    right: { open: true, width: RIGHT_BOUNDS.preferred },
    top: { open: true, ratio: DEFAULT_TOP_RATIO },
    bottom: { open: true },
  };
}

export function normalizeWorkbenchLayout(value: unknown, viewportWidth: number): WorkbenchLayout {
  const fallback = defaultWorkbenchLayout(viewportWidth);
  if (!value || typeof value !== "object") return fallback;
  const raw = value as { left?: Record<string, unknown>; right?: Record<string, unknown>; top?: Record<string, unknown>; bottom?: Record<string, unknown> };
  return {
    left: { open: bool(raw.left?.open, fallback.left.open), width: Math.round(clamp(finite(raw.left?.width, LEFT_BOUNDS.preferred), LEFT_BOUNDS.min, LEFT_BOUNDS.max)) },
    right: { open: bool(raw.right?.open, fallback.right.open), width: Math.round(clamp(finite(raw.right?.width, RIGHT_BOUNDS.preferred), RIGHT_BOUNDS.min, RIGHT_BOUNDS.max)) },
    top: { open: bool(raw.top?.open, true), ratio: raw.top?.ratio === LEGACY_DEFAULT_TOP_RATIO ? DEFAULT_TOP_RATIO : clamp(finite(raw.top?.ratio, DEFAULT_TOP_RATIO), 0.1, 0.9) },
    bottom: { open: bool(raw.bottom?.open, true) },
  };
}

export function loadWorkbenchLayout(storage: LayoutStorage | null | undefined, viewportWidth: number): WorkbenchLayout {
  try {
    const raw = storage?.getItem(WORKBENCH_LAYOUT_KEY);
    return normalizeWorkbenchLayout(raw ? JSON.parse(raw) : null, viewportWidth);
  } catch {
    return defaultWorkbenchLayout(viewportWidth);
  }
}

export function saveWorkbenchLayout(storage: LayoutStorage | null | undefined, layout: WorkbenchLayout): boolean {
  try {
    if (!storage) return false;
    storage.setItem(WORKBENCH_LAYOUT_KEY, JSON.stringify(layout));
    return true;
  } catch {
    // Optional persistence; the in-memory layout stays in effect.
    return false;
  }
}

/** ADR0500: width left for panes once the body padding and the gap beside each docked side pane are taken. */
export function paneRoom(container: number, dockedSides: number): number {
  return Math.max(0, container - PANE_GAP * 2 - PANE_GAP * dockedSides);
}

/**
 * Width a side pane may take inside `container`, keeping the centre at least CENTER_MIN wide when
 * possible. `other` is the width the opposite pane currently occupies (0 when hidden or floating).
 */
export function clampSideWidth(width: number, bounds: SideBounds, container: number, other: number): number {
  const room = container - other - CENTER_MIN;
  return Math.round(clamp(width, bounds.min, Math.max(bounds.min, Math.min(bounds.max, room))));
}

/**
 * M11-T35: widths of both open side panes when they do not fit beside the centre. The shortfall is
 * shared in proportion to how far each pane is above its minimum, so a narrow window no longer
 * squeezes the workspace pane alone to its minimum while the session list keeps its width.
 */
export function fitSideWidths(left: number, right: number, container: number): { left: number; right: number } {
  const l = clamp(left, LEFT_BOUNDS.min, LEFT_BOUNDS.max), r = clamp(right, RIGHT_BOUNDS.min, RIGHT_BOUNDS.max);
  const excess = l + r - (container - CENTER_MIN);
  if (excess <= 0) return { left: Math.round(l), right: Math.round(r) };
  const leftSlack = l - LEFT_BOUNDS.min, rightSlack = r - RIGHT_BOUNDS.min, slack = leftSlack + rightSlack;
  if (slack <= 0) return { left: LEFT_BOUNDS.min, right: RIGHT_BOUNDS.min };
  const cut = Math.min(excess, slack);
  return { left: Math.round(l - cut * leftSlack / slack), right: Math.round(r - cut * rightSlack / slack) };
}

/** Tab-area share of the centre height so that both halves keep their minimum heights. */
export function clampTopRatio(ratio: number, height: number): number {
  if (height <= TOP_MIN + BOTTOM_MIN) return clamp(ratio, 0.1, 0.9);
  return clamp(ratio, TOP_MIN / height, 1 - BOTTOM_MIN / height);
}

/** ADR0503: the bottom area can fold when tabs are open above or when a terminal/external session is open.
 *  Only a blank bottom area with no tabs above stays pinned open so the centre is never uselessly empty.
 *  ADR0540: a terminal or session in the bottom area keeps the top area (empty when no tabs) above it,
 *  so the terminal takes the lower part with a draggable split instead of the whole centre. */
export function centerVisibility(layout: WorkbenchLayout, hasTabs: boolean, hasBottomContent = false) {
  // ADR0478: open tabs always show above (no titlebar toggle hides them); `top.open` is ignored.
  const top = hasTabs || hasBottomContent;
  const canHideBottom = top || hasBottomContent;
  return { top, bottom: layout.bottom.open || !canHideBottom };
}
