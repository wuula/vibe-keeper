import { copyFile, mkdir, readFile, rm } from "node:fs/promises";
import { spawnSync } from "node:child_process";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const scriptDir = dirname(fileURLToPath(import.meta.url));
const root = resolve(scriptDir, "../..");
const outputDir = join(root, "apps/desktop/src-tauri/binaries");
const requestedTarget = process.env.VIBE_RELEASE_TARGET;

if (!requestedTarget) {
  throw new Error("VIBE_RELEASE_TARGET is required when staging release sidecars");
}

function run(command, args) {
  const result = spawnSync(command, args, { cwd: root, stdio: "inherit", env: process.env });
  if (result.status !== 0) {
    throw new Error(`${command} failed with status ${result.status ?? "unknown"}`);
  }
}

function binaryPath(target, name) {
  const extension = target.includes("windows") ? ".exe" : "";
  return join(root, "target", target, "release", `${name}${extension}`);
}

async function stageOne(target, bundleName, source) {
  const extension = target.includes("windows") ? ".exe" : "";
  await copyFile(source, join(outputDir, `${bundleName}-${target}${extension}`));
}

await rm(outputDir, { recursive: true, force: true });
await mkdir(outputDir, { recursive: true });

const workspace = await readFile(join(root, "Cargo.toml"), "utf8");
const versionMatch = workspace.match(/^version = "(\d+\.\d+\.\d+)"$/m);
if (!versionMatch) throw new Error("workspace release version is unavailable");
const binaries = [
  { source: "vibe-keeper", bundle: "vibe-keeper" },
  { source: "vibe-service", bundle: "vibe-service" },
  { source: "vibe-terminal-host", bundle: `vibe-terminal-host-${versionMatch[1]}` },
];
if (requestedTarget === "universal-apple-darwin") {
  const arches = ["aarch64-apple-darwin", "x86_64-apple-darwin"];
  for (const target of arches) {
    run("cargo", ["build", "--release", "--target", target, "-p", "vibe-cli", "-p", "vibe-service", "-p", "vibe-terminal-host"]);
    for (const binary of binaries) {
      await stageOne(target, binary.bundle, binaryPath(target, binary.source));
    }
  }
  for (const binary of binaries) {
    const destination = join(outputDir, `${binary.bundle}-${requestedTarget}`);
    run("lipo", ["-create", ...arches.map((target) => binaryPath(target, binary.source)), "-output", destination]);
  }
} else {
  run("cargo", ["build", "--release", "--target", requestedTarget, "-p", "vibe-cli", "-p", "vibe-service", "-p", "vibe-terminal-host"]);
  for (const binary of binaries) {
    await stageOne(requestedTarget, binary.bundle, binaryPath(requestedTarget, binary.source));
  }
}
