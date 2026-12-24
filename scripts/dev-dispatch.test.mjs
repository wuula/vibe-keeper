import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFile, mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";

test("the real dispatcher launches from a checkout with spaces and propagates launcher failure", async (t) => {
  const root = await mkdtemp(path.join(tmpdir(), "vibe dev dispatch "));
  t.after(() => rm(root, { recursive: true, force: true }));
  await mkdir(path.join(root, "scripts"));
  await copyFile(new URL("./dev-client.mjs", import.meta.url), path.join(root, "scripts/dev-client.mjs"));
  await writeFile(path.join(root, "scripts/dev-client.sh"), 'pwd\nexit 37\n');
  await writeFile(path.join(root, "scripts/dev-client.ps1"), 'Write-Output (Get-Location).Path\nexit 37\n');
  const result = spawnSync(process.execPath, [path.join(root, "scripts/dev-client.mjs")], {
    cwd: tmpdir(), encoding: "utf8",
  });
  assert.equal(result.status, 37, result.stderr);
  assert.equal(await realpath(result.stdout.trim()), await realpath(root));
});
