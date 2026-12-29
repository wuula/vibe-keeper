import { SessionStatusButton, sessionStatusItems } from "../workspace/SessionStatus";
import { SessionWorkspaceHeading } from "../workspace/SessionWorkspaceHeading";
import { CompactSessionRow } from "./CompactSessionRow";
import { SessionWorkbench, useWorkbenchLayout, type WorkbenchTab } from "../workbench/SessionWorkbench";
import { OVERLAY_BELOW, centerVisibility } from "../workbench/workbenchLayout";
import { WorkspaceRoots, type WorkspaceRevealRequest } from "../workbench/WorkspaceRoots";
import { dropFileContent, fileTabKey, fileTextForSaveAs, markFileOpen, openFileTab, type FileTab } from "../workbench/fileTabs";
import { trackSaveAsAvailability } from "../workbench/saveAsAvailability";
import { flushScratch, forgetScratch, markScratchSavedAs, markScratchStored, nextScratchIndex, scratchFilesChanged, scratchFilesVersion, scratchHasFile, scratchIndex, scratchKey, scratchText, subscribeScratch } from "../workbench/scratchTexts";
import { FILE_WRITE_MAX_BYTES, SCRATCH_MAX_ITEMS, base64Utf8, fileStat, findFiles, isLocalFileRoot, listFiles, listWorkspaceRoots, localFileRoot, revealFile, revealTerminalPath, rootIdTarget, rootTarget, saveTextAs, scratchDelete, scratchList, scratchRead, utf8Base64 } from "../workspace/api";
import { filesEndingWith, rootFileForLink, splitLocalFile } from "../workbench/terminalFileLinks";
import { QuickOpen, type CommandPaletteItem } from "../workbench/QuickOpen";
import { extractSymbols } from "../workbench/symbols";
import { editorPreferences, setEditorPreferences, toggleEditorWrap } from "../workbench/editorPreferences";
import { scopeWorkspaceSearchFolder, WorkspaceSearch } from "../workbench/WorkspaceSearch";
import { disguisesUrl, type TerminalLinkHandler, type TerminalLinkTarget, type TerminalRecordReader } from "../workspace/terminalActions";
import type { FileReveal } from "../workbench/FileViewer";
import { allKeys, canSplit, closeTabs as closeGroupTabs, emptyEditorGroups, focusGroup, focusedTab, groupOf, moveTab, newGroupId, openSplitCopy, openTab, reorderTab, selectTab as selectGroupTab, sortPinnedInGroup, splitRight, type EditorGroups } from "../workbench/editorGroups";
import { chordFromEvent, getShortcut, isRecordingShortcut, shouldYieldToTerminal, shortcutLabel, type ShortcutId } from "../shortcuts/shortcuts";
import { keysToRight, rememberClosed, savedKeys, switcherIndex, touchRecent, type ClosedTab } from "../workbench/tabHistory";
import { loadWorkbenchTabs, restoreWorkbenchTabs, saveWorkbenchTabs, serializeWorkbenchTabs } from "../workbench/workbenchTabs";
import { CatalogMenu } from "./CatalogMenu";
import { BlankAreaPopup, useBlankAreaMenu } from "../workbench/blankAreaMenu";
import type { PopupMenuItem } from "../workspace/PopupMenu";
import { catalogGroupName, catalogGroupPath, emptyCatalogPreferences, loadCatalogPreferences, saveCatalogPreferences, type CatalogPreferences } from "./catalogPreferences";
import { forgetTerminalRecovery } from "../workspace/terminalRecovery";
import { ConfigSwitchModal } from "../projects/ConfigSwitchModal";
import type { ContinuationOperation } from "../projects/continuation";
import { listEmbedded, terminalKey, uuidContext, validateUuidTarget, type EmbeddedTerminal, type UuidTarget, type UuidActionContext, type WorkspaceRoot, closeDiscardingEdits, setUnsavedEdits, SAVE_AS_EVENT, UNSAVED_CLOSE_EVENT } from "../workspace/api";
import { BlankTerminalPane, HidePanelButton, TerminalWorkspace, type TerminalRecordRequest } from "../workspace/TerminalWorkspace";
import { requestTerminalInsert } from "../workspace/terminalInject";
import { placeConversationDiagnostics } from "../../lib/conversationDiagnostics";
import { NewSessionButton } from "../projects/NewSessionButton";
import { embeddedSessionPreset, type NewSessionPreset, type NewSessionRequest } from "../projects/newSessionState";
import { sessionModelConfigLabel } from "../model-configs/SessionModelConfig";
import type { SessionConfigBinding, SessionLaunchConfig } from "../model-configs/modelConfigs";
import { ExternalIntegrationBanner, ExternalIntegrationNotice, isExternalUnintegrated } from "../settings/ExternalClaudeIntegration";
import { ExternalPiBanner } from "../settings/ExternalPiIntegration";
import { ExternalAgyBanner } from "../settings/ExternalAgyIntegration";
import { invoke } from "@tauri-apps/api/core";
import { useAttention } from "../attention/AttentionState";
import { AutomationManager } from "../automation/AutomationManager";
import type { TerminalChoice } from "../automation/automation";
import type { DiffTabModel } from "../git/DiffView";
import type { LogTabModel } from "../git/LogView";
import type { MergeTabModel } from "../git/MergeEditor";
import type { CompareTabModel } from "../workbench/CompareView";
import { dropDiffDraft } from "../git/diffDrafts";
import { forgetLogTab } from "../git/logMemory";
import { runEntryWrite, type GitEntryWrite } from "../git/entryGit";
import { gitWriteError } from "../git/writeErrors";
import { requestBlame } from "../workbench/blameRequests";
import { notifyWorkspaceChanged } from "../workspace/changeEvents";
import { lazy, memo, Suspense, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type RefObject, useSyncExternalStore } from "react";
import { closeConversation, configureGuard, isTauri, previewConversationTermination, readConversation, reviewGuard, saveWorkspacePreferences, terminateConversation, type ConversationProcessIdentity } from "../../lib/bridge";
import { capability, catalogReplyStatus, defaultGuardRetryPolicy, showCompletionIndicator, type AppSnapshot, type ConversationRead, type GuardRetryPolicy, type RetrySettings, type SessionSummary, type ToolKind, type WorkspacePreferences } from "../../lib/model";
import { copyText, CopyButton, EmptyState, Icon, IconButton, Modal, Notice, ToolMark, toolLabel, utf8Length, type Announce } from "../../components/ui";
import { SettingsSection } from "../../components/settings";
import { RenameForm } from "../settings/Preferences";
import { type Mutate } from "../../app/workspace";
import { MessageMarkdown } from "../../components/MessageMarkdown";
import { MessageTime } from "../../components/MessageTime";
import { ReadPoller } from "../../lib/readPoller";
import { groupSessionsByProject, pageSessionGroups, toggleCollapsedProject } from "./sessionProjectGroups";
import { useSessionAutoGroups } from "./useSessionAutoGroups";
import { SessionProjectGroup } from "./SessionProjectGroup";
import { translate as t, translateCount as tCount } from "../../i18n";
import { currentTerminalSessionId, displayTerminalName, displayTerminalSessionId, displayTerminalTool, observedTerminalSessionId, terminalForSession, terminalUuidTarget, embeddedDisplayNames } from "../workspace/terminalRuntime";


import { BackgroundClosures } from "./backgroundClosures";
import { LeftViewTabs, type LeftView } from "../workbench/LeftViewTabs";
// ADR0429: the viewer and CodeMirror load only when the first file opens.
const FileViewer = lazy(() => import("../workbench/FileViewer"));
const ScratchEditor = lazy(() => import("../workbench/ScratchEditor"));
// ADR0453: the Git view loads on demand so it adds nothing to startup.
const GitView = lazy(() => import("../git/GitView"));
const DiffView = lazy(() => import("../git/DiffView"));
const LogView = lazy(() => import("../git/LogView"));
const MergeEditor = lazy(() => import("../git/MergeEditor"));
const CompareView = lazy(() => import("../workbench/CompareView"));
/** ADR0441: absolute path of a file below a root, using the root's own separator. */
function joinPath(root: string, relative: string) {
  const windows = root.includes("\\") && !root.includes("/");
  const separator = windows ? "\\" : "/";
  return `${root.replace(/[\\/]+$/, "")}${separator}${windows ? relative.replace(/\//g, "\\") : relative}`;
}

export type CatalogKind = "all" | "embedded" | "native";
/** ADR0495: an action the mini window forwarded through Desktop; main runs its own handler. */
export type MiniActionRequest = { sequence: number; kind: "guard" | "settings" | "same_directory" | "close" | "rename_group" | "new_session"; sessionId?: string; path?: string };
export type SessionNavigation = { query: string; tool: "all" | ToolKind; page: number; scrollY: number; collapsedProjects?: string[]; catalogKind?: CatalogKind };
type CatalogItem =
  | { kind: "embedded"; path: string; entry: EmbeddedTerminal }
  | { kind: "native"; path: string; session: SessionSummary };
/** ADR0513: drop-target id of the "own group" zone; never a real directory (NUL cannot occur in paths). */
const OWN_GROUP_DROP = "\u0000own-group";
const catalogItemKey = (item: CatalogItem) => item.kind === "embedded" ? `embedded:${terminalKey(item.entry.terminal)}` : `native:${item.session.id}`;
const PAGE_SIZE = 40;
type GuardTarget = { sessionId: string; terminalKey?: string; uuid?: UuidTarget; context?: UuidActionContext };
/** ADR0427: one read-only record tab per session; terminal-opened records pin their exact UUID target. */
/** `terminalKey` binds a record opened from a built-in terminal to that terminal's current association. */
// ADR0485: a built-in terminal's record shows in place of that terminal (bottom area), with a way back.
type TerminalRecord = { terminalKey: string; sessionId: string; target?: UuidTarget; sequence: number };

/** ADR0562: same-directory conversations read to resolve a link label when none is linked. */
const MAX_RECORD_CANDIDATES = 4;

