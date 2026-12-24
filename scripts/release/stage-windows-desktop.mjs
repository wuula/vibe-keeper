import { mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const unknown = Buffer.from("__TAURI_BUNDLE_TYPE_VAR_UNK");
const nsis = Buffer.from("__TAURI_BUNDLE_TYPE_VAR_NSS");

// Tauri restores this marker in the build output after bundling. The manifest must describe
// the bytes inside NSIS, so stage a separate copy and fail if the upstream format changes.
export function nsisDesktopBytes(source) {
  const offset = source.indexOf(unknown);
  if (offset < 0 || source.indexOf(unknown, offset + unknown.length) >= 0) {
    throw new Error("expected exactly one Tauri unknown bundle-type marker");
  }
  const result = Buffer.from(source);
  nsis.copy(result, offset);
  return result;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [source, destination] = process.argv.slice(2);
  if (!source || !destination || resolve(source) === resolve(destination)) {
    throw new Error("usage: stage-windows-desktop.mjs <built.exe> <separate-nsis-copy.exe>");
  }
  const bytes = nsisDesktopBytes(await readFile(source));
  await mkdir(dirname(resolve(destination)), { recursive: true });
  await writeFile(destination, bytes);
}
