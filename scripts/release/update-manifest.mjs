// Names the update archive as GitHub serves it and writes the latest.json that the app reads.
import { readFile, rename, rm, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";

const directory = process.argv[2];
if (!directory) throw new Error("usage: node scripts/release/update-manifest.mjs <bundle/macos directory>");
const root = resolve(import.meta.dirname, "../..");
const workspace = await readFile(join(root, "Cargo.toml"), "utf8");
const version = workspace.match(/^version = "(\d+\.\d+\.\d+)"$/m)?.[1];
if (!version) throw new Error("workspace release version is unavailable");
const repository = process.env.VIBE_UPDATE_REPOSITORY;
if (!/^[A-Za-z0-9-]+\/[A-Za-z0-9._-]+$/.test(repository ?? "")) throw new Error("VIBE_UPDATE_REPOSITORY must be owner/repo");
const tag = process.env.VIBE_RELEASE_TAG || `v${version}`;
if (tag !== `v${version}` && !tag.startsWith(`v${version}-`)) {
  throw new Error(`tag ${tag} does not match the app version ${version}`);
}

const archive = `Vibe.Keeper_${version}_universal.app.tar.gz`;
const signature = (await readFile(join(directory, "Vibe Keeper.app.tar.gz.sig"), "utf8")).trim();
await rename(join(directory, "Vibe Keeper.app.tar.gz"), join(directory, archive));
await rm(join(directory, "Vibe Keeper.app.tar.gz.sig"));
const base = process.env.VIBE_UPDATE_TEST_BASE ?? `https://github.com/${repository}/releases/download/${tag}`;
const platform = { signature, url: `${base}/${archive}` };
await writeFile(join(directory, "latest.json"), `${JSON.stringify({
  version,
  pub_date: new Date().toISOString(),
  platforms: { "darwin-aarch64": platform, "darwin-x86_64": platform },
}, null, 2)}\n`);
console.log(`update archive ready: ${archive}`);
