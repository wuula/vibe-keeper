import type { Terminal } from "@xterm/xterm";
import { describe, expect, it, vi } from "vitest";
import { correctInverseContrast, installInverseContrastFix } from "./terminalInverseContrast";

const colors = { foreground: { css: "#1f2a28" }, background: { css: "#ffffff" } };
const host = { _themeService: { colors } };
const cell = (inverse: boolean, bgMode = 0) => ({ isInverse: () => (inverse ? 0x4000000 : 0), getBgColorMode: () => bgMode });

describe("inverse contrast correction (ADR0370)", () => {
  it("checks default-color inverse text against the theme background color", () => {
    const original = vi.fn(() => false);
    const fixed = correctInverseContrast(original);
    fixed.call(host, "el", colors.foreground, colors.foreground, cell(true), undefined, undefined);
    expect(original).toHaveBeenCalledWith("el", colors.foreground, colors.background, expect.anything(), undefined, undefined);
  });

  it("passes every other cell through unchanged", () => {
    const original = vi.fn(() => true);
    const fixed = correctInverseContrast(original);
    const palette = { css: "#bf3328" }, override = { css: "#000000" };
    const cases: Array<[unknown, ReturnType<typeof cell>, unknown]> = [
      [colors.foreground, cell(false), undefined], // normal text
      [colors.foreground, cell(true, 0x1000000), undefined], // inverse over a palette background
      [palette, cell(true), undefined], // not the theme foreground
      [colors.foreground, cell(true), override], // decoration foreground override
    ];
    for (const [fg, target, fgOverride] of cases) {
      original.mockClear();
      expect(fixed.call(host, "el", colors.background, fg, target, undefined, fgOverride)).toBe(true);
      expect(original).toHaveBeenCalledWith("el", colors.background, fg, target, undefined, fgOverride);
    }
  });

  it("patches the row factory class once and degrades safely on unexpected internals", () => {
    class RowFactory { _applyMinimumContrast(_e: unknown, _b: unknown, _f: unknown, _c: unknown, _bo: unknown, _fo: unknown) { return false; } }
    const original = RowFactory.prototype._applyMinimumContrast;
    const terminal = (factory: object | undefined) => ({ _core: { _renderService: { _renderer: { value: factory && { _rowFactory: factory } } } } }) as unknown as Terminal;
    expect(installInverseContrastFix(terminal(new RowFactory()))).toBe(true);
    const patched = RowFactory.prototype._applyMinimumContrast;
    expect(patched).not.toBe(original);
    expect(installInverseContrastFix(terminal(new RowFactory()))).toBe(true);
    expect(RowFactory.prototype._applyMinimumContrast).toBe(patched);

    expect(installInverseContrastFix({} as Terminal)).toBe(false);
    expect(installInverseContrastFix(terminal(undefined))).toBe(false);
    class Changed { _applyMinimumContrast(_e: unknown) { return false; } }
    const changed = Changed.prototype._applyMinimumContrast;
    expect(installInverseContrastFix(terminal(new Changed()))).toBe(false);
    expect(Changed.prototype._applyMinimumContrast).toBe(changed);
    const throwing = { get _core(): never { throw new Error("internal"); } } as unknown as Terminal;
    expect(installInverseContrastFix(throwing)).toBe(false);
  });
});
