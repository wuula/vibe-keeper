import assert from "node:assert/strict";
import { mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import {
  hashFileRecord,
  validateMetadataSet,
} from "./manifest.mjs";

function records(commit = "a".repeat(40)) {
  return ["desktop", "service", "terminal_host", "cli"].map((role) => ({
    role,
    metadata: {
      component: role,
      componentVersion: "1.0.0",
      protocols: { min: 1, max: 1 },
      buildCommit: commit,
      targetOs: "test",
      targetArch: "test",
    },
  }));
}

test("component matrix requires the same immutable release identity", () => {
  assert.deepEqual(validateMetadataSet(records()), {
    version: "1.0.0",
    protocols: { min: 1, max: 1 },
    commit: "a".repeat(40),
    targetOs: "test",
    targetArch: "test",
  });
  const mixed = records();
  mixed[1].metadata.componentVersion = "1.0.1";
  assert.throws(() => validateMetadataSet(mixed), /do not share/);
  const mixedTarget = records();
  mixedTarget[1].metadata.targetArch = "other";
  assert.throws(() => validateMetadataSet(mixedTarget), /do not share/);
  assert.throws(() => validateMetadataSet(records("development")), /full lowercase Git object ID/);
});

test("new bundles require CLI while legacy manifests remain verifiable", () => {
  const old = records().filter((record) => record.role !== "cli");
  assert.throws(() => validateMetadataSet(old), /component roles/);
  assert.equal(validateMetadataSet(old, { legacy: true }).version, "1.0.0");
  const wrongCli = records(); wrongCli[3].metadata.buildCommit = "b".repeat(40);
  assert.throws(() => validateMetadataSet(wrongCli), /do not share/);
});

test("artifact hashing rejects paths outside the release root", async () => {
  const root = await mkdtemp(join(tmpdir(), "vibe-release-"));
  const outside = await mkdtemp(join(tmpdir(), "vibe-release-outside-"));
  try {
    const artifact = join(root, "artifact.bin");
    await writeFile(artifact, "artifact");
    const record = await hashFileRecord(root, "installer", artifact);
    assert.equal(record.path, "artifact.bin");
    assert.equal(record.size, 8);
    const outsideArtifact = join(outside, "outside.bin");
    await writeFile(outsideArtifact, "outside");
    await assert.rejects(hashFileRecord(root, "outside", outsideArtifact), /below the release root/);
  } finally {
    await rm(root, { recursive: true, force: true });
    await rm(outside, { recursive: true, force: true });
  }
});

test("artifact hashing rejects symbolic links", { skip: process.platform === "win32" }, async () => {
  const root = await mkdtemp(join(tmpdir(), "vibe-release-"));
  try {
    const artifact = join(root, "artifact.bin");
    await writeFile(artifact, "artifact");
    const symlinkArtifact = join(root, "artifact-link.bin");
    await symlink(artifact, symlinkArtifact);
    await assert.rejects(hashFileRecord(root, "symlink", symlinkArtifact), /non-symlink/);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
