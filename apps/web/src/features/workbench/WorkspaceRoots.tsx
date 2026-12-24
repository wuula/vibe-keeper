import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Icon, Notice, type Announce } from "../../components/ui";
import { translate as t } from "../../i18n";
import { addWorkspaceRootFromTarget, chooseWorkspaceRoot, listWorkspaceRoots, removeWorkspaceRoot, rootTarget, terminalTarget, type EmbeddedTerminal, type WorkspaceRoot, type WorkspaceTarget } from "../workspace/api";
import { ViewHeader } from "./ViewHeader";
import { BlankAreaPopup, useBlankAreaMenu } from "./blankAreaMenu";
import { PopupMenu, ProjectFiles, type PopupMenuItem } from "../workspace/ProjectFiles";
import { locateEntry, type GitEntry, type GitEntryWrite } from "../git/entryGit";
import { fileBrowserKey, fullFilePath, retainRootStates } from "../workspace/projectFilesState";

// The last confirmed list survives hiding the pane so reopening does not flash an empty state.
let cachedRoots: WorkspaceRoot[] | null = null;
let cachedScroll = 0;

const rootKey = (root: WorkspaceRoot) => fileBrowserKey(rootTarget(root), root.path);

/**
 * ADR0428: the workbench left pane. Roots come only from the Desktop directory picker or an
 * existing terminal target; every file request uses the `root` target and is re-checked by
 * the Service. Hidden panes unmount and stop reading.
 */
export type OpenEditorItem = { key: string; title: string; tooltip?: string; active: boolean; dirty?: boolean; pinned?: boolean };

type EntryGit = NonNullable<NonNullable<Parameters<typeof WorkspaceRoots>[0]["entries"]>["git"]>;
const gitHandlers = (root: WorkspaceRoot, git: EntryGit) => ({
  locate: (relative: string) => locateEntry(root.id, relative),
  diff: (entry: GitEntry) => git.diff(root, entry),
  history: (entry: GitEntry, directory: boolean) => git.history(root, entry, directory),
  annotate: (relative: string) => git.annotate(root, relative),
  write: (entry: GitEntry, kind: GitEntryWrite, item: { relative: string; name: string; directory: boolean }) => git.write(root, entry, kind, item),
});

export type WorkspaceRevealRequest = { rootId: string; path: string; expand?: boolean; token: number };
let nextGlobalRevealToken = 0;
let lastHandledExplicitReveal = 0;

