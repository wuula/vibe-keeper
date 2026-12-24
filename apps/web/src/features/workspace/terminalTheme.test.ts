// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { terminalAppearance, watchAppearance } from "./terminalTheme";

const style = (vars: Record<string, string>) => ({ getPropertyValue: (name: string) => vars[name] ?? "" });

afterEach(() => { delete document.documentElement.dataset.theme; });

describe("terminal appearance (ADR0364/ADR0497)", () => {
  it("falls back to the light terminal core colors when no tokens resolve", () => {
    expect(terminalAppearance(style({})).theme).toEqual({ background: "#ffffff", foreground: "#1b1f24", cursor: "#12805a", selectionBackground: "#cfe8dc" });
    expect(terminalAppearance(style({})).search).toEqual({ matchBackground: "#d3ebde", matchOverviewRuler: "#12805a", activeMatchBackground: "#f3dca9", activeMatchColorOverviewRuler: "#87570a" });
    expect(terminalAppearance(style({})).minimumContrastRatio).toBe(1);
  });

  it("maps light tokens to the full theme, ANSI palette and contrast floor", () => {
    const look = terminalAppearance(style({ "--terminal-bg": " #ffffff", "--terminal-fg": "#1f2a28", "--terminal-cursor-accent": "#ffffff", "--terminal-ansi-bright-white": "#7f8a87", "--terminal-scrollbar": "#1426232e", "--terminal-min-contrast": "4.5", "--terminal-match": "#d3ebde" }));
    expect(look.theme).toMatchObject({ background: "#ffffff", foreground: "#1f2a28", cursorAccent: "#ffffff", brightWhite: "#7f8a87", scrollbarSliderBackground: "#1426232e" });
    expect(look.minimumContrastRatio).toBe(4.5);
    expect(look.search.matchBackground).toBe("#d3ebde");
  });

  it("ignores an invalid contrast value", () => {
    expect(terminalAppearance(style({ "--terminal-min-contrast": "0.2" })).minimumContrastRatio).toBe(1);
    expect(terminalAppearance(style({ "--terminal-min-contrast": "high" })).minimumContrastRatio).toBe(1);
  });

  it("reports data-theme changes until disposed", async () => {
    const onChange = vi.fn();
    const stop = watchAppearance(onChange);
    document.documentElement.dataset.theme = "light";
    await Promise.resolve();
    expect(onChange).toHaveBeenCalledTimes(1);
    stop();
    document.documentElement.dataset.theme = "dark";
    await Promise.resolve();
    expect(onChange).toHaveBeenCalledTimes(1);
  });
});
