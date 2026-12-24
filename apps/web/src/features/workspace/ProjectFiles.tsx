import { useEffect, useId, useLayoutEffect, useReducer, useRef, useState, type DragEvent, type KeyboardEvent, type ReactNode } from "react";
import { copyText, Icon, Notice } from "../../components/ui";
import { translate as t } from "../../i18n";
import { copyEntry, createEntry, deleteEntry, entryNameProblem, moveEntry, renameEntry, FILE_PAGE_SIZE, openFile, openFileWith, pathStamps, revealFile, workspaceErrorCode, WORKSPACE_POLL_MS, WORKSPACE_STAMPS_MAX_PATHS, type EntryKind, type FileEntry, type WorkspaceTarget } from "./api";
import { directoryNeedsRefresh, FILE_CACHE_MAX_ENTRIES, fileBrowserKey, fileBrowserState, fullFilePath, NO_SELECTION, storeDirectory } from "./projectFilesState";
import { WORKSPACE_PATH_DRAG } from "./terminalDrop";
import { readDirectoryRange } from "./projectFilesReader";
import type { GitEntry, GitEntryWrite } from "../git/entryGit";
import { PopupMenu, type PopupMenuAction, type PopupMenuItem } from "./PopupMenu";

export { PopupMenu, type PopupMenuItem };

/**
 * ADR0428: a user-added workspace root. The parent owns filtering, collapse-all and refresh-all;
 * the root starts collapsed and drops its cached pages whenever it is collapsed.
 */
export type WorkspaceRootMode = {
  available: boolean; filter: string; collapseToken: number; refreshToken: number;
  onRemove: () => void; onOpenTerminal: (relativeDirectory: string) => void;
  /** ADR0429: open a file in the built-in viewer; `pinned` false is a replaceable preview tab. */
  onOpenFile: (relative: string) => void;
  /** Expand to, select and scroll to this file (or folder when `expand` is set) when `token` changes. */
  reveal: { path: string; token: number; expand?: boolean } | null;
  /** ADR0440: display name instead of the folder name, and no "remove" for the pinned root. */
  label?: string; pinned?: boolean;
  /** ADR0444: confirm moving an entry to the Trash; the parent knows about unsaved tabs. */
  confirmDelete?: (entry: { relative: string; name: string; directory: boolean }) => Promise<boolean>;
  /** ADR0444: may refuse a rename (unsaved edits) and flush pending scratch writes first. */
  beforeRename?: (relative: string, directory: boolean) => Promise<boolean>;
  onEntryDeleted?: (relative: string, directory: boolean) => void;
  onEntryRenamed?: (from: string, to: string, directory: boolean) => void;
  /** ADR0461 (M12-T07): open search view scoped to this folder. */
  onSearchFolder?: (relativeDirectory: string) => void;
  /** ADR0461 (M12-T13): select file to compare, compare with selected, or compare with clipboard. */
  compareBaseName?: string | null;
  onSelectCompare?: (relative: string, name: string) => void;
  onCompareWithSelected?: (relative: string, name: string) => void;
  onCompareWithClipboard?: (relative: string, name: string) => void;
  /** ADR0466 (M11-T40): IDEA-like Git submenu for entries inside a repository. */
  git?: {
    locate: (relative: string) => Promise<GitEntry | null>;
    diff: (entry: GitEntry) => void;
    history: (entry: GitEntry, directory: boolean) => void;
    annotate: (relative: string) => void;
    write: (entry: GitEntry, kind: GitEntryWrite, item: { relative: string; name: string; directory: boolean }) => void;
  };
};
type Props = { target: WorkspaceTarget; directory: string; root?: WorkspaceRootMode };
type MenuAnchor = { path: string; left: number; top: number; trigger: HTMLElement };
type FileAction = "relative" | "full" | "name" | "open" | "openWith" | "reveal" | "terminal" | "refresh" | "remove" | "view" | "newFile" | "newFolder" | "rename" | "delete" | "searchFolder" | "copyEntry" | "pasteEntry" | "selectCompare" | "compareSelected" | "compareClipboard" | "gitDiff" | "gitHistory" | "gitAnnotate" | "gitStage" | "gitUnstage" | "gitRollback";

const WORKSPACE_TREE_DRAG = "application/x-vibe-tree-entry";
const handledRevealTokens = new Set<number>();
type CopiedTreeEntry = { rootKey: string; relative: string; name: string; directory: boolean };
let copiedTreeEntry: CopiedTreeEntry | null = null;

function copyNameCandidate(name: string, attempt: number): string {
  const dot = name.lastIndexOf(".");
  const suffix = attempt === 1 ? " copy" : ` copy ${attempt}`;
  if (dot > 0) return `${name.slice(0, dot)}${suffix}${name.slice(dot)}`;
  return `${name}${suffix}`;
}

export function ProjectFiles(props: Props) {
  return <FileBrowser key={fileBrowserKey(props.target, props.directory)} {...props} />;
}

const parentPath = (value: string) => value.includes("/") ? value.slice(0, value.lastIndexOf("/")) : "";

