import type { Terminal } from "@xterm/xterm";

/**
 * ADR0370: xterm 6.0.0's DOM renderer (still present in 6.1.0-beta.338) passes the theme
 * *foreground* as the text color to `_applyMinimumContrast` for SGR 7 inverse cells whose
 * background is the default color, although such text is drawn in the theme *background*. The
 * contrast check then compares the foreground with itself (ratio 1) and replaces the text with a
 * washed-out grey whenever `minimumContrastRatio > 1`. The WebGL renderer resolves the color
 * correctly. This wraps the DOM row factory so exactly that case uses the background color; every
 * other cell is passed through untouched. When xterm's internals do not have the expected shape
 * nothing is patched and xterm behaves as shipped (safe degradation).
 */

/** `Attributes.CM_DEFAULT`: `getBgColorMode()` is 0 for the default background. */
const CM_DEFAULT = 0;
const PATCHED = Symbol.for("vibe-keeper.xterm.inverse-contrast");

interface ContrastCell { isInverse(): number; getBgColorMode(): number }
interface ThemeColors { foreground: unknown; background: unknown }
type ApplyMinimumContrast = (this: { _themeService?: { colors?: ThemeColors } }, element: unknown, bg: unknown, fg: unknown, cell: ContrastCell, bgOverride: unknown, fgOverride: unknown) => boolean;
type RowFactoryPrototype = { _applyMinimumContrast?: ApplyMinimumContrast; [PATCHED]?: true };

/** Returns the corrected `_applyMinimumContrast`; exported for unit tests. */
export function correctInverseContrast(original: ApplyMinimumContrast): ApplyMinimumContrast {
  return function (element, bg, fg, cell, bgOverride, fgOverride) {
    const colors = this._themeService?.colors;
    if (colors && fg === colors.foreground && !fgOverride && cell.isInverse() && cell.getBgColorMode() === CM_DEFAULT) {
      fg = colors.background;
    }
    return original.call(this, element, bg, fg, cell, bgOverride, fgOverride);
  };
}

/**
 * Patches the DOM row factory class once (all terminals share it, including a DOM renderer created
 * later when WebGL is unavailable or loses its context). Call after `terminal.open()`.
 * Returns whether the class is patched.
 */
export function installInverseContrastFix(terminal: Terminal): boolean {
  try {
    const core = (terminal as unknown as { _core?: { _renderService?: { _renderer?: { value?: { _rowFactory?: object } } } } })._core;
    const factory = core?._renderService?._renderer?.value?._rowFactory;
    if (!factory) return false;
    const proto = Object.getPrototypeOf(factory) as RowFactoryPrototype | null;
    if (!proto) return false;
    if (proto[PATCHED]) return true;
    const original = proto._applyMinimumContrast;
    if (typeof original !== "function" || original.length !== 6) return false;
    proto._applyMinimumContrast = correctInverseContrast(original);
    proto[PATCHED] = true;
    return true;
  } catch {
    return false;
  }
}