export function WorkspaceRoots({ title, activeTerminal, online, onSearchFolder, onOpenTerminal, onOpenFile, onRootsChanged, onBeforeRemove, currentFile, revealCurrentToken = 0, revealEntry = null, scratchRefresh = 0, entries, openTabs = [], onSelectOpenTab, onCloseOpenTab, compareBaseName, onSelectCompare, onCompareWithSelected, onCompareWithClipboard, announce }: {
  title: string; activeTerminal: EmbeddedTerminal | null; online: boolean;
  /** ADR0461 (M12-T07): switches to search view scoped to one folder. */
  onSearchFolder?: (root: WorkspaceRoot, relativeDirectory: string) => void;
  /** ADR0541: `directory` is the absolute folder for the new-session dialog. */
  onOpenTerminal: (target: WorkspaceTarget, relativeDirectory: string, directory: string) => void;
  /** ADR0429: open a file in the workbench tab area. */
  onOpenFile: (root: WorkspaceRoot, relative: string) => void;
  /** Called with every confirmed root list, so tabs of removed roots can close. */
  onRootsChanged: (roots: WorkspaceRoot[]) => void;
  /** ADR0431: may ask before removing a root whose files have unsaved edits. */
  onBeforeRemove: (root: WorkspaceRoot) => boolean | Promise<boolean>;
  currentFile: { rootId: string; relative: string } | null;
  /** ADR0459: bumped by `revealActiveFile` shortcut to locate `currentFile` in the tree. */
  revealCurrentToken?: number;
  /** ADR0547: explicit path (file or directory) to reveal in the tree, e.g. from a terminal link. */
  revealEntry?: WorkspaceRevealRequest | null;
  announce: Announce;
  /** ADR0440: bumps when a scratch text file is created or deleted, to refresh that folder. */
  scratchRefresh?: number;
  /** ADR0461 (M12-T11): vertical open editors list at top of sidebar. */
  openTabs?: readonly OpenEditorItem[];
  onSelectOpenTab?: (key: string) => void;
  onCloseOpenTab?: (key: string) => void;
  /** ADR0461 (M12-T13): file comparison hooks. */
  compareBaseName?: string | null;
  onSelectCompare?: (root: WorkspaceRoot, relative: string, name: string) => void;
  onCompareWithSelected?: (root: WorkspaceRoot, relative: string, name: string) => void;
  onCompareWithClipboard?: (root: WorkspaceRoot, relative: string, name: string) => void;
  /** ADR0444: delete/rename hooks so open tabs follow the change. */
  entries?: {
    confirmDelete: (root: WorkspaceRoot, entry: { relative: string; name: string; directory: boolean }) => Promise<boolean>;
    beforeRename: (root: WorkspaceRoot, relative: string, directory: boolean) => Promise<boolean>;
    deleted: (root: WorkspaceRoot, relative: string, directory: boolean) => void;
    renamed: (root: WorkspaceRoot, from: string, to: string, directory: boolean) => void;
    /** ADR0466 (M11-T40): Git submenu actions for entries inside a repository. */
    git?: {
      diff: (root: WorkspaceRoot, entry: GitEntry) => void;
      history: (root: WorkspaceRoot, entry: GitEntry, directory: boolean) => void;
      annotate: (root: WorkspaceRoot, relative: string) => void;
      write: (root: WorkspaceRoot, entry: GitEntry, kind: GitEntryWrite, item: { relative: string; name: string; directory: boolean }) => void;
    };
  };
}) {
  const [roots, setRoots] = useState<WorkspaceRoot[] | null>(cachedRoots);
  const [error, setError] = useState(false);
  const [busy, setBusy] = useState(false);
  const [filterOpen, setFilterOpen] = useState(false);
  const [filter, setFilter] = useState("");
  const [openEditorsExpanded, setOpenEditorsExpanded] = useState(false);
  const [collapseToken, setCollapseToken] = useState(0);
  const [refreshToken, setRefreshToken] = useState(0);
  const [menu, setMenu] = useState<{ left: number; top: number; trigger: HTMLElement } | null>(null);
  // ADR0534: the empty part of the pane offers adding a folder, collapsing and refreshing.
  const blank = useBlankAreaMenu();
  const [reveal, setReveal] = useState<WorkspaceRevealRequest | null>(null);
  const bumpReveal = (rootId: string, path: string, expand = false) => {
    nextGlobalRevealToken += 1;
    setReveal({ rootId, path, ...(expand ? { expand: true } : {}), token: nextGlobalRevealToken });
  };
  const filterInput = useRef<HTMLInputElement>(null);
  // One scroll for all roots; restored once the reopened trees are tall enough again.
  const scroller = useRef<HTMLDivElement>(null);
  const restore = useRef<number | null>(cachedScroll || null);
  const alive = useRef(true);
  const reads = useRef(0);
  const accept = (next: WorkspaceRoot[]) => {
    cachedRoots = next;
    retainRootStates(next.map(rootKey));
    setRoots(next); setError(false);
    onRootsChanged(next);
  };
  const read = async () => {
    const version = ++reads.current;
    try {
      const result = await listWorkspaceRoots();
      if (alive.current && version === reads.current) accept(result.roots);
    } catch {
      if (alive.current && version === reads.current) setError(true);
    }
  };
  useEffect(() => {
    alive.current = true;
    if (online) void read();
    return () => { alive.current = false; };
  // Re-read when the Service connection returns.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [online]);
  useLayoutEffect(() => { if (filterOpen) filterInput.current?.focus(); }, [filterOpen]);
  const listed = roots !== null;
  useLayoutEffect(() => {
    const node = scroller.current;
    if (!node || restore.current === null) return;
    const apply = () => {
      if (restore.current === null || node.scrollHeight - node.clientHeight < restore.current) return;
      node.scrollTop = restore.current; restore.current = null; observer.disconnect();
    };
    const observer = new MutationObserver(apply);
    observer.observe(node, { childList: true, subtree: true });
    apply();
    const timer = setTimeout(() => { restore.current = null; observer.disconnect(); }, 3000);
    return () => { observer.disconnect(); clearTimeout(timer); };
  }, [listed]);

  const mutate = async (operation: () => Promise<{ roots: { roots: WorkspaceRoot[] } } | null>, done?: (result: unknown) => void) => {
    if (busy) return;
    setBusy(true); setMenu(null);
    reads.current += 1; // A mutation result supersedes any list read still in flight.
    try {
      const result = await operation();
      if (!alive.current) return;
      if (result) { accept(result.roots.roots); done?.(result); }
    } catch {
      if (alive.current) announce(t("工作空间操作失败，请重试。"), "danger");
    } finally {
      if (alive.current) setBusy(false);
    }
  };
  const addFolder = () => void mutate(chooseWorkspaceRoot);
  const terminalAvailable = !!activeTerminal && online;
  const addTerminalDirectory = () => {
    if (!activeTerminal) return;
    void mutate(() => addWorkspaceRootFromTarget(terminalTarget(activeTerminal.terminal)), result => {
      if (!(result as { added: boolean }).added) announce(t("该目录已在工作空间中。"), "info");
    });
  };
  const remove = async (root: WorkspaceRoot) => { if (await onBeforeRemove(root)) void mutate(() => removeWorkspaceRoot(root.id)); };
  const list = roots ?? [];
  const currentRoot = currentFile ? list.find(root => root.id === currentFile.rootId && root.available) : undefined;
  const lastRevealRequest = useRef(revealCurrentToken);
  useEffect(() => {
    if (revealCurrentToken === lastRevealRequest.current) return;
    lastRevealRequest.current = revealCurrentToken;
    if (!currentFile || !currentRoot) return;
    setMenu(null); setFilter(""); setFilterOpen(false);
    bumpReveal(currentFile.rootId, currentFile.relative);
  }, [revealCurrentToken, currentFile, currentRoot]);
  useEffect(() => {
    if (!revealEntry || revealEntry.token === lastHandledExplicitReveal) return;
    lastHandledExplicitReveal = revealEntry.token;
    setMenu(null); setFilter(""); setFilterOpen(false);
    if (!roots?.some(root => root.id === revealEntry.rootId)) void read();
    bumpReveal(revealEntry.rootId, revealEntry.path, revealEntry.expand === true);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [revealEntry]);
  const collapseAll: PopupMenuItem = { label: t("全部折叠"), disabled: !list.length, onSelect: () => { setMenu(null); setCollapseToken(value => value + 1); } };
  const refresh: PopupMenuItem = { label: t("刷新"), disabled: !online, onSelect: () => { setMenu(null); void read(); setRefreshToken(value => value + 1); } };
  const menuItems: PopupMenuItem[] = [
    { label: t("添加文件夹…"), disabled: !online || busy, onSelect: addFolder },
    { label: t("添加当前终端目录"), disabled: !terminalAvailable || busy, title: terminalAvailable ? undefined : t("打开内置终端后可用"), onSelect: addTerminalDirectory },
    "separator",
    collapseAll, refresh,
    { label: t("定位当前文件"), disabled: !currentRoot, title: currentRoot ? undefined : t("打开文件后可用"), onSelect: () => {
      if (!currentFile || !currentRoot) return;
      setMenu(null); setFilter(""); setFilterOpen(false);
      bumpReveal(currentFile.rootId, currentFile.relative);
    } },
  ];

  // ADR0440: the built-in scratch folder is pinned first, labelled "临时文件" and never removable.
  const renderRoot = (root: WorkspaceRoot) => <ProjectFiles key={root.id} target={rootTarget(root)} directory={root.path} root={{
    available: root.available, filter, collapseToken, refreshToken: root.scratch ? refreshToken + scratchRefresh : refreshToken,
    label: root.scratch ? t("临时文件") : undefined, pinned: !!root.scratch,
    onRemove: () => { if (!root.scratch) void remove(root); }, onOpenTerminal: relative => onOpenTerminal(rootTarget(root), relative, fullFilePath(root.path, relative)),
    onOpenFile: relative => onOpenFile(root, relative),
    reveal: reveal?.rootId === root.id ? { path: reveal.path, token: reveal.token, ...(reveal.expand ? { expand: true } : {}) } : null,
    confirmDelete: entries && (entry => entries.confirmDelete(root, entry)),
    beforeRename: entries && ((relative, directory) => entries.beforeRename(root, relative, directory)),
    onEntryDeleted: entries && ((relative, directory) => entries.deleted(root, relative, directory)),
    onEntryRenamed: entries && ((from, to, directory) => entries.renamed(root, from, to, directory)),
    onSearchFolder: onSearchFolder && !root.scratch ? (relative => onSearchFolder(root, relative)) : undefined,
    compareBaseName,
    onSelectCompare: onSelectCompare ? ((relative, name) => onSelectCompare(root, relative, name)) : undefined,
    onCompareWithSelected: onCompareWithSelected ? ((relative, name) => onCompareWithSelected(root, relative, name)) : undefined,
    onCompareWithClipboard: onCompareWithClipboard ? ((relative, name) => onCompareWithClipboard(root, relative, name)) : undefined,
    git: entries?.git && !root.scratch && root.available ? gitHandlers(root, entries.git) : undefined,
  }} />;

  return <>
    <ViewHeader title={title}>
      <button type="button" className="icon-button" aria-label={t("添加文件夹")} title={t("添加文件夹")} disabled={!online || busy} onClick={addFolder}><Icon name="plus" /></button>
      <button type="button" className="icon-button" aria-label={t("筛选文件")} title={t("筛选文件")} aria-expanded={filterOpen} disabled={!list.length} onClick={() => { if (filterOpen) setFilter(""); setFilterOpen(!filterOpen); }}><Icon name="filter" /></button>
      <button type="button" className="icon-button" aria-label={t("工作空间操作")} title={t("工作空间操作")} aria-haspopup="menu" aria-expanded={!!menu}
        onClick={event => { if (menu) { setMenu(null); return; } const rect = event.currentTarget.getBoundingClientRect(); setMenu({ left: rect.left, top: rect.bottom, trigger: event.currentTarget }); }}><Icon name="more" /></button>
    </ViewHeader>
    {menu ? <PopupMenu label={t("工作空间操作")} anchor={menu} items={menuItems} onClose={(restore = true) => { const trigger = menu.trigger; setMenu(null); if (restore) trigger.focus({ preventScroll: true }); }} /> : null}
    {filterOpen ? <input ref={filterInput} className="project-file-filter workspace-roots-filter" type="search" maxLength={256} aria-label={t("过滤已加载文件")} placeholder={t("过滤已加载文件")} value={filter} onChange={event => setFilter(event.target.value)}
      onKeyDown={event => { if (event.key === "Escape") { event.preventDefault(); setFilter(""); setFilterOpen(false); } }} /> : null}
    <BlankAreaPopup label={t("工作空间菜单")} menu={blank} items={() => [{ label: t("添加文件夹…"), disabled: !online || busy, onSelect: addFolder }, "separator", collapseAll, refresh]} />
    <div ref={scroller} className="workbench-side-content workspace-roots" tabIndex={-1} {...blank.handlers} onScroll={event => { if (restore.current === null) cachedScroll = event.currentTarget.scrollTop; }}>
      {openTabs.length > 0 && onSelectOpenTab ? <section className="open-editors-section" aria-label={t("已打开的编辑器")}>
        <button type="button" className="open-editors-header" aria-expanded={openEditorsExpanded} onClick={() => setOpenEditorsExpanded(v => !v)}>
          <span className="project-file-disclosure" aria-hidden="true"><Icon name="chevron" /></span>
          <span>{t("已打开的编辑器")}</span>
          <span className="open-editors-count">{openTabs.length}</span>
        </button>
        {openEditorsExpanded ? <ul className="open-editors-list">
          {openTabs.map(item => <li key={item.key} className={`open-editor-row${item.active ? " active" : ""}`}>
            <button type="button" className="open-editor-select" title={item.tooltip ?? item.title} onClick={() => onSelectOpenTab(item.key)}>
              {item.pinned ? <Icon name="pin" /> : <Icon name="file" />}
              <span className="open-editor-title">{item.title}</span>
              {item.dirty ? <i className="workbench-tab-dirty" aria-label={t("未保存")}>●</i> : null}
            </button>
            {onCloseOpenTab && !item.pinned ? <button type="button" className="icon-button open-editor-close" aria-label={t("关闭标签「{name}」", { name: item.title })} title={t("关闭标签「{name}」", { name: item.title })} onClick={() => onCloseOpenTab(item.key)}><Icon name="close" /></button> : null}
          </li>)}
        </ul> : null}
      </section> : null}
      {!online ? <p className="field-hint workbench-empty-hint">{t("连接本机服务后显示工作空间。")}</p>
        : error && !roots ? <Notice tone="warning">{t("工作空间读取失败。")}<button type="button" className="text-button retry-link" onClick={() => void read()}><Icon name="refresh" />{t("重试")}</button></Notice>
        : roots === null ? <p className="field-hint workbench-empty-hint" role="status">{t("正在读取工作空间…")}</p>
        : <>{list.filter(root => root.scratch).map(renderRoot)}{!list.some(root => !root.scratch) ? <div className="workspace-roots-empty">
          <p className="field-hint">{t("工作空间还没有文件夹。添加后可在这里浏览文件，不会自动加入终端目录。")}</p>
          <button type="button" className="button primary" disabled={busy} onClick={addFolder}><Icon name="folder" />{t("添加文件夹")}</button>
          {terminalAvailable ? <button type="button" className="button subtle" disabled={busy} onClick={addTerminalDirectory}><Icon name="terminal" />{t("添加当前终端目录")}</button> : null}
        </div>
        : list.filter(root => !root.scratch).map(renderRoot)}</>}
      {error && roots ? <p className="field-hint" role="status">{t("工作空间刷新失败，显示的是上次结果。")}</p> : null}
    </div>
  </>;
}