function FileBrowser({ target, directory, root }: Props) {
  const [state] = useState(() => fileBrowserState(fileBrowserKey(target, directory), { root: !!root }));
  const [, redraw] = useReducer(value => value + 1, 0);
  const [message, setMessage] = useState("");
  const [filterOpen, setFilterOpen] = useState(!!state.filter);
  const filterId = useId();
  const filterInput = useRef<HTMLInputElement>(null);
  const rootEntry: FileEntry = { name: root?.label ?? (directory.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || directory), relative_path: "", directory: true, openable: false };
  const [menu, setMenu] = useState<MenuAnchor | null>(null);
  // ADR0466: repository of the entry whose menu is open; resolved after the menu opens (cached list).
  const [gitMenu, setGitMenu] = useState<{ path: string; entry: GitEntry | null } | null>(null);
  const menuPath = menu?.path;
  const gitHandlers = useRef(root?.git);
  gitHandlers.current = root?.git;
  useEffect(() => {
    const git = gitHandlers.current;
    if (menuPath === undefined || !git) return;
    let current = true;
    git.locate(menuPath).then(entry => { if (current) setGitMenu({ path: menuPath, entry }); }, () => { if (current) setGitMenu({ path: menuPath, entry: null }); });
    return () => { current = false; };
  }, [menuPath]);
  const [busy, setBusy] = useState(false);
  // ADR0430: an inline name input at the top of the folder that receives the new entry.
  const [creating, setCreating] = useState<{ parent: string; kind: EntryKind; name: string; error: string; busy: boolean } | null>(null);
  const [renaming, setRenaming] = useState<{ path: string; directory: boolean; name: string; error: string; busy: boolean } | null>(null);
  const [dropDir, setDropDir] = useState<string | null>(null);
  const browserKey = fileBrowserKey(target, directory);
  const scroll = useRef<HTMLDivElement>(null);
  const restoreScroll = useRef<number | null>(state.scrollTop);
  const tree = useRef<HTMLDivElement>(null);
  const alive = useRef(false);
  const epoch = useRef(0);
  const pending = useRef(new Set<string>());
  const failures = useRef(new Map<string, number>());
  const opening = useRef(false);
  // Guard against a double-click landing on a neighbouring row after opening a file shifts the tree (e.g. Open Editors above).
  const lastPrimaryOpen = useRef<{ path: string; at: number } | null>(null);
  const latest = useRef(target);
  latest.current = target;
  const stamps = useRef(new Map<string, string | null>());
  const expandedPath = (path: string) => {
    if (path && !state.rootExpanded) return false;
    let current = path;
    while (current) {
      if (!state.expanded.has(current)) return false;
      current = current.includes("/") ? current.slice(0, current.lastIndexOf("/")) : "";
    }
    return true;
  };

  const load = async (path: string, count = FILE_PAGE_SIZE, fresh = false, refreshChildren = false) => {
    if (pending.current.has(path)) return;
    const generation = epoch.current;
    const readAt = Date.now();
    const current = () => alive.current && generation === epoch.current;
    pending.current.add(path); failures.current.delete(path); redraw();
    // ADR0448: the marker taken before reading is this listing's baseline, so a change made while
    // (or right after) it was read is still noticed by the next check.
    const marking = root && latest.current.kind === "root" ? pathStamps(latest.current, [path]).then(result => result.stamps[0] ?? null, () => undefined) : null;
    try {
      const page = await readDirectoryRange(latest.current, path, count, { hide_noise: false, refresh: fresh }, current);
      if (!page || !current()) return;
      const mark = await marking;
      if (mark !== undefined && mark !== null) stamps.current.set(path, mark);
      const { entries } = page;
      if (!storeDirectory(state, path, page, readAt)) {
        setMessage(t("已达到文件树浏览上限，请收起后刷新或使用系统文件管理器。")); return;
      }
      const parent = (value: string) => value.includes("/") ? value.slice(0, value.lastIndexOf("/")) : "";
      const cleared = root ? NO_SELECTION : "";
      if (!page.has_more && state.selected && state.selected !== NO_SELECTION && parent(state.selected) === path && !entries.some(entry => entry.relative_path === state.selected)) state.selected = cleared;
      for (const expanded of state.expanded) {
        if (!page.has_more && parent(expanded) === path && !entries.some(entry => entry.directory && entry.relative_path === expanded)) {
          for (const descendant of state.expanded) if (descendant === expanded || descendant.startsWith(`${expanded}/`)) state.expanded.delete(descendant);
          for (const cached of state.directories.keys()) if (cached === expanded || cached.startsWith(`${expanded}/`)) state.directories.delete(cached);
          if (state.selected.startsWith(`${expanded}/`)) state.selected = cleared;
        }
      }
      for (const entry of entries) {
        if (!entry.directory || !expandedPath(entry.relative_path)) continue;
        const previous = state.directories.get(entry.relative_path);
        if (refreshChildren || !previous) void load(entry.relative_path, Math.max(FILE_PAGE_SIZE, previous?.entries.length ?? 0), fresh, refreshChildren);
      }
    } catch {
      if (current()) failures.current.set(path, count);
    } finally {
      if (alive.current && generation === epoch.current) { pending.current.delete(path); redraw(); }
    }
  };

  const rootAvailable = root?.available ?? true;
  useEffect(() => {
    alive.current = true;
    if (root && (!rootAvailable || !state.rootExpanded)) return () => { alive.current = false; epoch.current += 1; pending.current.clear(); };
    if (!state.directories.has("")) void load("");
    else if ([...state.directories].some(([path, page]) => expandedPath(path) && directoryNeedsRefresh(page))) refresh();
    else for (const page of state.directories.values()) for (const entry of page.entries) {
      if (entry.directory && expandedPath(entry.relative_path) && !state.directories.has(entry.relative_path)) void load(entry.relative_path);
    }
    return () => { alive.current = false; epoch.current += 1; pending.current.clear(); };
  // Re-run only when the state object or root availability changes; `load` reads live refs.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [state, rootAvailable]);
  // ADR0448: while a root is open and the window is visible, its open folders are checked every
  // few seconds by modification time; a folder whose marker changed is re-read in place. Roots only
  // (stamps need a root target); failures wait for the next check.
  useEffect(() => {
    if (!root || !rootAvailable || target.kind !== "root") return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = async () => {
      if (!document.hidden && state.rootExpanded && !pending.current.size) {
        const paths = [...state.directories.keys()].filter(path => expandedPath(path)).slice(0, WORKSPACE_STAMPS_MAX_PATHS);
        const generation = epoch.current;
        try {
          const result = paths.length ? await pathStamps(latest.current, paths) : null;
          if (result && !stopped && generation === epoch.current) paths.forEach((path, index) => {
            const stamp = result.stamps[index] ?? null;
            const known = stamps.current.get(path);
            stamps.current.set(path, stamp);
            // A vanished folder is handled by its parent's re-read.
            if (known !== undefined && stamp !== null && known !== stamp) void load(path, Math.max(FILE_PAGE_SIZE, state.directories.get(path)?.entries.length ?? 0), true);
          });
        } catch { /* the next check retries; "刷新" stays available */ }
      }
      if (!stopped) timer = setTimeout(() => void tick(), WORKSPACE_POLL_MS);
    };
    timer = setTimeout(() => void tick(), WORKSPACE_POLL_MS);
    return () => { stopped = true; clearTimeout(timer); };
  // `load` and `expandedPath` read live refs and state.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [state, rootAvailable]);
  // Collapsing a root (one row or "collapse all") keeps no cached pages, so memory follows
  // only the roots that are open.
  const forgetPages = () => {
    epoch.current += 1; pending.current.clear(); failures.current.clear();
    state.directories.clear();
  };
  const collapseToken = root?.collapseToken ?? 0;
  const seenCollapse = useRef(collapseToken);
  useEffect(() => {
    if (seenCollapse.current === collapseToken) return;
    seenCollapse.current = collapseToken;
    state.rootExpanded = false; state.expanded.clear(); state.selected = NO_SELECTION; state.scrollTop = 0;
    forgetPages(); setMenu(null); setMessage(""); redraw();
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [collapseToken]);
  const refreshToken = root?.refreshToken ?? 0;
  const seenRefresh = useRef(refreshToken);
  useEffect(() => {
    if (seenRefresh.current === refreshToken) return;
    seenRefresh.current = refreshToken;
    if (rootAvailable && state.rootExpanded) refresh();
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshToken]);
  // ADR0429/ADR0547 "reveal current file / directory": open the root and every parent (plus the
  // target itself when revealing a folder), then select once its row exists. The 32-directory budget applies.
  const revealPath = root?.reveal?.path ?? null;
  const revealExpand = root?.reveal?.expand === true;
  const revealToken = root?.reveal?.token ?? 0;
  const pendingReveal = useRef<string | null>(null);
  const seenReveal = useRef(0);
  useEffect(() => {
    if (!revealToken || seenReveal.current === revealToken || handledRevealTokens.has(revealToken)) return;
    seenReveal.current = revealToken;
    handledRevealTokens.add(revealToken);
    if (handledRevealTokens.size > 128) handledRevealTokens.clear();
    if (revealPath === null || !rootAvailable) return;
    const toExpand: string[] = [];
    for (let path = parentPath(revealPath); path; path = parentPath(path)) toExpand.unshift(path);
    if (revealExpand && revealPath) toExpand.push(revealPath);
    if ([...new Set([...state.expanded, ...toExpand])].length > 32) { setMessage(t("已达到文件树浏览上限，请收起后刷新或使用系统文件管理器。")); return; }
    for (const path of toExpand) state.expanded.add(path);
    state.selected = revealPath; pendingReveal.current = revealPath;
    if (!state.rootExpanded) { state.rootExpanded = true; }
    if (!state.directories.has("")) void load("");
    else for (const path of toExpand) if (!state.directories.has(path)) void load(path);
    redraw();
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [revealToken]);
  useLayoutEffect(() => {
    const path = pendingReveal.current;
    if (path === null) return;
    const row = Array.from(tree.current?.querySelectorAll<HTMLElement>('[role="treeitem"]') ?? []).find(element => element.dataset.filePath === path);
    if (!row) return;
    pendingReveal.current = null;
    row.scrollIntoView({ block: "nearest" });
    row.focus({ preventScroll: true });
  });
  useLayoutEffect(() => {
    if (restoreScroll.current !== null && scroll.current && !pending.current.size) {
      scroll.current.scrollTop = restoreScroll.current;
      state.scrollTop = scroll.current.scrollTop;
      restoreScroll.current = null;
    }
  });

  useLayoutEffect(() => { if (filterOpen) filterInput.current?.focus(); }, [filterOpen]);

  const refresh = () => {
    restoreScroll.current = state.scrollTop;
    epoch.current += 1;
    pending.current.clear(); failures.current.clear();
    for (const path of state.directories.keys()) if (!expandedPath(path)) state.directories.delete(path);
    setMenu(null); setMessage("");
    void load("", Math.max(FILE_PAGE_SIZE, state.directories.get("")?.entries.length ?? 0), true, true);
  };
  const select = (path: string, focus = false) => {
    state.selected = path; setMenu(null); setMessage(""); redraw();
    if (focus) Array.from(tree.current?.querySelectorAll<HTMLElement>('[role="treeitem"]') ?? []).find(element => element.dataset.filePath === path)?.focus();
  };
  const showMenu = (path: string, trigger: HTMLElement, point?: { left: number; top: number }) => {
    const rect = trigger.getBoundingClientRect();
    select(path);
    setMenu({ path, trigger, ...(point ?? { left: rect.left, top: rect.bottom }) });
  };
  const closeMenu = (restoreFocus = true) => {
    setMenu(null);
    if (restoreFocus) Array.from(tree.current?.querySelectorAll<HTMLElement>('[role="treeitem"]') ?? [])
      .find(element => element.dataset.filePath === state.selected)?.focus({ preventScroll: true });
  };
  const toggle = (entry: FileEntry) => {
    if (entry.relative_path === "") {
      if (!rootAvailable) return;
      state.rootExpanded = !state.rootExpanded;
      if (!state.rootExpanded && root) { forgetPages(); setMessage(""); }
      if (state.rootExpanded) {
        const page = state.directories.get("");
        if (!page) void load("");
        else if ([...state.directories].some(([path, cached]) => expandedPath(path) && directoryNeedsRefresh(cached))) refresh();
        else for (const cached of state.directories.values()) for (const child of cached.entries) {
          if (child.directory && expandedPath(child.relative_path) && !state.directories.has(child.relative_path)) void load(child.relative_path);
        }
      }
      redraw(); return;
    }
    if (state.expanded.has(entry.relative_path)) state.expanded.delete(entry.relative_path);
    else {
      if (state.expanded.size >= 32) { setMessage(t("已达到文件树浏览上限，请收起后刷新或使用系统文件管理器。")); return; }
      state.expanded.add(entry.relative_path);
      const previous = state.directories.get(entry.relative_path);
      if (!previous || directoryNeedsRefresh(previous)) void load(entry.relative_path, Math.max(FILE_PAGE_SIZE, previous?.entries.length ?? 0), !!previous, !!previous);
    }
    redraw();
  };
  const operate = async (entry: FileEntry, operation: "open" | "openWith" | "reveal") => {
    if (opening.current || (operation !== "reveal" && !entry.openable)) return;
    opening.current = true; setBusy(true); setMenu(null); setMessage(operation === "openWith" ? t("请在系统窗口中选择打开应用。") : "");
    try {
      const result: { accepted: boolean; cancelled?: boolean } = await (operation === "openWith" ? openFileWith : operation === "open" ? openFile : revealFile)(latest.current, entry.relative_path);
      if (result?.cancelled && !result.accepted) {
        if (alive.current) setMessage(t("已取消打开方式。"));
        return;
      }
      if (!result?.accepted) throw new Error();
      if (alive.current) setMessage("");
    } catch {
      if (alive.current) setMessage(t("系统操作未确认，请先核对系统；不会自动重试。"));
    } finally {
      opening.current = false;
      if (alive.current) setBusy(false);
    }
  };

  const query = (root ? root.filter : state.filter).trim().toLocaleLowerCase();
  const loaded = [...state.directories.values()].flatMap(page => page.entries);
  const matching = new Set<string>();
  if (query) for (const entry of loaded) {
    if (!entry.relative_path.toLocaleLowerCase().includes(query)) continue;
    let path = entry.relative_path;
    while (path) { matching.add(path); path = path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : ""; }
  }
  const visible: FileEntry[] = [rootEntry];
  const collect = (path: string) => {
    for (const entry of state.directories.get(path)?.entries ?? []) {
      if (query && !matching.has(entry.relative_path)) continue;
      visible.push(entry);
      if (entry.directory && (query || state.expanded.has(entry.relative_path))) collect(entry.relative_path);
    }
  };
  if (state.rootExpanded || query) collect("");
  const tabPath = visible.some(entry => entry.relative_path === state.selected) ? state.selected : visible[0]?.relative_path;
  const menuEntry = menu?.path === "" && root ? rootEntry : loaded.find(entry => entry.relative_path === menu?.path);
  const keydown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!(event.target instanceof HTMLElement) || event.target.getAttribute("role") !== "treeitem") return;
    const index = visible.findIndex(entry => entry.relative_path === (event.target as HTMLElement).dataset.filePath);
    const entry = visible[index];
    if (!entry) return;
    if (root && entry.relative_path !== "") {
      if (event.key === "F2" && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey) {
        event.preventDefault(); event.stopPropagation();
        setRenaming({ path: entry.relative_path, directory: entry.directory, name: entry.name, error: "", busy: false });
        return;
      }
      const trash = (event.key === "Backspace" && event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey)
        || (event.key === "Delete" && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey);
      if (trash) {
        event.preventDefault(); event.stopPropagation();
        void removeEntry(entry);
        return;
      }
    }
    if (!["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Home", "End", "Enter", " ", "F10", "ContextMenu"].includes(event.key) || (event.key === "F10" && !event.shiftKey)) return;
    event.preventDefault(); event.stopPropagation();
    if (event.key === "ArrowDown") select(visible[Math.min(index + 1, visible.length - 1)].relative_path, true);
    if (event.key === "ArrowUp") select(visible[Math.max(index - 1, 0)].relative_path, true);
    if (event.key === "Home") select(visible[0].relative_path, true);
    if (event.key === "End") select(visible[visible.length - 1].relative_path, true);
    if (event.key === "ArrowRight" && entry.directory) {
      if (!(entry.relative_path === "" ? state.rootExpanded : state.expanded.has(entry.relative_path)) && !query) toggle(entry);
      else if (visible[index + 1] && (entry.relative_path === "" || visible[index + 1].relative_path.startsWith(`${entry.relative_path}/`))) select(visible[index + 1].relative_path, true);
    }
    if (event.key === "ArrowLeft") {
      if (entry.directory && (entry.relative_path === "" ? state.rootExpanded : state.expanded.has(entry.relative_path)) && !query) toggle(entry);
      else if (entry.relative_path) select(entry.relative_path.includes("/") ? entry.relative_path.slice(0, entry.relative_path.lastIndexOf("/")) : "", true);
    }
    if (event.key === " ") select(entry.relative_path);
    if (event.key === "Enter") { if (entry.directory) toggle(entry); else if (root) root.onOpenFile(entry.relative_path); else void operate(entry, "open"); }
    if ((event.key === "F10" || event.key === "ContextMenu") && (entry.relative_path || root)) showMenu(entry.relative_path, event.target as HTMLElement);
  };
  // ADR0450/ADR0461: workspace rows drag into the terminal (quoted path) or onto another folder to move.
  const moveEntryTo = async (sourceRelative: string, destinationDir: string, directoryEntry: boolean) => {
    if (!root || busy || !sourceRelative) return;
    if (parentPath(sourceRelative) === destinationDir) return;
    if (directoryEntry && (destinationDir === sourceRelative || destinationDir.startsWith(`${sourceRelative}/`))) {
      setMessage(t("不能将文件夹移动到自身子目录中。"));
      return;
    }
    if (!await root.beforeRename?.(sourceRelative, directoryEntry) && root.beforeRename) return;
    setBusy(true); setMessage("");
    try {
      const result = await moveEntry(latest.current, sourceRelative, destinationDir);
      if (!alive.current) return;
      dropBelow(sourceRelative);
      state.selected = result.relative_path;
      root.onEntryRenamed?.(sourceRelative, result.relative_path, directoryEntry);
      reloadParent(sourceRelative);
      if (parentPath(sourceRelative) !== destinationDir) {
        void load(destinationDir, Math.max(FILE_PAGE_SIZE, state.directories.get(destinationDir)?.entries.length ?? 0), true, true);
      }
    } catch (error) {
      if (!alive.current) return;
      const code = workspaceErrorCode(error);
      setMessage(code === "conflict" ? t("目标目录已存在同名文件或文件夹。") : t("移动失败，请刷新后重试。"));
    } finally { if (alive.current) setBusy(false); }
  };
  const pasteEntryTo = async (destinationDir: string) => {
    if (!root || busy || !copiedTreeEntry || copiedTreeEntry.rootKey !== browserKey) return;
    setBusy(true); setMessage("");
    try {
      let attempt = 0;
      let pasted: { relative_path: string } | null = null;
      while (attempt < 10) {
        const candidateName = attempt === 0 && parentPath(copiedTreeEntry.relative) !== destinationDir
          ? copiedTreeEntry.name
          : copyNameCandidate(copiedTreeEntry.name, attempt === 0 ? 1 : attempt);
        try {
          pasted = await copyEntry(latest.current, copiedTreeEntry.relative, destinationDir, candidateName);
          break;
        } catch (error) {
          if (workspaceErrorCode(error) === "conflict") { attempt += 1; continue; }
          throw error;
        }
      }
      if (!alive.current) return;
      if (!pasted) { setMessage(t("目标目录已存在同名文件或文件夹。")); return; }
      state.selected = pasted.relative_path;
      void load(destinationDir, Math.max(FILE_PAGE_SIZE, state.directories.get(destinationDir)?.entries.length ?? 0), true, true);
    } catch {
      if (alive.current) setMessage(t("复制失败，请刷新后重试。"));
    } finally { if (alive.current) setBusy(false); }
  };
  const dragPath = (relative: string, isDirectory = false) => root ? {
    draggable: renaming?.path !== relative,
    onDragStart: (event: DragEvent<HTMLDivElement>) => {
      const path = fullFilePath(directory, relative);
      event.dataTransfer.setData(WORKSPACE_PATH_DRAG, path);
      event.dataTransfer.setData("text/plain", path);
      if (relative) event.dataTransfer.setData(WORKSPACE_TREE_DRAG, JSON.stringify({ rootKey: browserKey, relative, directory: isDirectory }));
      event.dataTransfer.effectAllowed = relative ? "copyMove" : "copy";
    },
    ...(isDirectory ? {
      onDragOver: (event: DragEvent<HTMLDivElement>) => {
        if (!event.dataTransfer.types.includes(WORKSPACE_TREE_DRAG)) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = "move";
        if (dropDir !== relative) setDropDir(relative);
      },
      onDragLeave: () => { if (dropDir === relative) setDropDir(null); },
      onDrop: (event: DragEvent<HTMLDivElement>) => {
        if (!event.dataTransfer.types.includes(WORKSPACE_TREE_DRAG)) return;
        event.preventDefault(); event.stopPropagation();
        setDropDir(null);
        try {
          const payload = JSON.parse(event.dataTransfer.getData(WORKSPACE_TREE_DRAG)) as { rootKey: string; relative: string; directory: boolean };
          if (payload.rootKey === browserKey && payload.relative) void moveEntryTo(payload.relative, relative, payload.directory);
        } catch { /* ignore malformed drag */ }
      },
    } : {}),
  } : {};
  const renderDirectory = (path: string, level: number): ReactNode => {
    const page = state.directories.get(path);
    return <div role="none" key={path}>
      {createInput(path, level)}
      {page?.entries.map(entry => {
        if (query && !matching.has(entry.relative_path)) return null;
        const expanded = entry.directory && (query ? state.directories.has(entry.relative_path) : state.expanded.has(entry.relative_path));
        return <div role="none" key={entry.relative_path}>
          <div role="treeitem" aria-label={entry.name} aria-level={level} aria-expanded={entry.directory ? !!expanded : undefined} aria-selected={state.selected === entry.relative_path}
            tabIndex={entry.relative_path === tabPath ? 0 : -1}
            className={`project-file-row${entry.directory && dropDir === entry.relative_path ? " drop-target" : ""}`} data-file-path={entry.relative_path} style={{ paddingInlineStart: `${7 + (level - 1) * 16}px` }}
            title={entry.relative_path} {...dragPath(entry.relative_path, entry.directory)} onFocus={() => { state.selected = entry.relative_path; redraw(); }}
            onClick={event => {
              const shiftedSecondClick = event.detail >= 2 && lastPrimaryOpen.current && lastPrimaryOpen.current.path !== entry.relative_path && Date.now() - lastPrimaryOpen.current.at < 500;
              if (shiftedSecondClick) return;
              select(entry.relative_path);
              if (entry.directory && event.detail < 2) toggle(entry);
              if (!entry.directory && root && event.detail < 2) { lastPrimaryOpen.current = { path: entry.relative_path, at: Date.now() }; root.onOpenFile(entry.relative_path); }
            }}
            onDoubleClick={() => {
              if (entry.directory) return;
              if (root) {
                if (lastPrimaryOpen.current && lastPrimaryOpen.current.path !== entry.relative_path && Date.now() - lastPrimaryOpen.current.at < 500) return;
                root.onOpenFile(entry.relative_path);
              } else void operate(entry, "open");
            }}
            onContextMenu={event => { event.preventDefault(); showMenu(entry.relative_path, event.currentTarget, { left: event.clientX, top: event.clientY }); }}>
            <span className="project-file-disclosure" aria-hidden="true">{entry.directory ? <Icon name="chevron" /> : null}</span>
            <Icon name={entry.directory ? "folder" : "file"} />{renaming?.path === entry.relative_path ? renameInput(entry) : <span className="project-file-name">{entry.name}</span>}
          </div>
          {expanded ? renderDirectory(entry.relative_path, level + 1) : null}
        </div>;
      })}
      {pending.current.has(path) ? <p className="field-hint" role="status">{t("正在读取目录…")}</p> : null}
      {failures.current.has(path) ? <Notice tone="warning">{t("目录读取失败，已保留原列表。可重试此目录，或在系统文件管理器中查看。")}<button type="button" className="text-button retry-link" onClick={() => void load(path, failures.current.get(path), true, true)}><Icon name="refresh" />{t("重试")}</button></Notice> : null}
      {page?.has_more && !query ? <button type="button" className="text-button project-file-more" disabled={pending.current.has(path)} onClick={() => {
        if (page.entries.length >= FILE_CACHE_MAX_ENTRIES) setMessage(t("已达到文件树浏览上限，请收起后刷新或使用系统文件管理器。"));
        else void load(path, Math.min(FILE_CACHE_MAX_ENTRIES, page.entries.length + FILE_PAGE_SIZE), true);
      }}>{pending.current.has(path) ? t("正在加载更多…") : t("加载更多")}</button> : null}
    </div>;
  };

  const beginCreate = (parent: string, kind: EntryKind) => {
    if (!root || !rootAvailable) return;
    if (parent === "") { if (!state.rootExpanded) toggle(rootEntry); }
    else if (!state.expanded.has(parent)) {
      const entry = loaded.find(row => row.relative_path === parent);
      if (entry) toggle(entry);
    }
    setCreating({ parent, kind, name: "", error: "", busy: false });
  };
  const createProblem = (problem: string) => problem === "reserved" ? t("该名称在 Windows 上被保留，请换一个名称。")
    : problem === "character" ? t("名称不能包含 / \\ : * ? \" < > | 或控制字符。")
    : problem === "edge" ? t("名称不能以空格开头，也不能以空格或点结尾。")
    : t("请输入 1–255 字节的名称，且不能是 . 或 ..。");
  const submitCreate = async () => {
    if (!creating || creating.busy) return;
    const name = creating.name;
    const problem = entryNameProblem(name);
    if (problem) { setCreating({ ...creating, error: createProblem(problem) }); return; }
    const { parent, kind } = creating;
    setCreating({ ...creating, busy: true, error: "" });
    try {
      const created = await createEntry(latest.current, parent, name, kind);
      if (!alive.current) return;
      setCreating(null);
      state.selected = created.relative_path; pendingReveal.current = created.relative_path;
      const page = state.directories.get(parent);
      void load(parent, Math.max(FILE_PAGE_SIZE, (page?.entries.length ?? 0) + 1), true);
      if (kind === "file") root?.onOpenFile(created.relative_path);
    } catch (error) {
      if (!alive.current) return;
      const code = workspaceErrorCode(error);
      const message = code === "conflict" ? t("已存在同名文件或文件夹。")
        : code === "invalid_request" ? t("名称不可用，请换一个名称。")
        : code === "stale_target" ? t("目录已变化，请刷新工作空间后重试。")
        : t("新建结果未确认，请刷新后核对；不会自动重试。");
      setCreating(current => current && { ...current, busy: false, error: message });
    }
  };
  const createInput = (path: string, level: number) => creating?.parent === path ? <div role="none" className="project-file-create" style={{ paddingInlineStart: `${7 + (level - 1) * 16}px` }}>
    <Icon name={creating.kind === "file" ? "file" : "folder"} />
    <input autoFocus maxLength={255} aria-label={creating.kind === "file" ? t("新文件名称") : t("新文件夹名称")} aria-invalid={!!creating.error} value={creating.name} disabled={creating.busy}
      onChange={event => setCreating({ ...creating, name: event.target.value, error: "" })}
      onKeyDown={event => {
        event.stopPropagation();
        if (event.key === "Enter") { event.preventDefault(); void submitCreate(); }
        if (event.key === "Escape") { event.preventDefault(); setCreating(null); select(path, true); }
      }}
      onBlur={() => { if (!creating.busy && !creating.error) setCreating(null); }} />
    {creating.error ? <p className="project-file-create-error" role="alert">{creating.error}</p> : null}
  </div> : null;
  // ADR0444: forget tree state below a path that was deleted or renamed, then re-read its folder.
  const dropBelow = (path: string) => {
    for (const expanded of [...state.expanded]) if (expanded === path || expanded.startsWith(`${path}/`)) state.expanded.delete(expanded);
    for (const cached of [...state.directories.keys()]) if (cached === path || cached.startsWith(`${path}/`)) state.directories.delete(cached);
  };
  const reloadParent = (path: string) => {
    const parent = parentPath(path);
    void load(parent, Math.max(FILE_PAGE_SIZE, state.directories.get(parent)?.entries.length ?? 0), true, true);
  };
  const removeEntry = async (entry: FileEntry) => {
    if (!root || busy) return;
    if (!await root.confirmDelete?.({ relative: entry.relative_path, name: entry.name, directory: entry.directory })) return;
    setBusy(true); setMessage("");
    try {
      await deleteEntry(latest.current, entry.relative_path);
      if (!alive.current) return;
      dropBelow(entry.relative_path);
      state.selected = parentPath(entry.relative_path);
      root.onEntryDeleted?.(entry.relative_path, entry.directory);
      reloadParent(entry.relative_path);
    } catch (error) {
      if (!alive.current) return;
      const code = workspaceErrorCode(error);
      setMessage(code === "stale_target" || code === "capability_unavailable" ? t("删除失败：文件可能已被移动或删除，请刷新后重试。") : t("删除结果未确认，请刷新后核对；不会自动重试。"));
      reloadParent(entry.relative_path);
    } finally { if (alive.current) setBusy(false); }
  };
  const submitRename = async () => {
    if (!renaming || renaming.busy || !root) return;
    const { path, directory, name } = renaming;
    if (name === path.split("/").pop()) { setRenaming(null); select(path, true); return; }
    const problem = entryNameProblem(name);
    if (problem) { setRenaming({ ...renaming, error: createProblem(problem) }); return; }
    setRenaming({ ...renaming, busy: true, error: "" });
    if (!await root.beforeRename?.(path, directory) && root.beforeRename) { if (alive.current) setRenaming(current => current && { ...current, busy: false }); return; }
    try {
      const result = await renameEntry(latest.current, path, name);
      if (!alive.current) return;
      setRenaming(null);
      dropBelow(path);
      state.selected = result.relative_path; pendingReveal.current = result.relative_path;
      root.onEntryRenamed?.(path, result.relative_path, directory);
      reloadParent(path);
    } catch (error) {
      if (!alive.current) return;
      const code = workspaceErrorCode(error);
      const message = code === "conflict" ? t("已存在同名文件或文件夹。")
        : code === "invalid_request" ? t("名称不可用，请换一个名称。")
        : code === "stale_target" || code === "capability_unavailable" ? t("文件可能已被移动或删除，请刷新后重试。")
        : t("重命名结果未确认，请刷新后核对；不会自动重试。");
      setRenaming(current => current && { ...current, busy: false, error: message });
    }
  };
  const renameInput = (entry: FileEntry) => renaming && <span className="project-file-rename" onClick={event => event.stopPropagation()} onDoubleClick={event => event.stopPropagation()}>
    {/* Read-only (not disabled) while saving, so focus stays and Esc still cancels after an error. */}
    <input autoFocus maxLength={255} aria-label={t("重命名「{name}」", { name: entry.name })} aria-invalid={!!renaming.error} aria-busy={renaming.busy} value={renaming.name} readOnly={renaming.busy}
      onFocus={event => { const dot = entry.directory ? -1 : event.currentTarget.value.lastIndexOf("."); event.currentTarget.setSelectionRange(0, dot > 0 ? dot : event.currentTarget.value.length); }}
      onChange={event => setRenaming({ ...renaming, name: event.target.value, error: "" })}
      onKeyDown={event => {
        event.stopPropagation();
        if (event.key === "Enter") { event.preventDefault(); void submitRename(); }
        if (event.key === "Escape") { event.preventDefault(); setRenaming(null); select(entry.relative_path, true); }
      }}
      onBlur={() => { if (!renaming.busy) setRenaming(null); }} />
    {renaming.error ? <span className="project-file-create-error" role="alert">{renaming.error}</span> : null}
  </span>;
  const act = (action: FileAction) => {
    if (!menuEntry) return;
    closeMenu();
    if (action === "relative" || action === "full" || action === "name") {
      void copyText(action === "relative" ? menuEntry.relative_path : action === "name" ? menuEntry.name : fullFilePath(directory, menuEntry.relative_path), value => { if (alive.current) setMessage(value); });
    } else if (action === "terminal") root?.onOpenTerminal(menuEntry.directory ? menuEntry.relative_path : parentPath(menuEntry.relative_path));
    else if (action === "refresh") { if (root && !state.rootExpanded) toggle(rootEntry); else refresh(); }
    else if (action === "remove") root?.onRemove();
    else if (action === "view") root?.onOpenFile(menuEntry.relative_path);
    else if (action === "newFile" || action === "newFolder") beginCreate(menuEntry.relative_path, action === "newFile" ? "file" : "directory");
    else if (action === "rename") setRenaming({ path: menuEntry.relative_path, directory: menuEntry.directory, name: menuEntry.name, error: "", busy: false });
    else if (action === "delete") void removeEntry(menuEntry);
    else if (action === "searchFolder") root?.onSearchFolder?.(menuEntry.relative_path);
    else if (action === "copyEntry") { copiedTreeEntry = { rootKey: browserKey, relative: menuEntry.relative_path, name: menuEntry.name, directory: menuEntry.directory }; setMessage(t("已复制「{name}」，可在目录右键粘贴。", { name: menuEntry.name })); }
    else if (action === "pasteEntry") void pasteEntryTo(menuEntry.directory ? menuEntry.relative_path : parentPath(menuEntry.relative_path));
    else if (action === "selectCompare") root?.onSelectCompare?.(menuEntry.relative_path, menuEntry.name);
    else if (action === "compareSelected") root?.onCompareWithSelected?.(menuEntry.relative_path, menuEntry.name);
    else if (action === "compareClipboard") root?.onCompareWithClipboard?.(menuEntry.relative_path, menuEntry.name);
    else if (action === "gitDiff" || action === "gitHistory" || action === "gitAnnotate" || action === "gitStage" || action === "gitUnstage" || action === "gitRollback") {
      const entry = gitMenu?.path === menuEntry.relative_path ? gitMenu.entry : null;
      const git = root?.git;
      if (!entry || !git) return;
      const item = { relative: menuEntry.relative_path, name: menuEntry.name, directory: menuEntry.directory };
      if (action === "gitDiff") git.diff(entry);
      else if (action === "gitHistory") git.history(entry, menuEntry.directory);
      else if (action === "gitAnnotate") git.annotate(menuEntry.relative_path);
      else git.write(entry, action === "gitStage" ? "stage" : action === "gitUnstage" ? "unstage" : "rollback", item);
    }
    else void operate(menuEntry, action);
  };
  const rootLabel = root && !rootAvailable ? t("{name}（目录不可用）", { name: rootEntry.name }) : rootEntry.name;
  return <section className={`project-files${root ? " workspace-root" : ""}`} aria-label={root ? t("工作空间根目录「{name}」", { name: rootEntry.name }) : t("项目目录")} onKeyDown={event => {
    if (event.key === "Escape" && menu) { event.preventDefault(); event.stopPropagation(); closeMenu(); }
  }}>
    {root ? null : <><div className="project-file-tools">
      <button type="button" className="icon-button" aria-label={t("筛选文件")} title={t("筛选文件")} aria-expanded={filterOpen} aria-controls={filterOpen ? filterId : undefined} onClick={() => {
        setMenu(null);
        if (filterOpen) { state.filter = ""; setFilterOpen(false); }
        else setFilterOpen(true);
      }}><Icon name="filter" /></button>
      <button type="button" className="icon-button" aria-label={t("刷新文件树")} title={t("刷新文件树")} onClick={() => refresh()}><Icon name="refresh" /></button>
    </div>
    {filterOpen ? <input ref={filterInput} id={filterId} className="project-file-filter" type="search" maxLength={256} aria-label={t("过滤已加载文件")} placeholder={t("过滤已加载文件")} value={state.filter} onChange={event => { state.filter = event.target.value; setMenu(null); redraw(); }} /> : null}</>}
    {menuEntry && menu ? <FileMenu key={menuEntry.relative_path} entry={menuEntry} anchor={menu} busy={busy} pinned={!!root?.pinned} canPaste={copiedTreeEntry?.rootKey === browserKey} compareBaseName={root?.compareBaseName} hasCompare={!!root?.onSelectCompare} inRepo={!!root?.git && gitMenu?.path === menuEntry.relative_path && !!gitMenu.entry} mode={!root ? "project" : menuEntry.relative_path === "" ? (rootAvailable ? "root" : "unavailable-root") : "child"} onClose={closeMenu} onAction={act} /> : null}
    <div className="project-file-scroll" ref={scroll} onScroll={event => { if (restoreScroll.current === null) state.scrollTop = event.currentTarget.scrollTop; }}>
      <div role="tree" aria-label={t("项目文件树")} ref={tree} onKeyDown={keydown}>
        <div role="treeitem" aria-label={rootLabel} aria-level={1} aria-expanded={rootAvailable ? !!query || state.rootExpanded : undefined} aria-selected={state.selected === ""} tabIndex={tabPath === "" ? 0 : -1}
          className={`project-file-row project-file-root${root ? " workspace-root-row" : ""}${rootAvailable ? "" : " unavailable"}${dropDir === "" ? " drop-target" : ""}`} data-file-path="" title={directory} {...(rootAvailable ? dragPath("", true) : {})}
          onFocus={() => { state.selected = ""; redraw(); }} onClick={event => { select(""); if (event.detail < 2) toggle(rootEntry); }}
          onContextMenu={root ? event => { event.preventDefault(); showMenu("", event.currentTarget, { left: event.clientX, top: event.clientY }); } : undefined}>
          <span className="project-file-disclosure" aria-hidden="true">{rootAvailable ? <Icon name="chevron" /> : null}</span><Icon name={root ? "folder-root" : "folder"} /><span className="project-file-name">{rootEntry.name}</span>
          {root && !rootAvailable ? <span className="workspace-root-state">{t("目录不可用")}</span> : null}
        </div>
        {state.rootExpanded || query ? renderDirectory("", 2) : null}
      </div>
      {visible.length === 1 && rootAvailable && (state.rootExpanded || (query && !root)) && !pending.current.size && !failures.current.size ? <p className="field-hint">{query ? t("已加载条目中没有匹配项。") : t("目录为空或没有可显示的文件。")}</p> : null}
    </div>
    {message ? <p className="field-hint" role="status">{message}</p> : null}
  </section>;
}

type MenuMode = "project" | "root" | "unavailable-root" | "child";

function FileMenu({ entry, anchor, busy, mode, pinned, canPaste, compareBaseName, hasCompare, inRepo = false, onAction, onClose }: { entry: FileEntry; anchor: MenuAnchor; busy: boolean; mode: MenuMode; pinned: boolean; canPaste?: boolean; compareBaseName?: string | null; hasCompare?: boolean; inRepo?: boolean; onAction: (action: FileAction) => void; onClose: (restoreFocus?: boolean) => void }) {
  const item = (label: string, action: FileAction, disabled = false): PopupMenuAction => ({ label, disabled, onSelect: () => onAction(action) });
  const create = [item(t("新建文件"), "newFile"), item(t("新建文件夹"), "newFolder"), ...(canPaste ? [item(t("粘贴"), "pasteEntry", busy)] : [])];
  const compareItems = !entry.directory && mode === "child" && hasCompare ? [
    item(t("选择以进行比较"), "selectCompare"),
    ...(compareBaseName ? [item(t("与「{name}」比较", { name: compareBaseName }), "compareSelected")] : []),
    item(t("与剪贴板比较"), "compareClipboard"),
  ] : [];
  const file = !entry.directory ? [...(mode === "child" ? [item(t("内置查看"), "view", !entry.openable)] : []), ...compareItems, item(t("用默认应用打开"), "open", !entry.openable || busy), item(t("打开方式…"), "openWith", !entry.openable || busy)] : [];
  // ADR0466: IDEA-like Git submenu; every write is undoable from the Git view's operation log.
  const gitItems: PopupMenuItem[] = [
    ...(entry.directory ? [] : [item(t("显示差异"), "gitDiff"), item(t("注解（Blame）"), "gitAnnotate")]),
    item(entry.directory ? t("显示目录历史") : t("显示文件历史"), "gitHistory"), "separator",
    item(t("添加到暂存区"), "gitStage", busy), item(t("从暂存区移除"), "gitUnstage", busy), "separator",
    { ...item(t("回滚改动…"), "gitRollback", busy), danger: true },
  ];
  const git: PopupMenuItem[] = inRepo && (mode === "root" || mode === "child") ? ["separator", { label: "Git", onSelect: () => {}, submenu: gitItems }] : [];
  const items: PopupMenuItem[] = mode === "project" ? [
    item(t("复制相对路径"), "relative"), item(t("复制完整路径"), "full"), ...file, item(t("在系统文件管理器中显示"), "reveal", busy),
  ] : mode === "unavailable-root" ? [
    item(t("复制完整路径"), "full"), item(t("复制名称"), "name"), ...(pinned ? [] : ["separator" as const, { ...item(t("从工作空间移除"), "remove"), danger: true }]),
  ] : mode === "root" ? [
    item(t("在系统文件管理器中显示"), "reveal", busy), item(t("复制完整路径"), "full"), item(t("复制名称"), "name"), "separator",
    ...create, ...(pinned ? [] : [item(t("在此文件夹中搜索"), "searchFolder")]), item(t("在终端中打开"), "terminal"), item(t("刷新"), "refresh"), ...git, ...(pinned ? [] : ["separator" as const, { ...item(t("从工作空间移除"), "remove"), danger: true }]),
  ] : [
    ...file, ...(file.length ? ["separator" as const] : []),
    item(t("在系统文件管理器中显示"), "reveal", busy), item(t("复制完整路径"), "full"), item(t("复制相对路径"), "relative"), item(t("复制名称"), "name"), "separator",
    ...(entry.directory ? [...create, ...(pinned ? [] : [item(t("在此文件夹中搜索"), "searchFolder")])] : canPaste ? [item(t("粘贴"), "pasteEntry", busy)] : []), item(t("在终端中打开"), "terminal"), ...git,
    // ADR0444/ADR0461: entries below a root can be copied, renamed and moved to the Trash.
    "separator", item(t("复制"), "copyEntry", busy), item(t("重命名…"), "rename", busy), { ...item(t("删除…"), "delete", busy), danger: true },
  ];
  return <PopupMenu label={t("文件操作：{name}", { name: entry.name })} anchor={anchor} items={items} onClose={onClose} />;
}
