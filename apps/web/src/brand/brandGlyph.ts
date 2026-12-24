// ADR0536 M11-T117: the one Vibe Keeper mark — a keep-alive loop around a terminal prompt.
// Drawn on a 24-unit grid as round-capped strokes. The in-app brand mark (`Icon name="brand"`)
// and every generated app icon (`apps/web/scripts/brand-icons.mjs`) read these paths, so they
// cannot drift apart. The arrowhead stays clear of the top-right corner, where the macOS Dock
// completion dot (ADR0250) is drawn.

/** Loop: from the lower right, clockwise past the bottom, left and top, ending at the upper right. */
export const BRAND_LOOP = "M18.51 17.46A8.5 8.5 0 1 1 18.01 5.99";
/** Arrowhead pointing along the loop's clockwise direction. */
export const BRAND_ARROW = "M18.01 2.9V5.99H14.92";
/** Prompt chevron, centred with the cursor inside the loop. */
export const BRAND_CHEVRON = "M9.1 9.5 11.6 12 9.1 14.5";
/** Prompt cursor. */
export const BRAND_CURSOR = "M13.4 14.5H15.4";

export const BRAND_GLYPH_PATHS = [BRAND_LOOP, BRAND_ARROW, BRAND_CHEVRON, BRAND_CURSOR] as const;
/** 16–24px icons: the cursor merges with the loop at that size, so it is left out. */
export const BRAND_GLYPH_SMALL_PATHS = [BRAND_LOOP, BRAND_ARROW, "M9.3 8.8 12.5 12 9.3 15.2"] as const;
