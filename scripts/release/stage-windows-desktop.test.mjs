import assert from "node:assert/strict";
import test from "node:test";
import { nsisDesktopBytes } from "./stage-windows-desktop.mjs";

test("NSIS staging changes only the bundle marker and preserves the original", () => {
  const source = Buffer.concat([
    Buffer.from([0, 255, 77, 90]),
    Buffer.from("__TAURI_BUNDLE_TYPE_VAR_UNK"),
    Buffer.from([0, 128, 1]),
  ]);
  const before = Buffer.from(source);
  const staged = nsisDesktopBytes(source);
  assert.deepEqual(source, before);
  assert.equal(staged.length, source.length);
  assert.deepEqual(staged.subarray(0, 4), source.subarray(0, 4));
  assert.deepEqual(staged.subarray(-3), source.subarray(-3));
  assert.equal(staged.subarray(4, -3).toString(), "__TAURI_BUNDLE_TYPE_VAR_NSS");
});

test("an absent or ambiguous upstream marker stops staging", () => {
  for (const source of [
    Buffer.from("MZ no marker"),
    Buffer.from("__TAURI_BUNDLE_TYPE_VAR_NSS"),
    Buffer.from("__TAURI_BUNDLE_TYPE_VAR_UNK__TAURI_BUNDLE_TYPE_VAR_UNK"),
  ]) {
    assert.throws(() => nsisDesktopBytes(source), /exactly one/);
  }
});
