import { listFiles, type DirectoryEntries, type FileEntry, type WorkspaceTarget } from "./api";
import { FILE_CACHE_MAX_BYTES, FILE_CACHE_MAX_ENTRIES } from "./projectFilesState";

// Build a replacement off-screen. No result is published until every page belongs
// to the same snapshot; an invalidated view must not issue another request.
export async function readDirectoryRange(
  target: WorkspaceTarget, path: string, count: number,
  options: { hide_noise: boolean; refresh: boolean }, current: () => boolean,
): Promise<DirectoryEntries | null> {
  const limit = Math.max(1, Math.min(FILE_CACHE_MAX_ENTRIES, count));
  const entries: FileEntry[] = [];
  const seen = new Set<string>();
  let bytes = 0;
  let snapshot: string | undefined;
  for (let requests = 0; requests < 20 && current(); requests += 1) {
    const size = Math.min(1000, limit - entries.length);
    const page = await listFiles(target, path, entries.length, size, {
      hide_noise: options.hide_noise, refresh: requests === 0 && options.refresh,
      ...(requests > 0 ? { snapshot_id: snapshot } : {}),
    });
    if (!current()) return null;
    if (!page || !Array.isArray(page.entries) || page.entries.length > size
      || (requests > 0 && page.snapshot_id !== snapshot)) throw new Error("Invalid directory snapshot");
    snapshot = page.snapshot_id;
    for (const entry of page.entries) {
      if (typeof entry?.name !== "string" || typeof entry.relative_path !== "string"
        || typeof entry.directory !== "boolean" || typeof entry.openable !== "boolean"
        || seen.has(entry.relative_path)) throw new Error("Invalid directory entry");
      seen.add(entry.relative_path);
      bytes += (entry.name.length + entry.relative_path.length) * 2;
      if (bytes > FILE_CACHE_MAX_BYTES) throw new Error("Directory range exceeds its budget");
      entries.push(entry);
    }
    if (!page.has_more || entries.length >= limit) return { ...page, entries };
    if (!snapshot || !page.entries.length) throw new Error("Directory pagination made no progress");
  }
  if (!current()) return null;
  throw new Error("Directory range exceeds its request budget");
}
