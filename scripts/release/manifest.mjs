import { createHash } from "node:crypto";
import { lstat, readFile, realpath, writeFile } from "node:fs/promises";
import { spawnSync } from "node:child_process";
import { dirname, relative, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";

const REQUIRED_ROLES = ["desktop", "service", "terminal_host", "cli"];

export async function hashFileRecord(root, role, path) {
  const rootReal = await realpath(root);
  const requestedMetadata = await lstat(path);
  if (!requestedMetadata.isFile() || requestedMetadata.isSymbolicLink()) {
    throw new Error(`${role} must be a regular non-symlink file`);
  }
  const pathReal = await realpath(path);
  const rel = relative(rootReal, pathReal);
  if (!rel || rel === ".." || rel.startsWith(`..${sep}`) || resolve(rootReal, rel) !== pathReal) {
    throw new Error(`${role} must be a file below the release root`);
  }
  const metadata = await lstat(pathReal);
  if (!metadata.isFile() || metadata.isSymbolicLink()) {
    throw new Error(`${role} must be a regular non-symlink file`);
  }
  const bytes = await readFile(pathReal);
  return {
    role,
    path: rel.split(sep).join("/"),
    size: bytes.length,
    sha256: createHash("sha256").update(bytes).digest("hex"),
  };
}

export function validateMetadataSet(records, { allowDevelopment = false, legacy = false } = {}) {
  const requiredRoles = legacy ? REQUIRED_ROLES.filter((role) => role !== "cli") : REQUIRED_ROLES;
  const roles = records.map((record) => record.role).sort();
  if (JSON.stringify(roles) !== JSON.stringify([...requiredRoles].sort())) {
    throw new Error(`component roles must be exactly ${requiredRoles.join(", ")}`);
  }
  const versions = new Set(records.map((record) => record.metadata.componentVersion));
  const protocols = new Set(records.map((record) => JSON.stringify(record.metadata.protocols)));
  const commits = new Set(records.map((record) => record.metadata.buildCommit));
  const targets = new Set(records.map((record) => `${record.metadata.targetOs}/${record.metadata.targetArch}`));
  if (versions.size !== 1 || protocols.size !== 1 || commits.size !== 1 || targets.size !== 1) {
    throw new Error("release components do not share version, protocol range, build commit, and target");
  }
  const commit = records[0].metadata.buildCommit;
  if (!allowDevelopment && !/^[0-9a-f]{40}$/.test(commit)) {
    throw new Error("release build commit must be a full lowercase Git object ID");
  }
  for (const record of records) {
    if (record.metadata.component !== record.role) {
      throw new Error(`${record.role} binary reported component ${record.metadata.component}`);
    }
    const range = record.metadata.protocols;
    if (!Number.isInteger(range?.min) || !Number.isInteger(range?.max) || range.min < 1 || range.min > range.max) {
      throw new Error(`${record.role} reported an invalid protocol range`);
    }
  }
  return {
    version: records[0].metadata.componentVersion,
    protocols: records[0].metadata.protocols,
    commit,
    targetOs: records[0].metadata.targetOs,
    targetArch: records[0].metadata.targetArch,
  };
}

function parseArgs(values) {
  const parsed = { component: [], artifact: [] };
  for (let index = 0; index < values.length; index += 1) {
    const key = values[index];
    if (!key.startsWith("--")) throw new Error(`unexpected argument ${key}`);
    const name = key.slice(2);
    if (name === "allow-development") {
      parsed.allowDevelopment = true;
      continue;
    }
    const value = values[index += 1];
    if (value === undefined) throw new Error(`missing value for ${key}`);
    if (name === "component" || name === "artifact") parsed[name].push(value);
    else parsed[name] = value;
  }
  return parsed;
}

function splitRecord(value) {
  const separator = value.indexOf("=");
  if (separator < 1 || separator === value.length - 1) throw new Error(`expected role=path, got ${value}`);
  return [value.slice(0, separator), value.slice(separator + 1)];
}

function readComponentMetadata(path) {
  const result = spawnSync(path, ["--release-metadata"], { encoding: "utf8", windowsHide: true });
  if (result.status !== 0) throw new Error(`cannot read release metadata from ${path}`);
  try {
    return JSON.parse(result.stdout.trim());
  } catch {
    throw new Error(`invalid release metadata from ${path}`);
  }
}

async function createManifest(args) {
  for (const required of ["root", "platform", "target", "output"]) {
    if (!args[required]) throw new Error(`--${required} is required`);
  }
  const components = [];
  for (const value of args.component) {
    const [role, path] = splitRecord(value);
    components.push({ ...(await hashFileRecord(args.root, role, path)), metadata: readComponentMetadata(path) });
  }
  components.sort((left, right) => left.role.localeCompare(right.role));
  const common = validateMetadataSet(components, { allowDevelopment: args.allowDevelopment });
  const artifacts = [];
  for (const value of args.artifact) {
    const [role, path] = splitRecord(value);
    artifacts.push(await hashFileRecord(args.root, role, path));
  }
  artifacts.sort((left, right) => left.role.localeCompare(right.role));
  if (artifacts.length === 0) throw new Error("at least one release artifact is required");
  const manifest = {
    schemaVersion: 2,
    product: "Vibe Keeper",
    version: common.version,
    buildCommit: common.commit,
    protocols: common.protocols,
    targetOs: common.targetOs,
    targetArch: common.targetArch,
    platform: args.platform,
    target: args.target,
    components,
    artifacts,
  };
  await writeFile(args.output, `${JSON.stringify(manifest, null, 2)}\n`, { flag: "wx", mode: 0o644 });
}

async function verifyManifest(args) {
  for (const required of ["root", "manifest"]) if (!args[required]) throw new Error(`--${required} is required`);
  const manifest = JSON.parse(await readFile(args.manifest));
  if (![1, 2].includes(manifest.schemaVersion) || manifest.product !== "Vibe Keeper") throw new Error("unsupported release manifest");
  const all = [...manifest.components, ...manifest.artifacts];
  for (const record of all) {
    const actual = await hashFileRecord(args.root, record.role, resolve(args.root, record.path));
    if (actual.path !== record.path) throw new Error(`${record.role} path is not canonical`);
    if (actual.size !== record.size || actual.sha256 !== record.sha256) throw new Error(`${record.role} hash mismatch`);
  }
  const metadata = manifest.components.map((record) => ({
    role: record.role,
    metadata: readComponentMetadata(resolve(args.root, record.path)),
  }));
  const common = validateMetadataSet(metadata, { allowDevelopment: args.allowDevelopment, legacy: manifest.schemaVersion === 1 });
  if (common.version !== manifest.version || common.commit !== manifest.buildCommit
      || JSON.stringify(common.protocols) !== JSON.stringify(manifest.protocols)
      || common.targetOs !== manifest.targetOs || common.targetArch !== manifest.targetArch) {
    throw new Error("manifest metadata does not match component binaries");
  }
}

async function main() {
  const [command, ...values] = process.argv.slice(2);
  const args = parseArgs(values);
  if (command === "create") await createManifest(args);
  else if (command === "verify") await verifyManifest(args);
  else throw new Error("usage: manifest.mjs <create|verify> [options]");
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((error) => {
    process.stderr.write(`release manifest error: ${error.message}\n`);
    process.exitCode = 1;
  });
}
