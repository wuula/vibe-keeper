import {
  chmodSync,
  closeSync,
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  rmSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { performance } from "node:perf_hooks";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";

const root = resolve(import.meta.dirname, "..");
const options = parseOptions(process.argv.slice(2));
const version = readFileSync(join(root, "Cargo.toml"), "utf8").match(
  /^version\s*=\s*"([^"]+)"/m,
)?.[1];
if (!version) throw new Error("workspace version is missing");

const windows = process.platform === "win32";
const windowsServiceEndpoint = String.raw`\\.\pipe\vibe-keeper-service-v1`;
const suffix = windows ? ".exe" : "";
if (windows) assertWindowsServiceEndpointUnused();
const shortTemporaryRoot = process.platform === "darwin" ? "/tmp" : tmpdir();
// Keep the macOS Unix socket below its platform path limit while retaining an isolated root.
const isolatedRoot = mkdtempSync(join(shortTemporaryRoot, "v-"));
const binRoot = join(isolatedRoot, "bin");
const stateRoot = join(isolatedRoot, "state");
mkdirSync(binRoot);
mkdirSync(stateRoot);
const cli = stage(options.cli, `vibe-keeper${suffix}`);
const service = stage(options.service, `vibe-service${suffix}`);
stage(options.host, `vibe-terminal-host-${version}${suffix}`);

const environment = {
  ...process.env,
  VIBE_SERVICE_BIN: service,
  ...(windows
    ? { LOCALAPPDATA: stateRoot, USERPROFILE: stateRoot }
    : { HOME: stateRoot }),
};

let terminalId;
let serviceStarted = false;
try {
  trace("service.start");
  // The start command can fail after spawning the Service, so cleanup must assume delivery.
  serviceStarted = true;
  runJson(["--json", "service", "start"]);
  trace("service.ready");
  const compatibility = runJson(["--json", "compat", "check"]);
  if (!compatibility.compatible) throw new Error("Service protocol is incompatible");

  for (let index = 0; index < options.warmup; index += 1) {
    assertReady(runJson(["--json", "status"]));
  }
  const samples = [];
  for (let index = 0; index < options.samples; index += 1) {
    const startedAt = performance.now();
    assertReady(runJson(["--json", "status"]));
    samples.push(performance.now() - startedAt);
  }
  samples.sort((left, right) => left - right);
  const p95 = samples[Math.ceil(samples.length * 0.95) - 1];
  if (p95 >= options.thresholdMs) {
    throw new Error(
      `local status P95 ${p95.toFixed(2)} ms exceeded ${options.thresholdMs} ms`,
    );
  }

  const created = runJson(["--json", "terminal", "create", "--name", "M06-T06"]);
  terminalId = created.terminal?.terminal_id;
  if (!terminalId || created.terminal.state !== "running") {
    throw new Error("terminal create did not return a running terminal");
  }
  trace("terminal.created");
  // The echoed command must not itself contain the expected contiguous output marker.
  const markerSuffix = randomUUID();
  const marker = `product-${markerSuffix}`;
  const command = windows
    ? `Write-Output ('product-' + '${markerSuffix}')`
    : `printf '%s%s\\n' 'product-' '${markerSuffix}'`;
  runJson(["--json", "terminal", "input", terminalId, "text", command]);
  runJson(["--json", "terminal", "input", terminalId, "enter"]);
  runJson(["--json", "terminal", "resize", terminalId, "100", "30"]);

  // One read never spans a resize, so continue from where the previous read ended.
  let text = "";
  let sequence = 0;
  for (let attempt = 0; attempt < 60; attempt += 1) {
    const { output } = runJson([
      "--json",
      "terminal",
      "output",
      terminalId,
      "--from",
      String(sequence),
      "--timeout-ms",
      "100",
    ]);
    text += output.text;
    sequence = output.to_sequence;
    if (text.includes(marker)) break;
    sleep(50);
  }
  if (!text.includes(marker)) {
    throw new Error("terminal output did not contain the E2E marker");
  }
  trace("terminal.output-confirmed");

  runJson(["--json", "terminal", "end", terminalId]);
  terminalId = undefined;
  trace("terminal.ended");
  runJson(["--json", "service", "stop"]);
  trace("service.shutdown-accepted");
  waitForServiceStop();
  serviceStarted = false;
  trace("service.stopped");

  console.log(
    JSON.stringify(
      {
        result: "pass",
        platform: process.platform,
        architecture: process.arch,
        samples: options.samples,
        warmup: options.warmup,
        threshold_ms: options.thresholdMs,
        local_status_ms: {
          min: round(samples[0]),
          median: round(samples[Math.floor(samples.length / 2)]),
          p95: round(p95),
          max: round(samples.at(-1)),
        },
        product_flow: [
          "service.start",
          "compat.check",
          "status",
          "terminal.create",
          "terminal.input.text",
          "terminal.input.enter",
          "terminal.resize",
          "terminal.output",
          "terminal.end",
          "service.stop",
        ],
      },
      null,
      2,
    ),
  );
} finally {
  trace("cleanup.begin");
  if (terminalId) tryRun(["--json", "terminal", "end", terminalId]);
  if (serviceStarted) {
    tryRun(["--json", "service", "stop"]);
    tryWaitForServiceStop();
  }
  if (windows) sleep(250);
  cleanupIsolatedRoot();
  trace("cleanup.complete");
}

