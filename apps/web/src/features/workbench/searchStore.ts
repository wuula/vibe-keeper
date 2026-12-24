import type { TextFileMatches, TextSearchOptions, WorkspaceRoot } from "../workspace/api";

/**
 * ADR0451/ADR0461: state of the left pane's "search & replace in files" view. Lives outside
 * React so the query, glob filters, replacement draft and results survive switching views.
 */
export type SearchRequest = { query: string; options: TextSearchOptions; rootId?: string };
export type SearchRootResult = { root: WorkspaceRoot; files: TextFileMatches[]; truncated: boolean };
export type SearchOutcome = { roots: SearchRootResult[]; rootCount: number; failed: boolean; invalid: boolean };
export type SearchState = {
  query: string;
  replacement: string;
  options: TextSearchOptions;
  rootId?: string;
  filtersOpen: boolean;
  replaceOpen: boolean;
  busy: boolean;
  outcome: SearchOutcome | null;
  searched: SearchRequest | null;
  /** Files (`rootId\nrelative`) whose matches are folded. */
  collapsed: ReadonlySet<string>;
  /** Files (`rootId\nrelative`) temporarily hidden from the current result list. */
  dismissedFiles: ReadonlySet<string>;
  /** Individual matches (`rootId\nrelative\nline:col`) temporarily hidden. */
  dismissedMatches: ReadonlySet<string>;
};
export type SearchRunner = (request: SearchRequest) => Promise<SearchOutcome>;

const norm = (value?: string) => (value ?? "").trim();
const sameRequest = (a: SearchRequest | null, b: SearchRequest | null) => !!a && !!b && a.query === b.query
  && a.options.match_case === b.options.match_case
  && a.options.whole_word === b.options.whole_word
  && a.options.regex === b.options.regex
  && norm(a.options.include_glob) === norm(b.options.include_glob)
  && norm(a.options.exclude_glob) === norm(b.options.exclude_glob)
  && norm(a.options.relative_dir) === norm(b.options.relative_dir)
  && (a.rootId ?? "") === (b.rootId ?? "");

export const searchFileKey = (rootId: string, relative: string) => `${rootId}\n${relative}`;
export const searchMatchKey = (fileKey: string, line: number, column: number) => `${fileKey}\n${line}:${column}`;

/** Visible (non-dismissed) file and match counts in one outcome. */
export function searchSummary(outcome: SearchOutcome, dismissedFiles: ReadonlySet<string> = new Set(), dismissedMatches: ReadonlySet<string> = new Set()) {
  let files = 0, matches = 0;
  for (const root of outcome.roots) {
    for (const file of root.files) {
      const fk = searchFileKey(root.root.id, file.relative_path);
      if (dismissedFiles.has(fk)) continue;
      const visible = file.matches.filter(m => !dismissedMatches.has(searchMatchKey(fk, m.line, m.column))).length;
      if (!visible) continue;
      files += 1;
      matches += visible;
    }
  }
  return { files, matches, truncated: outcome.roots.some(root => root.truncated) };
}

export function createSearchStore(runner: SearchRunner) {
  let state: SearchState = {
    query: "",
    replacement: "",
    options: { match_case: false, whole_word: false, regex: false, include_glob: "", exclude_glob: "", relative_dir: "" },
    filtersOpen: false,
    replaceOpen: false,
    busy: false,
    outcome: null,
    searched: null,
    collapsed: new Set(),
    dismissedFiles: new Set(),
    dismissedMatches: new Set(),
  };
  const listeners = new Set<() => void>();
  let pending: SearchRequest | null = null;
  let current: SearchRequest | null = null;
  let generation = 0;
  const set = (change: Partial<SearchState>) => { state = { ...state, ...change }; for (const listener of listeners) listener(); };
  const drain = async () => {
    while (pending) {
      const request = pending, started = generation;
      pending = null; current = request;
      if (!state.busy) set({ busy: true });
      let outcome: SearchOutcome;
      try { outcome = await runner(request); } catch { outcome = { roots: [], rootCount: 0, failed: true, invalid: false }; }
      current = null;
      if (!pending && started === generation) {
        set({ outcome, searched: request, collapsed: new Set(), dismissedFiles: new Set(), dismissedMatches: new Set() });
      }
    }
    set({ busy: false });
  };
  return {
    get: () => state,
    subscribe: (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    edit: (change: Partial<Pick<SearchState, "query" | "replacement" | "options" | "rootId" | "filtersOpen" | "replaceOpen">>) => set(change),
    scopeFolder: (rootId: string, relativeDir: string) => set({
      rootId,
      filtersOpen: true,
      options: { ...state.options, relative_dir: relativeDir },
    }),
    clearFolderScope: () => set({
      rootId: undefined,
      options: { ...state.options, relative_dir: "" },
    }),
    /** Searches the current query; `force` repeats a search that already ran (Enter). */
    search: (force = false) => {
      const request: SearchRequest = { query: state.query, options: { ...state.options }, rootId: state.rootId };
      if (!request.query) {
        pending = null; generation += 1;
        if (state.outcome || state.searched) {
          set({ outcome: null, searched: null, collapsed: new Set(), dismissedFiles: new Set(), dismissedMatches: new Set() });
        }
        return;
      }
      if (!force && sameRequest(request, pending ?? current ?? state.searched)) return;
      const idle = !pending && !current;
      pending = request;
      if (idle) void drain();
    },
    toggleFile: (key: string) => {
      const collapsed = new Set(state.collapsed);
      if (!collapsed.delete(key)) collapsed.add(key);
      set({ collapsed });
    },
    dismissFile: (key: string) => {
      const dismissedFiles = new Set(state.dismissedFiles);
      dismissedFiles.add(key);
      set({ dismissedFiles });
    },
    dismissMatch: (fileKey: string, line: number, column: number) => {
      const dismissedMatches = new Set(state.dismissedMatches);
      dismissedMatches.add(searchMatchKey(fileKey, line, column));
      set({ dismissedMatches });
    },
  };
}
export type SearchStore = ReturnType<typeof createSearchStore>;
