import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { spawnSync } from "node:child_process";

const app = process.argv[2];
if (process.platform !== "darwin" || !app) {
  throw new Error("usage on macOS: node scripts/release/verify-macos-app.mjs <App.app>");
}
const config = JSON.parse(readFileSync(resolve(import.meta.dirname, "../../apps/desktop/src-tauri/tauri.conf.json"), "utf8"));
const inspect = spawnSync("/usr/bin/codesign", ["--display", "--verbose=2", app], { encoding: "utf8" });
if (inspect.status !== 0) throw new Error("macOS app has no bundle signature");
const identity = /^Identifier=(.+)$/m.exec(inspect.stderr)?.[1];
if (identity !== config.identifier) throw new Error("macOS signing identity does not match the app identifier");
const plist = spawnSync("/usr/bin/plutil", ["-extract", "CFBundleIdentifier", "raw", "-o", "-", resolve(app, "Contents/Info.plist")], { encoding: "utf8" });
if (plist.status !== 0 || plist.stdout.trim() !== identity) throw new Error("macOS bundle identifier does not match its signing identity");
if (!/^Info\.plist entries=\d+$/m.test(inspect.stderr) || !/^Sealed Resources version=\d+/m.test(inspect.stderr)) {
  throw new Error("macOS signature must bind Info.plist and bundle resources");
}
const verify = spawnSync("/usr/bin/codesign", ["--verify", "--deep", "--strict", "--all-architectures", app], { encoding: "utf8" });
if (verify.status !== 0) throw new Error("macOS app signature integrity check failed");
console.log(`macOS app signature and notification identity verified: ${identity}`);
