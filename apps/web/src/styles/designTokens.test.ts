import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

// ADR0497: component styles reference only the semantic tokens and scales in tokens.css.
const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");
const tokens = read("./tokens.css");
const sheets = {
  "styles.css": read("../styles.css"),
  "workspace.css": read("../features/workspace/workspace.css"),
  "git.css": read("../features/git/git.css"),
};
/** Strip comments and fallback values inside `var(--x, fallback)` before checking. */
const body = (css: string) => css.replace(/\/\*[\s\S]*?\*\//g, "").replace(/var\((--[\w-]+),[^()]*(\([^()]*\))?[^()]*\)/g, "var($1)");
const declarations = (css: string, property: string) => [...body(css).matchAll(new RegExp(`(?<![\\w-])${property}:\\s*([^;}]+)`, "g"))].map(match => match[1].trim());

describe("design tokens (ADR0497)", () => {
  it("defines one light appearance and no hue-numbered tokens", () => {
    expect(tokens).not.toMatch(/data-theme=dark|data-theme=light/);
    expect(tokens).not.toMatch(/--(surface|text|border)-(teal|green|amber|blue|red|neutral)-\d+/);
    for (const name of ["--bg-canvas", "--bg-surface", "--border", "--text", "--text-muted", "--accent", "--danger", "--warning", "--font-base", "--radius-md", "--shadow-md"]) {
      expect(tokens, name).toContain(`${name}:`);
    }
  });

  it("menu hover stays visibly distinct from the menu surface", () => {
    const resolve = (name: string): string => {
      const value = declarations(tokens + sheets["workspace.css"], name)[0];
      const reference = /^var\((--[\w-]+)\)$/.exec(value);
      return reference ? resolve(reference[1]) : value;
    };
    const channels = (hex: string) => [1, 3, 5].map(index => parseInt(hex.slice(index, index + 2), 16));
    const surface = channels(resolve("--menu-surface"));
    const difference = channels(resolve("--menu-hover")).map((value, index) => Math.abs(value - surface[index]));
    expect(Math.max(...difference)).toBeGreaterThanOrEqual(20);
  });

  // ADR0499: information that must be read (group counts, source labels, message times) uses --text-muted, not --text-faint.
  it("readable small text never uses the faint color", () => {
    const rule = (css: string, selector: string) => {
      const block = body(css).split("}").find(part => part.split("{")[0].trim() === selector);
      expect(block, selector).toBeDefined();
      return block!.split("{")[1].replace(/\s+/g, "");
    };
    for (const [css, selector] of [
      [sheets["styles.css"], ".message-time"],
      [sheets["workspace.css"], ":is(.workbench-right,.mini-list) .session-project-count small"],
      [sheets["workspace.css"], ":is(.workbench-right,.mini-list) .compact-project-group .session-project-count .count-badge"],
      [sheets["workspace.css"], ":is(.workbench-right,.mini-list) .compact-session-title .source-badge"],
    ] as const) {
      expect(rule(css, selector), selector).toContain("color:var(--text-muted)");
    }
    // ADR0551: built-in and external source badges in the session list and mini window use distinct readable semantic palettes.
    const embeddedBadge = rule(sheets["workspace.css"], ":is(.workbench-right,.mini-list) .compact-session-title .source-badge.embedded");
    const nativeBadge = rule(sheets["workspace.css"], ":is(.workbench-right,.mini-list) .compact-session-title .source-badge.native");
    expect(embeddedBadge).toContain("color:var(--accent-text)");
    expect(embeddedBadge).toContain("background:var(--accent-subtle)");
    expect(embeddedBadge).toContain("border-color:var(--accent-border)");
    expect(nativeBadge).toContain("color:var(--warning-text)");
    expect(nativeBadge).toContain("background:var(--warning-subtle)");
    expect(nativeBadge).toContain("border-color:var(--warning-border)");
    // ADR0499: a notice action takes its own line so a drawer over the notice's end cannot hide it.
    expect(rule(sheets["workspace.css"], ".notice > .notice-action")).toContain("display:block");
  });

  // ADR0500: smoothness first. No live blur on panes, no fixed backgrounds, motion only on the compositor.
  for (const [file, css] of Object.entries(sheets)) {
    it(`${file} keeps the glass cheap (ADR0500)`, () => {
      expect(declarations(css, "backdrop-filter").filter(value => value !== "none")).toEqual([]);
      expect(declarations(css, "background-attachment").filter(value => value === "fixed")).toEqual([]);
      // The aurora and other soft glows come from tokens; components do not paint their own sized blobs (tiny dot patterns are fine).
      expect(body(css)).not.toMatch(/radial-gradient\(\s*\d+%/);
      const animated = [...body(css).matchAll(/@keyframes\s+([\w-]+)\s*\{((?:[^{}]*\{[^{}]*\})*[^{}]*)\}/g)]
        .flatMap(([, name, frames]) => [...frames.matchAll(/([a-z-]+)\s*:/g)].map(match => `${name}:${match[1]}`));
      // `content` only steps the three reply dots; everything else stays on transform/opacity.
      expect(animated.filter(entry => !/:(transform|opacity)$/.test(entry) && entry !== "reply-ellipsis:content")).toEqual([]);
    });
  }

  for (const [file, css] of Object.entries(sheets)) {
    it(`${file} uses no raw colors`, () => {
      const raw = body(css).match(/#[0-9a-fA-F]{3,8}\b|rgba?\(\s*\d/g) ?? [];
      // The only allowed literal is the opaque mask stop of the Git ref fade.
      expect(raw.filter(value => value !== "#000")).toEqual([]);
    });

    it(`${file} uses only the type scale`, () => {
      const allowed = /^(var\(--(font-[\w-]+|menu-font-size|sidebar-font-size|editor-font-size)\)|inherit|0|[\d.]+em|clamp\(.+\))$/;
      expect(declarations(css, "font-size").filter(value => !allowed.test(value))).toEqual([]);
      expect(declarations(css, "font-weight").filter(value => !["400", "500", "600", "inherit", "normal"].includes(value))).toEqual([]);
    });

    it(`${file} keeps spacing on the 2/4px grid (ADR0498)`, () => {
      const onGrid = (px: number) => { const value = Math.abs(px); return value <= 2 || (value <= 24 ? value % 2 === 0 : value % 4 === 0); };
      const off = ["padding", "padding-[a-z-]+", "margin", "margin-[a-z-]+", "gap", "row-gap", "column-gap"]
        .flatMap(property => declarations(css, property))
        .filter(value => !value.includes("calc("))
        .flatMap(value => [...value.matchAll(/(-?\d+(?:\.\d+)?)px/g)].map(match => Number(match[1])))
        .filter(px => !onGrid(px));
      expect(off).toEqual([]);
    });

    it(`${file} uses only the breakpoint scale (ADR0498)`, () => {
      const widths = [...body(css).matchAll(/@media \((max|min)-width:(\d+)px\)/g)].map(match => `${match[1]}:${match[2]}`);
      const allowed = ["max:480", "max:600", "max:760", "max:1000", "min:761", "min:1000", "min:1180"];
      expect(widths.filter(width => !allowed.includes(width))).toEqual([]);
      expect(body(css)).not.toMatch(/@media ?\((max|min)-width: \d/);
    });

    it(`${file} uses only the radius scale`, () => {
      const part = /^(var\(--(radius-[\w-]+|menu-radius|menu-item-radius)\)|0|1px|2px|50%)$/;
      expect(declarations(css, "border-radius").filter(value => !value.split(/\s+/).every(piece => part.test(piece)))).toEqual([]);
    });
  }
});
