import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

// ADR0369/ADR0497: guards the terminal palette in tokens.css against unreadable ANSI colors.
const css = readFileSync(new URL("../../styles/tokens.css", import.meta.url), "utf8");

function block(selector: string): Record<string, string> {
  const start = css.indexOf(`${selector} {`);
  const body = css.slice(start, css.indexOf("\n}", start));
  return Object.fromEntries([...body.matchAll(/--(terminal-[\w-]+):\s*([^;]+);/g)].map(match => [match[1], match[2].trim()]));
}

function luminance(hex: string): number {
  const [r, g, b] = [1, 3, 5].map(index => parseInt(hex.slice(index, index + 2), 16) / 255)
    .map(channel => (channel <= 0.03928 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

const NORMAL = ["red", "green", "yellow", "blue", "magenta", "cyan", "white"];
const BRIGHT = ["bright-black", ...NORMAL.map(name => `bright-${name}`)];

describe("terminal palette (ADR0364/ADR0497)", () => {
  const light = block(":root");

  it("defines a complete light palette with a contrast floor", () => {
    expect(light["terminal-bg"]).toBe("#ffffff");
    expect(light["terminal-min-contrast"]).toBe("4.5");
    for (const name of ["black", ...NORMAL, ...BRIGHT]) expect(light[`terminal-ansi-${name}`], name).toMatch(/^#[0-9a-f]{6}$/);
  });

  it("keeps light normal ANSI colors at least 4.5:1 on white (ADR0364)", () => {
    for (const name of NORMAL.filter(name => name !== "white")) expect(contrast(light[`terminal-ansi-${name}`], light["terminal-bg"]), name).toBeGreaterThanOrEqual(4.5);
    expect(contrast(light["terminal-fg"], light["terminal-bg"])).toBeGreaterThanOrEqual(12);
  });
});
