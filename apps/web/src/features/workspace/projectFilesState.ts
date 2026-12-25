import type { DirectoryEntries, WorkspaceTarget } from "./api";

export const FILE_CACHE_MAX_AGE_MS = 15_000;
export const FILE_CACHE_MAX_ENTRIES = 4000;
export const FILE_CACHE_MAX_BYTES = 2 * 1024 * 1024;
export type CachedDirectory = DirectoryEntries & { readAt: number };

export type FileBrowserState = {
  directories: Map<string, CachedDirectory>;
  expanded: Set<string>;
  selected: string;
  scrollTop: number;
  filter: string;
  rootExpanded: boolean;
};

const states = new Map<string, FileBrowserState>();

export function fileBrowserKey(target: WorkspaceTarget, directory: string) {
  return JSON.stringify(target.kind === "terminal"
    ? [target.kind, target.terminal_id, target.host_generation, directory]
    : target.kind === "root" ? [target.kind, target.root_id, directory]
    : target.kind === "local_file" ? [target.kind, target.directory, directory]
    : [target.kind, target.session_id, target.expected_directory, directory]);
}

// ADR0428: workspace roots keep their own state (at most 32 roots) apart from the 8 most
// recent terminal/session targets; a collapsed root keeps no cached pages.
const rootStates = new Map<string, FileBrowserState>();
/** Several roots are shown together, so none starts out selected. */
export const NO_SELECTION = "\u0000";

export function fileBrowserState(key: string, options: { root?: boolean } = {}): FileBrowserState {
  if (options.root) {
    const state = rootStates.get(key) ?? { directories: new Map(), expanded: new Set(), selected: NO_SELECTION, scrollTop: 0, filter: "", rootExpanded: false };
    rootStates.set(key, state);
    return state;
  }
  const state = states.get(key) ?? { directories: new Map(), expanded: new Set(), selected: "", scrollTop: 0, filter: "", rootExpanded: true };
  states.delete(key);
  states.set(key, state);
  while (states.size > 8) states.delete(states.keys().next().value!);
  return state;
}

/** Drops browser state for roots that are no longer in the workspace. */
export function retainRootStates(keys: Iterable<string>) {
  const keep = new Set(keys);
  for (const key of rootStates.keys()) if (!keep.has(key)) rootStates.delete(key);
}

export function directoryNeedsRefresh(page: CachedDirectory, now = Date.now()) {
  return now < page.readAt || now - page.readAt >= FILE_CACHE_MAX_AGE_MS;
}

export function storeDirectory(state: FileBrowserState, path: string, page: DirectoryEntries, readAt = Date.now()) {
  const directories = new Map(state.directories).set(path, { ...page, readAt });
  const entries = [...directories.values()].flatMap(value => value.entries);
  const bytes = entries.reduce((total, entry) => total + (entry.name.length + entry.relative_path.length) * 2, 0);
  if (directories.size > 32 || entries.length > FILE_CACHE_MAX_ENTRIES || bytes > FILE_CACHE_MAX_BYTES) return false;
  state.directories.set(path, { ...page, readAt });
  return true;
}

export function fullFilePath(directory: string, relative: string) {
  if (!relative) return directory;
  const separator = directory.includes("\\") ? "\\" : "/";
  return `${directory.replace(/[\\/]+$/, "")}${separator}${relative.split("/").join(separator)}`;
}
