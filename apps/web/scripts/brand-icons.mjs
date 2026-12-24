#!/usr/bin/env node
// ADR0536 M11-T117: regenerate every app icon from one vector master.
//
//   node apps/web/scripts/brand-icons.mjs [outputRoot]
//
// With no argument it writes into the repository (desktop bundle icons + web icons). Pass a
// scratch directory to preview first; the same relative layout is created under it. Rendering
// uses the Playwright Chromium already installed for the remote access test, so no extra image tool is
// needed. The .icns step uses macOS `iconutil` and is skipped elsewhere with a warning.
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { BRAND_PALETTE, iconSvg } from "./brand-icon-svg.mjs";

const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const out = resolve(process.argv[2] ?? repo);
const desktopDir = join(out, "apps/desktop/src-tauri/icons");
const webDir = join(out, "apps/web/public/icons");

// macOS: 1024 grid with an 824 tile (Apple's app icon template) and a soft shadow.
const palette = BRAND_PALETTE;
const mac = (px) => iconSvg({ size: px, body: px * (824 / 1024), shadow: px >= 64, palette });
// Windows taskbar/Explorer: tile nearly fills the canvas, no shadow.
const win = (px) => iconSvg({ size: px, body: px * (px <= 32 ? 1 : 0.94), radius: 0.2, palette });
// Browser/PWA "any": rounded tile edge to edge; iOS and maskable: square full bleed (the OS masks it).
const rounded = (px) => iconSvg({ size: px, palette });
const square = (px) => iconSvg({ size: px, radius: 0, palette });

async function main() {
  const browser = await chromium.launch();
  const page = await browser.newPage({ deviceScaleFactor: 1 });
  const render = async (svg, px, opaque = false) => {
    await page.setViewportSize({ width: px, height: px });
    await page.setContent(`<style>html,body{margin:0;background:transparent}svg{display:block}</style>${svg}`);
    return page.screenshot({ omitBackground: !opaque, clip: { x: 0, y: 0, width: px, height: px } });
  };

  mkdirSync(desktopDir, { recursive: true });
  mkdirSync(webDir, { recursive: true });

  // Desktop master PNG (also Tauri's runtime window/Dock icon in development).
  writeFileSync(join(desktopDir, "icon.png"), await render(mac(1024), 1024));

  // macOS .icns from an iconset; each slot rendered at its true pixel size.
  const iconset = mkdtempSync(join(tmpdir(), "vk-icon-")) + "/icon.iconset";
  mkdirSync(iconset);
  for (const pt of [16, 32, 128, 256, 512]) {
    writeFileSync(join(iconset, `icon_${pt}x${pt}.png`), await render(mac(pt), pt));
    writeFileSync(join(iconset, `icon_${pt}x${pt}@2x.png`), await render(mac(pt * 2), pt * 2));
  }
  if (process.platform === "darwin") {
    execFileSync("iconutil", ["-c", "icns", "-o", join(desktopDir, "icon.icns"), iconset]);
  } else {
    console.warn("iconutil unavailable: icon.icns left unchanged");
  }
  rmSync(dirname(iconset), { recursive: true, force: true });

  // Windows .ico with PNG-encoded entries for every common shell size.
  const icoSizes = [16, 20, 24, 32, 40, 48, 64, 128, 256];
  const images = [];
  for (const px of icoSizes) images.push(await render(win(px), px));
  writeFileSync(join(desktopDir, "icon.ico"), ico(icoSizes, images));

  // Web: iOS home screen (opaque square), PWA any + maskable, and the SVG favicon.
  writeFileSync(join(webDir, "icon-180.png"), await render(square(180), 180, true));
  writeFileSync(join(webDir, "icon-192.png"), await render(rounded(192), 192));
  writeFileSync(join(webDir, "icon-512.png"), await render(rounded(512), 512));
  writeFileSync(join(webDir, "icon-maskable-512.png"), await render(square(512), 512, true));
  writeFileSync(join(webDir, "favicon.svg"), `${rounded(64).replace(/ width="64" height="64"/, "")}\n`);

  await browser.close();
  console.log(`brand icons written under ${out}`);
}

function ico(sizes, pngs) {
  const header = Buffer.alloc(6 + 16 * pngs.length);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(pngs.length, 4);
  let offset = header.length;
  pngs.forEach((png, i) => {
    const at = 6 + 16 * i;
    const px = sizes[i];
    header.writeUInt8(px >= 256 ? 0 : px, at);
    header.writeUInt8(px >= 256 ? 0 : px, at + 1);
    header.writeUInt16LE(1, at + 4);
    header.writeUInt16LE(32, at + 6);
    header.writeUInt32LE(png.length, at + 8);
    header.writeUInt32LE(offset, at + 12);
    offset += png.length;
  });
  return Buffer.concat([header, ...pngs]);
}

await main();
