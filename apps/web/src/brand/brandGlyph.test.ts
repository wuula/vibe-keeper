import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "vitest";
import { BRAND_GLYPH_PATHS } from "./brandGlyph";

const publicDir = fileURLToPath(new URL("../../public/", import.meta.url));

// ADR0536: generated icons must come from the current shared glyph; rerun
// `node apps/web/scripts/brand-icons.mjs` after changing brandGlyph.ts.
test("the generated favicon draws the shared brand glyph", () => {
  const favicon = readFileSync(`${publicDir}icons/favicon.svg`, "utf8");
  for (const d of BRAND_GLYPH_PATHS) expect(favicon).toContain(`d="${d}"`);
});

test("every manifest icon exists, including the maskable one", () => {
  const manifest = JSON.parse(readFileSync(`${publicDir}manifest.webmanifest`, "utf8")) as { icons: { src: string; purpose?: string }[] };
  for (const icon of manifest.icons) expect(existsSync(`${publicDir}${icon.src.slice(1)}`)).toBe(true);
  expect(manifest.icons.some((icon) => icon.purpose === "maskable")).toBe(true);
});
