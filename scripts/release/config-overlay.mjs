import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const scriptDir = dirname(fileURLToPath(import.meta.url));
const root = resolve(scriptDir, "../..");
const workspace = await readFile(resolve(root, "Cargo.toml"), "utf8");
const match = workspace.match(/^version = "(\d+\.\d+\.\d+)"$/m);
if (!match) throw new Error("workspace release version is unavailable");

const hostName = `vibe-terminal-host-${match[1]}`;
if (process.argv[2] === "--host-name") {
  process.stdout.write(hostName);
} else {
  process.stdout.write(JSON.stringify({
    bundle: {
      externalBin: ["binaries/vibe-keeper", "binaries/vibe-service", `binaries/${hostName}`],
      // Set by build-macos.sh when the release keys are available.
      ...(process.env.VIBE_SIGNING_IDENTITY
        ? { createUpdaterArtifacts: true, macOS: { signingIdentity: process.env.VIBE_SIGNING_IDENTITY } }
        : {}),
    },
  }));
}