export function SessionsPage({ closures, openRequest, miniAction, snapshot, mutate, busy, refresh, reconcile, announce, retrySettings, discovery, navigation, onRenameSaved, onCatalogCountChange }: { closures: BackgroundClosures; openRequest?: { id: string; sequence: number }; miniAction?: MiniActionRequest; snapshot: AppSnapshot; mutate: Mutate; busy: boolean; refresh: () => void | Promise<unknown>; reconcile: () => void | Promise<unknown>; announce: Announce; retrySettings: RetrySettings; discovery?: { loading: boolean; error: boolean; timestamp?: number | null }; navigation: RefObject<SessionNavigation>; onRenameSaved: (sessionId: string, preferences: WorkspacePreferences, name?: string) => void; onCatalogCountChange?: (count: number) => void }) {
  const attention = useAttention();
  const [catalogPreferences, setCatalogPreferences] = useState(() => { try { return loadCatalogPreferences(window.localStorage); } catch { return emptyCatalogPreferences(); } });
  const [filtersOpen, setFiltersOpen] = useState(false);
  const filtersId = useId();
  const [replyRefresh, setReplyRefresh] = useState(0);
  const [renamingGroup, setRenamingGroup] = useState<string | null>(null);
  const [groupNameDraft, setGroupNameDraft] = useState("");
  const [groupSaveError, setGroupSaveError] = useState(false);
  const draggingItem = useRef<string | null>(null);
  const [dropGroup, setDropGroup] = useState<string | null>(null);
  const [dragActive, setDragActive] = useState(false);
  const saveCatalog = (next: CatalogPreferences) => {
    try {
      if (!saveCatalogPreferences(window.localStorage, next)) throw new Error("save failed");
      setCatalogPreferences(next); return true;
    } catch { announce(t("会话分组保存失败，请重试。"), "danger"); return false; }
  };
  const [clearingUnread, setClearingUnread] = useState(false);
  const unreadTargets = snapshot.sessions.filter(session => attention.hasCompletion(session.id) && session.nativeTurnId)
    .map(session => [session.id, session.nativeTurnId!] as [string, string]);
  const hasPendingNotifications = attention.snapshot.pending_notifications.length > 0;
  // ADR0492: the broom also drops every notification still waiting to be submitted.
  const clearUnread = async () => {
    if (clearingUnread || (!unreadTargets.length && !hasPendingNotifications)) return;
    setClearingUnread(true);
    try {
      let cleared = true;
      if (unreadTargets.length) {
        try { await invoke("completion_clear", { targets: unreadTargets }); await refresh(); }
        catch { cleared = false; }
      }
      if (!await attention.clearPending(Number.MAX_SAFE_INTEGER)) cleared = false;
      await attention.refresh();
      if (cleared) announce(t("未读标记已清理。"));
      else announce(t("未读标记清理失败，请重试。"), "danger");
    } finally { setClearingUnread(false); }
  };
  const [renaming, setRenaming] = useState<{ session: SessionSummary; target?: GuardTarget } | null>(null);
  const [query, setQuery] = useState(navigation.current.query);
  const [tool, setTool] = useState(navigation.current.tool);
  const [catalogKind, setCatalogKind] = useState<CatalogKind>(navigation.current.catalogKind ?? "all");
  const [page, setPage] = useState(navigation.current.page);
  const [collapsedProjects, setCollapsedProjects] = useState(() => [...new Set((navigation.current.collapsedProjects ?? [])
    .map(path => path.replace(/^(embedded|native):/, "")))]);
  const panel = useRef<HTMLElement>(null);
  // ADR0534: the empty part of the session list offers new session, refresh and clearing unread.
  const catalogBlank = useBlankAreaMenu();
  const closureState = useSyncExternalStore(closures.subscribe, closures.getSnapshot, closures.getSnapshot);
  const hiddenKeys = useMemo(() => new Set(closureState.records.filter(record => record.state !== "failed").map(record => record.key)), [closureState]);
  const [listedEmbedded, setEmbedded] = useState<EmbeddedTerminal[]>([]);
  const embedded = useMemo(() => {
    const rows = [...listedEmbedded];
    for (const record of closureState.records) {
      if (record.state === "failed" && record.target.kind === "embedded") {
        const entry = record.target.entry;
        if (!rows.some(row => terminalKey(row.terminal) === terminalKey(entry.terminal))) rows.push(entry);
      }
    }
    return rows.filter(row => !hiddenKeys.has(`embedded:${terminalKey(row.terminal)}`));
  }, [listedEmbedded, closureState, hiddenKeys]);
  const [activeTerminal, setActiveTerminal] = useState<EmbeddedTerminal | null>(null);
  const [terminalSelection, setTerminalSelection] = useState(0);
  const [embeddedError, setEmbeddedError] = useState(false);
  const [embeddedCloseTarget, setEmbeddedCloseTarget] = useState<EmbeddedTerminal | null>(null);
  // ADR0495: a forwarded built-in terminal action waits for the first terminal list read.
  const [embeddedRead, setEmbeddedRead] = useState(false);
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const acceptEmbeddedRead = (values: EmbeddedTerminal[], startedAt: number) => {
    if (!mounted.current || !closures.observe("embedded", values.map(row => `embedded:${terminalKey(row.terminal)}`), startedAt)) return false;
    targets.current.embedded = values;
    targets.current.embeddedError = false;
    setEmbedded(values);
    setEmbeddedError(false);
    setEmbeddedRead(true);
    return true;
  };
  const failEmbeddedRead = (startedAt: number) => {
    if (!mounted.current || !closures.observe("embedded", [], startedAt, false)) return;
    targets.current.embeddedError = true;
    setEmbeddedError(true);
    setEmbeddedRead(true);
  };
  const refreshEmbedded = async () => {
    if (!isTauri) return;
    const startedAt = closures.beginRead();
    try { acceptEmbeddedRead(await listEmbedded(), startedAt); }
    catch { failEmbeddedRead(startedAt); }
  };
  useEffect(() => {
    if (!isTauri) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      if (!document.hidden) {
        const startedAt = closures.beginRead();
        try { const values = await listEmbedded(); if (!stopped) acceptEmbeddedRead(values, startedAt); }
        catch { if (!stopped) failEmbeddedRead(startedAt); }
      }
      if (!stopped) timer = setTimeout(() => void poll(), 5000);
    };
    void poll();
    return () => { stopped = true; clearTimeout(timer); };
  }, [closures]);
  // ADR0427: single-layer workbench. Records opened from a terminal's bar are read-only tabs above
  // the terminal area; opening one never replaces or ends the current built-in terminal.
  const workbench = useWorkbenchLayout();
  const [terminalRecord, setTerminalRecord] = useState<TerminalRecord | null>(null);
  // ADR0433: top-area tabs live in VS Code-like editor groups; new tabs open in the focused group.
  const [groups, setGroups] = useState<EditorGroups>(emptyEditorGroups);
  // ADR0432: a session opened from the list shows in the bottom area in place of the terminal (one
  // at a time; the list is the switcher). The terminal stays connected but hidden meanwhile.
  const [listRecord, setListRecord] = useState<string | null>(null);
  // ADR0437: clicking the selected list row again clears the bottom area (the terminal stays connected).
  const selected = listRecord;
  const showBottom = () => workbench.update(current => current.bottom.open ? current : { ...current, bottom: { open: true } });
  const showTabs = () => workbench.update(current => current.top.open ? current : { ...current, top: { ...current.top, open: true } });
  // ADR0454: merge tabs for conflicted files (not restored after a restart).
  const [mergeTabs, setMergeTabs] = useState<MergeTabModel[]>([]);
  const latestMerges = useRef(mergeTabs);
  latestMerges.current = mergeTabs;
  const openMergeTab = (model: Omit<MergeTabModel, "key">) => {
    const key = `git-merge:${model.target.root_id}:${model.target.repo}:${model.path}`;
    if (!latestMerges.current.some(tab => tab.key === key)) { const next = [...latestMerges.current, { ...model, key }]; latestMerges.current = next; setMergeTabs(next); }
    setGroups(current => openTab(current, key));
    showTabs();
  };
  // ADR0453 §5.10: Log tabs (not restored after a restart).
  const [logTabs, setLogTabs] = useState<LogTabModel[]>([]);
  const latestLogs = useRef(logTabs);
  latestLogs.current = logTabs;
  const openLogTab = (model: Omit<LogTabModel, "key">) => {
    const key = `git-log:${model.target.root_id}:${model.target.repo}:${model.filter?.path ?? ""}`;
    if (!latestLogs.current.some(tab => tab.key === key)) { const next = [...latestLogs.current, { ...model, key }]; latestLogs.current = next; setLogTabs(next); }
    setGroups(current => openTab(current, key));
    showTabs();
  };
  // ADR0429: workspace files open as tabs beside the records (records first, then files).
  const [fileTabs, setFileTabs] = useState<FileTab[]>([]);
  const latestFileTabs = useRef(fileTabs);
  latestFileTabs.current = fileTabs;
  const replaceFileTabs = (next: FileTab[]) => {
    for (const tab of latestFileTabs.current) if (!next.some(row => row.key === tab.key)) dropFileContent(tab.key);
    latestFileTabs.current = next;
    setFileTabs(next);
  };
  // ADR0431: tabs with unsaved edits; they are never evicted and are confirmed on close.
  const [dirtyFiles, setDirtyFiles] = useState<ReadonlySet<string>>(new Set());
  const latestDirty = useRef(dirtyFiles);
  latestDirty.current = dirtyFiles;
  const setFileDirty = (key: string, dirty: boolean) => {
    const next = new Set(latestDirty.current);
    if (dirty) next.add(key); else next.delete(key);
    if (next.size === latestDirty.current.size && dirty === latestDirty.current.has(key)) return;
    latestDirty.current = next; setDirtyFiles(next);
  };
  const [discard, setDiscard] = useState<{ message: string; resolve: (discard: boolean) => void } | null>(null);
  const confirmDiscard = (message: string) => new Promise<boolean>(resolve => setDiscard({ message, resolve }));
  // ADR0433: every open is a regular tab (no replaceable preview); the tree's single/double click
  // and Enter all open or focus the same tab.
  // ADR0446: a position to show once in a file tab (from a terminal file link).
  const [fileReveals, setFileReveals] = useState<Record<string, FileReveal>>({});
  const revealToken = useRef(0);
  const openFileInTab = (root: WorkspaceRoot, relative: string, position?: { line?: number; column?: number; length?: number }) => {
    // ADR0440: scratch files in the pinned folder open as auto-saving scratch tabs.
    const scratchFile = root.scratch ? /^untitled-([1-9]\d{0,3})\.txt$/.exec(relative) : null;
    if (scratchFile && Number(scratchFile[1]) <= SCRATCH_MAX_ITEMS) {
      const index = Number(scratchFile[1]);
      markScratchStored(index); openScratchTab(index);
      if (position) setFileReveals(current => ({ ...current, [scratchKey(index)]: { ...position, token: ++revealToken.current } }));
      return;
    }
    const key = fileTabKey(root.id, relative);
    markFileOpen(key);
    if (position) setFileReveals(current => ({ ...current, [key]: { ...position, token: ++revealToken.current } }));
    const previous = latestFileTabs.current;
    const next = openFileTab(previous, { rootId: root.id, rootPath: root.path, relative }, Date.now(), latestDirty.current);
    replaceFileTabs(next);
    const evicted = new Set(previous.filter(tab => !next.some(row => row.key === tab.key)).map(tab => tab.key));
    setGroups(current => openTab(closeGroupTabs(current, evicted), key));
    showTabs();
  };
  const touchFile = (key: string) => {
    if (latestFileTabs.current.some(tab => tab.key === key)) replaceFileTabs(latestFileTabs.current.map(tab => tab.key === key ? { ...tab, touched: Date.now() } : tab));
  };
  const selectTab = (key: string) => {
    setGroups(current => selectGroupTab(current, key));
    touchFile(key);
  };
  const closeTabs = (keys: Set<string>) => {
    if ([...keys].some(key => latestDirty.current.has(key))) {
      const next = new Set([...latestDirty.current].filter(key => !keys.has(key)));
      latestDirty.current = next; setDirtyFiles(next);
    }
    setFileReveals(current => Object.keys(current).some(key => keys.has(key)) ? Object.fromEntries(Object.entries(current).filter(([key]) => !keys.has(key))) : current);
    replaceFileTabs(latestFileTabs.current.filter(tab => !keys.has(tab.key)));
    replaceScratchTabs(latestScratch.current.filter(index => !keys.has(scratchKey(index))));
    if (latestMerges.current.some(tab => keys.has(tab.key))) { const next = latestMerges.current.filter(tab => !keys.has(tab.key)); latestMerges.current = next; setMergeTabs(next); }
    if (latestLogs.current.some(tab => keys.has(tab.key))) { for (const key of keys) forgetLogTab(key); const next = latestLogs.current.filter(tab => !keys.has(tab.key)); latestLogs.current = next; setLogTabs(next); }
    if (latestDiffs.current.some(tab => keys.has(tab.key))) {
      for (const key of keys) dropDiffDraft(key);
      replaceDiffTabs(latestDiffs.current.filter(tab => !keys.has(tab.key)));
    }
    setCompareTabs(current => current.some(tab => keys.has(tab.key)) ? current.filter(tab => !keys.has(tab.key)) : current);
    if ([...keys].some(key => latestPinned.current.has(key))) {
      const next = new Set([...latestPinned.current].filter(key => !keys.has(key)));
      latestPinned.current = next; setPinnedTabs(next);
    }
    setGroups(current => closeGroupTabs(current, keys));
  };
  // ADR0439: scratch texts. A click on the empty part of a tab strip creates one in that group;
  // edits are written to the Service's application directory; closing deletes the file.
  const [scratchTabs, setScratchTabs] = useState<number[]>([]);
  const latestScratch = useRef(scratchTabs);
  latestScratch.current = scratchTabs;
  const replaceScratchTabs = (next: number[]) => { latestScratch.current = next; setScratchTabs(next); };
  // ADR0453: Git diff tabs (not restored after a restart).
  const [diffTabs, setDiffTabs] = useState<DiffTabModel[]>([]);
  const latestDiffs = useRef(diffTabs);
  latestDiffs.current = diffTabs;
  const replaceDiffTabs = (next: DiffTabModel[]) => { latestDiffs.current = next; setDiffTabs(next); };
  const openDiffTab = (model: Omit<DiffTabModel, "key">) => {
    const key = `git-diff:${model.target.root_id}:${model.target.repo}:${model.path}${model.commit ? `@${model.commit.base ?? ""}..${model.commit.oid}` : ""}`;
    if (!latestDiffs.current.some(tab => tab.key === key)) replaceDiffTabs([...latestDiffs.current, { ...model, key }]);
    setGroups(current => openTab(current, key));
    showTabs();
  };
  const scratchTitle = (index: number) => t("未命名-{index}", { index });
  const openScratchTab = (index: number, groupId?: string) => {
    if (!latestScratch.current.includes(index)) replaceScratchTabs([...latestScratch.current, index]);
    setGroups(current => openTab(groupId ? focusGroup(current, groupId) : current, scratchKey(index)));
    showTabs();
  };
  // ADR0440: numbers skip both open tabs and files already in the scratch folder.
  const newScratch = async (groupId: string) => {
    let stored: number[] = [];
    try { stored = (await scratchList())?.items?.map(item => item.index) ?? []; } catch { /* open tabs still avoid clashes */ }
    for (const index of stored) markScratchStored(index);
    const index = nextScratchIndex([...latestScratch.current, ...stored]);
    if (index === null) { announce(t("临时文本已达 1000 个，请先在“临时文件”目录中整理。"), "warning"); return; }
    openScratchTab(index, groupId);
  };
  const scratchRefresh = useSyncExternalStore(subscribeScratch, scratchFilesVersion, scratchFilesVersion);
  /** Text of a scratch tab, read from the Service if the tab never mounted. */
  const currentScratch = async (index: number) => {
    await flushScratch(index);
    if (scratchText(index) === null && scratchHasFile(index)) return base64Utf8((await scratchRead(index)).content_base64);
    return scratchText(index) ?? "";
  };
  /** ADR0439/ADR0442: writes a copy through the system save panel; false when cancelled or failed. */
  const saveCopyAs = async (name: string, text: string) => {
    const encoded = utf8Base64(text);
    if (encoded.bytes > FILE_WRITE_MAX_BYTES) { announce(t("内容超过 2MB，无法另存为。"), "warning"); return false; }
    try {
      const result = await saveTextAs(name, encoded.base64);
      if (!result) return false;
      announce(t("已另存为「{path}」。", { path: result.path }));
      return true;
    } catch {
      announce(t("另存为结果未确认，请在所选位置核对；不会自动重试。"), "warning");
      return false;
    }
  };
  /** ADR0442/ADR0443: "Save As…" for one tab, from the system menu or the tab menu. */
  const saveTabAs = (key: string | null | undefined) => {
    const scratch = key ? scratchIndex(key) : null;
    if (scratch !== null) { void saveScratchAs(scratch); return; }
    const file = key ? latestFileTabs.current.find(tab => tab.key === key) : undefined;
    const text = file ? fileTextForSaveAs(file.key) : null;
    if (!file || text === null) { announce(t("当前没有可另存为的文本，请先在上方打开文件或临时文本。"), "info"); return; }
    void saveCopyAs(file.name, text);
  };
  const saveScratchAs = async (index: number) => {
    let text: string;
    try { text = await currentScratch(index); } catch { announce(t("临时文本读取失败，请关闭后重试。"), "warning"); return false; }
    const saved = await saveCopyAs(`${scratchTitle(index)}.txt`, text);
    if (saved) markScratchSavedAs(index, text);
    return saved;
  };
  // ADR0440: closing never asks. Pending text is written first; an empty scratch text also
  // deletes its file, one with content stays in the scratch folder.
  const closeScratches = async (indexes: number[]) => {
    for (const index of indexes) {
      let text: string | null = null;
      try { text = await currentScratch(index); } catch { /* unreadable: keep the file */ }
      if (text === "" && scratchHasFile(index)) {
        try { await scratchDelete(index); scratchFilesChanged(); } catch { announce(t("临时文本「{name}」未能删除，请稍后重试。", { name: scratchTitle(index) }), "warning"); }
      }
      forgetScratch(index);
    }
    closeTabs(new Set(indexes.map(scratchKey)));
  };
  // ADR0452: file and scratch tabs the user closes can be reopened (⌘⇧T) where they were.
  const closedTabs = useRef<ClosedTab[]>([]);
  const rememberClosedTabs = (keys: readonly string[]) => {
    const closed: ClosedTab[] = [];
    for (const key of keys) {
      const group = groupOf(latestGroups.current, key);
      if (!group) continue;
      const place = { key, groupId: group.id, position: group.keys.indexOf(key) };
      const scratch = scratchIndex(key);
      const file = latestFileTabs.current.find(tab => tab.key === key);
      if (scratch !== null) closed.push({ kind: "scratch", index: scratch, ...place });
      else if (file) closed.push({ kind: "file", rootId: file.rootId, rootPath: file.rootPath, relative: file.relative, ...place });
    }
    if (closed.length) closedTabs.current = rememberClosed(closedTabs.current, closed);
  };
  const closeOneTab = async (key: string) => {
    const scratch = scratchIndex(key);
    if (scratch !== null) { rememberClosedTabs([key]); await closeScratches([scratch]); return; }
    if (latestDirty.current.has(key) && !await confirmDiscard(t("「{name}」有未保存的修改，关闭后将丢失。", { name: latestFileTabs.current.find(tab => tab.key === key)?.name ?? "" }))) return;
    rememberClosedTabs([key]);
    closeTabs(new Set([key]));
  };
  /** Closes several tabs of one group, asking once when any has unsaved edits. */
  const closeGroupKeys = async (keys: string[]) => {
    if (!keys.length) return;
    const unsaved = keys.filter(row => latestDirty.current.has(row)).length;
    if (unsaved && !await confirmDiscard(t("有 {count} 个文件未保存，关闭后这些修改将丢失。", { count: unsaved }))) return;
    rememberClosedTabs(keys);
    // ADR0440: scratch texts close without asking; their files stay unless empty.
    const scratches = keys.map(scratchIndex).filter((index): index is number => index !== null);
    closeTabs(new Set(keys.filter(row => scratchIndex(row) === null)));
    await closeScratches(scratches);
  };
  // ADR0461 (M12-T11): pinned tabs stay grouped at the left and resist bulk-close actions.
  const [pinnedTabs, setPinnedTabs] = useState<ReadonlySet<string>>(() => new Set());
  const latestPinned = useRef(pinnedTabs);
  latestPinned.current = pinnedTabs;
  const splitCopySeq = useRef(0);
  const [compareTabs, setCompareTabs] = useState<CompareTabModel[]>([]);
  const [compareBase, setCompareBase] = useState<{ root: WorkspaceRoot; relative: string; name: string } | null>(null);
  const compareSeq = useRef(0);
  const openCompareTab = (model: Omit<CompareTabModel, "key">) => {
    const key = `compare:${++compareSeq.current}`;
    setCompareTabs(current => [...current, { ...model, key }]);
    setGroups(current => openTab(current, key));
    showTabs();
  };
  const compareFileWithClipboard = async (root: WorkspaceRoot, relative: string, name: string) => {
    let text = "";
    try {
      text = isTauri ? await invoke<string>("workspace_clipboard_read") : await navigator.clipboard.readText();
    } catch {
      try { text = await navigator.clipboard.readText(); } catch { announce(t("无法读取剪贴板文本，请检查系统权限。"), "warning"); return; }
    }
    openCompareTab({
      title: t("{name} ↔ 剪贴板", { name }),
      left: { kind: "text", text, label: t("剪贴板"), fileName: name },
      right: { kind: "file", root, relative, label: relative },
    });
  };
  const togglePinTab = (key: string) => {
    const next = new Set(latestPinned.current);
    if (!next.delete(key)) next.add(key);
    latestPinned.current = next;
    setPinnedTabs(next);
    setGroups(current => sortPinnedInGroup(current, key, next));
  };
  const cloneFileToSplit = (key: string) => {
    const source = latestFileTabs.current.find(tab => tab.key === key);
    if (!source) return;
    const baseKey = fileTabKey(source.rootId, source.relative);
    const copyKey = `${baseKey}#split-${++splitCopySeq.current}`;
    const copy: FileTab = { ...source, key: copyKey, touched: Date.now() };
    setFileTabs(current => [...current, copy]);
    setGroups(current => openSplitCopy(current, key, copyKey));
    showTabs();
  };
  const closeOtherTabs = (key: string) => closeGroupKeys((groupOf(latestGroups.current, key)?.keys ?? []).filter(row => row !== key && !latestPinned.current.has(row)));
  const savedTabsOf = (key: string) => {
    const group = groupOf(latestGroups.current, key);
    return group ? savedKeys(latestGroups.current, group.id, latestDirty.current, row => scratchIndex(row) !== null).filter(row => !latestPinned.current.has(row)) : [];
  };
  const groupTabsToClose = (groupId: string) => (latestGroups.current.groups.find(group => group.id === groupId)?.keys ?? []).filter(row => !latestPinned.current.has(row));
  const reopening = useRef(false);
  const reopenClosedTab = async () => {
    if (reopening.current) return;
    reopening.current = true;
    try {
      while (closedTabs.current.length) {
        const [entry, ...rest] = closedTabs.current;
        closedTabs.current = rest;
        if (allKeys(latestGroups.current).includes(entry.key)) continue;
        if (entry.kind === "file") {
          // A failed root list keeps the entry for the next try; a missing root or file skips it.
          let roots: WorkspaceRoot[];
          try { roots = (await listWorkspaceRoots()).roots; } catch { closedTabs.current = [entry, ...closedTabs.current]; return; }
          const root = isLocalFileRoot(entry.rootId) ? localFileRoot(entry.rootPath) : roots.find(row => row.id === entry.rootId && row.available && !row.scratch);
          if (!root) continue;
          try { await fileStat(rootTarget(root), entry.relative); } catch { continue; }
          setGroups(current => focusGroup(current, entry.groupId));
          openFileInTab(root, entry.relative);
        } else {
          let stored: number[];
          try { stored = (await scratchList())?.items?.map(item => item.index) ?? []; } catch { closedTabs.current = [entry, ...closedTabs.current]; return; }
          if (!stored.includes(entry.index)) continue;
          markScratchStored(entry.index);
          openScratchTab(entry.index, entry.groupId);
        }
        setGroups(current => groupOf(current, entry.key)?.id === entry.groupId ? reorderTab(current, entry.key, entry.position) : current);
        return;
      }
    } finally { reopening.current = false; }
  };
  const groupActions = {
    onSelectTab: selectTab,
    onCloseTab: (key: string) => void closeOneTab(key),
    onCloseOthers: (key: string) => void closeOtherTabs(key),
    // ADR0452: "close to the right" and "close saved" act on the tab's own group.
    onCloseToRight: (key: string) => void closeGroupKeys(keysToRight(latestGroups.current, key).filter(row => !latestPinned.current.has(row))),
    onCloseSaved: (key: string) => void closeGroupKeys(savedTabsOf(key)),
    canCloseSaved: (key: string) => savedTabsOf(key).length > 0,
    onTogglePin: togglePinTab,
    onCloneSplit: cloneFileToSplit,
    canCloneSplit: (key: string) => latestFileTabs.current.some(tab => tab.key === key),
    onCompareClipboard: (key: string) => {
      const file = latestFileTabs.current.find(tab => tab.key === key);
      if (!file) return;
      void compareFileWithClipboard({ id: file.rootId, path: file.rootPath, added_at_ms: 0, available: true }, file.relative, file.name);
    },
    onFocusGroup: (id: string) => setGroups(current => focusGroup(current, id)),
    onMoveTab: (key: string, groupId: string, index?: number) => { setGroups(current => moveTab(current, key, groupId, index)); touchFile(key); },
    onSplitTab: (key: string) => setGroups(current => splitRight(current, key)),
    onResizeGroups: (ratios: number[]) => setGroups(current => ratios.length === current.groups.length ? { ...current, ratios } : current),
    onNewScratch: (groupId: string) => void newScratch(groupId),
    // ADR0534: the tab strip's empty-space menu; pinned tabs resist "close all" like other bulk closes.
    onReopenTab: () => void reopenClosedTab(),
    canReopenTab: () => closedTabs.current.length > 0,
    onCloseGroup: (groupId: string) => void closeGroupKeys(groupTabsToClose(groupId)),
    canCloseGroup: (groupId: string) => groupTabsToClose(groupId).length > 0,
    // ADR0540: the empty editor area above the terminal opens quick open like ⌘P.
    onQuickOpen: () => setQuickOpen({ initialQuery: "" }),
    // ADR0443: right-clicking a scratch text or text file tab offers "Save As…".
    onSaveAs: (key: string) => saveTabAs(key),
    canSaveAs: (key: string) => scratchIndex(key) !== null || (latestFileTabs.current.some(tab => tab.key === key) && fileTextForSaveAs(key) !== null),
    // ADR0450: file tabs copy their full or root-relative path; scratch texts their file path.
    pathOf: (key: string) => {
      const file = latestFileTabs.current.find(tab => tab.key === key);
      if (file) return { full: joinPath(file.rootPath, file.relative), relative: file.relative };
      const index = scratchIndex(key);
      return index !== null && scratchDirectory ? { full: joinPath(scratchDirectory, `untitled-${index}.txt`) } : null;
    },
    onCopyText: (text: string) => void copyText(text, announce),
    // ADR0535: file tabs reveal their file through the same root-checked request as the file tree.
    canReveal: (key: string) => latestFileTabs.current.some(tab => tab.key === key),
    onReveal: (key: string) => {
      const file = latestFileTabs.current.find(tab => tab.key === key);
      if (!file) return;
      void revealFile(rootIdTarget(file.rootId), file.relative)
        .then(result => { if (!result?.accepted) throw new Error(); })
        .catch(() => announce(t("系统操作未确认，请先核对系统；不会自动重试。"), "warning"));
    },
  };
  // ADR0447: open file and scratch tabs come back after a restart. The saved value is read once the
  // Service is reachable; files whose root is gone (or scratch texts without a file) are dropped.
  // Nothing is saved until that attempt finished or the user opened a tab first.
  const tabsSettled = useRef(false);
  const latestGroups = useRef(groups);
  latestGroups.current = groups;
  const tabsStorage = () => { try { return window.localStorage; } catch { return null; } };
  const connected = isTauri && snapshot.connection === "connected";
  useEffect(() => {
    if (tabsSettled.current || !connected) return;
    const saved = loadWorkbenchTabs(tabsStorage());
    if (!saved) { tabsSettled.current = true; return; }
    let cancelled = false;
    const wantsScratch = saved.groups.some(group => group.tabs.some(tab => tab.kind === "scratch"));
    void Promise.all([listWorkspaceRoots(), wantsScratch ? scratchList() : Promise.resolve({ items: [] })]).then(([roots, stored]) => {
      if (cancelled || tabsSettled.current) return;
      tabsSettled.current = true;
      if (allKeys(latestGroups.current).length) return;
      const available = new Map(roots.roots.filter(root => root.available && !root.scratch).map(root => [root.id, root]));
      const scratch = new Set((stored?.items ?? []).map(item => item.index));
      const restored = restoreWorkbenchTabs(saved, tab => tab.kind === "file" ? available.has(tab.rootId) : scratch.has(tab.index), newGroupId, Date.now());
      if (!restored) return;
      for (const index of restored.scratch) markScratchStored(index);
      const files = restored.files.map(file => ({ ...file, rootPath: available.get(file.rootId)!.path }));
      for (const file of files) markFileOpen(file.key);
      replaceFileTabs(files);
      replaceScratchTabs(restored.scratch);
      setGroups(restored.groups);
      showTabs();
    }).catch(() => { /* retried when the connection returns; nothing was saved meanwhile */ });
    return () => { cancelled = true; };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connected]);
  useEffect(() => {
    if (!tabsSettled.current) {
      if (!allKeys(groups).length) return;
      tabsSettled.current = true;
    }
    saveWorkbenchTabs(tabsStorage(), serializeWorkbenchTabs(groups, fileTabs));
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [groups, fileTabs]);
  // ADR0449/ADR0459: quick open (⌘P / Ctrl+P) and Go to Line (⌃G / Ctrl+G).
  const [quickOpen, setQuickOpen] = useState<{ initialQuery: string } | null>(null);
  // ADR0451: the left pane shows the file tree or "search in files" (⌘⇧F / Ctrl+Shift+F).
  const [leftView, setLeftView] = useState<LeftView>("files");
  const [searchFocus, setSearchFocus] = useState(0);
  const [revealFileToken, setRevealFileToken] = useState(0);
  const [revealTreeEntry, setRevealTreeEntry] = useState<WorkspaceRevealRequest | null>(null);
  const showSearch = () => {
    workbench.update(current => ({ ...current, left: { ...current.left, open: true }, right: window.innerWidth < OVERLAY_BELOW ? { ...current.right, open: false } : current.right }));
    setLeftView("search"); setSearchFocus(value => value + 1);
  };
  const showFiles = () => {
    workbench.update(current => ({ ...current, left: { ...current.left, open: true }, right: window.innerWidth < OVERLAY_BELOW ? { ...current.right, open: false } : current.right }));
    setLeftView("files");
  };
  // ADR0453/ADR0459: the Git view.
  const showGit = () => {
    workbench.update(current => ({ ...current, left: { ...current.left, open: true }, right: window.innerWidth < OVERLAY_BELOW ? { ...current.right, open: false } : current.right }));
    setLeftView("git");
  };
  const revealActiveInFiles = () => {
    const key = focusedTab(latestGroups.current);
    if (!key || !latestFileTabs.current.some(tab => tab.key === key)) return;
    workbench.update(current => ({ ...current, left: { ...current.left, open: true }, right: window.innerWidth < OVERLAY_BELOW ? { ...current.right, open: false } : current.right }));
    setLeftView("files");
    setRevealFileToken(value => value + 1);
  };
  const focusGroupByIndex = (index: number) => {
    const target = latestGroups.current.groups[index];
    if (!target) return;
    setGroups(current => focusGroup(current, target.id));
    showTabs();
    requestAnimationFrame(() => {
      const section = document.querySelector<HTMLElement>(`[data-group-id="${CSS.escape(target.id)}"]`);
      (section?.querySelector<HTMLElement>(".cm-content") ?? section?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]'))?.focus();
    });
  };
  const stepGroupTab = (delta: 1 | -1) => {
    const current = latestGroups.current;
    const group = current.groups.find(row => row.id === current.focused) ?? current.groups[0];
    if (!group || group.keys.length < 2) return;
    const index = group.active ? group.keys.indexOf(group.active) : 0;
    const nextKey = group.keys[(Math.max(0, index) + delta + group.keys.length) % group.keys.length];
    selectTab(nextKey);
    showTabs();
    requestAnimationFrame(() => {
      const section = document.querySelector<HTMLElement>(`[data-group-id="${CSS.escape(group.id)}"]`);
      (section?.querySelector<HTMLElement>(".cm-content") ?? section?.querySelector<HTMLElement>(`[data-tab-key="${CSS.escape(nextKey)}"] [role="tab"]`))?.focus();
    });
  };
  const toggleFocusEditorTerminal = () => {
    const inTerminal = !!(document.activeElement as HTMLElement | null)?.closest(".terminal-workspace");
    const hasTabs = allKeys(latestGroups.current).length > 0;
    if (inTerminal && hasTabs) {
      showTabs();
      requestAnimationFrame(() => {
        const groupId = latestGroups.current.focused;
        const section = document.querySelector<HTMLElement>(`[data-group-id="${CSS.escape(groupId)}"]`) ?? document.querySelector<HTMLElement>("#workbench-tabs");
        (section?.querySelector<HTMLElement>(".cm-content") ?? section?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]'))?.focus();
      });
    } else {
      workbench.update(current => ({ ...current, bottom: { open: true } }));
      requestAnimationFrame(() => {
        (document.querySelector<HTMLElement>(".terminal-workspace .xterm-helper-textarea") ?? document.querySelector<HTMLElement>("#workbench-terminal button"))?.focus();
      });
    }
  };
  const jumpActiveLine = (line: number, column?: number) => {
    const key = focusedTab(latestGroups.current);
    if (!key) return;
    const isFile = latestFileTabs.current.some(tab => tab.key === key);
    const isScratch = scratchIndex(key) !== null;
    if (!isFile && !isScratch) return;
    showTabs();
    setFileReveals(current => ({ ...current, [key]: { line, ...(column ? { column } : {}), token: ++revealToken.current } }));
  };
  const workbenchShortcutActions = useRef<Partial<Record<ShortcutId, () => void>>>({});
  workbenchShortcutActions.current = {
    commandPalette: () => setQuickOpen({ initialQuery: ">" }),
    quickOpen: () => setQuickOpen({ initialQuery: "" }),
    goToLine: () => setQuickOpen({ initialQuery: ":" }),
    goToSymbol: () => setQuickOpen({ initialQuery: "@" }),
    searchFiles: showSearch,
    showFiles,
    showGit,
    revealActiveFile: revealActiveInFiles,
    newSession: () => { if (isTauri && online) newSession(); },
    toggleLeftPane: () => workbench.update(current => ({ ...current, left: { ...current.left, open: !current.left.open }, right: window.innerWidth < OVERLAY_BELOW && !current.left.open ? { ...current.right, open: false } : current.right })),
    toggleBottomPane: () => {
      const hasTop = allKeys(latestGroups.current).length > 0;
      if (hasTop || Boolean(activeTerminal || listRecord)) {
        workbench.update(current => ({ ...current, bottom: { open: !current.bottom.open } }));
      } else {
        document.querySelector<HTMLElement>(".terminal-workspace .xterm-helper-textarea")?.focus();
      }
    },
    toggleRightPane: () => workbench.update(current => ({ ...current, right: { ...current.right, open: !current.right.open }, left: window.innerWidth < OVERLAY_BELOW && !current.right.open ? { ...current.left, open: false } : current.left })),
    toggleFocusEditorTerminal,
    closeTab: () => {
      if (!centerVisibility(workbench.layout, allKeys(latestGroups.current).length > 0).top) return;
      const key = focusedTab(latestGroups.current);
      if (key) void closeOneTab(key);
    },
    reopenTab: () => void reopenClosedTab(),
    newScratch: () => void newScratch(latestGroups.current.focused),
    splitEditor: () => {
      if (!centerVisibility(workbench.layout, allKeys(latestGroups.current).length > 0).top) return;
      const key = focusedTab(latestGroups.current);
      if (key && canSplit(latestGroups.current, key)) setGroups(current => splitRight(current, key));
    },
    prevTab: () => stepGroupTab(-1),
    nextTab: () => stepGroupTab(1),
    focusGroup1: () => focusGroupByIndex(0),
    focusGroup2: () => focusGroupByIndex(1),
    focusGroup3: () => focusGroupByIndex(2),
    saveAs: () => {
      if (!centerVisibility(workbench.layout, allKeys(latestGroups.current).length > 0).top) return;
      const key = focusedTab(latestGroups.current);
      if (key && groupActions.canSaveAs(key)) saveTabAs(key);
    },
  };
  // ADR0452: most recently used order of the top tabs, for ⌃Tab.
  const recentTabs = useRef<string[]>([]);
  useEffect(() => { recentTabs.current = touchRecent(recentTabs.current, focusedTab(groups), allKeys(groups)); }, [groups]);
  const [switcher, setSwitcherState] = useState<{ order: string[]; index: number } | null>(null);
  const switcherRef = useRef(switcher);
  const setSwitcher = (next: typeof switcher) => { switcherRef.current = next; setSwitcherState(next); };
  /** Shows the chosen tab (or cancels with `null`) and puts the focus on its tab button. */
  const finishSwitch = (index: number | null) => {
    const current = switcherRef.current;
    setSwitcher(null);
    const key = current && index !== null ? current.order[index] : undefined;
    if (!key || !allKeys(latestGroups.current).includes(key)) return;
    selectTab(key); showTabs();
    requestAnimationFrame(() => document.querySelector<HTMLElement>(`[data-tab-key="${CSS.escape(key)}"] [role=tab]`)?.focus());
  };
  const finishSwitchRef = useRef(finishSwitch);
  finishSwitchRef.current = finishSwitch;
  useEffect(() => {
    if (!isTauri) return;
    const platform = snapshot.platform;
    const handledIds: readonly ShortcutId[] = [
      "commandPalette", "quickOpen", "goToLine", "goToSymbol", "searchFiles", "showFiles", "showGit", "revealActiveFile", "newSession",
      "toggleLeftPane", "toggleBottomPane", "toggleRightPane", "toggleFocusEditorTerminal",
      "closeTab", "reopenTab", "newScratch", "splitEditor",
      "prevTab", "nextTab", "focusGroup1", "focusGroup2", "focusGroup3", "saveAs",
    ];
    const keydown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || isRecordingShortcut()) return;
      // ⌃Tab / ⌃⇧Tab on both platforms, terminal included (shells do not use it).
      if (event.key === "Tab" && event.ctrlKey && !event.metaKey && !event.altKey) {
        if (document.querySelector("dialog[open]")) return;
        const current = switcherRef.current;
        const open = allKeys(latestGroups.current);
        const order = current?.order ?? recentTabs.current.filter(key => open.includes(key));
        if (order.length < 2) return;
        event.preventDefault(); event.stopPropagation();
        setSwitcher({ order, index: switcherIndex(order.length, current?.index ?? null, event.shiftKey) });
        return;
      }
      if (switcherRef.current && event.key === "Escape") { event.preventDefault(); event.stopPropagation(); finishSwitchRef.current(null); return; }
      const chord = chordFromEvent(event);
      if (!chord) return;
      const matched = handledIds.find(id => getShortcut(id, platform) === chord);
      if (!matched) return;
      if (document.querySelector("dialog[open]")) return;
      const inTerminal = event.target instanceof Element && !!event.target.closest(".xterm");
      if (inTerminal && (matched === "saveAs" || shouldYieldToTerminal(chord))) return;
      event.preventDefault(); event.stopPropagation();
      workbenchShortcutActions.current[matched]?.();
    };
    // Releasing ⌃ picks the highlighted tab; leaving the window cancels.
    const keyup = (event: KeyboardEvent) => { if (event.key === "Control" && switcherRef.current) finishSwitchRef.current(switcherRef.current.index); };
    const blur = () => { if (switcherRef.current) finishSwitchRef.current(null); };
    window.addEventListener("keydown", keydown, true);
    window.addEventListener("keyup", keyup, true);
    window.addEventListener("blur", blur);
    return () => { window.removeEventListener("keydown", keydown, true); window.removeEventListener("keyup", keyup, true); window.removeEventListener("blur", blur); };
  }, [snapshot.platform]);
  const beforeRootRemove = async (root: WorkspaceRoot) => {
    const unsaved = latestFileTabs.current.filter(tab => tab.rootId === root.id && latestDirty.current.has(tab.key));
    return !unsaved.length || confirmDiscard(t("「{name}」中有 {count} 个文件未保存，移除后这些修改将丢失。", { name: root.path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? root.path, count: unsaved.length }));
  };
  // ADR0431: the Desktop holds a main-window close while edits are unsaved and asks here.
  const unsaved = dirtyFiles.size > 0;
  useEffect(() => { if (isTauri) void setUnsavedEdits(unsaved).catch(() => undefined); }, [unsaved]);
  useEffect(() => {
    if (!isTauri) return;
    let stop: (() => void) | undefined;
    let stopped = false;
    void import("@tauri-apps/api/event").then(({ listen }) => listen(UNSAVED_CLOSE_EVENT, () => {
      void confirmDiscard(t("有 {count} 个文件未保存，关闭窗口后这些修改将丢失。", { count: latestDirty.current.size })).then(discard => { if (discard) void closeDiscardingEdits().catch(() => undefined); });
    })).then(unlisten => { if (stopped) unlisten(); else stop = unlisten; }).catch(() => undefined);
    return () => { stopped = true; stop?.(); };
  }, []);
  // ADR0442: the system menu's "Save As…" saves the focused scratch text or file tab.
  const saveAsMenu = useRef<() => void>(() => undefined);
  useEffect(() => {
    if (!isTauri) return;
    let stop: (() => void) | undefined;
    let stopped = false;
    void import("@tauri-apps/api/event").then(({ listen }) => listen(SAVE_AS_EVENT, () => saveAsMenu.current()))
      .then(unlisten => { if (stopped) unlisten(); else stop = unlisten; }).catch(() => undefined);
    // ADR0443: the menu item exists only while a text editor has focus.
    const untrack = trackSaveAsAvailability();
    return () => { stopped = true; stop?.(); untrack(); };
  }, []);
  // ADR0444: deleting or renaming workspace entries keeps open tabs in step.
  const [entryDelete, setEntryDelete] = useState<{ message: string; resolve: (confirmed: boolean) => void } | null>(null);
  const [gitRollback, setGitRollback] = useState<{ message: string; resolve: (confirmed: boolean) => void } | null>(null);
  const below = (relative: string, path: string) => path === relative || path.startsWith(`${relative}/`);
  const affectedFiles = (root: WorkspaceRoot, relative: string) => latestFileTabs.current.filter(tab => tab.rootId === root.id && below(relative, tab.relative));
  const affectedScratch = (root: WorkspaceRoot, relative: string) => root.scratch ? latestScratch.current.filter(index => below(relative, `untitled-${index}.txt`)) : [];
  const forgetScratchTabs = (indexes: number[]) => {
    if (!indexes.length) return;
    for (const index of indexes) forgetScratch(index);
    closeTabs(new Set(indexes.map(scratchKey)));
  };
  const entryHandlers = {
    confirmDelete: (root: WorkspaceRoot, entry: { relative: string; name: string; directory: boolean }) => {
      const mac = snapshot.platform === "macos";
      const message = entry.directory
        ? (mac ? t("「{name}」及其中的所有内容将移到废纸篓。", { name: entry.name }) : t("「{name}」及其中的所有内容将移到回收站。", { name: entry.name }))
        : (mac ? t("「{name}」将移到废纸篓。", { name: entry.name }) : t("「{name}」将移到回收站。", { name: entry.name }));
      const unsaved = affectedFiles(root, entry.relative).filter(tab => latestDirty.current.has(tab.key)).length;
      return new Promise<boolean>(resolve => setEntryDelete({ message: unsaved ? `${message}${t("其中 {count} 个已打开的文件有未保存的修改，删除后这些修改将丢失。", { count: unsaved })}` : message, resolve }));
    },
    beforeRename: async (root: WorkspaceRoot, relative: string) => {
      if (affectedFiles(root, relative).some(tab => latestDirty.current.has(tab.key))) { announce(t("有未保存的修改，请先保存后再重命名。"), "warning"); return false; }
      for (const index of affectedScratch(root, relative)) await flushScratch(index);
      return true;
    },
    deleted: (root: WorkspaceRoot, relative: string) => {
      const files = affectedFiles(root, relative).map(tab => tab.key);
      if (files.length) closeTabs(new Set(files));
      forgetScratchTabs(affectedScratch(root, relative));
      if (root.scratch) scratchFilesChanged();
    },
    renamed: (root: WorkspaceRoot, from: string, to: string) => {
      const reopen = affectedFiles(root, from).map(tab => `${to}${tab.relative.slice(from.length)}`);
      const scratch = affectedScratch(root, from);
      if (scratch.length) reopen.push(to);
      const files = affectedFiles(root, from).map(tab => tab.key);
      if (files.length) closeTabs(new Set(files));
      forgetScratchTabs(scratch);
      if (root.scratch) scratchFilesChanged();
      for (const relative of reopen) openFileInTab(root, relative);
    },
    // ADR0466 (M11-T40): IDEA-like Git submenu of the file tree; writes are undoable in the Git view.
    git: {
      diff: (root: WorkspaceRoot, entry: { target: DiffTabModel["target"]; repository: DiffTabModel["repository"]; path: string }) =>
        openDiffTab({ root, target: entry.target, repository: entry.repository, path: entry.path, mode: "head_worktree" }),
      history: (root: WorkspaceRoot, entry: { target: LogTabModel["target"]; repository: LogTabModel["repository"]; path: string }, directory: boolean) =>
        openLogTab({ root, target: entry.target, repository: entry.repository, ...(entry.path ? { filter: { path: entry.path, follow: !directory } } : {}) }),
      annotate: (root: WorkspaceRoot, relative: string) => { requestBlame(fileTabKey(root.id, relative)); openFileInTab(root, relative); },
      write: (root: WorkspaceRoot, entry: Parameters<typeof runEntryWrite>[0], kind: GitEntryWrite, item: { relative: string; name: string; directory: boolean }) => void (async () => {
        if (kind === "rollback") {
          if (affectedFiles(root, item.relative).some(tab => latestDirty.current.has(tab.key))) { announce(t("有未保存的修改，请先保存后再回滚。"), "warning"); return; }
          const trash = snapshot.platform === "macos" ? t("废纸篓") : t("回收站");
          const message = item.directory
            ? t("将「{name}」中所有未提交的改动（含已暂存）恢复为 HEAD 版本，新增和未跟踪的文件移到{trash}。此操作无法撤销。", { name: item.name, trash })
            : t("将「{name}」未提交的改动（含已暂存）恢复为 HEAD 版本；新增或未跟踪的文件移到{trash}。此操作无法撤销。", { name: item.name, trash });
          if (!await new Promise<boolean>(resolve => setGitRollback({ message, resolve }))) return;
        }
        try {
          const { result, count } = await runEntryWrite(entry, kind);
          if (!result) announce(kind === "stage" ? t("「{name}」没有需要暂存的改动。", { name: item.name }) : kind === "unstage" ? t("「{name}」没有已暂存的改动。", { name: item.name }) : t("「{name}」没有可回滚的改动。", { name: item.name }));
          else if (result.outcome === "succeeded") announce(kind === "stage" ? t("已暂存「{name}」中的 {count} 个路径。", { name: item.name, count })
            : kind === "unstage" ? t("已从暂存区移除「{name}」中的 {count} 个路径。", { name: item.name, count })
            : t("已回滚「{name}」中的 {count} 个路径。", { name: item.name, count }));
          else announce(result.outcome === "unknown" ? t("操作结果未知，已重新读取状态；不会自动重试。") : t("Git 操作失败。"), "warning");
        } catch (error) { announce(gitWriteError(error), "warning"); }
        finally { notifyWorkspaceChanged(); }
      })(),
    },
  };
  // Removing a root closes the files that belonged to it.
  const rootsChanged = (roots: WorkspaceRoot[]) => {
    autoGroups.setRoots(roots);
    setScratchDirectory(roots.find(root => root.scratch)?.path ?? null);
    const ids = new Set(roots.map(root => root.id));
    const gone = latestFileTabs.current.filter(tab => !ids.has(tab.rootId) && !isLocalFileRoot(tab.rootId)).map(tab => tab.key);
    if (gone.length) closeTabs(new Set(gone));
  };
  const [historyOpen, setHistoryOpen] = useState(false);
  // ADR0441: hovering a tab shows its path; the scratch folder comes from the workspace roots.
  const [scratchDirectory, setScratchDirectory] = useState<string | null>(null);
  const markViewed = (sessionId: string | null | undefined) => {
    const session = snapshot.sessions.find(row => row.id === sessionId);
    if (!isTauri || snapshot.connection !== "connected" || !session || session.stale || !session.nativeTurnId || !attention.hasCompletion(session.id)) return;
    // Capture the observed turn before navigation or any asynchronous refresh.
    const targets = [[session.id, session.nativeTurnId]];
    void (async () => {
      try {
        await invoke("completion_clear", { targets });
        await refresh();
        await attention.refresh();
      } catch { announce(t("未读标记清理失败，请重试。"), "danger"); }
    })();
  };
  const openEmbedded = (entry: EmbeddedTerminal) => {
    if (!embeddedError) markViewed(displayTerminalSessionId(entry));
    setEmbedded(previous => previous.some(row => terminalKey(row.terminal) === terminalKey(entry.terminal))
      ? previous.map(row => terminalKey(row.terminal) === terminalKey(entry.terminal) ? entry : row) : [...previous, entry]);
    // Opening a terminal always shows the terminal area.
    showBottom();
    setListRecord(null);
    setTerminalRecord(null);
    setActiveTerminal(entry);
    setTerminalSelection(value => value + 1);
  };
  const openSession = (sessionId: string) => {
    markViewed(sessionId);
    setTerminalRecord(null);
    setListRecord(sessionId);
    showBottom();
  };
  const openTerminalRecord = (request: TerminalRecordRequest) => {
    setListRecord(null);
    setTerminalRecord(current => ({ terminalKey: request.terminalKey, sessionId: request.session.id, target: request.target, sequence: (current?.sequence ?? 0) + 1 }));
    showBottom();
  };
  // ADR0594: a notification or mini window request shows the session's built-in terminal when it has one.
  const handledOpenRequest = useRef(0);
  useEffect(() => {
    if (!openRequest || openRequest.sequence <= handledOpenRequest.current) return;
    const { id, sequence } = openRequest;
    handledOpenRequest.current = sequence;
    const openTerminal = () => {
      const latest = targets.current;
      const entry = terminalForSession(latest.embedded.filter(row => !latest.hiddenKeys.has(`embedded:${terminalKey(row.terminal)}`)), id);
      if (!entry) return false;
      if (displayTerminalSessionId(entry) !== id) markViewed(id);
      openEmbedded(entry);
      return true;
    };
    if (openTerminal()) return;
    if (!snapshot.sessions.find(row => row.id === id)?.embeddedTerminal) { openSession(id); return; }
    // The terminal list is not polled while the window is hidden, so read it once before giving up.
    void refreshEmbedded().then(() => {
      if (mounted.current && handledOpenRequest.current === sequence && !openTerminal()) openSession(id);
    });
  }, [openRequest]);
  // ADR0495: run a mini window menu/header action with the same handlers and checks as this list's rows.
  const handledMiniAction = useRef(0);
  useEffect(() => {
    const request = miniAction;
    if (!request || request.sequence <= handledMiniAction.current) return;
    if (request.kind === "new_session") { handledMiniAction.current = request.sequence; newSession(); return; }
    if (request.kind === "rename_group") {
      handledMiniAction.current = request.sequence;
      const path = request.path ?? "";
      setRenamingGroup(path); setGroupNameDraft(catalogGroupName(path, catalogPreferences)); setGroupSaveError(false);
      return;
    }
    const session = snapshot.sessions.find(row => row.id === request.sessionId && !row.stale);
    const entry = session?.embeddedTerminal ? embedded.find(row => linkedSessionFor(row)?.id === session.id) : undefined;
    if (session?.embeddedTerminal && !entry && !embeddedRead) return;
    handledMiniAction.current = request.sequence;
    const unavailable = () => announce(t("会话不可用，请刷新列表后重试。"), "warning");
    if (!session || !online || (session.embeddedTerminal && !entry)) { unavailable(); return; }
    if (request.kind === "guard") {
      if (pendingGuardIds.current.has(session.id) || (!guardEnabledFor(session) && session.canGuard !== true)) { unavailable(); return; }
      void runGuardToggle(session, entry ? { sessionId: session.id, terminalKey: terminalKey(entry.terminal), uuid: terminalUuidTarget(entry, session.id) } : undefined);
    } else if (request.kind === "settings") void openGuard(session, entry);
    else if (request.kind === "same_directory") {
      if (entry) newSession(embeddedSessionPreset(entry, workspaceSessions));
      else if (session.project && !discovery?.error) newSession(nativeSessionPreset(session));
      else unavailable();
    } else if (request.kind === "close") {
      if (entry) setEmbeddedCloseTarget(entry);
      else if (!closeUnavailable(session)) void previewClosure(session);
      else unavailable();
    }
  }, [miniAction, embedded, embeddedRead, snapshot.sessions]);
  const [guard, setGuard] = useState<GuardTarget | null>(null);
  const [closeTarget, setCloseTarget] = useState<{ session: SessionSummary; process: ConversationProcessIdentity | null; error: boolean } | null>(null);
  const [previewing, setPreviewing] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const closePreviewRequest = useRef(0);
  const [pendingGuards, setPendingGuards] = useState<Set<string>>(() => new Set());
  const [guardOverrides, setGuardOverrides] = useState<Record<string, boolean>>({});
  const pendingGuardIds = useRef(new Set<string>());
  const pendingGuardTargets = useRef(new Map<string, boolean>());
  const guardEnabledFor = (session: SessionSummary) => guardOverrides[session.id] ?? session.guardEnabled;
  useEffect(() => {
    setGuardOverrides((current) => {
      let changed = false;
      const next = { ...current };
      for (const [sessionId, enabled] of Object.entries(current)) {
        if (snapshot.sessions.find((session) => session.id === sessionId)?.guardEnabled === enabled) {
          delete next[sessionId];
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, [snapshot.sessions]);
  // Keep hidden closure targets out of both catalog surfaces and guard links.
  const workspaceSessions = useMemo(() => {
    const rows = [...snapshot.sessions];
    for (const record of closureState.records) {
      if (record.state === "failed" && record.target.kind === "native") {
        const session = record.target.session;
        if (!rows.some(row => row.id === session.id)) rows.push({ ...session, stale: true });
      }
    }
    return rows.filter(session => !hiddenKeys.has(`native:${session.id}`));
  }, [snapshot.sessions, closureState, hiddenKeys]);
  const activeSessions = useMemo(() => workspaceSessions.filter(session => !session.embeddedTerminal), [workspaceSessions]);
  const endedHistories = workspaceSessions.filter(session => session.embeddedTerminal && !embedded.some(entry =>
    terminalUuidTarget(entry, session.id) || entry.linked_session_id === session.id || entry.active_session_id === session.id || entry.associated_session_ids?.includes(session.id)));
  const catalogTotal = activeSessions.length + embedded.length;
  // ADR0513: workspace root, then Git repository, then the directory itself; manual moves win.
  const autoGroups = useSessionAutoGroups([...activeSessions.map(session => session.project), ...embedded.map(entry => entry.terminal.working_directory), ...(activeTerminal ? [activeTerminal.terminal.working_directory] : [])], isTauri);
  const groupPathOf = (key: string, path: string) => catalogGroupPath(key, autoGroups.groupOf(path), catalogPreferences);
  useEffect(() => { onCatalogCountChange?.(catalogTotal); }, [catalogTotal, onCatalogCountChange]);
  const sessions = useMemo(() => {
    const search = query.trim().toLowerCase();
    return activeSessions.filter((session) => (tool === "all" || session.tool === tool) && (!search || `${session.name} ${session.project} ${session.id} ${catalogGroupName(groupPathOf(`native:${session.id}`, session.project), catalogPreferences)}`.toLowerCase().includes(search)));
  }, [activeSessions, tool, query, catalogPreferences, autoGroups.groupOf]);
  const embeddedRows = useMemo(() => activeTerminal && !embedded.some(row => terminalKey(row.terminal) === terminalKey(activeTerminal.terminal)) ? [activeTerminal, ...embedded] : embedded, [activeTerminal, embedded]);
  // ADR0365: a default Shell showing Codex is named like a launched Codex terminal (display only).
  const embeddedNames = useMemo(() => embeddedDisplayNames(embeddedRows, entry => embeddedError ? entry.terminal.display_name
    : displayTerminalName(entry, displayTerminalTool(embedded.find(row => terminalKey(row.terminal) === terminalKey(entry.terminal)) ?? entry, workspaceSessions))), [embeddedRows, embedded, embeddedError, workspaceSessions]);
  const matchedEmbedded = useMemo(() => {
    const search = query.trim().toLowerCase();
    return embeddedRows.filter((entry) => (tool === "all" || displayTerminalTool(entry, workspaceSessions) === tool)
      && (!search || `${entry.terminal.display_name} ${embeddedNames.get(terminalKey(entry.terminal)) ?? ""} ${entry.terminal.working_directory} ${entry.terminal.command} ${entry.terminal.terminal_id} ${catalogGroupName(groupPathOf(`embedded:${terminalKey(entry.terminal)}`, entry.terminal.working_directory), catalogPreferences)}`.toLowerCase().includes(search)));
  }, [embeddedRows, embeddedNames, query, tool, workspaceSessions, catalogPreferences, autoGroups.groupOf]);
  const catalogItems = useMemo<CatalogItem[]>(() => {
    const items: CatalogItem[] = [];
    if (catalogKind !== "native") {
      for (const entry of matchedEmbedded) items.push({ kind: "embedded", path: entry.terminal.working_directory, entry });
    }
    if (catalogKind !== "embedded") {
      for (const session of sessions) items.push({ kind: "native", path: session.project, session });
    }
    return items;
  }, [catalogKind, matchedEmbedded, sessions]);
  const pages = Math.max(1, Math.ceil(catalogItems.length / PAGE_SIZE));
  const currentPage = Math.min(page, pages);
  const start = (currentPage - 1) * PAGE_SIZE;
  const projectGroups = useMemo(() => groupSessionsByProject(catalogItems, item => groupPathOf(catalogItemKey(item), item.path)), [catalogItems, catalogPreferences, autoGroups.groupOf]);
  const visibleGroups = pageSessionGroups(projectGroups, start, PAGE_SIZE);
  const allCatalogItems: CatalogItem[] = [...embeddedRows.map(entry => ({ kind: "embedded" as const, path: entry.terminal.working_directory, entry })), ...activeSessions.map(session => ({ kind: "native" as const, path: session.project, session }))];
  const moveGroups = [...new Set(allCatalogItems.map(item => groupPathOf(catalogItemKey(item), item.path)))];
  // ADR0513: moving a row into its automatic group drops the manual move instead of storing it;
  // `ownGroup` is the "own group" drop zone: the row's own directory, even if no group shows it.
  const moveItem = (key: string, path: string | null, ownGroup = false) => {
    const item = allCatalogItems.find(row => catalogItemKey(row) === key);
    const target = ownGroup ? item?.path : path;
    if (item && target != null && (ownGroup || moveGroups.includes(target))) {
      const groups = { ...catalogPreferences.groups };
      if (target === autoGroups.groupOf(item.path)) delete groups[key]; else groups[key] = target;
      const changed = groups[key] !== catalogPreferences.groups[key] || Object.hasOwn(groups, key) !== Object.hasOwn(catalogPreferences.groups, key);
      if (!changed || saveCatalog({ ...catalogPreferences, groups })) setCollapsedProjects(paths => paths.filter(value => value !== target));
    }
    draggingItem.current = null; setDropGroup(null); setDragActive(false);
  };
  const actionLabel = (text: string) => <span className="catalog-action-label">{text}</span>;
  const dragProps = (key: string) => ({
    // The "own group" zone appears on the next frame: changing the DOM inside dragstart can cancel the drag.
    onDragStart: (event: import("react").DragEvent) => { if ((event.target as HTMLElement).closest(".catalog-more, .session-quick-actions, .outer-session-config")) { event.preventDefault(); return; } draggingItem.current = key; event.dataTransfer.effectAllowed = "move"; event.dataTransfer.setData("application/x-vibe-session", key); window.setTimeout(() => { if (draggingItem.current === key) setDragActive(true); }); },
    onDragEnd: () => { draggingItem.current = null; setDropGroup(null); setDragActive(false); },
  });
  useLayoutEffect(() => { navigation.current = { ...navigation.current, query, tool, page: currentPage, scrollY: navigation.current.scrollY, collapsedProjects, catalogKind }; }, [navigation, query, tool, currentPage, collapsedProjects, catalogKind]);
  useEffect(() => { if (page !== currentPage) setPage(currentPage); }, [page, currentPage]);
  const changePage = (value: number) => {
    setPage(Math.max(1, Math.min(pages, value || 1)));
    panel.current?.scrollIntoView({ block: "start" });
  };
  const targets = useRef({ embedded, embeddedError, sessions: snapshot.sessions, connection: snapshot.connection, hiddenKeys });
  targets.current = { embedded, embeddedError, sessions: snapshot.sessions, connection: snapshot.connection, hiddenKeys };
  const targetIsCurrent = (target: GuardTarget) => {
    if (!target.terminalKey) return true;
    const latest = targets.current;
    return mounted.current && !latest.embeddedError && latest.connection === "connected"
      && !latest.hiddenKeys.has(`embedded:${target.terminalKey}`)
      && !latest.hiddenKeys.has(`native:${target.sessionId}`)
      && latest.sessions.some(session => session.id === target.sessionId && !session.stale)
      && (target.uuid ? JSON.stringify(terminalUuidTarget(latest.embedded.find(row => terminalKey(row.terminal) === target.terminalKey), target.sessionId)) === JSON.stringify(target.uuid)
        : currentTerminalSessionId(latest.embedded.find(row => terminalKey(row.terminal) === target.terminalKey)) === target.sessionId);
  };
  const verifyTarget = async (target: GuardTarget) => {
    if (!target.terminalKey) return;
    if (!targetIsCurrent(target)) throw new Error(t("会话不可用，请刷新列表后重试。"));
    if (target.uuid) await validateUuidTarget(target.uuid);
    const startedAt = closures.beginRead();
    let values: EmbeddedTerminal[];
    try { values = await listEmbedded(); }
    catch (error) { failEmbeddedRead(startedAt); throw error; }
    // Use the returned evidence immediately; do not wait for a React render to revoke a target.
    if (!acceptEmbeddedRead(values, startedAt)) throw new Error(t("会话不可用，请刷新列表后重试。"));
    if (!targetIsCurrent(target)) throw new Error(t("会话不可用，请刷新列表后重试。"));
  };
  const guardSession = guard && targetIsCurrent(guard) ? snapshot.sessions.find(session => session.id === guard.sessionId) : undefined;
  const renamingSession = renaming && (!renaming.target || targetIsCurrent(renaming.target)) ? renaming.session : undefined;
  useEffect(() => { if (guard && !guardSession) setGuard(null); }, [guard, guardSession]);
  useEffect(() => { if (renaming && !renamingSession) setRenaming(null); }, [renaming, renamingSession]);
  const guardSettings = guardSession ? {
    ...retrySettings,
    guardContinuation: snapshot.preferences?.guard_continuations[guardSession.id] ?? t("继续"),
  } : { ...retrySettings, guardContinuation: t("继续") };
  const unread = !!discovery && !discovery.timestamp;
  const discovering = unread && discovery.loading;
  const online = isTauri && snapshot.connection === "connected" && !busy;
  const manualRefresh = async () => {
    if (refreshing) return;
    setRefreshing(true);
    setReplyRefresh(value => value + 1);
    autoGroups.refresh();
    try { await Promise.allSettled([Promise.resolve(refresh()), refreshEmbedded()]); } finally { setRefreshing(false); }
  };
  const runGuardToggle = async (session: SessionSummary, target?: GuardTarget) => {
    if (pendingGuardIds.current.has(session.id)) return;
    const previousEnabled = guardEnabledFor(session);
    const targetEnabled = !previousEnabled;
    pendingGuardIds.current.add(session.id);
    pendingGuardTargets.current.set(session.id, targetEnabled);
    setPendingGuards(new Set(pendingGuardIds.current));
    try {
      if (target) await verifyTarget(target);
      const continuation = snapshot.preferences?.guard_continuations[session.id] ?? t("继续");
      const context = target?.uuid ? await uuidContext(target.uuid) : undefined;
      await configureGuard(session.id, targetEnabled, continuation, retrySettings, undefined, context);
      setGuardOverrides((current) => ({ ...current, [session.id]: targetEnabled }));
      announce(targetEnabled ? t("守护已开启。") : t("守护已关闭。"));
    } catch {
      setGuardOverrides((current) => {
        const next = { ...current };
        if (previousEnabled === session.guardEnabled) delete next[session.id];
        else next[session.id] = previousEnabled;
        return next;
      });
      announce(t("守护操作未确认，请核对状态后重试。"), "warning");
    } finally {
      pendingGuardIds.current.delete(session.id);
      pendingGuardTargets.current.delete(session.id);
      setPendingGuards(new Set(pendingGuardIds.current));
      // Reconcile the optimistic label in the background without waiting for
      // unrelated terminal or remote snapshot reads.
      void Promise.resolve(reconcile()).catch(() => undefined);
    }
  };
  // ADR0511: running built-in terminals offered as scheduled-task targets (exact current session only).
  const [automationOpen, setAutomationOpen] = useState(false);
  const automationTerminals = useMemo<TerminalChoice[]>(() => embeddedError ? [] : embedded.filter(entry => entry.terminal.state === "running").map(entry => {
    const id = observedTerminalSessionId(entry);
    const session = id ? workspaceSessions.find(row => row.id === id && !row.stale) : undefined;
    return { key: terminalKey(entry.terminal), sessionId: session?.id ?? null, tool: session?.tool ?? displayTerminalTool(entry, workspaceSessions) ?? null, name: embeddedNames.get(terminalKey(entry.terminal)) ?? entry.terminal.display_name, directory: entry.terminal.working_directory };
  }), [embedded, embeddedError, workspaceSessions, embeddedNames]);
  const linkedSessionFor = (entry: EmbeddedTerminal) => {
    if (embeddedError) return undefined;
    const linkedId = observedTerminalSessionId(embedded.find(row => terminalKey(row.terminal) === terminalKey(entry.terminal)));
    return linkedId && !hiddenKeys.has(`native:${linkedId}`) ? snapshot.sessions.find(session => session.id === linkedId) : undefined;
  };
  // ADR0365: what the row shows (type, reply preview, unread). Actions keep using linkedSessionFor.
  const displayedSessionFor = (entry: EmbeddedTerminal) => {
    if (embeddedError) return undefined;
    const shownId = displayTerminalSessionId(embedded.find(row => terminalKey(row.terminal) === terminalKey(entry.terminal)));
    return shownId && !hiddenKeys.has(`native:${shownId}`) ? snapshot.sessions.find(session => session.id === shownId) : undefined;
  };
  const sessionGuardButton = (session: SessionSummary, target?: GuardTarget) => {
    const pending = pendingGuards.has(session.id);
    const enabled = pending ? (pendingGuardTargets.current.get(session.id) ?? guardEnabledFor(session)) : guardEnabledFor(session);
    return <button type="button" className={`button guard-toggle ${pending ? "is-loading " : ""}${enabled ? "danger" : "subtle"}`} aria-label={enabled ? t("关闭守护") : t("开启守护")} title={enabled ? t("关闭守护") : t("开启守护")} aria-busy={pending} aria-pressed={enabled} disabled={session.stale || !isTauri || snapshot.connection !== "connected" || pending || (!enabled && session.canGuard !== true)} onClick={() => void runGuardToggle(session, target)}><Icon name="shield" /><span className="catalog-action-label">{pending ? enabled ? t("正在关闭…") : t("正在开启…") : enabled ? t("关闭守护") : t("开启守护")}</span></button>;
  };
  const embeddedGuardButton = (entry: EmbeddedTerminal) => {
    const session = linkedSessionFor(entry);
    if (!session) return <button type="button" className="button subtle guard-toggle" aria-label={t("开启守护")} title={t("内置终端会在原生会话的进程身份可核验后自动关联；不按目录、名称或时间猜测绑定。")} disabled><Icon name="shield" /><span className="catalog-action-label">{t("开启守护")}</span></button>;
    return sessionGuardButton(session, { sessionId: session.id, terminalKey: terminalKey(entry.terminal), uuid: terminalUuidTarget(entry, session.id) });
  };
  const requestEmbeddedEnd = (target: EmbeddedTerminal, next: EmbeddedTerminal | null = null, exited = false) => {
    const started = closures.start({ kind: "embedded", entry: target }, async () => {
      try {
        await invoke("terminal_end", { terminalId: target.terminal.terminal_id, hostGeneration: target.terminal.host_generation });
      } catch (error) {
        // A confirmed process exit needs only best-effort Host cleanup. For a
        // live target, one read may prove it already disappeared; never resend.
        if (exited) { forgetTerminalRecovery(target.terminal); return; }
        const values = await listEmbedded().catch(() => null);
        if (!values || values.some(row => terminalKey(row.terminal) === terminalKey(target.terminal))) throw error;
      }
      forgetTerminalRecovery(target.terminal);
    }, async () => { await Promise.allSettled([refreshEmbedded(), Promise.resolve(reconcile())]); });
    if (!started) return;
    onEmbeddedEnded(target, next);
  };
  const endEmbedded = () => {
    if (!embeddedCloseTarget) return;
    requestEmbeddedEnd(embeddedCloseTarget);
    setEmbeddedCloseTarget(null);
  };
  const onEmbeddedEnded = (ended: EmbeddedTerminal, next: EmbeddedTerminal | null) => {
    const endedKey = terminalKey(ended.terminal);
    setEmbedded((current) => current.filter((row) => terminalKey(row.terminal) !== endedKey));
    if (activeTerminal && terminalKey(activeTerminal.terminal) === endedKey) {
      if (next) { setActiveTerminal(next); setTerminalSelection((value) => value + 1); }
      // ADR0382/ADR0427: without a chosen next terminal the terminal area stays blank.
      else setActiveTerminal(null);
    }
  };
  const confirmClosure = () => {
    if (!closeTarget || (closeTarget.session.tool !== "codex" && !closeTarget.process) || previewing) return;
    const { session, process } = closeTarget;
    const started = closures.start({ kind: "native", session }, () => session.tool === "codex" ? closeConversation(session.id) : terminateConversation(session.id, process!), reconcile);
    if (!started) return;
    if (terminalRecord?.sessionId === session.id) setTerminalRecord(null);
    if (listRecord === session.id) setListRecord(null);
    setCloseTarget(null);
  };
  const dismissClosure = () => {
    closePreviewRequest.current += 1;
    setPreviewing(null);
    setCloseTarget(null);
  };
  const previewClosure = async (session: SessionSummary) => {
    if (previewing) return;
    const request = ++closePreviewRequest.current;
    setCloseTarget({ session, process: null, error: false });
    if (session.tool === "codex") return;
    setPreviewing(session.id);
    try {
      const process = await previewConversationTermination(session.id);
      if (request === closePreviewRequest.current) setCloseTarget({ session, process, error: false });
    } catch {
      if (request === closePreviewRequest.current) setCloseTarget({ session, process: null, error: true });
    } finally {
      if (request === closePreviewRequest.current) setPreviewing(null);
    }
  };
  const [configWindow, setConfigWindow] = useState<EmbeddedTerminal | null>(null);
  // ADR0358: after continuing in a new window, offer (never force) closing the origin window.
  // ADR0559: `external` marks an external session, which has no built-in terminal to end.
  const [handoff, setHandoff] = useState<{ oldKey: string; oldName: string; newKey: string; sourceId: string | null; external: boolean } | null>(null);
  const [handedOff, setHandedOff] = useState<ReadonlySet<string>>(() => new Set());
  const continued = (result: ContinuationOperation, source: NewSessionPreset) => {
    const origin = source.originTerminal, sourceId = source.continuationSource?.session_id ?? null;
    if (!result.terminal || (!origin && !(source.externalSession && sourceId))) return;
    const oldKey = origin ? terminalKey(origin) : `native:${sourceId}`;
    const oldName = origin ? embeddedNames.get(oldKey) ?? origin.display_name : source.sourceName ?? "";
    // ADR0360: information without a decision is a transient toast, never a persistent banner.
    if (result.session_confirmation.state !== "verified") { announce(`${t("新窗口已打开，新会话尚未确认。")}${t("请确认新窗口正常后再关闭旧窗口「{name}」。", { name: oldName })}`, "info"); return; }
    setHandoff({ oldKey, oldName, newKey: `${result.terminal.terminal_id}:${result.terminal.host_generation}`,
      sourceId, external: !origin });
  };
  const keepOld = () => { if (handoff && !handoff.external) setHandedOff(previous => new Set(previous).add(handoff.oldKey)); setHandoff(null); };
  const closeOld = () => {
    if (!handoff) return;
    if (handoff.external) {
      // The session list's own close flow re-checks the process and asks for confirmation.
      const session = workspaceSessions.find(row => row.id === handoff.sourceId);
      setHandoff(null);
      if (session && !closeUnavailable(session)) void previewClosure(session);
      else announce(t("会话不可用，请刷新列表后重试。"), "warning");
      return;
    }
    const old = embedded.find(row => terminalKey(row.terminal) === handoff.oldKey);
    const busy = workspaceSessions.find(row => row.id === handoff.sourceId)?.status === "working";
    setHandoff(null);
    if (!old) return;
    if (busy) setEmbeddedCloseTarget(old); else requestEmbeddedEnd(old);
  };
  const configTrigger = useRef<HTMLElement | null>(null);
  // Selection keeps the Host identity; only the latest successful observation supplies a source.
  const currentPreset = (entry: EmbeddedTerminal) => embeddedSessionPreset(
    (!embeddedError && embedded.find(row => terminalKey(row.terminal) === terminalKey(entry.terminal)))
      || { ...entry, active_session_id: null, linked_session_id: null }, workspaceSessions);
  const configSource = configWindow ? currentPreset(configWindow) : null;
  const [newSessionRequest, setNewSessionRequest] = useState<NewSessionRequest>();
  const newSession = (preset?: NewSessionPreset) => setNewSessionRequest(previous => ({ sequence: (previous?.sequence ?? 0) + 1, preset }));
  const guardOpenSequence = useRef(0);
  const openGuard = async (session: SessionSummary, entry?: EmbeddedTerminal) => {
    const sequence = ++guardOpenSequence.current;
    const uuid = terminalUuidTarget(entry, session.id);
    try {
      const context = uuid ? await uuidContext(uuid) : undefined;
      if (mounted.current && sequence === guardOpenSequence.current) setGuard({ sessionId: session.id, terminalKey: entry ? terminalKey(entry.terminal) : undefined, uuid, context });
    } catch { announce(t("会话不可用，请刷新列表后重试。"), "warning"); }
  };
  const sessionSettingsAction = (session: SessionSummary | undefined, entry?: EmbeddedTerminal) => <button type="button" className="text-button" aria-label={t("进程设置")} title={!session ? t("尚未关联原生会话") : t("进程设置")} disabled={!session || session.stale || !online} onClick={() => { if (session) void openGuard(session, entry); }}><Icon name="gear" /><span className="catalog-action-label">{t("进程设置")}</span></button>;
  const sessionCloseAction = (session: SessionSummary) => <button type="button" className={`text-button danger${previewing === session.id ? " is-loading" : ""}`} aria-label={t("关闭会话")} title={t("关闭会话：如果你已关闭此会话的终端或编辑器页面，但它仍显示在列表中，可使用此按钮清理。")} aria-busy={previewing === session.id} disabled={closeUnavailable(session)} onClick={() => void previewClosure(session)}><span className="end-terminal-icon" aria-hidden="true"><Icon name="close" /></span><span className="catalog-action-label">{t("关闭会话")}</span></button>;
  const hasBottomContent = Boolean(activeTerminal || listRecord);
  const visibility = centerVisibility(workbench.layout, fileTabs.length + scratchTabs.length + diffTabs.length + logTabs.length + mergeTabs.length + compareTabs.length > 0, hasBottomContent);
  const embeddedRow = (entry: EmbeddedTerminal) => {
    const baseName = embeddedNames.get(terminalKey(entry.terminal)) ?? entry.terminal.display_name;
    const name = handedOff.has(terminalKey(entry.terminal)) ? t("{name} · 已转到新窗口", { name: baseName }) : baseName;
    const session = linkedSessionFor(entry);
    const shown = session ?? displayedSessionFor(entry);
    const currentTool = shown?.tool ?? (embeddedError ? entry.tool : displayTerminalTool(embedded.find(row => terminalKey(row.terminal) === terminalKey(entry.terminal)) ?? entry, snapshot.sessions));
    const active = !listRecord && !!activeTerminal && terminalKey(activeTerminal.terminal) === terminalKey(entry.terminal);
    const showCompletion = !!shown && showCompletionIndicator(shown.status, attention.hasCompletion(shown.id), shown.stale || !online || embeddedError);
    // ADR0423: only an exact current-session link proves this terminal's reply state.
    const replyStatus = session ? catalogReplyStatus(session.status, session.stale || !online || embeddedError) : null;
    const sameDirectory = <button type="button" className="icon-button" aria-label={t("新建同目录会话")} title={t("新建同目录会话")} disabled={!online || entry.terminal.state === "creating"} onClick={() => newSession(embeddedSessionPreset(entry, workspaceSessions))}><Icon name="plus" />{actionLabel(t("新建同目录会话"))}</button>;
    const end = <button type="button" className="text-button danger" aria-label={t("结束终端")} title={t("结束终端")} disabled={!online} onClick={() => setEmbeddedCloseTarget(entry)}><span className="end-terminal-icon" aria-hidden="true"><Icon name="close" /></span><span className="catalog-action-label">{t("结束终端")}</span></button>;
    const settings = sessionSettingsAction(session, entry);
    const actions = <div className="catalog-action-list" role="group" aria-label={t("会话快捷操作")}>{embeddedGuardButton(entry)}{settings}{sameDirectory}{end}</div>;
    const currentConfig = entry.current_model_config?.tool === currentTool ? entry.current_model_config : undefined;
    const launchConfig: SessionLaunchConfig | null | undefined = currentConfig ? { source: "saved", ...currentConfig } : shown?.launchConfig;
    const sessionConfig: SessionConfigBinding | null | undefined = currentConfig ? { source: "launch" } : shown?.sessionConfig;
    return <CompactSessionRow key={terminalKey(entry.terminal)} terminalKey={terminalKey(entry.terminal)} name={name} tool={currentTool} kind="embedded" current={active} configLabel={currentTool ? sessionModelConfigLabel(launchConfig, sessionConfig) : undefined} session={shown} target={session ? terminalUuidTarget(entry, session.id) : undefined} available={online && !embeddedError} replyStatus={replyStatus} completion={showCompletion} refreshKey={replyRefresh} onOpen={() => openEmbedded(entry)} {...dragProps(`embedded:${terminalKey(entry.terminal)}`)} actions={actions} />;
  };
  const nativeSessionPreset = (session: SessionSummary): NewSessionPreset => ({ directory: session.project, tool: session.tool, continuationSource: { session_id: session.id, terminal: null }, configSource: { kind: "session", session_id: session.id, expected_directory: session.project } });
  // ADR0559: the switch dialog keeps only the picked session; its source is re-read from the live list.
  const [externalSwitch, setExternalSwitch] = useState<SessionSummary | null>(null);
  const externalLive = externalSwitch ? activeSessions.find(row => row.id === externalSwitch.id && !row.stale) : undefined;
  const externalSource: NewSessionPreset | null = externalSwitch ? externalLive
    ? { ...nativeSessionPreset(externalLive), externalSession: true, sourceName: externalLive.name }
    : { directory: externalSwitch.project, tool: externalSwitch.tool, externalSession: true } : null;
  const closeUnavailable = (session: SessionSummary) => session.stale || !online || (session.notStarted && session.tool !== "codex") || !!previewing || capability(snapshot, session.tool === "codex" ? "conversation.close_v1" : "conversation.terminate_v1")?.available !== true;
  const nativeSessionRow = (session: SessionSummary) => {
    const showCompletion = showCompletionIndicator(session.status, attention.hasCompletion(session.id), session.stale || snapshot.connection !== "connected");
    const replyStatus = catalogReplyStatus(session.status, session.stale || snapshot.connection !== "connected");
    const sameDirectory = session.project ? <button type="button" className="icon-button" aria-label={t("新建同目录会话")} title={t("新建同目录会话")} disabled={session.stale || !online || !!discovery?.error} onClick={() => newSession(nativeSessionPreset(session))}><Icon name="plus" />{actionLabel(t("新建同目录会话"))}</button> : null;
    const toBuiltIn = session.project ? <button type="button" className="icon-button" aria-label={t("切换到内置终端")} title={t("切换到内置终端")} disabled={session.stale || session.notStarted || !online || !!discovery?.error} onClick={() => { configTrigger.current = null; setExternalSwitch(session); }}><Icon name="switch" />{actionLabel(t("切换到内置终端"))}</button> : null;
    const settings = sessionSettingsAction(session), close = sessionCloseAction(session);
    const actions = <div className="catalog-action-list" role="group" aria-label={t("会话快捷操作")}>{sessionGuardButton(session)}{settings}{toBuiltIn}{sameDirectory}{close}</div>;
    return <CompactSessionRow key={session.id} sessionId={session.id} name={session.name} tool={session.tool} kind="native" current={selected === session.id} configLabel={sessionModelConfigLabel(session.launchConfig, session.sessionConfig)} session={session} available={online && !discovery?.error} replyStatus={replyStatus} completion={showCompletion} refreshKey={replyRefresh} onOpen={() => openSession(session.id)} {...dragProps(`native:${session.id}`)} actions={actions} />;
  };
  const catalogKinds: { kind: CatalogKind; label: string; count: number }[] = [
    { kind: "all", label: t("全部"), count: matchedEmbedded.length + sessions.length },
    { kind: "embedded", label: t("内置终端"), count: matchedEmbedded.length },
    { kind: "native", label: t("系统终端"), count: sessions.length },
  ];
  const filtered = query.trim() !== "" || tool !== "all" || catalogKind !== "all";
  const filterAction = <button type="button" className={`icon-button${filtered ? " filters-active" : ""}`} aria-label={t("筛选会话")} title={t("筛选会话")} aria-expanded={filtersOpen} aria-controls={filtersId} onClick={() => setFiltersOpen(value => !value)}><Icon name="filter" /></button>;
  const refreshAction = <button type="button" className={`icon-button${refreshing ? " is-loading" : ""}`} aria-label={t("刷新列表")} title={t("刷新列表")} aria-busy={refreshing} disabled={refreshing} onClick={() => void manualRefresh()}><Icon name="refresh" /></button>;
  const createCatalogAction = <button type="button" className="icon-button" aria-label={t("新建会话")} title={t("新建会话")} aria-haspopup="dialog" disabled={!isTauri || !online} onClick={event => { event.currentTarget.focus({ preventScroll: true }); newSession(); }}><Icon name="plus" /></button>;
  // ADR0427: the former outer-list buttons sit above the right session list.
  const listUtilities = isTauri ? <div className="session-list-utilities"><button type="button" className="icon-button" aria-label={t("一键清理未读")} title={t("一键清理未读")} disabled={clearingUnread || (!unreadTargets.length && !hasPendingNotifications)} aria-busy={clearingUnread} onClick={() => void clearUnread()}><Icon name="broom" /></button><button type="button" className="icon-button" aria-label={t("定时任务")} title={t("定时任务")} aria-haspopup="dialog" onClick={() => setAutomationOpen(true)}><Icon name="clock" /></button></div> : null;
  // ADR0512: the mini window button sits alone at the header's far right, after a divider.
  const miniWindowAction = isTauri ? <><span className="catalog-actions-divider" aria-hidden="true" /><button type="button" className="icon-button" aria-label={t("精简小窗")} title={t("精简小窗")} onClick={() => void invoke("mini_open").catch(() => announce(t("无法打开精简小窗，请重试。"), "danger"))}><Icon name="mini-window" /></button></> : null;
  const catalogActions = <div className="workbench-catalog-actions" role="toolbar" aria-label={t("会话列表操作")}>{listUtilities}{refreshAction}{filterAction}{createCatalogAction}{miniWindowAction}</div>;
  const catalogBlankItems = (): PopupMenuItem[] => [
    { label: t("新建会话…"), disabled: !isTauri || !online, onSelect: () => newSession() },
    { label: t("刷新列表"), disabled: refreshing, onSelect: () => void manualRefresh() },
    ...(isTauri ? ["separator" as const, { label: t("一键清理未读"), disabled: clearingUnread || (!unreadTargets.length && !hasPendingNotifications), onSelect: () => void clearUnread() }] : []),
  ];
  const catalog = <><BlankAreaPopup label={t("会话列表菜单")} menu={catalogBlank} items={catalogBlankItems} />
  <div className="session-catalog compact-catalog" tabIndex={-1} {...catalogBlank.handlers}>
    {embeddedError ? <Notice tone="warning">{t("内置终端列表读取失败，请刷新重试。")}</Notice> : null}
    <ExternalIntegrationBanner visible={snapshot.sessions.some(isExternalUnintegrated)} />
    <ExternalPiBanner />
    <ExternalAgyBanner />
    <section className="session-panel" aria-label={t("终端与会话")} ref={panel} tabIndex={-1}>
      {discovery?.error ? <Notice tone="warning">{t("当前打开的会话暂时无法读取，上次结果和草稿仍保留。其他工作空间仍可使用。")}<button className="text-button" disabled={refreshing} onClick={() => void manualRefresh()}>{t("重试读取会话")}</button></Notice> : null}
      {/* ADR0368: list actions, filters and pagination stay pinned while the list scrolls. */}
      <div className="session-catalog-header">
      {filtersOpen ? <div id={filtersId}><div className="panel-toolbar"><div className="section-title"><span className="count-badge">{unread ? t("等待读取") : tCount("{count} 项", catalogItems.length)}</span></div><div className="toolbar-actions">
        <select aria-label={t("按工具筛选")} value={tool} onChange={(event) => { setTool(event.target.value as "all" | ToolKind); setPage(1); }}><option value="all">{t("全部工具")}</option><option value="codex">Codex</option><option value="claude">Claude Code</option><option value="antigravity">Antigravity CLI</option><option value="pi">pi</option></select>
        <label className="search"><Icon name="search" /><input type="search" placeholder={t("搜索终端、会话、项目或 ID")} aria-label={t("搜索会话")} value={query} onChange={(event) => { setQuery(event.target.value); setPage(1); }} /></label>
      </div></div>
      <div className="catalog-kind-tabs" role="group" aria-label={t("终端分类")}>
        {catalogKinds.map((item) => <button type="button" key={item.kind} aria-label={t("{label}，{count} 项", { label: item.label, count: item.count })} aria-pressed={catalogKind === item.kind} onClick={() => { setCatalogKind(item.kind); setPage(1); }}><span>{item.label}</span><span className="count-badge" aria-hidden="true">{item.count}</span></button>)}
      </div>
      </div> : null}
      {pages > 1 ? <nav className="session-pagination" aria-label={t("会话分页")}><span aria-live="polite">{t("{from}–{to} / {total} 条", { from: start + 1, to: Math.min(start + PAGE_SIZE, catalogItems.length), total: catalogItems.length })}</span><div><IconButton icon="chevron-left" className="compact" label={t("上一页")} disabled={currentPage === 1} onClick={() => changePage(currentPage - 1)} /><label>{t("第 ")}<input aria-label={t("跳转会话页")} type="number" min={1} max={pages} value={currentPage} onChange={(event) => changePage(Math.trunc(Number(event.target.value)))} />{t(" / {pages} 页", { pages })}</label><IconButton icon="arrow" className="compact" label={t("下一页")} disabled={currentPage === pages} onClick={() => changePage(currentPage + 1)} /></div></nav> : null}
      </div>
      <div className="session-project-groups">{visibleGroups.map(group => {
        return <SessionProjectGroup key={group.path} path={group.path} compact displayName={catalogGroupName(group.path, catalogPreferences)}
          draggingOver={dropGroup === group.path}
          onDragOver={event => { if (!draggingItem.current) return; event.preventDefault(); event.dataTransfer.dropEffect = "move"; setDropGroup(group.path); }}
          onDrop={event => { event.preventDefault(); if (draggingItem.current) moveItem(draggingItem.current, group.path); }}
          actions={<CatalogMenu label={t("会话组操作")} contextScope=".session-project-heading"><button type="button" onClick={() => { setRenamingGroup(group.path); setGroupNameDraft(catalogGroupName(group.path, catalogPreferences)); setGroupSaveError(false); }}><Icon name="edit" /><span className="catalog-action-label">{t("修改名称")}</span></button></CatalogMenu>} total={group.total} visible={group.sessions.length} unit="item" collapsed={collapsedProjects.includes(group.path)} onToggle={() => setCollapsedProjects(paths => toggleCollapsedProject(paths, group.path))}>
          <div className="session-list">{group.sessions.map(item => item.kind === "embedded" ? embeddedRow(item.entry) : nativeSessionRow(item.session))}</div>
        </SessionProjectGroup>;
      })}{dragActive ? <div className={`session-own-group-drop${dropGroup === OWN_GROUP_DROP ? " drag-over" : ""}`} role="region" aria-label={t("拖到这里单独成组")}
        onDragOver={event => { if (!draggingItem.current) return; event.preventDefault(); event.dataTransfer.dropEffect = "move"; setDropGroup(OWN_GROUP_DROP); }}
        onDragLeave={() => setDropGroup(value => value === OWN_GROUP_DROP ? null : value)}
        onDrop={event => { event.preventDefault(); if (draggingItem.current) moveItem(draggingItem.current, null, true); }}>{t("拖到这里单独成组")}</div> : null}</div>
      {!catalogItems.length ? <EmptyState title={discovering ? t("正在检查打开的会话…") : discovery?.error ? t("会话读取未完成") : filtered ? t("没有匹配的终端或会话") : t("还没有打开的终端或会话")} detail={discovering ? t("可以先使用终端和系统设置，打开 AI 会话后会显示在这里。") : t("点击“新建会话”选择项目和工具，或在电脑打开 AI 工具后刷新。")} /> : null}
      <div className="session-list-footer">{endedHistories.length ? <button type="button" className="text-button" onClick={() => setHistoryOpen(true)}>{t("终端历史记录")}</button> : null}<Icon name="terminal" /><span>{t("会话按工作空间或 Git 仓库自动归组，可拖动单独调整；数量为列表条目，不代表打开的终端数。身份和操作互不合并。")}</span></div>
    </section>
    </div></>;
  const workspaceEntry = activeTerminal ?? undefined;
  // A hidden terminal whose Host generation left a successful list read is dropped, so a replaced
  // generation can never be restored from the old renderer (the former retained-terminal rule).
  const activeKey = activeTerminal ? terminalKey(activeTerminal.terminal) : null;
  const activeListed = !activeKey || embedded.some(row => terminalKey(row.terminal) === activeKey);
  // ADR0485: the active terminal's record covers that terminal until "back" (or another row) is picked.
  const terminalRecordShown = !listRecord && !!terminalRecord && terminalRecord.terminalKey === activeKey;
  const terminalShown = visibility.bottom && !listRecord && !terminalRecordShown;
  // ADR0503: the bottom area can fold whenever tabs are open above or a terminal/external session is open.
  const hideBottom = () => workbench.update(current => ({ ...current, bottom: { open: false } }));
  const hidePanel = visibility.top || hasBottomContent ? hideBottom : undefined;
  const hideBlankPanel = visibility.top ? hideBottom : undefined;
  // ADR0481: selecting the current list row again keeps it selected (and unfolds a folded bottom area).
  useEffect(() => {
    if (activeKey && !activeListed && !terminalShown && !embeddedError) setActiveTerminal(null);
  }, [activeKey, activeListed, terminalShown, embeddedError]);
  // A terminal-opened record stays valid only while that terminal still observes the same session
  // (post-prompt records keep the exact UUID target pinned when opened), as the former drawer did.
  const recordAvailable = (record: TerminalRecord) => {
    if (record.target) return true;
    const owner = embedded.find(row => terminalKey(row.terminal) === record.terminalKey);
    return online && !embeddedError && !!owner && observedTerminalSessionId(owner) === record.sessionId;
  };
  const backToTerminal = () => { setTerminalRecord(null); setTerminalSelection(value => value + 1); };
  // ADR0482/ADR0483: every record has the terminal's bar (config, status, refresh); the bottom one adds "−".
  const recordView = (session: SessionSummary | undefined, key: string, target: UuidTarget | undefined, onBack?: () => void) =>
    <SessionRecord session={session} recordKey={key} target={target} online={online} announce={announce} hidePanel={hidePanel} onBack={onBack} />;
  const sendToAi = (text: string) => {
    if (!text) return;
    if (workspaceEntry) {
      const targetKey = terminalKey(workspaceEntry.terminal);
        setListRecord(null);
        setTerminalRecord(null);
      workbench.update(current => current.bottom.open ? current : { ...current, bottom: { open: true } });
      const deliver = () => {
        if (requestTerminalInsert(text, "terminal", targetKey)) {
          announce(t("已发送到当前终端输入框（未自动回车）。"));
          return;
        }
        if (requestTerminalInsert(text, "notepad", targetKey)) {
          announce(t("终端暂不可输入，已添加到终端编辑框。"));
          return;
        }
        void copyText(text, announce);
        announce(t("当前终端暂不可输入，已复制到剪贴板。"));
      };
      if (terminalShown) deliver();
      else requestAnimationFrame(() => requestAnimationFrame(deliver));
      return;
    }
    void copyText(text, announce);
    announce(t("当前没有打开的内置终端，已复制到剪贴板。"));
  };
  const tabs: WorkbenchTab[] = [];
  for (const tab of fileTabs) tabs.push({ key: tab.key, title: tab.name, tooltip: joinPath(tab.rootPath, tab.relative), icon: "file", dirty: dirtyFiles.has(tab.key), pinned: pinnedTabs.has(tab.key),
    content: <Suspense fallback={<p className="field-hint workbench-empty-hint" role="status">{t("正在读取文件…")}</p>}><FileViewer tab={tab} announce={announce} onDirtyChange={setFileDirty} reveal={fileReveals[tab.key]} onOpenDiff={openDiffTab} onOpenLog={openLogTab} /></Suspense> });
  for (const index of scratchTabs) tabs.push({ key: scratchKey(index), title: scratchTitle(index), tooltip: scratchDirectory ? joinPath(scratchDirectory, `untitled-${index}.txt`) : t("临时文本，自动保存在应用目录"), icon: "file", pinned: pinnedTabs.has(scratchKey(index)),
    content: <Suspense fallback={<p className="field-hint workbench-empty-hint" role="status">{t("正在读取临时文本…")}</p>}><ScratchEditor index={index} title={scratchTitle(index)} reveal={fileReveals[scratchKey(index)]} onSaveAs={index => void saveScratchAs(index)} /></Suspense> });
  for (const tab of mergeTabs) tabs.push({ key: tab.key, title: t("合并：{name}", { name: tab.path.split("/").pop() ?? tab.path }), tooltip: joinPath(tab.root.path, tab.path), icon: "branch", dirty: dirtyFiles.has(tab.key), pinned: pinnedTabs.has(tab.key),
    content: <Suspense fallback={<p className="field-hint workbench-empty-hint" role="status">{t("正在读取冲突…")}</p>}><MergeEditor tab={tab} onDirtyChange={setFileDirty} /></Suspense> });
  for (const tab of logTabs) tabs.push({ key: tab.key, title: tab.filter?.path ? t("历史：{name}", { name: tab.filter.path.split("/").pop() ?? tab.filter.path }) : t("提交历史"), tooltip: tab.filter?.path ? joinPath(tab.root.path, tab.filter.path) : tab.root.path, icon: "list", pinned: pinnedTabs.has(tab.key),
    content: <Suspense fallback={<p className="field-hint workbench-empty-hint" role="status">{t("正在读取提交历史…")}</p>}><LogView tab={tab} onOpenDiff={openDiffTab} /></Suspense> });
  for (const tab of diffTabs) tabs.push({ key: tab.key, title: t("{name}（改动）", { name: tab.path.split("/").pop() ?? tab.path }), tooltip: joinPath(tab.root.path, tab.path), icon: "branch", dirty: dirtyFiles.has(tab.key), pinned: pinnedTabs.has(tab.key),
    content: <Suspense fallback={<p className="field-hint workbench-empty-hint" role="status">{t("正在读取改动…")}</p>}><DiffView tab={tab} onDirtyChange={setFileDirty} onOpenFile={openFileInTab} /></Suspense> });
  for (const tab of compareTabs) tabs.push({ key: tab.key, title: tab.title, tooltip: `${tab.left.label} ↔ ${tab.right.label}`, icon: "split", pinned: pinnedTabs.has(tab.key),
    content: <Suspense fallback={<p className="field-hint workbench-empty-hint" role="status">{t("正在读取对比…")}</p>}><CompareView tab={tab} /></Suspense> });
  const focusedKey = focusedTab(groups);
  const activeFile = fileTabs.find(tab => tab.key === focusedKey);
  const activeScratchIndex = focusedKey ? scratchIndex(focusedKey) : null;
  const activeJumpName = activeFile?.name ?? (activeScratchIndex !== null ? scratchTitle(activeScratchIndex) : null);
  saveAsMenu.current = () => saveTabAs(visibility.top ? focusedTab(groups) : null);
  const handoffNotice = handoff && workspaceEntry && terminalKey(workspaceEntry.terminal) === handoff.newKey && (handoff.external ? workspaceSessions.some(row => row.id === handoff.sourceId && !row.stale) : embedded.some(row => terminalKey(row.terminal) === handoff.oldKey)) ? <div className="handoff-notice" role="status"><p><strong>{t("已在新窗口继续对话。")}</strong> {workspaceSessions.find(row => row.id === handoff.sourceId)?.status === "working" ? t("旧窗口「{name}」仍在回复，关闭会中断它。", { name: handoff.oldName }) : handoff.external ? t("外部终端里的原会话「{name}」仍在运行。不再需要的话可以关闭。", { name: handoff.oldName }) : t("旧窗口「{name}」仍在运行。不再需要的话可以关闭，原对话记录会保留在列表里。", { name: handoff.oldName })}</p><div className="handoff-actions"><button type="button" className="button subtle" onClick={keepOld}>{t("暂不关闭")}</button><button type="button" className={workspaceSessions.find(row => row.id === handoff.sourceId)?.status === "working" ? "button danger" : "button primary"} disabled={!online} onClick={closeOld}>{handoff.external ? t("关闭原会话") : t("关闭旧窗口")}</button></div></div> : undefined;
  // ADR0446/ADR0547/ADR0583: every file a terminal names opens in the built-in viewer tab, which offers
  // the default application and "open with" for formats it cannot show. A folder inside a root is
  // revealed in the tree. Resolves false when no such file or folder is reachable in the workbench.
  const openTerminalFile = async (terminal: Parameters<TerminalLinkHandler>[0], link: Extract<TerminalLinkTarget, { kind: "file" }>): Promise<boolean> => {
    if (!isTauri || snapshot.connection !== "connected") return false;
    let roots: WorkspaceRoot[];
    try { roots = (await listWorkspaceRoots()).roots; } catch { return false; }
    const directory = terminal.working_directory;
    const locate = async (path: string): Promise<{ root: WorkspaceRoot; relative: string } | null> => {
      const inside = rootFileForLink(roots, directory, path);
      const outside = inside ? null : splitLocalFile(directory, path);
      const file = inside ?? (outside && { root: localFileRoot(outside.directory), relative: outside.name });
      return file?.relative ? fileStat(rootTarget(file.root), file.relative).then(() => file, () => null) : null;
    };
    const open = (file: { root: WorkspaceRoot; relative: string }) => {
      openFileInTab(file.root, file.relative, link.line ? { line: link.line, column: link.column } : undefined);
      return true;
    };
    const direct = await locate(link.value);
    if (direct) return open(direct);
    const match = rootFileForLink(roots, directory, link.value);
    if (match) {
      try {
        await listFiles(rootTarget(match.root), match.relative, 0, 1);
        showFiles();
        setRevealTreeEntry(previous => ({ rootId: match.root.id, path: match.relative, expand: true, token: (previous?.token ?? 0) + 1 }));
        return true;
      } catch { /* Neither a file nor a folder at that place. */ }
    }
    // Replies often name a folder once and then list bare file names: the nearest one that has the file wins.
    const near = await Promise.all((link.nearby ?? []).map(folder => locate(`${folder.replace(/[\\/]+$/, "")}/${link.value}`)));
    const nearest = near.find(file => file !== null);
    if (nearest) return open(nearest);
    if (!match) return false;
    if (link.nearby) {
      try {
        const listing = await findFiles(rootTarget(match.root));
        const found = filesEndingWith(listing.files, link.value);
        if (found.length === 1 && !listing.truncated) return open({ root: match.root, relative: found[0] });
        // Several files share the name and nothing on screen tells them apart: list them in quick open.
        if (found.length) { setQuickOpen({ initialQuery: link.value }); return true; }
      } catch { /* Reported as not found by the caller. */ }
    }
    return false;
  };
  // ADR0584: a trusted click opens without asking. Web addresses go to the system browser unless the
  // text shown names another site; anything else outside the workbench is only shown in the file manager.
  const openTerminalLink: TerminalLinkHandler = async (terminal, link) => {
    if (!isTauri) return;
    if (link.kind === "url") {
      if (link.shown && disguisesUrl(link.shown, link.value, link.shownWraps)) {
        announce(t("链接文字与实际地址不一致，未打开。实际地址：{url}", { url: link.value }), "warning");
        return;
      }
      try { await invoke("workspace_open_url", { url: link.value }); }
      catch { announce(t("无法打开链接“{url}”，不会自动重试。", { url: link.value }), "warning"); }
      return;
    }
    if (await openTerminalFile(terminal, link)) return;
    try { await revealTerminalPath(link.value, terminal.working_directory); }
    catch { announce(t("没有找到文件“{name}”。", { name: link.value }), "warning"); }
  };
  // ADR0562: Codex underlines Markdown file links without sending their target; the record has it.
  const readTerminalRecord: TerminalRecordReader = terminal => {
    if (!isTauri || snapshot.connection !== "connected") return null;
    const row = embedded.find(item => terminalKey(item.terminal) === terminalKey(terminal));
    if (!row) return null;
    const read = (id: string) => readConversation(id).then(value => value.conversation.session_id === id
      ? (value.history?.messages ?? []).filter(message => message.role === "assistant").map(message => message.text) : []);
    const linked = displayTerminalSessionId(row);
    // A Codex that resumed another task inside its TUI holds several sessions, so the Service may link
    // none. Sessions of the same tool and directory are candidates the on-screen text must confirm.
    const shownTool = displayTerminalTool(row, workspaceSessions);
    const nearby = async () => {
      const candidates = workspaceSessions.filter(session => session.id !== linked && !session.stale && !session.notStarted && session.project === terminal.working_directory && (!shownTool || session.tool === shownTool)).slice(0, MAX_RECORD_CANDIDATES);
      const found = await Promise.all(candidates.map(session => read(session.id).catch((): string[] => [])));
      return { linked: false, messages: found.reverse().flat() };
    };
    return linked ? read(linked).catch((): string[] => []).then(messages => messages.length ? { linked: true, messages } : nearby()) : nearby();
  };
  // ADR0542: the blank terminal pane's empty space offers a new session plus the empty editor area's three items.
  const blankPaneMenu = (): PopupMenuItem[] => [
    { label: t("新建会话…"), disabled: !isTauri || !online, onSelect: () => newSession() },
    "separator",
    { label: t("新建临时文本"), onSelect: () => groupActions.onNewScratch(groups.focused) },
    { label: t("重新打开关闭的标签"), disabled: !groupActions.canReopenTab(), onSelect: groupActions.onReopenTab },
    { label: t("快速打开文件…"), onSelect: groupActions.onQuickOpen },
  ];
  const terminalPane = workspaceEntry ? <TerminalWorkspace onHidePanel={hidePanel} onLink={openTerminalLink} onReadRecord={readTerminalRecord} onSendToAi={sendToAi} handoffNotice={handoffNotice} visible={terminalShown} platform={snapshot.platform} entry={workspaceEntry} entries={embedded} suspended={!!configWindow || !!externalSwitch} associationAvailable={!embeddedError} selection={terminalSelection} sessions={workspaceSessions} online={online} onConfigSwitch={trigger => { configTrigger.current = trigger; setConfigWindow(activeTerminal); }} onOpenRecord={openTerminalRecord} onEndRequest={requestEmbeddedEnd} refresh={async () => { await refresh(); await refreshEmbedded(); }} announce={announce} />
    : <BlankTerminalPane onHidePanel={hideBlankPanel} hidden={!!listRecord || terminalRecordShown} shortcuts={visibility.top ? undefined : snapshot.platform} disabled={!isTauri || !online} onCreate={() => newSession()} menuItems={blankPaneMenu} />;
  const terminalRecordSession = terminalRecord && terminalRecordShown && recordAvailable(terminalRecord) ? workspaceSessions.find(row => row.id === terminalRecord.sessionId && !row.stale) : undefined;
  const bottomPane = <>{terminalPane}{listRecord ? recordView(workspaceSessions.find(row => row.id === listRecord), `list:${listRecord}`, undefined)
    : terminalRecord && terminalRecordShown ? recordView(terminalRecordSession, `terminal:${terminalRecord.terminalKey}:${terminalRecord.sessionId}:${terminalRecord.sequence}`, terminalRecord.target, backToTerminal) : null}</>;
  // ADR0481: "−" folds the bottom area into a bar at the foot of the centre; the bar (or the list) unfolds it.
  const showBottomArea = () => workbench.update(current => ({ ...current, bottom: { open: true } }));
  const recordShownId = listRecord ?? (terminalRecordShown ? terminalRecord!.sessionId : null);
  const foldedName = recordShownId ? (workspaceSessions.find(row => row.id === recordShownId)?.name ?? t("会话详情"))
    : workspaceEntry ? (embeddedNames.get(terminalKey(workspaceEntry.terminal)) ?? workspaceEntry.terminal.display_name) : t("终端区");
  const foldedKey = shortcutLabel("toggleBottomPane", snapshot.platform);
  const bottomBar = visibility.top || hasBottomContent ? <button type="button" className="workbench-bottom-folded" aria-label={t("显示终端区")} title={foldedKey ? `${t("显示终端区")}（${foldedKey}）` : t("显示终端区")} onClick={showBottomArea}>
    <Icon name={recordShownId ? "message" : "terminal"} /><span className="workbench-bottom-folded-name">{foldedName}</span><span className="workbench-bottom-folded-show" aria-hidden="true"><Icon name="chevron" /></span>
  </button> : undefined;
  // W1 keeps the current terminal's read-only project directory in the workspace column (ADR0427).
  // ADR0476: the view tabs sit in the workbench titlebar; picking one also opens a closed pane.
  const viewTabs = <LeftViewTabs current={workbench.layout.left.open ? leftView : null} onSelect={view => view === "search" ? showSearch() : view === "git" ? showGit() : showFiles()} />;
  const workspacePane = leftView === "git" ? <Suspense fallback={<p className="field-hint workbench-empty-hint">{t("正在加载 Git…")}</p>}><GitView online={online && isTauri} onOpenFile={openFileInTab} onOpenDiff={openDiffTab} onOpenLog={openLogTab} onOpenMerge={openMergeTab} /></Suspense>
    : leftView === "search" ? <WorkspaceSearch online={online && isTauri} focusToken={searchFocus} onOpenMatch={openFileInTab} />
    : <WorkspaceRoots title={t("工作空间")} onSearchFolder={(root, relative) => { scopeWorkspaceSearchFolder(root.id, relative); setLeftView("search"); setSearchFocus(value => value + 1); }} activeTerminal={workspaceEntry ?? null} online={online && isTauri} onOpenTerminal={(_target, _relative, directory) => { if (isTauri && online) newSession({ directory, folderOnly: true }); }}
    onOpenFile={openFileInTab} scratchRefresh={scratchRefresh} entries={entryHandlers} onRootsChanged={rootsChanged} onBeforeRemove={beforeRootRemove} currentFile={activeFile ? { rootId: activeFile.rootId, relative: activeFile.relative } : null} revealCurrentToken={revealFileToken} revealEntry={revealTreeEntry}
    openTabs={allKeys(groups).flatMap(key => { const tab = tabs.find(row => row.key === key); return tab ? [{ key: tab.key, title: tab.title, tooltip: tab.tooltip, active: key === focusedKey, dirty: tab.dirty, pinned: tab.pinned }] : []; })}
    onSelectOpenTab={key => { selectTab(key); showTabs(); }}
    onCloseOpenTab={key => void closeOneTab(key)}
    compareBaseName={compareBase?.name ?? null}
    onSelectCompare={(root, relative, name) => { setCompareBase({ root, relative, name }); announce(t("已选择「{name}」作为对比基准，右键其他文件即可比较。", { name })); }}
    onCompareWithSelected={(root, relative, name) => {
      if (!compareBase) return;
      openCompareTab({
        title: `${compareBase.name} ↔ ${name}`,
        left: { kind: "file", root: compareBase.root, relative: compareBase.relative, label: compareBase.relative },
        right: { kind: "file", root, relative, label: relative },
      });
    }}
    onCompareWithClipboard={(root, relative, name) => void compareFileWithClipboard(root, relative, name)}
    announce={announce} />;
  const paletteCommands: CommandPaletteItem[] = useMemo(() => {
    const plat = snapshot.platform;
    const key = (id: ShortcutId) => shortcutLabel(id, plat);
    const hasTop = centerVisibility(workbench.layout, allKeys(groups).length > 0).top;
    const focused = focusedTab(groups);
    const autoMode = editorPreferences().autoSave;
    const nextAutoMode = autoMode === "off" ? "afterDelay" : autoMode === "afterDelay" ? "onFocusChange" : "off";
    return [
      { id: "quick-open", category: t("文件"), label: t("快速打开文件"), shortcut: key("quickOpen"), run: () => workbenchShortcutActions.current.quickOpen?.() },
      { id: "go-to-line", category: t("文件"), label: t("跳转到指定行"), shortcut: key("goToLine"), disabled: !activeJumpName, run: () => workbenchShortcutActions.current.goToLine?.() },
      { id: "go-to-symbol", category: t("文件"), label: t("跳转到文件中的符号"), shortcut: key("goToSymbol"), disabled: !activeJumpName, run: () => workbenchShortcutActions.current.goToSymbol?.() },
      { id: "new-scratch", category: t("文件"), label: t("新建临时文本"), shortcut: key("newScratch"), run: () => workbenchShortcutActions.current.newScratch?.() },
      { id: "save-as", category: t("文件"), label: t("另存为"), shortcut: key("saveAs"), disabled: !hasTop || !focused || !groupActions.canSaveAs(focused), run: () => workbenchShortcutActions.current.saveAs?.() },
      { id: "search-files", category: t("视图"), label: t("在文件中搜索"), shortcut: key("searchFiles"), run: () => workbenchShortcutActions.current.searchFiles?.() },
      { id: "show-files", category: t("视图"), label: t("切换到文件树"), shortcut: key("showFiles"), run: () => workbenchShortcutActions.current.showFiles?.() },
      { id: "show-git", category: t("视图"), label: t("打开 Git 视图"), shortcut: key("showGit"), run: () => workbenchShortcutActions.current.showGit?.() },
      { id: "reveal-file", category: t("视图"), label: t("在文件树中定位当前文件"), shortcut: key("revealActiveFile"), disabled: !activeFile, run: () => workbenchShortcutActions.current.revealActiveFile?.() },
      { id: "toggle-left", category: t("视图"), label: t("切换左侧边栏"), shortcut: key("toggleLeftPane"), run: () => workbenchShortcutActions.current.toggleLeftPane?.() },
      { id: "toggle-bottom", category: t("视图"), label: t("切换底部终端区"), shortcut: key("toggleBottomPane"), run: () => workbenchShortcutActions.current.toggleBottomPane?.() },
      { id: "toggle-right", category: t("视图"), label: t("切换右侧会话列表"), shortcut: key("toggleRightPane"), run: () => workbenchShortcutActions.current.toggleRightPane?.() },
      { id: "toggle-focus", category: t("视图"), label: t("切换编辑器与终端焦点"), shortcut: key("toggleFocusEditorTerminal"), run: () => workbenchShortcutActions.current.toggleFocusEditorTerminal?.() },
      { id: "split-editor", category: t("标签"), label: t("向右拆分编辑器"), shortcut: key("splitEditor"), disabled: !hasTop || !focused || !canSplit(groups, focused), run: () => workbenchShortcutActions.current.splitEditor?.() },
      { id: "close-tab", category: t("标签"), label: t("关闭当前标签"), shortcut: key("closeTab"), disabled: !hasTop || !focused, run: () => workbenchShortcutActions.current.closeTab?.() },
      { id: "reopen-tab", category: t("标签"), label: t("重新打开关闭的标签"), shortcut: key("reopenTab"), run: () => workbenchShortcutActions.current.reopenTab?.() },
      { id: "toggle-wrap", category: t("编辑器"), label: t("切换自动换行"), shortcut: key("toggleWordWrap"), run: () => { toggleEditorWrap(); announce(editorPreferences().wrap ? t("已开启自动换行。") : t("已关闭自动换行。")); } },
      { id: "cycle-auto-save", category: t("编辑器"), label: t("切换自动保存模式"), run: () => {
        setEditorPreferences({ autoSave: nextAutoMode });
        announce(nextAutoMode === "off" ? t("自动保存已关闭。") : nextAutoMode === "afterDelay" ? t("已开启输入停顿后自动保存。") : t("已开启失焦时自动保存。"));
      } },
      { id: "new-session", category: t("终端"), label: t("新建会话"), shortcut: key("newSession"), disabled: !isTauri || !online, run: () => workbenchShortcutActions.current.newSession?.() },
      { id: "refresh-sessions", category: t("会话"), label: t("刷新列表"), disabled: !online, run: () => { void refresh(); void refreshEmbedded(); } },
    ];
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot.platform, workbench.layout, groups, activeFile, activeJumpName, online, quickOpen]);
    return <div className="session-workspace is-open">
    {historyOpen ? <Modal title={t("终端历史记录")} onClose={() => setHistoryOpen(false)}><div className="form-stack">{endedHistories.map(session => <button type="button" className="button subtle" key={session.id} onClick={() => { setHistoryOpen(false); openSession(session.id); }}>{session.name} · {session.id.split(":").at(-1)?.slice(0, 8)}</button>)}</div></Modal> : null}
    <NewSessionButton continuationSources={snapshot.sessions.filter(session => !session.stale).map(session => { const entry = embedded.find(entry => entry.active_session_id === session.id); return entry ? embeddedSessionPreset(entry, workspaceSessions) : { directory: session.project, tool: session.tool, continuationSource: { session_id: session.id, terminal: null } }; }).filter(source => !!source.continuationSource)} continuationAvailable={snapshot.capabilities.some(c => c.id === "native_continuation_v1" && c.available)} hideTrigger openRequest={newSessionRequest} onEmbedded={openEmbedded} disabled={!isTauri || !online} onCreated={refresh} announce={announce} />
    {configWindow || externalSwitch ? <ConfigSwitchModal source={externalSource ?? configSource} onContinued={continued} continuationAvailable={snapshot.capabilities.some(c => c.id === "native_continuation_v1" && c.available)} onClose={() => { setConfigWindow(null); setExternalSwitch(null); }} onCreated={refresh} onEmbedded={openEmbedded} announce={announce} returnFocus={configTrigger} identifySource={async () => { await Promise.all([refresh(), refreshEmbedded()]); }} /> : null}
    <SessionWorkbench state={workbench} tabs={tabs} groups={groups} groupActions={groupActions} showTop={visibility.top} showBottom={visibility.bottom}
      left={{ title: leftView === "search" ? t("搜索") : leftView === "git" ? t("Git") : t("工作空间"), content: workspacePane, customHeader: true, tabs: viewTabs }}
      right={{ title: t("会话列表"), actions: catalogActions, content: catalog }}
      bottom={bottomPane} bottomBar={bottomBar} />
    {switcher ? <div className="tab-switcher" role="listbox" aria-label={t("切换标签")}>
      {switcher.order.map((key, index) => {
        const tab = tabs.find(row => row.key === key);
        return tab ? <div key={key} role="option" aria-selected={index === switcher.index} className="tab-switcher-item" title={tab.tooltip ?? tab.title}
          onMouseDown={event => event.preventDefault()} onClick={() => finishSwitch(index)}>
          {tab.icon ? <Icon name={tab.icon} /> : null}<span>{tab.title}</span>{tab.dirty ? <i aria-label={t("未保存")}>●</i> : null}
        </div> : null;
      })}
    </div> : null}
    {quickOpen ? <QuickOpen initialQuery={quickOpen.initialQuery} currentFileName={activeJumpName} commands={paletteCommands} symbols={focusedKey && activeJumpName ? extractSymbols(activeJumpName, fileTextForSaveAs(focusedKey) ?? (activeScratchIndex !== null ? scratchText(activeScratchIndex) ?? "" : "")) : []} recent={[...fileTabs].sort((a, b) => b.touched - a.touched).map(tab => ({ rootId: tab.rootId, relative: tab.relative }))} onClose={() => setQuickOpen(null)} onOpen={(root, relative, position) => openFileInTab(root, relative, position ?? {})} onJumpLine={jumpActiveLine} /> : null}
    {gitRollback ? <Modal title={t("确认回滚")} onClose={() => { gitRollback.resolve(false); setGitRollback(null); }}>
      <p>{gitRollback.message}</p>
      <div className="modal-actions"><button type="button" className="button subtle" onClick={() => { gitRollback.resolve(false); setGitRollback(null); }}>{t("取消")}</button><button type="button" className="button danger" onClick={() => { gitRollback.resolve(true); setGitRollback(null); }}>{t("确认回滚")}</button></div>
    </Modal> : null}
    {entryDelete ? <Modal title={t("删除")} onClose={() => { entryDelete.resolve(false); setEntryDelete(null); }}>
      <p>{entryDelete.message}</p>
      <div className="modal-actions"><button type="button" className="button subtle" onClick={() => { entryDelete.resolve(false); setEntryDelete(null); }}>{t("取消")}</button><button type="button" className="button danger" onClick={() => { entryDelete.resolve(true); setEntryDelete(null); }}>{snapshot.platform === "macos" ? t("移到废纸篓") : t("移到回收站")}</button></div>
    </Modal> : null}
    {discard ? <Modal title={t("放弃未保存的修改？")} onClose={() => { discard.resolve(false); setDiscard(null); }}>
      <p>{discard.message}</p>
      <div className="modal-actions"><button type="button" className="button subtle" onClick={() => { discard.resolve(false); setDiscard(null); }}>{t("取消")}</button><button type="button" className="button danger" onClick={() => { discard.resolve(true); setDiscard(null); }}>{t("放弃修改")}</button></div>
    </Modal> : null}
    {automationOpen ? <Modal title={t("定时任务")} wide className="automation-modal" onClose={() => setAutomationOpen(false)}><AutomationManager sessions={workspaceSessions} terminals={automationTerminals} disabled={!isTauri || !online} onTerminalOpened={openEmbedded} /></Modal> : null}
    {renamingGroup !== null ? <Modal title={t("修改会话组名称")} onClose={() => setRenamingGroup(null)}><form className="form-stack" onSubmit={event => { event.preventDefault(); if (!groupNameDraft.trim()) return; if (saveCatalog({ ...catalogPreferences, names: { ...catalogPreferences.names, [renamingGroup]: groupNameDraft.trim() } })) setRenamingGroup(null); else setGroupSaveError(true); }}><label>{t("会话组名称")}<input autoFocus aria-label={t("会话组名称")} maxLength={80} value={groupNameDraft} onChange={event => setGroupNameDraft(event.target.value)} /></label>{groupSaveError ? <Notice tone="danger">{t("会话分组保存失败，请重试。")}</Notice> : null}<div className="modal-actions"><button type="button" className="button subtle" onClick={() => setRenamingGroup(null)}>{t("取消")}</button><button type="submit" className="button primary" disabled={!groupNameDraft.trim()}>{t("保存")}</button></div></form></Modal> : null}
    {renamingSession && snapshot.preferences ? <Modal title={t("重命名会话")} onClose={() => setRenaming(null)}><RenameForm id={renamingSession.id} name={renamingSession.name} kind="session_names" preferences={snapshot.preferences} mutate={(action, message, options) => mutate(async () => { if (renaming?.target) await verifyTarget(renaming.target); return action(); }, message, options)} busy={busy} onSaved={(preferences, name) => { onRenameSaved(renamingSession.id, preferences, name); setRenaming(null); }} /></Modal> : null}
    {embeddedCloseTarget ? <Modal title={t("结束终端")} onClose={() => setEmbeddedCloseTarget(null)}><p>{t("确认结束「{name}」？这会停止其中的进程，正在运行的任务和未保存状态可能丢失。仅返回列表不会结束终端。", { name: embeddedCloseTarget.terminal.display_name })}</p><div className="modal-actions"><button className="button subtle" onClick={() => setEmbeddedCloseTarget(null)}>{t("取消")}</button><button className="button danger" onClick={endEmbedded}>{t("确认结束终端")}</button></div></Modal> : null}
    {closeTarget ? <Modal title={t("关闭会话")} onClose={dismissClosure}>
      {closeTarget.session.tool === "codex" ? <p>{t("工具未在终端显示、仅在后台运行时可用。")}<br />{t("不会退出终端或工具，需自行关闭。")}</p> : <p>{t("将结束工具进程，未保存状态可能丢失。")}<br />{t("终端和 Vibe Keeper 需自行关闭。")}</p>}
      {previewing ? <Notice>{t("正在核验进程身份…")}</Notice> : closeTarget.error ? <Notice tone="warning">{t("无法确认该会话对应的唯一进程，请刷新会话后重试。")}</Notice> : null}
      <div className="modal-actions"><button className="button subtle" onClick={dismissClosure}>{t("取消")}</button><button className="button danger" disabled={(closeTarget.session.tool !== "codex" && !closeTarget.process) || !!previewing} onClick={() => void confirmClosure()}>{closeTarget.session.status === "working" ? t("停止执行并关闭") : t("确认关闭会话")}</button></div>
    </Modal> : null}
    {guardSession ? <Modal title={t("进程设置")} className="process-settings-modal" onClose={() => setGuard(null)}><GuardForm key={guardSession.id} uuidContext={guard?.context} session={guardSession} snapshot={snapshot} settings={guardSettings} mutate={mutate} verifyTarget={guard ? () => verifyTarget(guard) : undefined} busy={busy} onRename={() => setRenaming({ session: guardSession, target: guard ?? undefined })} onClose={() => setGuard(null)} /></Modal> : null}
  </div>;
}

function SessionRecord({ session, recordKey, target, online, announce, hidePanel, onBack }: { session?: SessionSummary; recordKey: string; target?: UuidTarget; online: boolean; announce: Announce; hidePanel?: () => void; onBack?: () => void }) {
  const [reload, setReload] = useState(0);
  return <div className="workbench-record workbench-list-record" role="region" aria-label={t("会话详情")}>
    {/* ADR0436: the bottom-area detail only hides; the list (or a terminal row) switches away.
        ADR0485: a terminal's own record also offers "back" to that terminal. */}
    <header className="terminal-focus-toolbar terminal-bar workbench-record-bar">
      {onBack ? <button type="button" className="button subtle workspace-back" aria-label={t("返回终端")} title={t("返回终端")} onClick={onBack}><Icon name="arrow" /></button> : null}
      {session ? <SessionWorkspaceHeading name={session.name} tool={session.tool} directory={session.project} sessionId={session.id} announce={announce}
        status={<SessionStatusButton items={sessionStatusItems({ tool: session.tool, session, offline: !online })} />} /> : null}
      <span className="workspace-toolbar-spacer" aria-hidden="true" />
      {session ? <IconButton icon="refresh" label={t("刷新记录")} onClick={() => setReload(value => value + 1)} /> : null}
      <HidePanelButton onHide={hidePanel} />
    </header>
    <div className="workbench-record-body">{session ? <SessionDetail key={recordKey} session={session} uuidTarget={target} announce={announce} reload={reload} /> : <Notice>{t("会话不可用，请刷新列表后重试。")}</Notice>}</div>
  </div>;
}

export function NativeSessionWorkspace({ session, announce, onClose, uuidTarget }: { uuidTarget?: UuidTarget; session?: SessionSummary; announce: Announce; onClose: () => void }) {
  const [reload, setReload] = useState(0);
  return <section className="terminal-focus native-session-focus" role="dialog" aria-modal="false" aria-label={t("会话详情")}>
    <header className="terminal-focus-toolbar native-session-toolbar">
      <button type="button" className="button subtle workspace-back" title={t("返回")} aria-label={t("返回")} onClick={onClose}><Icon name="arrow" /></button>
      {session ? <SessionWorkspaceHeading name={session.name} tool={session.tool} directory={session.project} sessionId={session.id} announce={announce} /> : <strong>{t("会话详情")}</strong>}
      <span className="workspace-toolbar-spacer" aria-hidden="true" />
      {session ? <IconButton icon="refresh" label={t("刷新记录")} onClick={() => setReload(value => value + 1)} /> : null}
    </header>
    <div className="native-session-main">{session ? <SessionDetail key={session.id} session={session} uuidTarget={uuidTarget} announce={announce} reload={reload} /> : <Notice>{t("会话不可用，请刷新列表后重试。")}</Notice>}</div>
  </section>;
}

type ConversationMessage = NonNullable<ConversationRead["history"]>["messages"][number];
type ConversationDiagnostic = NonNullable<NonNullable<ConversationRead["history"]>["diagnostics"]>[number];
export type ConversationGroup = { id: string; role: ConversationMessage["role"]; text: string; turn?: string; recordedAt?: string };
type ConversationTimelineItem = { kind: "message"; group: ConversationGroup } | { kind: "diagnostic"; diagnostic: ConversationDiagnostic };
const VISIBLE_CONVERSATION_LINES = 8;
const sameConversationTurn = (previous?: string, current?: string) => !previous || !current || previous === current;

export function groupConversationMessages(messages: ConversationMessage[]) {
  const groups: ConversationGroup[] = [];
  for (const message of messages) {
    const previous = groups.at(-1);
    if (previous?.role === message.role && sameConversationTurn(previous.turn, message.native_turn_id)) {
      previous.text += `\n\n${message.text}`;
      previous.turn ??= message.native_turn_id;
      previous.recordedAt = message.recorded_at;
    } else {
      groups.push({ id: message.id, role: message.role, text: message.text, turn: message.native_turn_id, recordedAt: message.recorded_at });
    }
  }
  return groups;
}

export function conversationTimeline(messages: ConversationMessage[], diagnostics: ConversationDiagnostic[]): ConversationTimelineItem[] {
  const { after, tail } = placeConversationDiagnostics(messages, diagnostics);
  const items: ConversationTimelineItem[] = [];
  for (const message of messages) {
    const previous = items.at(-1);
    if (previous?.kind === "message" && previous.group.role === message.role && sameConversationTurn(previous.group.turn, message.native_turn_id)) {
      previous.group.text += `\n\n${message.text}`;
      previous.group.turn ??= message.native_turn_id;
      previous.group.recordedAt = message.recorded_at;
    } else {
      items.push({ kind: "message", group: { id: message.id, role: message.role, text: message.text, turn: message.native_turn_id, recordedAt: message.recorded_at } });
    }
    for (const diagnostic of after.get(message.id) ?? []) items.push({ kind: "diagnostic", diagnostic });
  }
  for (const diagnostic of tail) items.push({ kind: "diagnostic", diagnostic });
  return items;
}

function conversationRecordSignature(value: ConversationRead): string {
  const messages = value.history?.messages ?? [];
  const diagnostics = value.history?.diagnostics ?? [];
  return JSON.stringify([
    value.conversation.session_id,
    value.conversation.status,
    value.conversation.native_turn_id ?? "",
    value.conversation.not_started ?? false,
    value.error_detail ?? "",
    value.history?.truncated ?? false,
    messages.map((message) => [message.id, message.role, message.native_turn_id ?? "", message.recorded_at ?? "", message.text]),
    diagnostics.map((diagnostic) => [diagnostic.id, diagnostic.kind, diagnostic.native_turn_id ?? "", diagnostic.after_message_id ?? "", diagnostic.recorded_at ?? "", diagnostic.text]),
  ]);
}

export const ConversationFrame = memo(function ConversationFrame({ group, tool, announce, ongoing = false, live = false, active = true }: { group: ConversationGroup; tool: ToolKind; announce: Announce; ongoing?: boolean; live?: boolean; active?: boolean }) {
  const [expanded, setExpanded] = useState(live);
  const [overflows, setOverflows] = useState(false);
  const frameRef = useRef<HTMLElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const manualRef = useRef<boolean | null>(null);
  const prevText = useRef(group.text);
  // ADR0503: scrolling up (live: true -> false) must not auto-collapse the newest answer or shrink
  // scrollHeight underneath the reader; keep manual expand/collapse choices across unchanged polls.
  useLayoutEffect(() => {
    const textChanged = prevText.current !== group.text;
    prevText.current = group.text;
    if (textChanged) {
      manualRef.current = null;
      setExpanded(live);
    } else if (live && manualRef.current === null) {
      setExpanded(true);
    }
  }, [group.text, live]);
  useLayoutEffect(() => {
    const node = content.current;
    if (!node || !active) return;
    const measure = () => {
      if (!node.classList.contains("expanded")) {
        setOverflows(node.scrollHeight > node.clientHeight + 1);
        return;
      }
      // ADR0503: measure expanded height against the collapsed line cap without removing `.expanded`,
      // so resize or state updates never force a collapse reflow that jumps the scroll container.
      const fontSize = parseFloat(getComputedStyle(node).fontSize) || 14;
      const collapsedLimit = fontSize * 1.9 * VISIBLE_CONVERSATION_LINES;
      setOverflows(node.scrollHeight > collapsedLimit + 1);
    };
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [group.text, expanded, active]);
  const toggleExpanded = (fromQuickCollapse = false) => {
    const next = !expanded;
    manualRef.current = next;
    setExpanded(next);
    if (!next && fromQuickCollapse) {
      requestAnimationFrame(() => {
        const frame = frameRef.current;
        const scroller = frame?.closest<HTMLElement>(".conversation");
        if (!frame || !scroller) return;
        const frameTop = frame.getBoundingClientRect().top;
        const scrollerTop = scroller.getBoundingClientRect().top;
        if (frameTop < scrollerTop) scroller.scrollTop += frameTop - scrollerTop - 8;
      });
    }
  };
  return <article ref={frameRef} className={`message ${group.role}${overflows && expanded ? " is-expanded" : ""}`}>
    <div className="message-label">
      <span>{group.role === "user" ? t("问题") : t("{tool} · 回答", { tool: toolLabel(tool) })}</span>
      <CopyButton label={t("复制{what}", { what: group.role === "user" ? t("问题") : t("回答") })} copy={() => copyText(group.text, announce)} />
      {overflows && expanded ? <button type="button" className="text-button message-collapse-quick" aria-label={t("快捷收起")} title={t("收起")} onClick={() => toggleExpanded(true)}><Icon name="chevron" /><span>{t("收起")}</span></button> : null}
    </div>
    <div className={`message-text${expanded ? " expanded" : ""}`} ref={content} style={{ "--visible-lines": VISIBLE_CONVERSATION_LINES } as React.CSSProperties}><MessageMarkdown text={group.text} announce={announce} /></div>
    {overflows ? <button type="button" className="text-button message-expand" aria-expanded={expanded} onClick={() => toggleExpanded(false)}>{expanded ? t("收起") : t("展开全文")}</button> : null}
    <MessageTime recordedAt={group.recordedAt} ongoing={ongoing} />
  </article>;
});

export function SessionDetail({ session, announce, uuidTarget, active = true, reload = 0 }: { uuidTarget?: UuidTarget; session: SessionSummary; announce: Announce; active?: boolean; reload?: number }) {
  const attention = useAttention();
  const recordKey = [session.id, uuidTarget?.terminal_id, uuidTarget?.host_generation, uuidTarget?.runtime_generation].join("\0");
  const [loadedRecord, setLoadedRecord] = useState<{ key: string; signature: string; value: ConversationRead } | null>(null);
  const record = loadedRecord?.key === recordKey ? loadedRecord.value : null;
  const loadedBoundary = useRef(0);
  useEffect(() => {
    if (active && record?.history && record.conversation.session_id === session.id && !document.hidden && !session.stale && loadedBoundary.current) {
      void attention.update({ sessionId: session.id, completedThroughId: loadedBoundary.current });
    }
  }, [record, session.id, attention.update, active]);
  const [readError, setReadError] = useState(false);
  const [follow, setFollow] = useState(true);
  const [jumpSeq, setJumpSeq] = useState(0);
  const followRef = useRef(follow);
  followRef.current = follow;
  const scroll = useRef<HTMLDivElement>(null);
  const generation = useRef(0);
  const replyingRef = useRef(false);
  const lastScrolledContent = useRef<string | null>(null);
  useEffect(() => {
    if (!active) return;
    const current = ++generation.current;
    // One in-flight read per session: visibility returns refresh immediately, and a late answer
    // from an older session or reload can never overwrite the newest content.
    const poller = new ReadPoller(async (signal) => {
      const boundary = attention.boundary(session.id);
      try {
        const value = await (uuidTarget ? readConversation(session.id, uuidTarget) : readConversation(session.id));
        if (signal.aborted || generation.current !== current) return;
        loadedBoundary.current = boundary;
        if (value.conversation.session_id !== session.id) throw new Error("session read target mismatch");
        replyingRef.current = value.conversation.status === "in_progress";
        const signature = conversationRecordSignature(value);
        // ADR0503: skip unchanged poll snapshots so scrolling is never interrupted by redundant re-renders.
        setLoadedRecord((previous) => previous?.key === recordKey && previous.signature === signature ? previous : { key: recordKey, signature, value });
        setReadError(false);
      } catch {
        if (signal.aborted || generation.current !== current) return;
        setReadError(true);
      }
    }, () => replyingRef.current ? 2000 : 5000);
    void poller.refresh();
    return () => { generation.current += 1; replyingRef.current = false; poller.dispose(); };
  }, [session.id, uuidTarget?.terminal_id, uuidTarget?.host_generation, uuidTarget?.runtime_generation, reload, active, recordKey]);
  const contentKey = loadedRecord?.key === recordKey ? `${recordKey}\0${loadedRecord.signature}` : null;
  // ADR0503: scroll to bottom only when new content arrives while following or when "back to latest" is clicked,
  // never when user scrolling passively enters the bottom threshold (which cancels macOS momentum scroll).
  useEffect(() => {
    if (!active || !scroll.current || !contentKey) return;
    if (lastScrolledContent.current === contentKey) return;
    lastScrolledContent.current = contentKey;
    if (!followRef.current) return;
    scroll.current.scrollTop = scroll.current.scrollHeight;
    // M11-T152: a long answer adds its collapse controls right after this commit; land below them too.
    const settle = requestAnimationFrame(() => {
      if (followRef.current && scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
    });
    return () => cancelAnimationFrame(settle);
  }, [contentKey, active]);
  useEffect(() => {
    if (jumpSeq > 0 && active && scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
  }, [jumpSeq, active]);
  const jumpToLatest = () => {
    followRef.current = true;
    setFollow(true);
    setJumpSeq((value) => value + 1);
    if (scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
  };
  const timeline = useMemo(() => conversationTimeline(record?.history?.messages ?? [], record?.history?.diagnostics ?? []), [record]);
  let lastMessageIndex = -1;
  timeline.forEach((item, index) => { if (item.kind === "message") lastMessageIndex = index; });
  const terminalErrorCovered = !!record?.history?.diagnostics?.some((diagnostic) =>
    (!!record.conversation.native_turn_id && diagnostic.native_turn_id === record.conversation.native_turn_id)
    || (!!record.error_detail && diagnostic.text === record.error_detail));
  const replyFailed = !!record && !readError && !terminalErrorCovered && (record.conversation.status === "failed" || !!record.error_detail);
  // M11-T152: only a fresh in-progress reading claims a live reply; a failed read or stale session shows none.
  const replying = record?.conversation.status === "in_progress" && !readError && !session.stale;
  return <div className="detail-pane">
    {readError ? <Notice tone="warning">{t("记录暂时无法读取，可刷新重试。已显示的记录仍保留。")}</Notice> : null}
    {record && !record.history ? <Notice tone="warning">{t("当前服务未提供最近对话记录，请更新同版本服务。")}</Notice> : null}
    {record?.history?.truncated ? <Notice>{t("仅显示最近的有界记录，较早内容已截断。")}</Notice> : null}
    {/* ADR0483: reading at the bottom follows new answers; scrolled up, a "back to latest" button floats at the foot. */}
    <div className="conversation-frame">
    <div className="conversation" ref={scroll} onScroll={() => {
      const node = scroll.current;
      if (!node) return;
      const nearBottom = node.scrollHeight - node.scrollTop - node.clientHeight <= 70;
      if (followRef.current !== nearBottom) {
        followRef.current = nearBottom;
        setFollow(nearBottom);
      }
    }}>
      {!record && !readError ? <p className="muted">{t("正在读取原生记录…")}</p> : null}
      {timeline.map((item, index) => item.kind === "message" ? <ConversationFrame key={item.group.id} group={item.group} tool={session.tool} announce={announce} active={active}
        ongoing={index === lastMessageIndex && item.group.role === "assistant" && record?.conversation.status === "in_progress"}
        live={follow && index === lastMessageIndex && item.group.role === "assistant"} /> : <article key={item.diagnostic.id} className="message assistant reply-error conversation-diagnostic" role="alert">
          <strong>{t("回复出错了")}</strong><p>{item.diagnostic.text}</p><MessageTime recordedAt={item.diagnostic.recorded_at} />
        </article>)}
      {replyFailed ? <article className="message assistant reply-error" role="alert">
        <strong>{t("回复出错了")}</strong><p>{record.error_detail || t("本次回复未能完成，请稍后重试或在电脑端查看错误详情。")}</p>
      </article> : null}
      {record?.history?.messages.length === 0 && !(record.history.diagnostics?.length) && !replyFailed && !replying ? <EmptyState title={record.conversation.not_started ? t("尚未开始对话") : t("暂无对话记录")} detail={record.conversation.not_started ? t("可在手机或原工具窗口发送第一条消息，开始对话。") : t("原生工具产生消息后会在这里显示。")} /> : null}
      {replying ? <p className="conversation-replying" role="status"><span className="reply-status-dots" aria-hidden="true"><i /><i /><i /></span>{t("{tool} 正在回复…", { tool: toolLabel(session.tool) })}</p> : null}
    </div>
    {follow ? null : <button type="button" className="conversation-latest" aria-label={t("回到最新")} title={t("回到最新")} onClick={jumpToLatest}><Icon name="follow" /></button>}
    </div>
  </div>;
}

export function GuardForm({ session, snapshot, settings, mutate, verifyTarget, uuidContext, busy, onRename, onClose }: { uuidContext?: UuidActionContext; session: SessionSummary; snapshot: AppSnapshot; settings: RetrySettings & { guardContinuation: string }; mutate: Mutate; verifyTarget?: () => Promise<void>; busy: boolean; onRename?: () => void; onClose: () => void }) {
  const formMounted = useRef(true);
  const targetCheck = useRef(verifyTarget);
  targetCheck.current = verifyTarget;
  useEffect(() => { formMounted.current = true; return () => { formMounted.current = false; }; }, []);
  const write = async <T,>(action: () => Promise<T>): Promise<T> => {
    if (!formMounted.current) throw new Error(t("会话不可用，请刷新列表后重试。"));
    await targetCheck.current?.();
    if (!formMounted.current) throw new Error(t("会话不可用，请刷新列表后重试。"));
    return action();
  };
  const guardAvailable = (!session.notStarted || session.tool === "codex") && session.canGuard !== false;
  const [retryPolicy, setRetryPolicy] = useState<GuardRetryPolicy>(() => structuredClone(session.guardRetryPolicy ?? settings.retryPolicy ?? defaultGuardRetryPolicy()));
  const [continuation, setContinuation] = useState(settings.guardContinuation);
  const [submitting, setSubmitting] = useState(false);
  const savedContinuation = snapshot.preferences?.guard_continuations[session.id] ?? t("继续");
  const [error, setError] = useState(false);
  const [saveMessage, setSaveMessage] = useState("");
  const [ruleError, setRuleError] = useState("");
  const [continuationError, setContinuationError] = useState("");
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const [errorLocation, setErrorLocation] = useState<{ section: string } | null>(null);
  const formRoot = useRef<HTMLFormElement>(null);
  const locked = busy || submitting;
  const reveal = (section: string) => {
    setExpanded((value) => ({ ...value, [section]: true }));
    setErrorLocation({ section });
  };
  useEffect(() => {
    if (!errorLocation) return;
    const section = Array.from(formRoot.current?.querySelectorAll<HTMLElement>("[data-settings-section]") ?? []).find((node) => node.dataset.settingsSection === errorLocation.section);
    const target = section?.querySelector<HTMLElement>('[role="alert"]') ?? section;
    if (target) { target.tabIndex = -1; target.focus(); target.scrollIntoView({ block: "nearest" }); }
  }, [errorLocation]);
  const submit = async () => {
    if (locked || !guardAvailable || session.stale || !isTauri || snapshot.connection !== "connected") return;
    if (!continuation.trim() || utf8Length(continuation) > 8192) {
      setContinuationError(t("请填写续接语句，且不超过 8192 字节。")); reveal(t("续接语句")); return;
    }
    setContinuationError("");
    const invalid = validateRetryPolicy(retryPolicy);
    if (invalid) { setRuleError(invalid); reveal(t("重试规则")); return; }
    setRuleError("");
    setSaveMessage("");
    setSubmitting(true);
    setError(false);
    try {
      if (continuation !== savedContinuation && snapshot.preferences) {
        const saved = await mutate(() => write(() => saveWorkspacePreferences({ ...snapshot.preferences!, guard_continuations: { ...snapshot.preferences!.guard_continuations, [session.id]: continuation } })), t("本会话续接语句已保存。"), { deferRefresh: true, updatePreferences: true });
        if (!saved) { setSaveMessage(t("续接语句保存未确认；守护尚未保存。")); reveal(t("续接语句")); return; }
      }
      const ok = await mutate(() => write(() => configureGuard(session.id, true, continuation, { ...settings, retryPolicy }, undefined, uuidContext)), t("守护配置已生效。"), { deferRefresh: true });
      if (!ok) { setSaveMessage(t("{prefix}守护保存未确认，请核对后重试。", { prefix: continuation !== savedContinuation ? t("续接语句已保存；") : "" })); reveal(t("重试规则")); return; }
      if (formMounted.current) onClose();
    } finally {
      setSubmitting(false);
    }
  };
  const guardDisabled = !guardAvailable || session.stale || locked || !isTauri || snapshot.connection !== "connected";
  const sectionState = (title: string) => ({ open: !!expanded[title], onOpenChange: (open: boolean) => setExpanded((value) => ({ ...value, [title]: open })) });
  return <form ref={formRoot} className="process-settings form-stack" noValidate onSubmit={(event) => { event.preventDefault(); void submit(); }}>
    {uuidContext ? <p className="field-hint">{t("操作目标：{id}", { id: session.id })}</p> : null}
    <div className="process-settings-scroll">
      <div className="process-settings-context">
        <ToolMark tool={session.tool} />
        <div className="process-settings-identity"><div className="process-settings-name"><strong>{session.name}</strong>{onRename ? <button type="button" className="icon-button" title={t("改变显示名称")} aria-label={t("重命名 {name}", { name: session.name })} disabled={session.stale || locked || !isTauri || snapshot.connection !== "connected" || !snapshot.preferences} onClick={onRename}><Icon name="edit" /></button> : null}</div><span>{toolLabel(session.tool)}<span aria-hidden="true"> · </span>{t("仅此会话")}</span><code title={session.project}>{session.project}</code></div>
        <span className={`process-guard-status ${session.guardState === "paused" ? "paused" : session.guardEnabled ? "enabled" : ""}`}><Icon name="shield" />{!guardAvailable ? t("守护不可用") : session.guardState === "paused" ? t("守护待复核") : session.guardEnabled ? t("守护已开启") : t("守护未开启")}</span>
      </div>
      {isExternalUnintegrated(session) ? <ExternalIntegrationNotice /> : null}
      {session.notStarted ? <Notice>{t("尚未开始对话")}</Notice> : !guardAvailable ? <Notice>{t("当前会话不支持守护。")}</Notice> : null}
      {error ? <Notice tone="danger">{t("操作未确认，配置已保留。")}</Notice> : null}
      {session.guardPauseReason === "stop_rule_matched" ? <Notice tone="warning">{t("失败命中停止重试规则，守护已暂停。")}</Notice> : null}
      {session.guardPauseReason === "no_retry_rule" ? <Notice tone="warning">{t("没有可用的进入重试规则，守护已暂停。")}</Notice> : null}
      {session.guardState === "paused" ? <Notice tone="warning">{t("请先核对终端中上次输入的结果，再恢复守护。")}<button type="button" className="button subtle" disabled={guardDisabled} onClick={() => void mutate(() => write(() => reviewGuard(session.id)), t("守护已恢复待命。"), { deferRefresh: true }).then((ok) => { if (!formMounted.current) return; if (ok) onClose(); else setError(true); })}>{t("已核对，恢复守护")}</button></Notice> : null}
      <div className="process-settings-group">
        <h2>{t("失败处理")}</h2>
        <SettingsSection title={t("续接语句")} icon="message" summary={continuation.trim() || t("尚未填写续接语句")} {...sectionState(t("续接语句"))} help={<p>{t("守护检测到明确失败后，会向本会话发送这段文字，作为继续任务的指令。仅作用于当前会话，点击「保存配置」后生效。")}</p>}>
          {continuationError && <Notice tone="danger">{continuationError}</Notice>}
          <label>{t("失败后发送")}<textarea aria-label={t("本会话续接语句")} disabled={guardDisabled} value={continuation} maxLength={8192} onChange={(event) => setContinuation(event.target.value)} /></label>
          {session.tool === "claude" && <p className="field-hint">{t("Claude 会显示「Stop hook feedback」标题，实际传给模型的仍是你设置的续接语句；无需开启增强窗口控制或授予终端控制权限。")}</p>}
        </SettingsSection>
        <SettingsSection title={t("重试规则")} icon="shield" summary={t("{enter} 条进入规则 · {stop} 条停止规则", { enter: retryPolicy.enter.length, stop: retryPolicy.stop.length })} {...sectionState(t("重试规则"))} help={<p>{t("仅明确失败会触发重试。Codex 和 Claude 原生失败守护不需要窗口控制权限；Claude 仅在原失败 Hook 等待窗口内续接，超时或结果不确定时暂停，等待人工复核。进入规则按顺序匹配错误文本，命中后按调度重试，可限制最多重试次数；停止规则命中后立即停止重试并暂停守护，优先级高于进入规则。")}</p>}>
          {ruleError && <Notice tone="danger">{ruleError}</Notice>}
          <RetryRulesEditor value={retryPolicy} onChange={setRetryPolicy} disabled={guardDisabled} />
        </SettingsSection>
      </div>
    </div>
    <div className="process-settings-footer">
      {saveMessage && <Notice tone="danger">{saveMessage}</Notice>}
      <div className="process-settings-actions"><p>{submitting ? t("正在保存配置…") : guardAvailable && !session.guardEnabled ? t("保存配置后将开启本会话守护") : t("更改将在保存后生效")}</p><div><button type="button" className="button subtle" disabled={locked} onClick={onClose}>{t("取消")}</button><button type="submit" className={`button primary${submitting ? " is-loading" : ""}`} aria-busy={submitting} disabled={!guardAvailable || session.stale || locked || !isTauri || snapshot.connection !== "connected"}>{submitting ? <><Icon name="refresh" />{t("正在保存…")}</> : t("保存配置")}</button></div></div>
    </div>
  </form>;
}

function validateRetryPolicy(policy: GuardRetryPolicy): string {
  if (!policy.enter.length) return t("至少保留一条进入重试规则。");
  if (policy.enter.length > 32 || policy.stop.length > 32) return t("每组规则最多 32 条。");
  const validPattern = (pattern: string) => {
    // Rust regex syntax (including (?i)) is validated by the Service and the preview endpoint.
    return !!pattern && utf8Length(pattern) <= 512;
  };
  if ([...policy.enter, ...policy.stop].some((rule) => !validPattern(rule.pattern))) return t("请填写有效且不超过 512 字节的正则表达式；* 可匹配所有错误。");
  for (const rule of policy.enter) {
    if (rule.schedule.kind === "at") {
      if (!Number.isSafeInteger(rule.schedule.at_ms) || rule.schedule.at_ms <= 0 || rule.max_attempts !== 1) return t("一次性重试时间无效；该方式只能重试一次。");
    } else {
      const { min_ms, max_ms } = rule.schedule;
      if (!Number.isInteger(min_ms) || !Number.isInteger(max_ms) || min_ms < 1000 || max_ms > 86_400_000 || min_ms > max_ms) return t("重试区间须为 1～86400 秒，且开始不能晚于结束。");
      if (rule.max_attempts !== null && (!Number.isInteger(rule.max_attempts) || rule.max_attempts < 1 || rule.max_attempts > 4294967295)) return t("最多重试次数须为正整数。");
    }
  }
  return "";
}

function localDateTime(timestamp: number): string {
  if (!timestamp) return "";
  const date = new Date(timestamp);
  return new Date(timestamp - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

function RetryRulesEditor({ value, onChange, disabled = false }: { value: GuardRetryPolicy; onChange: (next: GuardRetryPolicy) => void; disabled?: boolean }) {
  const setEnter = (index: number, patch: Partial<GuardRetryPolicy["enter"][number]>) => onChange({ ...value, enter: value.enter.map((rule, at) => at === index ? { ...rule, ...patch } : rule) });
  const setStop = (index: number, pattern: string) => onChange({ ...value, stop: value.stop.map((rule, at) => at === index ? { ...rule, pattern } : rule) });
  const move = (kind: "enter" | "stop", index: number, step: number) => {
    const list = [...value[kind]];
    [list[index], list[index + step]] = [list[index + step], list[index]];
    onChange({ ...value, [kind]: list });
  };
  const controls = (kind: "enter" | "stop", index: number, length: number) => <div className="retry-rule-actions">
    <button type="button" className="button subtle" aria-label={t("上移{kind}规则 {index}", { kind: kind === "enter" ? t("进入") : t("停止"), index: index + 1 })} disabled={disabled || index === 0} onClick={() => move(kind, index, -1)}>↑</button>
    <button type="button" className="button subtle" aria-label={t("下移{kind}规则 {index}", { kind: kind === "enter" ? t("进入") : t("停止"), index: index + 1 })} disabled={disabled || index === length - 1} onClick={() => move(kind, index, 1)}>↓</button>
    <button type="button" className="button subtle" aria-label={t("删除{kind}规则 {index}", { kind: kind === "enter" ? t("进入") : t("停止"), index: index + 1 })} disabled={disabled || (kind === "enter" && length === 1)} onClick={() => onChange({ ...value, [kind]: value[kind].filter((_, at) => at !== index) })}>{t("删除")}</button>
  </div>;
  return <div className="retry-rules-editor">
    <section aria-label={t("进入重试规则")}><div className="retry-section-heading"><h3>{t("进入重试规则")}</h3><button type="button" className="button subtle" disabled={disabled || value.enter.length >= 32} onClick={() => onChange({ ...value, enter: [...value.enter, { id: crypto.randomUUID(), pattern: "*", schedule: { kind: "interval", min_ms: 1000, max_ms: 1000 }, max_attempts: null }] })}>{t("添加进入规则")}</button></div>
      {value.enter.map((rule, index) => <div className="retry-rule-card" key={rule.id}><div className="retry-rule-heading"><strong>{t("规则 ")}{index + 1}</strong>{controls("enter", index, value.enter.length)}</div>
        <label>{t("重试规则（正则表达式）")}<input aria-label={t("进入规则 {index} 正则", { index: index + 1 })} disabled={disabled} value={rule.pattern} maxLength={512} onChange={(event) => setEnter(index, { pattern: event.target.value })} /></label>
        <label>{t("重试方式")}<select aria-label={t("进入规则 {index} 重试方式", { index: index + 1 })} disabled={disabled} value={rule.schedule.kind} onChange={(event) => setEnter(index, event.target.value === "at" ? { schedule: { kind: "at", at_ms: 0 }, max_attempts: 1 } : { schedule: { kind: "interval", min_ms: 1000, max_ms: 1000 }, max_attempts: null })}><option value="interval">{t("时间间隔重试")}</option><option value="at">{t("固定时间点后重试")}</option></select></label>
        {rule.schedule.kind === "at" ? <label>{t("重试日期与时间")}<input type="datetime-local" aria-label={t("进入规则 {index} 重试时间", { index: index + 1 })} disabled={disabled} value={localDateTime(rule.schedule.at_ms)} onChange={(event) => setEnter(index, { schedule: { kind: "at", at_ms: event.target.value ? new Date(event.target.value).getTime() : 0 } })} /></label> : <div className="form-grid"><label>{t("区间开始（秒）")}<input type="number" aria-label={t("进入规则 {index} 区间开始", { index: index + 1 })} disabled={disabled} min={1} max={86400} value={rule.schedule.min_ms / 1000} onChange={(event) => setEnter(index, { schedule: { kind: "interval", min_ms: Number(event.target.value) * 1000, max_ms: rule.schedule.kind === "interval" ? rule.schedule.max_ms : 1000 } })} /></label><label>{t("区间结束（秒）")}<input type="number" aria-label={t("进入规则 {index} 区间结束", { index: index + 1 })} disabled={disabled} min={1} max={86400} value={rule.schedule.max_ms / 1000} onChange={(event) => setEnter(index, { schedule: { kind: "interval", min_ms: rule.schedule.kind === "interval" ? rule.schedule.min_ms : 1000, max_ms: Number(event.target.value) * 1000 } })} /></label></div>}
        {rule.schedule.kind === "at" ? <label>{t("最多重试次数")}<input type="number" value={1} readOnly aria-label={t("进入规则 {index} 最多重试次数", { index: index + 1 })} /></label> : <div className="form-grid"><label>{t("次数限制")}<select aria-label={t("进入规则 {index} 次数限制", { index: index + 1 })} disabled={disabled} value={rule.max_attempts === null ? "unlimited" : "limited"} onChange={(event) => setEnter(index, { max_attempts: event.target.value === "unlimited" ? null : 1 })}><option value="unlimited">{t("无限次数")}</option><option value="limited">{t("指定次数")}</option></select></label>{rule.max_attempts !== null ? <label>{t("最多重试次数")}<input type="number" aria-label={t("进入规则 {index} 最多重试次数", { index: index + 1 })} disabled={disabled} min={1} step={1} value={rule.max_attempts} onChange={(event) => setEnter(index, { max_attempts: Number(event.target.value) })} /></label> : null}</div>}
      </div>)}
    </section>
    <section aria-label={t("停止重试规则")}><div className="retry-section-heading"><h3>{t("停止重试规则")}</h3><button type="button" className="button subtle" disabled={disabled || value.stop.length >= 32} onClick={() => onChange({ ...value, stop: [...value.stop, { id: crypto.randomUUID(), pattern: "" }] })}>{t("添加停止规则")}</button></div>
      {value.stop.length ? value.stop.map((rule, index) => <div className="retry-rule-card" key={rule.id}><div className="retry-rule-heading"><strong>{t("规则 ")}{index + 1}</strong>{controls("stop", index, value.stop.length)}</div><label>{t("停止重试规则（正则表达式）")}<input aria-label={t("停止规则 {index} 正则", { index: index + 1 })} disabled={disabled} value={rule.pattern} maxLength={512} onChange={(event) => setStop(index, event.target.value)} /></label></div>) : <p className="field-hint">{t("尚未设置停止重试规则。")}</p>}
    </section>
  </div>
}
