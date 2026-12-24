import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const scriptDir = dirname(fileURLToPath(import.meta.url));
const root = resolve(scriptDir, "../..");

function run(command, args) {
  const result = spawnSync(command, args, { cwd: root, stdio: "inherit", env: process.env });
  if (result.status !== 0) {
    throw new Error(`${command} failed with status ${result.status ?? "unknown"}`);
  }
}

if (!process.env.npm_execpath) {
  throw new Error("npm_execpath is required when preparing the release bundle");
}
run(process.execPath, [process.env.npm_execpath, "--prefix", "apps/web", "run", "build"]);

process.env.VIBE_REQUIRE_WEB_ASSETS = "1";
run(process.execPath, [resolve(scriptDir, "stage-sidecars.mjs")]);
