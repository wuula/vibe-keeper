import { describe, expect, it } from "vitest";
import { CENTER_MIN, LEFT_BOUNDS, PANE_GAP, RIGHT_BOUNDS, WORKBENCH_LAYOUT_KEY, paneRoom, centerVisibility, clampSideWidth, clampTopRatio, fitSideWidths, defaultWorkbenchLayout, loadWorkbenchLayout, saveWorkbenchLayout, type LayoutStorage } from "./workbenchLayout";

function memory(initial: Record<string, string> = {}): LayoutStorage & { values: Record<string, string> } {
  const values = { ...initial };
  return { values, getItem: key => values[key] ?? null, setItem: (key, value) => { values[key] = value; } };
}

describe("workbench layout", () => {
  it("defaults to the confirmed widths and hides the workspace on narrower windows", () => {
    expect(defaultWorkbenchLayout(1440)).toEqual({ left: { open: true, width: 260 }, right: { open: true, width: 320 }, top: { open: true, ratio: 0.5 }, bottom: { open: true } });
    expect(defaultWorkbenchLayout(1099).left.open).toBe(false);
    expect(defaultWorkbenchLayout(1099).right.open).toBe(true);
  });

  it("round-trips through storage and repairs damaged or out-of-range values", () => {
    const storage = memory();
    const layout = { ...defaultWorkbenchLayout(1440), left: { open: false, width: 300 } };
    expect(saveWorkbenchLayout(storage, layout)).toBe(true);
    expect(loadWorkbenchLayout(storage, 1440)).toEqual(layout);
    expect(loadWorkbenchLayout(memory({ [WORKBENCH_LAYOUT_KEY]: "{" }), 1440)).toEqual(defaultWorkbenchLayout(1440));
    const repaired = loadWorkbenchLayout(memory({ [WORKBENCH_LAYOUT_KEY]: JSON.stringify({ left: { open: "yes", width: 9999 }, right: { width: -5 }, top: { ratio: 3 }, bottom: null }) }), 1000);
    expect(repaired).toEqual({ left: { open: false, width: LEFT_BOUNDS.max }, right: { open: true, width: RIGHT_BOUNDS.min }, top: { open: true, ratio: 0.9 }, bottom: { open: true } });
  });

  it("ADR0540 moves a never-dragged split saved at the old default to the lower half, keeping dragged ones", () => {
    const saved = (ratio: number) => loadWorkbenchLayout(memory({ [WORKBENCH_LAYOUT_KEY]: JSON.stringify({ ...defaultWorkbenchLayout(1440), top: { open: true, ratio } }) }), 1440).top.ratio;
    expect(saved(0.55)).toBe(0.5);
    expect(saved(0.62)).toBe(0.62);
    expect(saved(0.3)).toBe(0.3);
  });

  it("reports storage failures without throwing", () => {
    const failing: LayoutStorage = { getItem: () => { throw new Error("denied"); }, setItem: () => { throw new Error("quota"); } };
    expect(saveWorkbenchLayout(failing, defaultWorkbenchLayout(1440))).toBe(false);
    expect(saveWorkbenchLayout(null, defaultWorkbenchLayout(1440))).toBe(false);
    expect(loadWorkbenchLayout(failing, 1440)).toEqual(defaultWorkbenchLayout(1440));
  });

  it("leaves room for the floating-pane gaps before fitting widths (ADR0500)", () => {
    expect(PANE_GAP).toBe(8);
    expect(paneRoom(1000, 0)).toBe(1000 - 16);
    expect(paneRoom(1000, 1)).toBe(1000 - 24);
    expect(paneRoom(1000, 2)).toBe(1000 - 32);
    expect(paneRoom(10, 2)).toBe(0);
    // With one docked list the centre still gets CENTER_MIN after the gaps.
    expect(paneRoom(1000, 1) - clampSideWidth(640, RIGHT_BOUNDS, paneRoom(1000, 1), 0)).toBe(CENTER_MIN);
  });

  it("keeps the centre at least CENTER_MIN wide while respecting pane bounds", () => {
    expect(clampSideWidth(400, LEFT_BOUNDS, 1368, 320)).toBe(400);
    expect(clampSideWidth(600, LEFT_BOUNDS, 1368, 320)).toBe(LEFT_BOUNDS.max);
    expect(clampSideWidth(400, LEFT_BOUNDS, 1000, 320)).toBe(1000 - 320 - CENTER_MIN);
    expect(clampSideWidth(400, LEFT_BOUNDS, 800, 320)).toBe(LEFT_BOUNDS.min);
    expect(clampSideWidth(10, RIGHT_BOUNDS, 1368, 0)).toBe(RIGHT_BOUNDS.min);
  });

  it("keeps both centre halves above their minimum heights", () => {
    expect(clampTopRatio(0.55, 800)).toBe(0.55);
    expect(clampTopRatio(0.01, 800)).toBe(160 / 800);
    expect(clampTopRatio(0.99, 800)).toBe(1 - 120 / 800);
    expect(clampTopRatio(0.99, 200)).toBe(0.9);
  });

  it("never leaves a blank centre empty, while allowing an active terminal or external session to fold (ADR0503)", () => {
    const layout = defaultWorkbenchLayout(1440);
    expect(centerVisibility(layout, false)).toEqual({ top: false, bottom: true });
    expect(centerVisibility(layout, true)).toEqual({ top: true, bottom: true });
    expect(centerVisibility({ ...layout, bottom: { open: false } }, true)).toEqual({ top: true, bottom: false });
    expect(centerVisibility({ ...layout, bottom: { open: false } }, false)).toEqual({ top: false, bottom: true });
    // ADR0540: a terminal or session keeps the (possibly empty) top area above it, folded or not.
    expect(centerVisibility(layout, false, true)).toEqual({ top: true, bottom: true });
    expect(centerVisibility({ ...layout, bottom: { open: false } }, false, true)).toEqual({ top: true, bottom: false });
    // ADR0478: a layout saved with the top area closed no longer hides open tabs.
    expect(centerVisibility({ ...layout, top: { open: false, ratio: 0.5 }, bottom: { open: false } }, true)).toEqual({ top: true, bottom: false });
  });

  it("M11-T35 shares a narrow window's shortfall between both side panes", () => {
    expect(fitSideWidths(260, 320, 1368)).toEqual({ left: 260, right: 320 });
    const fitted = fitSideWidths(260, 320, 952);
    expect(fitted.left + fitted.right).toBe(952 - CENTER_MIN);
    expect(fitted.left).toBeGreaterThan(LEFT_BOUNDS.min + 30);
    expect(fitted.right).toBeGreaterThan(RIGHT_BOUNDS.min);
    expect(fitSideWidths(260, 320, 700)).toEqual({ left: LEFT_BOUNDS.min, right: RIGHT_BOUNDS.min });
  });
});
