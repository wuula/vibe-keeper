import assert from "node:assert/strict";
import { mkdtemp, mkdir, readFile, rm, writeFile, chmod } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import test from "node:test";

const scriptsDir = path.dirname(fileURLToPath(import.meta.url));
const cleaner = path.join(scriptsDir, "clean-dev-target.sh");
const entrypoint = path.join(scriptsDir, "dev-client.sh");
const limitKib = 12 * 1024 * 1024;

async function fixture() {
  const root = await mkdtemp(path.join(tmpdir(), "vibe-dev-cache-test-"));
  const bin = path.join(root, "bin");
  const cargoLog = path.join(root, "cargo.log");
  await mkdir(path.join(root, "target"));
  await mkdir(bin);
  await writeFile(path.join(root, "Cargo.toml"), "[workspace]\nmembers = []\n");
  await writeFile(
    path.join(bin, "du"),
    "#!/bin/sh\nprintf '%s\\t%s\\n' \"$FAKE_DU_KIB\" \"$2\"\n",
  );
  await writeFile(
    path.join(bin, "cargo"),
    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$CARGO_LOG\"\n[ \"${FAKE_CARGO_FAIL:-0}\" -eq 0 ]\n",
  );
  await chmod(path.join(bin, "du"), 0o755);
  await chmod(path.join(bin, "cargo"), 0o755);

  const run = (sizeKib, extraEnv = {}) =>
    spawnSync("sh", [cleaner, root], {
      encoding: "utf8",
      env: {
        ...process.env,
        PATH: `${bin}:${process.env.PATH}`,
        CARGO_LOG: cargoLog,
        FAKE_DU_KIB: String(sizeKib),
        ...extraEnv,
      },
    });
  return { root, cargoLog, run };
}

test("keeps the target directory at the 12 GiB boundary", async (t) => {
  const state = await fixture();
  t.after(() => rm(state.root, { recursive: true, force: true }));

  const result = state.run(limitKib);
  assert.equal(result.status, 0, result.stderr);
  await assert.rejects(readFile(state.cargoLog, "utf8"), { code: "ENOENT" });
});

test("cleans only the repository target directory above 12 GiB", async (t) => {
  const state = await fixture();
  t.after(() => rm(state.root, { recursive: true, force: true }));

  const result = state.run(limitKib + 1);
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /超过 12 GiB/);
  assert.equal(
    await readFile(state.cargoLog, "utf8"),
    `clean --target-dir ${path.join(state.root, "target")}\n`,
  );
});

test("fails closed when cargo clean fails", async (t) => {
  const state = await fixture();
  t.after(() => rm(state.root, { recursive: true, force: true }));

  const result = state.run(limitKib + 1, { FAKE_CARGO_FAIL: "1" });
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /自动清理失败/);
});

test("rejects a directory that is not a repository root", async (t) => {
  const state = await fixture();
  t.after(() => rm(state.root, { recursive: true, force: true }));
  await rm(path.join(state.root, "Cargo.toml"));

  const result = state.run(limitKib + 1);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /不是 Cargo 仓库根目录/);
  await assert.rejects(readFile(state.cargoLog, "utf8"), { code: "ENOENT" });
});

test("dev entrypoint force-replaces repo-local processes without a protocol handshake", async () => {
  const script = await readFile(entrypoint, "utf8");
  const definition = script.indexOf("stop_repo_local_dev_processes() {");
  const firstStop = script.indexOf("stop_repo_local_dev_processes\n", definition);
  const cleanup = script.indexOf('sh "$root_dir/scripts/clean-dev-target.sh" "$root_dir"');
  const build = script.indexOf("cargo build -p vibe-service");
  const secondStop = script.indexOf("stop_repo_local_dev_processes\n", firstStop + 1);
  const tauri = script.indexOf("exec npm --prefix ../web exec tauri -- dev");

  assert(definition >= 0);
  assert.match(script, /root "\/target\/debug\/vibe-service"/);
  assert.doesNotMatch(script, /service stop/);
  assert(firstStop > definition);
  assert(cleanup > firstStop);
  assert(build > cleanup);
  assert(secondStop > build);
  assert(tauri > secondStop);
});

test("stops the Service but leaves its Tailscale Serve worker to clean up", async () => {
  const script = await readFile(entrypoint, "utf8");
  const program = script.match(/awk -v root="\$root_dir" '([^']+)'/)?.[1];
  assert(program);
  const root = "/work/vibe-keeper";
  const service = `${root}/target/debug/vibe-service`;
  const result = spawnSync("awk", ["-v", `root=${root}`, program], {
    encoding: "utf8",
    input: [
      `  101 ${service}`,
      `  102 ${service} --tailscale-serve-worker /usr/local/bin/tailscale 61471`,
      `  103 ${root}/target/debug/Vibe Keeper Dev.app/Contents/MacOS/vibe-desktop`,
      `  104 node ${root}/apps/web/node_modules/.bin/vite --port 1420`,
      "  105 /other/checkout/target/debug/vibe-service",
      "",
    ].join("\n"),
  });
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(result.stdout.trim().split("\n"), ["101", "103", "104"]);
});
