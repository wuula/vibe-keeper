import { beforeEach, expect, test, vi } from "vitest";
const listFiles = vi.fn();
vi.mock("./api", () => ({ listFiles: (...args: unknown[]) => listFiles(...args) }));
import { readDirectoryRange } from "./projectFilesReader";

const target = { kind: "terminal" as const, terminal_id: "one", host_generation: "generation" };
const files = Array.from({ length: 4500 }, (_, index) => ({ name: `${index}.ts`, relative_path: `src/${index}.ts`, directory: false, openable: true }));
const options = { hide_noise: true, refresh: true };
beforeEach(() => {
  listFiles.mockReset();
  listFiles.mockImplementation(async (_target, _path, offset: number, limit: number) => ({
    entries: files.slice(offset, offset + limit), has_more: offset + limit < files.length, truncated: true, snapshot_id: "fresh",
  }));
});

test("rebuilds a bounded range using one fresh snapshot and literal target and path", async () => {
  const result = await readDirectoryRange(target, "src", 1200, options, () => true);
  expect(result?.entries).toEqual(files.slice(0, 1200));
  expect(listFiles.mock.calls).toEqual([
    [target, "src", 0, 1000, { hide_noise: true, refresh: true }],
    [target, "src", 1000, 200, { hide_noise: true, refresh: false, snapshot_id: "fresh" }],
  ]);
});

test("caps retained entries without reading beyond the range", async () => {
  const result = await readDirectoryRange(target, "src", 10_000, options, () => true);
  expect(result?.entries).toHaveLength(4000);
  expect(result?.has_more).toBe(true);
  expect(listFiles).toHaveBeenCalledTimes(4);
});

test.each(["changed", "missing", "duplicate", "empty", "oversized"])("rejects a %s continuation instead of returning a mixed range", async invalid => {
  listFiles.mockImplementationOnce(async () => ({ entries: files.slice(0, 1000), has_more: true, snapshot_id: "fresh" }));
  listFiles.mockImplementationOnce(async () => ({
    entries: invalid === "empty" ? [] : invalid === "duplicate" ? files.slice(0, 200) : invalid === "oversized" ? files.slice(1000, 1201) : files.slice(1000, 1200),
    has_more: true, snapshot_id: invalid === "changed" ? "different" : invalid === "missing" ? undefined : "fresh",
  }));
  await expect(readDirectoryRange(target, "src", 1200, options, () => true)).rejects.toThrow();
  expect(listFiles).toHaveBeenCalledTimes(2);
});

test("bounds path bytes and stops follow-up requests after view invalidation", async () => {
  listFiles.mockResolvedValueOnce({ entries: [{ ...files[0], name: "x".repeat(1024 * 1024) }], has_more: true, snapshot_id: "fresh" });
  await expect(readDirectoryRange(target, "src", 1200, options, () => true)).rejects.toThrow();
  let current = true;
  listFiles.mockImplementationOnce(async () => { current = false; return { entries: files.slice(0, 1000), has_more: true, snapshot_id: "fresh" }; });
  expect(await readDirectoryRange(target, "src", 1200, options, () => current)).toBeNull();
  expect(listFiles).toHaveBeenCalledTimes(2);
});
