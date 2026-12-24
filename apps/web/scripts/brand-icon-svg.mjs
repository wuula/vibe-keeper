// ADR0536 M11-T117: SVG for one app icon tile; rasterised by brand-icons.mjs.
import { BRAND_GLYPH_PATHS, BRAND_GLYPH_SMALL_PATHS } from "../src/brand/brandGlyph.ts";

// Tokens from apps/web/src/styles/tokens.css: --accent → --accent-cyan (the vivid brand gradient).
const ACCENT = "#2563ff";
const CYAN = "#06b6d4";

/**
 * Tile and glyph colours. `glyph` is a solid colour or a [from, to] gradient drawn
 * across the glyph's 24-unit grid; `rim` outlines the tile so it separates from a
 * Dock or wallpaper of similar colour. `inkOpacity` 0 drops the glyph shadow (its filter
 * region showed as a faint square on the white tile).
 */
export const PALETTES = {
  blue: { tile: [ACCENT, CYAN], glyph: "#fff", glow: "#fff", glowOpacity: 0.32, rim: "#fff", rimOpacity: 0.22, ink: "#062a6b", inkOpacity: 0.28 },
  light: { tile: ["#ffffff", "#e6eeff"], glyph: [ACCENT, CYAN], glow: "#fff", glowOpacity: 0.9, rim: "#1d3f8f", rimOpacity: 0.14, ink: "#2563ff", inkOpacity: 0 },
  dark: { tile: ["#14204a", "#071a2e"], glyph: ["#5b8cff", "#22d3ee"], glow: "#3b6dff", glowOpacity: 0.35, rim: "#9fc0ff", rimOpacity: 0.28, ink: "#22d3ee", inkOpacity: 0.35 },
};

/**
 * The palette the generated icons use: a white tile with the blue→cyan glyph. The blue tile
 * merged into blue-tinted macOS Docks; white separates from blue
 * and dark Docks, and the rim plus shadow from light ones.
 */
export const BRAND_PALETTE = PALETTES.light;

/**
 * One icon as SVG on a `size` canvas.
 * - body: the tile's square box inside the canvas; `radius` its corner ratio (0 = full bleed).
 * - shadow: macOS-style soft drop shadow under the tile.
 * The glyph is sized from the tile so every variant keeps the same proportions.
 */
export function iconSvg({ size, body = size, radius = 0.225, shadow = false, palette = BRAND_PALETTE }) {
  const inset = (size - body) / 2;
  // Apple's template puts the tile slightly above centre so the shadow has room below.
  const top = shadow ? inset - body * 0.012 : inset;
  const rx = body * radius;
  const small = size <= 24;
  // 24-unit glyph grid spans 70% of the tile (the loop's outer edge near 55%); small icons
  // enlarge it so the strokes stay separate pixels.
  const unit = (body * (small ? 0.84 : 0.7)) / 24;
  // Keep strokes legible when the whole icon is only 16–32px: at least ~1.25 device pixels.
  const stroke = Math.min(2.6, Math.max(2, 1.25 / unit));
  const gx = inset + (body - 24 * unit) / 2;
  const gy = top + (body - 24 * unit) / 2;
  const detail = body >= 128;
  const glyph = (small ? BRAND_GLYPH_SMALL_PATHS : BRAND_GLYPH_PATHS).map((d) => `<path d="${d}"/>`).join("");
  const [from, to] = palette.tile;
  const glyphFill = Array.isArray(palette.glyph) ? "url(#fg)" : palette.glyph;
  // A gradient on strokes must use user space: the cursor stroke has a zero-height bounding box.
  const glyphGradient = Array.isArray(palette.glyph)
    ? `<linearGradient id="fg" gradientUnits="userSpaceOnUse" x1="4" y1="3" x2="20" y2="21"><stop offset="0" stop-color="${palette.glyph[0]}"/><stop offset="1" stop-color="${palette.glyph[1]}"/></linearGradient>`
    : "";
  // Small icons keep a rim (at least ~1px) so the tile edge stays visible on a similar background.
  const rimWidth = Math.max(body * 0.008, small || size <= 32 ? 1 : 0);
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">
<defs>
  <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="${from}"/><stop offset="1" stop-color="${to}"/></linearGradient>
  <radialGradient id="glow" cx="0.22" cy="0.12" r="0.9"><stop offset="0" stop-color="${palette.glow}" stop-opacity="${palette.glowOpacity}"/><stop offset="0.55" stop-color="${palette.glow}" stop-opacity="0"/></radialGradient>
  ${glyphGradient}
  <filter id="drop" x="-20%" y="-20%" width="140%" height="150%" color-interpolation-filters="sRGB"><feDropShadow dx="0" dy="${body * 0.012}" stdDeviation="${body * 0.014}" flood-color="#0b1e4d" flood-opacity="0.32"/></filter>
  <filter id="ink" x="-20%" y="-20%" width="140%" height="140%" color-interpolation-filters="sRGB"><feDropShadow dx="0" dy="${unit * 0.35}" stdDeviation="${unit * 0.45}" flood-color="${palette.ink}" flood-opacity="${palette.inkOpacity}"/></filter>
</defs>
<g${shadow ? ' filter="url(#drop)"' : ""}>
  <rect x="${inset}" y="${top}" width="${body}" height="${body}" rx="${rx}" fill="url(#bg)"/>
</g>
${detail ? `<rect x="${inset}" y="${top}" width="${body}" height="${body}" rx="${rx}" fill="url(#glow)"/>` : ""}
<rect x="${inset + rimWidth / 2}" y="${top + rimWidth / 2}" width="${body - rimWidth}" height="${body - rimWidth}" rx="${rx - rimWidth / 2}" fill="none" stroke="${palette.rim}" stroke-opacity="${palette.rimOpacity}" stroke-width="${rimWidth}"/>
<g transform="translate(${gx} ${gy}) scale(${unit})" fill="none" stroke="${glyphFill}" stroke-width="${stroke}" stroke-linecap="round" stroke-linejoin="round"${detail && palette.inkOpacity ? ' filter="url(#ink)"' : ""}>${glyph}</g>
</svg>`;
}
