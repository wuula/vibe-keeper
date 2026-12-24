import type { ITheme } from "@xterm/xterm";

/**
 * Built-in terminal colors (ADR0364 light palette; ADR0497 keeps only the light appearance). Values
 * live in `styles/tokens.css` as `--terminal-*`; xterm needs concrete colors, so they are read from
 * the computed style of the terminal element (and re-read if `<html data-theme>` ever changes).
 */
const THEME_KEYS = {
  background: "bg", foreground: "fg", cursor: "cursor", cursorAccent: "cursor-accent", selectionBackground: "selection",
  scrollbarSliderBackground: "scrollbar", scrollbarSliderHoverBackground: "scrollbar-hover", scrollbarSliderActiveBackground: "scrollbar-active",
  black: "ansi-black", red: "ansi-red", green: "ansi-green", yellow: "ansi-yellow", blue: "ansi-blue", magenta: "ansi-magenta", cyan: "ansi-cyan", white: "ansi-white",
  brightBlack: "ansi-bright-black", brightRed: "ansi-bright-red", brightGreen: "ansi-bright-green", brightYellow: "ansi-bright-yellow",
  brightBlue: "ansi-bright-blue", brightMagenta: "ansi-bright-magenta", brightCyan: "ansi-bright-cyan", brightWhite: "ansi-bright-white",
} as const satisfies Partial<Record<keyof ITheme, string>>;

/** Fallbacks reproduce the light terminal core colors if tokens are unavailable. */
const FALLBACK = { bg: "#ffffff", fg: "#1b1f24", cursor: "#12805a", selection: "#cfe8dc", match: "#d3ebde", "match-ruler": "#12805a", "match-active": "#f3dca9", "match-active-ruler": "#87570a" } as Record<string, string>;

type Read = (token: string) => string;

function reader(style: Pick<CSSStyleDeclaration, "getPropertyValue">): Read {
  return token => style.getPropertyValue(`--terminal-${token}`).trim() || FALLBACK[token] || "";
}

export interface TerminalAppearance {
  theme: ITheme;
  /** Lifts unreadable foregrounds (e.g. apps tuned for dark backgrounds); 1 disables. */
  minimumContrastRatio: number;
  search: { matchBackground: string; matchOverviewRuler: string; activeMatchBackground: string; activeMatchColorOverviewRuler: string };
}

export function terminalAppearance(style: Pick<CSSStyleDeclaration, "getPropertyValue">): TerminalAppearance {
  const read = reader(style);
  const theme: ITheme = {};
  for (const [key, token] of Object.entries(THEME_KEYS)) {
    const value = read(token);
    if (value) (theme as Record<string, string>)[key] = value;
  }
  const contrast = Number(read("min-contrast"));
  return {
    theme,
    minimumContrastRatio: Number.isFinite(contrast) && contrast >= 1 ? contrast : 1,
    search: { matchBackground: read("match"), matchOverviewRuler: read("match-ruler"), activeMatchBackground: read("match-active"), activeMatchColorOverviewRuler: read("match-active-ruler") },
  };
}

/** Calls `onChange` whenever `<html data-theme>` changes; returns a disposer. */
export function watchAppearance(onChange: () => void): () => void {
  if (typeof MutationObserver === "undefined" || typeof document === "undefined") return () => undefined;
  const observer = new MutationObserver(onChange);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
  return () => observer.disconnect();
}