function parseOptions(values) {
  const defaults = {
    cli: join(root, "target", "debug", `vibe-keeper${process.platform === "win32" ? ".exe" : ""}`),
    service: join(root, "target", "debug", `vibe-service${process.platform === "win32" ? ".exe" : ""}`),
    host: join(root, "target", "debug", `vibe-terminal-host${process.platform === "win32" ? ".exe" : ""}`),
    samples: 40,
    warmup: 5,
    thresholdMs: 200,
  };
  for (let index = 0; index < values.length; index += 2) {
    const name = values[index];
    const value = values[index + 1];
    if (!value) throw new Error(`missing value for ${name}`);
    if (name === "--cli") defaults.cli = resolve(value);
    else if (name === "--service") defaults.service = resolve(value);
    else if (name === "--host") defaults.host = resolve(value);
    else if (name === "--samples") defaults.samples = positiveInteger(value, name);
    else if (name === "--warmup") defaults.warmup = positiveInteger(value, name);
    else if (name === "--threshold-ms") defaults.thresholdMs = positiveInteger(value, name);
    else throw new Error(`unknown option ${name}`);
  }
  if (defaults.samples < 20) throw new Error("--samples must be at least 20");
  return defaults;
}

function positiveInteger(value, name) {
  const parsed = Number(value);
  if (!Number.isSafeInteger(parsed) || parsed <= 0) {
    throw new Error(`${name} must be a positive integer`);
  }
  return parsed;
}

function stage(source, name) {
  const destination = join(binRoot, name);
  copyFileSync(resolve(source), destination);
  if (!windows) chmodSync(destination, 0o755);
  return destination;
}

function runJson(args) {
  if (windows) return runWindowsJson(args);
  const output = execFileSync(cli, args, {
    encoding: "utf8",
    env: environment,
    timeout: 10_000,
    windowsHide: true,
  });
  return JSON.parse(output);
}

function runWindowsJson(args) {
  const captureId = randomUUID();
  const stdoutPath = join(isolatedRoot, `${captureId}.stdout`);
  const stderrPath = join(isolatedRoot, `${captureId}.stderr`);
  const stdout = openSync(stdoutPath, "w");
  const stderr = openSync(stderrPath, "w");
  let failure;
  try {
    execFileSync(cli, args, {
      env: environment,
      timeout: 10_000,
      windowsHide: true,
      stdio: ["ignore", stdout, stderr],
    });
  } catch (error) {
    failure = error;
  } finally {
    closeSync(stdout);
    closeSync(stderr);
  }
  const output = readFileSync(stdoutPath, "utf8");
  const errorOutput = readFileSync(stderrPath, "utf8");
  rmSync(stdoutPath, { force: true });
  rmSync(stderrPath, { force: true });
  if (failure) {
    failure.stdout = output;
    failure.stderr = errorOutput;
    throw failure;
  }
  return JSON.parse(output);
}

function tryRun(args) {
  try {
    runJson(args);
  } catch {
    // Best-effort cleanup remains scoped to this script's isolated state.
  }
}

function waitForServiceStop() {
  for (let attempt = 0; attempt < 50; attempt += 1) {
    try {
      runJson(["--json", "service", "status"]);
      sleep(100);
    } catch {
      return;
    }
  }
  throw new Error("Service did not stop within 5 seconds");
}

function tryWaitForServiceStop() {
  try {
    waitForServiceStop();
  } catch {
    // Best-effort cleanup preserves the original test failure.
  }
}

function assertWindowsServiceEndpointUnused() {
  const script = `if (Test-Path -LiteralPath '${windowsServiceEndpoint}') { exit 0 } else { exit 1 }`;
  try {
    execFileSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], {
      stdio: "ignore",
      timeout: 5_000,
      windowsHide: true,
    });
  } catch (error) {
    if (error?.status === 1) return;
    throw new Error(`unable to verify the Windows Service endpoint ${windowsServiceEndpoint}`, { cause: error });
  }
  throw new Error(
    `refusing to run: ${windowsServiceEndpoint} is already in use; this test would stop the existing Service. ` +
      "Stop that Service or run the test in a separate Windows user session.",
  );
}

function cleanupIsolatedRoot() {
  try {
    rmSync(isolatedRoot, {
      recursive: true,
      force: true,
      maxRetries: windows ? 40 : 0,
      retryDelay: 100,
    });
  } catch (error) {
    trace(`cleanup-warning: ${error instanceof Error ? error.message : String(error)}`);
  }
}

function assertReady(status) {
  if (status.service?.status !== "ready" || !Array.isArray(status.terminals)) {
    throw new Error("status did not return a ready Service snapshot");
  }
}

function sleep(milliseconds) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, milliseconds);
}

function round(value) {
  return Number(value.toFixed(2));
}

function trace(event) {
  if (process.env.VIBE_E2E_TRACE === "1") console.error(`[product-e2e] ${event}`);
}
