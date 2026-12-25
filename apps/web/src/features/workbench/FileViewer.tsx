import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { EditorView } from "@codemirror/view";
import { Compartment } from "@codemirror/state";
import { Icon, Modal, Notice, type Announce } from "../../components/ui";
import { MessageMarkdown } from "../../components/MessageMarkdown";
import { translate as t } from "../../i18n";
import { notifyWorkspaceChanged, onWorkspaceChanged } from "../workspace/changeEvents";
import { gitBlame, gitBlob } from "../git/api";
import { decodeBase64Text } from "../git/blobText";
import { runEntryWrite } from "../git/entryGit";
import { gitWriteError } from "../git/writeErrors";
import { PopupMenu, type PopupMenuItem } from "../workspace/ProjectFiles";
import { blameTabs, onBlameRequest } from "./blameRequests";
import { copySelection, cutSelection, pasteClipboard, selectAllText, selectedText } from "./editorContextMenu";
import { openFind } from "./findPanel";
import { locateFile, type FileRepo } from "../git/fileRepo";
import type { DiffTabModel } from "../git/DiffView";
import type { LogTabModel } from "../git/LogView";
import { base64Utf8, FILE_WRITE_MAX_BYTES, fileStat, formatWorkspaceFile, isLocalFileRoot, openFile, openFileWith, pathStamps, readWorkspaceFile, rootIdTarget, utf8Base64, workspaceErrorCode, writeFile, WORKSPACE_POLL_MS, type LoadedFile, type WorkspaceTarget } from "../workspace/api";
import { createCodeView, revealPosition, type CodeCursor, type CodeIndent } from "./codeView";
import { AUTO_SAVE_DELAY_MS, editorPreferences, subscribeEditorPreferences } from "./editorPreferences";
import { shortcutLabel, shortcutPlatform, subscribeShortcuts, useShortcutOverrides } from "../shortcuts/shortcuts";
import { WrapToggle } from "./WrapToggle";
import { FontSizeControl, fontSizeKeyDown } from "./FontSizeControl";
import { FindButton } from "./FindButton";
import { ToolbarChoice, ToolbarIcon, ToolbarMenu, ToolbarMenuItem } from "./ToolbarMenu";
import { activeSymbolAtLine, extractSymbols, symbolKindBadge } from "./symbols";
import { LargeFileViewer } from "./LargeFileViewer";
import { cachedFileContent, fileDraft, keepFileDraft, markRevealShown, registerLiveText, revealShown, storeFileContent, type FileTab } from "./fileTabs";

const markdown = (name: string) => /\.(md|markdown|mdx)$/i.test(name);
const sizeLabel = (bytes: number) => bytes < 1024 ? `${bytes} B` : bytes < 1024 * 1024 ? `${(bytes / 1024).toFixed(1)} KB` : `${(bytes / 1024 / 1024).toFixed(1)} MB`;
type TextFile = Extract<LoadedFile, { kind: "text" }>;

/**
 * ADR0429/ADR0431: built-in viewer and editor for one workspace file. Text up to 512 KB is
 * editable; saving replaces the file only if it still has the revision the edit began from.
 * Content stays in memory for open tabs only; nothing is logged or sent anywhere else.
 */
/** ADR0446: a position to show once per `token` (from a terminal file link). */
/** A position to show; without `line` the tab only takes the keyboard focus (M11-T35: quick open). */
export type FileReveal = { line?: number; column?: number; length?: number; token: number };

/** ADR0453 §7: views that already carry the Git change gutter. */
const gutterViews = new WeakSet<EditorView>();
/** ADR0453 §5.11: file tabs with Blame on (only the active tab of a group is mounted). */
/** ADR0463: Markdown opens in the editor; a chosen split/preview is kept while the tab stays open. */
type MarkdownMode = "source" | "split" | "preview";
const markdownModes = new Map<string, MarkdownMode>();

export default function FileViewer({ tab, announce, onDirtyChange, reveal, onOpenDiff, onOpenLog }: { tab: FileTab; announce: Announce; onDirtyChange: (key: string, dirty: boolean) => void; reveal?: FileReveal; onOpenDiff?: (model: Omit<DiffTabModel, "key">) => void; onOpenLog?: (model: Omit<LogTabModel, "key">) => void }) {
  const target: WorkspaceTarget = rootIdTarget(tab.rootId);
  // ADR0583: a file outside the workspace roots is read-only and has no Git or change polling.
  const local = isLocalFileRoot(tab.rootId);
  const [file, setFile] = useState<LoadedFile | null>(() => cachedFileContent(tab.key) ?? null);
  const [loaded, setLoaded] = useState(0); // bumps when new disk content replaces the editor text
  const [state, setState] = useState<"loading" | "ready" | "failed" | "budget">(file ? "ready" : "loading");
  const [mode, setModeState] = useState<MarkdownMode>(() => markdownModes.get(tab.key) ?? "source");
  const setMode = (next: MarkdownMode) => { if (next === "source") markdownModes.delete(tab.key); else markdownModes.set(tab.key, next); setModeState(next); };
  const [liveMarkdown, setLiveMarkdown] = useState<string | null>(null);
  const previewPaneRef = useRef<HTMLDivElement>(null);
  const scrollSyncing = useRef<"editor" | "preview" | null>(null);
  const [language, setLanguage] = useState<string | null>(null);
  // ADR0445/ADR0460: cursor position, detected indentation and shared editor preferences.
  const [cursor, setCursor] = useState<CodeCursor | null>(null);
  const [indent, setIndent] = useState<CodeIndent | null>(null);
  const prefs = useSyncExternalStore(subscribeEditorPreferences, editorPreferences, editorPreferences);
  const wrap = prefs.wrap;
  const [dirtyVersion, setDirtyVersion] = useState(0);
  const viewerRef = useRef<HTMLDivElement>(null);
  const [busy, setBusy] = useState(false);
  const [dirty, setDirtyState] = useState(() => fileDraft(tab.key) !== undefined);
  const [saving, setSaving] = useState(false);
  const [conflict, setConflict] = useState<"save" | "external" | null>(null);
  const [confirmOverwrite, setConfirmOverwrite] = useState(false);
  const [saveError, setSaveError] = useState("");
  const [formatting, setFormatting] = useState(false);
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const alive = useRef(true);
  const reads = useRef(0);
  const stampRef = useRef<string | null | undefined>(undefined);
  const saved = useRef<LoadedFile | null>(file);
  const dirtyRef = useRef(dirty);
  const setDirty = (value: boolean) => {
    if (dirtyRef.current === value) return;
    dirtyRef.current = value; setDirtyState(value); onDirtyChange(tab.key, value);
  };
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  // ADR0453 §7 / ADR0459: change markers against HEAD + live customizable F7/⇧F7 navigation.
  const gitSlot = useRef(new Compartment()).current;
  const gitNavSlot = useRef(new Compartment()).current;
  const gitKeymapFactory = useRef<(() => ReturnType<typeof import("../git/changeGutter").changeGutterKeymap>) | null>(null);
  const gitFile = useRef<{ located: FileRepo | null; sequence: number }>({ located: null, sequence: 0 });
  const gutterModule = useRef<typeof import("../git/changeGutter") | null>(null);
  // ADR0466: the editor's own Chinese context menu replaces the system (English) one.
  const [editorMenu, setEditorMenu] = useState<{ left: number; top: number; trigger: HTMLElement } | null>(null);
  const openDiffRef = useRef(onOpenDiff);
  openDiffRef.current = onOpenDiff;
  // ADR0453 §5.11: Blame beside line numbers and file history for files inside a repository.
  const blameSlot = useRef(new Compartment()).current;
  const [inRepo, setInRepo] = useState(false);
  const [blameOn, setBlameOn] = useState(() => blameTabs.has(tab.key));
  const blameOnRef = useRef(blameTabs.has(tab.key));
  const openLogRef = useRef(onOpenLog);
  openLogRef.current = onOpenLog;
  const openHistory = () => {
    const located = gitFile.current.located;
    if (located && openLogRef.current) openLogRef.current({ root: { id: tab.rootId, path: tab.rootPath, added_at_ms: 0, available: true }, target: located.target, repository: located.repository, filter: { path: located.path, follow: true } });
  };
  const applyBlame = async (on: boolean) => {
    const editor = view.current;
    blameOnRef.current = on; setBlameOn(on);
    if (on) blameTabs.add(tab.key); else blameTabs.delete(tab.key);
    if (!editor) return;
    if (!on) { editor.dispatch({ effects: blameSlot.reconfigure([]) }); return; }
    try {
      const located = gitFile.current.located ?? await locateFile(tab.rootId, tab.relative);
      if (!located || view.current !== editor) return;
      const [blame, module] = await Promise.all([gitBlame(located.target, located.path), import("../git/blameGutter")]);
      if (view.current !== editor || !blameOnRef.current) return;
      editor.dispatch({ effects: blameSlot.reconfigure(module.blameGutter({ onOpenCommit: () => openHistory() })) });
      editor.dispatch({ effects: module.setBlame.of(blame) });
    } catch {
      blameOnRef.current = false; setBlameOn(false); blameTabs.delete(tab.key);
      announce(t("暂时无法读取这个文件的 Blame。"));
    }
  };
  useEffect(() => onBlameRequest(key => { if (key === tab.key && !blameOnRef.current) void applyBlameRef.current(true); }), [tab.key]);
  const refreshGitBase = async () => {
    const editor = view.current;
    if (!editor || local) return;
    const sequence = ++gitFile.current.sequence;
    const stale = () => sequence !== gitFile.current.sequence || view.current !== editor;
    try {
      const located = await locateFile(tab.rootId, tab.relative);
      if (stale()) return;
      gitFile.current.located = located;
      setInRepo(located !== null);
      const blob = located ? await gitBlob(located.target, located.path, { kind: "head" }) : null;
      if (stale()) return;
      const text = blob?.exists && !blob.binary && !blob.too_large ? decodeBase64Text(blob.content_base64 ?? "") : null;
      if (text === null && !gutterViews.has(editor)) return;
      const gutter = await import("../git/changeGutter");
      if (stale()) return;
      gutterModule.current = gutter;
      if (!gutterViews.has(editor)) {
        gutterViews.add(editor);
        gitKeymapFactory.current = gutter.changeGutterKeymap;
        editor.dispatch({ effects: [
          gitSlot.reconfigure(gutter.changeGutter({ onOpenDiff: () => {
            const current = gitFile.current.located;
            if (current && openDiffRef.current) openDiffRef.current({ root: { id: tab.rootId, path: tab.rootPath, added_at_ms: 0, available: true }, target: current.target, repository: current.repository, path: current.path, mode: "head_worktree" });
          } })),
          gitNavSlot.reconfigure(gutter.changeGutterKeymap()),
        ] });
      }
      editor.dispatch({ effects: gutter.setChangeBase.of(text) });
    } catch { /* markers are optional */ }
  };
  const applyBlameRef = useRef(applyBlame);
  applyBlameRef.current = applyBlame;
  const refreshGitRef = useRef(refreshGitBase);
  refreshGitRef.current = refreshGitBase;
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const later = () => { clearTimeout(timer); timer = setTimeout(() => void refreshGitRef.current(), 500); };
    const stop = onWorkspaceChanged(later);
    window.addEventListener("focus", later);
    return () => { clearTimeout(timer); stop(); window.removeEventListener("focus", later); };
  }, []);
  const revealRef = useRef(reveal);
  revealRef.current = reveal;
  const applyReveal = () => {
    const target = revealRef.current, editor = view.current;
    if (!target || !editor || revealShown(tab.key, target.token)) return;
    markRevealShown(tab.key, target.token);
    if (target.line === undefined) editor.focus();
    else revealPosition(editor, target.line, target.column, target.length);
  };

  const load = async () => {
    const version = ++reads.current;
    const current = () => alive.current && version === reads.current;
    setState("loading");
    // ADR0448: the marker taken before reading is the baseline for the periodic check.
    const marking = local ? Promise.resolve(undefined) : pathStamps(target, [tab.relative]).then(result => result.stamps[0] ?? null, () => undefined);
    try {
      const next = await readWorkspaceFile(target, tab.relative, current);
      if (!next || !current()) return;
      const mark = await marking;
      if (mark !== undefined && mark !== null) stampRef.current = mark;
      if (!storeFileContent(tab.key, next)) { setState("budget"); return; }
      saved.current = next; keepFileDraft(tab.key, null);
      setDirty(false); setConflict(null); setSaveError("");
      setFile(next); setLoaded(value => value + 1); setState("ready");
    } catch {
      if (current()) setState("failed");
    }
  };
  // ADR0431: check for outside changes when the tab becomes active and when the window regains
  // focus. Unedited files reload; edited files show the conflict bar instead.
  const check = async () => {
    const known = saved.current;
    if (!known) return;
    try {
      const stat = await fileStat(target, tab.relative);
      if (!alive.current || saved.current !== known || stat.revision === known.revision) return;
      if (dirtyRef.current) setConflict("external"); else void load();
    } catch { /* A failed check changes nothing; saving still compares revisions. */ }
  };
  useEffect(() => {
    if (!file) void load(); else void check();
    const focus = () => void check();
    window.addEventListener("focus", focus);
    return () => window.removeEventListener("focus", focus);
  }, [tab.key]);
  // ADR0448: the visible file is also checked every few seconds by its modification marker, so a
  // change made by an AI tool shows without switching windows (same reload/conflict rules as above).
  const checkRef = useRef(check);
  checkRef.current = check;
  useEffect(() => {
    if (local) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = async () => {
      if (!document.hidden && saved.current) {
        try {
          const [stamp = null] = (await pathStamps(target, [tab.relative])).stamps;
          if (!stopped) {
            const last = stampRef.current;
            if (last !== undefined && stamp !== null && stamp !== last) { void checkRef.current(); notifyWorkspaceChanged(); }
            stampRef.current = stamp;
          }
        } catch { /* the next check retries */ }
      }
      if (!stopped) timer = setTimeout(() => void tick(), WORKSPACE_POLL_MS);
    };
    timer = setTimeout(() => void tick(), WORKSPACE_POLL_MS);
    return () => { stopped = true; clearTimeout(timer); };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab.key]);

  const text = file?.kind === "text" ? file : null;
  const editable = !local && !!text && text.bytes <= FILE_WRITE_MAX_BYTES;
  const showCode = !!text && !(markdown(tab.name) && mode === "preview");
  const splitMarkdown = showCode && markdown(tab.name) && mode === "split";
  const formatCode = async (quiet = false): Promise<string | null> => {
    const editor = view.current;
    if (!editable || !editor || formatting) return null;
    const raw = editor.state.doc.toString();
    const encoded = utf8Base64(raw);
    if (encoded.bytes > FILE_WRITE_MAX_BYTES) return null;
    setFormatting(true);
    try {
      const result = await formatWorkspaceFile(target, tab.relative, encoded.base64);
      if (!alive.current || !view.current) return null;
      const nextText = base64Utf8(result.content_base64);
      if (result.changed && nextText !== raw) {
        view.current.dispatch({ changes: { from: 0, to: view.current.state.doc.length, insert: nextText } });
      }
      if (!quiet) announce(result.changed ? t("已使用 {tool} 格式化。", { tool: result.formatter }) : t("代码已符合 {tool} 格式。", { tool: result.formatter }));
      return nextText;
    } catch {
      if (!quiet && alive.current) announce(t("当前文件类型未找到可用格式化器或存在语法错误。"), "warning");
      return null;
    } finally { if (alive.current) setFormatting(false); }
  };
  const formatRef = useRef(formatCode);
  formatRef.current = formatCode;
  const save = async (expected?: string, quiet = false) => {
    const current = saved.current;
    const editor = view.current;
    if (!editable || !editor || current?.kind !== "text" || saving) return;
    if (!quiet && editorPreferences().formatOnSave) await formatCode(true);
    const content = editor.state.doc.toString();
    const encoded = utf8Base64(content);
    if (encoded.bytes > FILE_WRITE_MAX_BYTES) { setSaveError(t("内容超过 2MB，无法在应用内保存。")); return; }
    setSaving(true); setSaveError("");
    try {
      const result = await writeFile(target, tab.relative, expected ?? current.revision, encoded.base64, current.encoding);
      if (!alive.current) return;
      const next: TextFile = { ...current, text: content, bytes: encoded.bytes, size: result.size, revision: result.revision };
      saved.current = next; storeFileContent(tab.key, next); keepFileDraft(tab.key, null);
      setFile(next); setConflict(null);
      setDirty(editor.state.doc.toString() !== content);
      if (!quiet) announce(t("已保存「{name}」。", { name: tab.name }));
    } catch (error) {
      if (!alive.current) return;
      const code = workspaceErrorCode(error);
      if (code === "conflict") setConflict("save");
      else setSaveError(code === "stale_target" ? t("工作空间目录已变化，未保存。") : t("保存结果未确认，请重新读取文件核对；不会自动重试。"));
    } finally { if (alive.current) setSaving(false); }
  };
  const saveRef = useRef(save);
  saveRef.current = save;
  const overwrite = async () => {
    setConfirmOverwrite(false);
    try {
      const stat = await fileStat(target, tab.relative);
      if (alive.current) await save(stat.revision);
    } catch { if (alive.current) setSaveError(t("保存结果未确认，请重新读取文件核对；不会自动重试。")); }
  };

  useEffect(() => {
    if (!showCode || !text || !host.current) return;
    let created: { view: EditorView; destroy: () => void } | null = null;
    let active = true;
    const draft = fileDraft(tab.key);
    const lineSeparator = text.eol === "crlf" ? "\r\n" : "\n";
    void createCodeView(host.current, draft ?? text.text, tab.name, () => active, editable ? {
      lineSeparator,
      onChange: editor => {
        const base = saved.current;
        const content = editor.state.doc;
        const nextDirty = !(base?.kind === "text" && content.length === base.text.length && content.toString() === base.text);
        setDirty(nextDirty);
        if (nextDirty) setDirtyVersion(v => v + 1);
        if (markdown(tab.name)) setLiveMarkdown(content.toString());
      },
      onSave: () => void saveRef.current(),
    } : undefined, next => setCursor(next), [gitSlot.of([]), gitNavSlot.of([]), blameSlot.of([])], editable ? () => void formatRef.current() : undefined).then(result => {
      if (!result) return;
      created = result; view.current = result.view;
      void refreshGitRef.current();
      if (blameOnRef.current) void applyBlame(true);
      // ADR0442: "Save As…" reads the editor text with the file's own line endings.
      const editor = result.view;
      unregister = registerLiveText(tab.key, () => editor.state.sliceDoc());
      stopGitShortcuts = subscribeShortcuts(() => {
        if (gitKeymapFactory.current && gutterViews.has(editor)) editor.dispatch({ effects: gitNavSlot.reconfigure(gitKeymapFactory.current()) });
      });
      setLanguage(result.language); setIndent(result.indent);
      applyReveal();
    });
    let unregister = () => {};
    let stopGitShortcuts = () => {};
    return () => {
      active = false;
      unregister();
      stopGitShortcuts();
      // Unsaved text survives switching tabs; it is dropped only when the tab closes.
      if (created && dirtyRef.current) keepFileDraft(tab.key, created.view.state.doc.toString());
      if (created && view.current === created.view) view.current = null;
      created?.destroy();
    };
  }, [showCode, loaded, tab.name, editable]);

  // ADR0460 (M12-T03): optional auto-save (afterDelay / onFocusChange), keeping revision CAS protection.
  useEffect(() => {
    if (prefs.autoSave !== "afterDelay" || !dirty || !editable || conflict || saving) return;
    const timer = setTimeout(() => {
      if (alive.current && dirtyRef.current) void saveRef.current(undefined, true);
    }, AUTO_SAVE_DELAY_MS);
    return () => clearTimeout(timer);
  }, [prefs.autoSave, dirty, dirtyVersion, editable, conflict, saving]);

  useEffect(() => {
    if (prefs.autoSave !== "onFocusChange" || !editable) return;
    const trigger = () => {
      if (alive.current && dirtyRef.current && !conflict) void saveRef.current(undefined, true);
    };
    const onFocusOut = (event: FocusEvent) => {
      const next = event.relatedTarget as Node | null;
      if (!next || !viewerRef.current?.contains(next)) trigger();
    };
    const node = viewerRef.current;
    node?.addEventListener("focusout", onFocusOut);
    window.addEventListener("blur", trigger);
    return () => {
      node?.removeEventListener("focusout", onFocusOut);
      window.removeEventListener("blur", trigger);
    };
  }, [prefs.autoSave, editable, conflict]);

  // ADR0462 (M12-T14): smooth scroll ratio sync between editor and Markdown preview in split mode.
  useEffect(() => {
    if (!markdown(tab.name) || mode !== "split") return;
    const scroller = host.current?.querySelector<HTMLElement>(".cm-scroller");
    const preview = previewPaneRef.current;
    if (!scroller || !preview) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const sync = (source: HTMLElement, target: HTMLElement, owner: "editor" | "preview") => {
      if (scrollSyncing.current && scrollSyncing.current !== owner) return;
      scrollSyncing.current = owner;
      const maxSource = Math.max(1, source.scrollHeight - source.clientHeight);
      const ratio = source.scrollTop / maxSource;
      target.scrollTop = ratio * Math.max(0, target.scrollHeight - target.clientHeight);
      clearTimeout(timer);
      timer = setTimeout(() => { scrollSyncing.current = null; }, 60);
    };
    const onEditorScroll = () => sync(scroller, preview, "editor");
    const onPreviewScroll = () => sync(preview, scroller, "preview");
    scroller.addEventListener("scroll", onEditorScroll, { passive: true });
    preview.addEventListener("scroll", onPreviewScroll, { passive: true });
    return () => {
      clearTimeout(timer);
      scroller.removeEventListener("scroll", onEditorScroll);
      preview.removeEventListener("scroll", onPreviewScroll);
    };
  }, [tab.name, mode, loaded]);

  // A Markdown preview switches to the source so the position can be shown.
  useEffect(() => {
    if (!reveal || revealShown(tab.key, reveal.token)) return;
    if (reveal.line === undefined && !view.current) {
      // Focus only: a preview, image or a file still loading keeps the focus on the tab itself so
      // typing never lands in the terminal that had it before; a code view takes it once created.
      viewerRef.current?.focus({ preventScroll: true });
      if (!(markdown(tab.name) && mode === "preview")) return;
      markRevealShown(tab.key, reveal.token);
    } else if (markdown(tab.name) && mode === "preview") setMode("source");
    else applyReveal();
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reveal?.token]);
  const system = async (operation: "open" | "openWith") => {
    if (busy) return;
    setBusy(true);
    try {
      const result: { accepted: boolean; cancelled?: boolean } = await (operation === "open" ? openFile : openFileWith)(target, tab.relative);
      if (result?.cancelled && !result.accepted) announce(t("已取消打开方式。"), "info");
      else if (!result?.accepted) throw new Error();
    } catch { announce(t("系统操作未确认，请先核对系统；不会自动重试。"), "warning"); }
    finally { if (alive.current) setBusy(false); }
  };
  const openActions = <>
    <button type="button" className="button subtle" disabled={busy} onClick={() => void system("open")}>{t("用默认应用打开")}</button>
    <button type="button" className="button subtle" disabled={busy} onClick={() => void system("openWith")}>{t("打开方式…")}</button>
  </>;
  const position = showCode && cursor ? (cursor.selections > 1 ? t("{count} 个光标", { count: cursor.selections }) : t("行 {line}，列 {column}", { line: cursor.line, column: cursor.column })) : null;
  const indentLabel = showCode && editable && indent ? (indent.kind === "tab" ? t("制表符缩进") : t("空格：{size}", { size: indent.size })) : null;
  const details = text
    ? [position, indentLabel, language ?? (showCode ? t("纯文本") : "Markdown"), text.encoding === "utf8_bom" ? "UTF-8 BOM" : "UTF-8", text.eol === "none" ? null : text.eol.toUpperCase(), sizeLabel(text.size), editable ? null : t("只读")].filter(Boolean).join(" · ")
    : file ? sizeLabel(file.size) : "";

  useShortcutOverrides();
  const saveKey = shortcutLabel("saveFile", shortcutPlatform());
  const formatKey = shortcutLabel("formatDocument", shortcutPlatform());
  const symbols = useMemo(() => (text ? extractSymbols(tab.name, fileDraft(tab.key) ?? text.text) : []), [tab.key, tab.name, text, dirtyVersion]);
  const activeSymbol = showCode && cursor ? activeSymbolAtLine(symbols, cursor.line) : null;
  const pathParts = tab.relative.split("/");
  const editorMenuItems = (editor: EditorView): PopupMenuItem[] => {
    const run = (action: () => unknown) => () => { setEditorMenu(null); editor.focus(); void action(); };
    const clipboard = (action: (view: EditorView) => Promise<boolean>) => run(async () => {
      try { await action(editor); } catch { announce(t("无法访问剪贴板，请检查系统权限。"), "warning"); }
    });
    const hasSelection = selectedText(editor).length > 0;
    const located = gitFile.current.located;
    const changeIndex = gutterModule.current?.changeIndexAt(editor.state, editor.state.selection.main.head) ?? -1;
    const git: PopupMenuItem[] = located ? [
      { label: blameOn ? t("隐藏注解") : t("注解（Blame）"), onSelect: run(() => applyBlame(!blameOn)) },
      ...(onOpenLog ? [{ label: t("显示历史"), onSelect: run(openHistory) }] : []),
      ...(onOpenDiff ? [{ label: t("与 HEAD 比较"), onSelect: run(() => onOpenDiff({ root: { id: tab.rootId, path: tab.rootPath, added_at_ms: 0, available: true }, target: located.target, repository: located.repository, path: located.path, mode: "head_worktree" })) }] : []),
      "separator",
      { label: t("回滚此处改动"), disabled: !editable || changeIndex < 0, title: changeIndex < 0 ? t("光标所在行没有相对 HEAD 的改动") : undefined, onSelect: run(() => {
        const spec = gutterModule.current?.revertChangeSpec(editor.state, changeIndex);
        if (spec) editor.dispatch(spec);
      }) },
      { label: t("添加到暂存区"), title: dirty ? t("暂存的是磁盘上已保存的内容") : undefined, onSelect: run(async () => {
        try {
          const { result } = await runEntryWrite(located, "stage");
          announce(!result ? t("「{name}」没有需要暂存的改动。", { name: tab.name })
            : result.outcome === "succeeded" ? t("已暂存「{name}」。", { name: tab.name })
            : result.outcome === "unknown" ? t("操作结果未知，已重新读取状态；不会自动重试。") : t("Git 操作失败。"), result && result.outcome !== "succeeded" ? "warning" : undefined);
        } catch (error) { announce(gitWriteError(error), "warning"); }
        finally { notifyWorkspaceChanged(); }
      }) },
    ] : [];
    return [
      { label: t("剪切"), disabled: !editable || !hasSelection, onSelect: clipboard(cutSelection) },
      { label: t("复制"), disabled: !hasSelection, onSelect: clipboard(copySelection) },
      { label: t("粘贴"), disabled: !editable, onSelect: clipboard(pasteClipboard) },
      { label: t("全选"), onSelect: run(() => selectAllText(editor)) },
      "separator",
      { label: t("查找"), onSelect: run(() => openFind(editor)) },
      ...(editable ? [{ label: t("格式化文档"), disabled: formatting, onSelect: run(() => formatCode()) }] : []),
      ...(git.length ? ["separator" as const, { label: "Git", onSelect: () => {}, submenu: git }] : []),
    ];
  };
  return <div ref={viewerRef} tabIndex={-1} className="file-viewer" onKeyDown={fontSizeKeyDown} role="region" aria-label={t("文件「{name}」", { name: tab.name })}>
    <div className="file-viewer-bar">
      <span className="file-viewer-path" title={`${tab.rootPath.replace(/[\\/]+$/, "")}/${tab.relative}`}>{/* M11-T35: code views show the path once, in the breadcrumbs below. */}{showCode ? null : tab.relative}{dirty ? <span className="file-viewer-dirty" aria-label={t("未保存")}> ●</span> : null}</span>
      <span className="file-viewer-meta">{details}</span>
      {/* ADR0463: icons with a filled pressed state; less frequent actions live in "More actions". */}
      {text && markdown(tab.name) ? <ToolbarChoice label={t("Markdown 显示方式")} value={mode} onChange={next => {
        const editor = view.current;
        if (next === "preview" && editor && dirtyRef.current) keepFileDraft(tab.key, editor.state.doc.toString());
        if (next === "split" && editor) setLiveMarkdown(editor.state.doc.toString());
        setMode(next);
      }} options={[{ value: "source", icon: "edit", label: t("编辑") }, { value: "split", icon: "split", label: t("分屏") }, { value: "preview", icon: "eye", label: t("预览") }]} /> : null}
      {text || file?.kind === "too_large" ? <FontSizeControl /> : null}
      {showCode ? <FindButton view={() => view.current} /> : null}
      {showCode ? <WrapToggle wrap={wrap} /> : null}
      {editable ? <ToolbarIcon icon="save" className={`file-viewer-save${dirty ? " is-dirty" : ""}`} label={saving ? t("正在保存…") : t("保存")} shortcut={saveKey} disabled={!dirty || saving || !showCode} onClick={() => void save()} /> : null}
      <ToolbarMenu>
        {showCode && inRepo ? <ToolbarMenuItem icon="annotate" label={t("注解")} title={t("在行号旁显示每行最后修改的作者与时间")} pressed={blameOn} onClick={() => void applyBlame(!blameOn)} /> : null}
        {inRepo && onOpenLog ? <ToolbarMenuItem icon="branch" label={t("文件历史")} onClick={openHistory} /> : null}
        {showCode && editable ? <ToolbarMenuItem icon="format" label={formatting ? t("格式化中…") : t("格式化文档")} shortcut={formatKey} disabled={formatting} onClick={() => void formatCode()} /> : null}
        <ToolbarMenuItem icon="refresh" label={t("重新读取文件")} title={dirty ? t("请先保存或放弃修改") : undefined} disabled={state === "loading" || dirty} onClick={() => void load()} />
      </ToolbarMenu>
    </div>
    {showCode ? <nav className="file-viewer-breadcrumbs" aria-label={t("文件面包屑")} title={`${tab.rootPath.replace(/[\\/]+$/, "")}/${tab.relative}`}>
      {pathParts.map((part, idx) => <span key={`${idx}-${part}`} className="breadcrumb-part">{idx > 0 ? <span className="breadcrumb-sep" aria-hidden="true">›</span> : null}<span className={idx === pathParts.length - 1 ? "breadcrumb-file" : "breadcrumb-dir"}>{part}</span></span>)}
      {symbols.length ? <>
        <span className="breadcrumb-sep" aria-hidden="true">›</span>
        <select className="breadcrumb-symbol-select" aria-label={t("跳转到文件中的符号")} value={activeSymbol ? String(activeSymbol.line) : ""} onChange={event => {
          const line = Number(event.target.value);
          const sym = symbols.find(item => item.line === line);
          if (sym && view.current) revealPosition(view.current, sym.line, sym.column);
        }}>
          {!activeSymbol ? <option value="">{t("文件符号（{count}）", { count: symbols.length })}</option> : null}
          {symbols.map(sym => <option key={`${sym.line}:${sym.name}`} value={String(sym.line)}>{`${"  ".repeat(Math.min(sym.depth, 4))}[${symbolKindBadge(sym.kind)}] ${sym.name} :${sym.line}`}</option>)}
        </select>
      </> : null}
    </nav> : null}
    {conflict ? <div className="file-viewer-conflict" role="alert">
      <span>{conflict === "save" ? t("文件已在外部修改，本次保存未执行。") : t("文件已在外部修改，你有未保存的修改。")}</span>
      <button type="button" className="button subtle" onClick={() => void load()}>{t("重新读取（放弃我的修改）")}</button>
      <button type="button" className="button danger" disabled={saving} onClick={() => setConfirmOverwrite(true)}>{t("仍然覆盖…")}</button>
    </div> : null}
    {saveError ? <Notice tone="warning">{saveError}</Notice> : null}
    {editorMenu && view.current ? <PopupMenu pointerOnly label={t("编辑器菜单")} anchor={editorMenu} items={editorMenuItems(view.current)} onClose={restore => { setEditorMenu(null); if (restore) view.current?.focus(); }} /> : null}
    {confirmOverwrite ? <Modal title={t("覆盖外部修改")} onClose={() => setConfirmOverwrite(false)}>
      <p>{t("「{name}」已被其他程序修改。覆盖会用你的内容替换磁盘上的当前内容，外部修改将丢失。", { name: tab.name })}</p>
      <div className="modal-actions"><button type="button" className="button subtle" onClick={() => setConfirmOverwrite(false)}>{t("取消")}</button><button type="button" className="button danger" onClick={() => void overwrite()}>{t("确认覆盖")}</button></div>
    </Modal> : null}
    <div className="file-viewer-body">
      {state === "loading" && !file ? <p className="field-hint workbench-empty-hint" role="status">{t("正在读取文件…")}</p>
        : state === "failed" && !file ? <><Notice tone="warning">{t("文件读取失败，可能已被移动或删除。")}<button type="button" className="text-button retry-link" onClick={() => void load()}><Icon name="refresh" />{t("重试")}</button></Notice><div className="file-viewer-actions">{openActions}</div></>
        : state === "budget" ? <Notice tone="warning">{t("已打开的文件内容超过 16MB，请先关闭一些文件标签。")}</Notice>
        : !file ? null
        : file.kind === "too_large" ? <LargeFileViewer target={target} relative={tab.relative} sizeLabel={sizeLabel(file.size)} openActions={openActions} />
        : file.kind === "binary" ? <div className="file-viewer-unsupported">
          <p>{t("不支持预览该文件格式。")}</p>
          <div className="file-viewer-actions">{openActions}</div>
        </div>
        : file.kind === "image" ? <div className="file-viewer-image"><img src={file.dataUrl} alt={tab.name} /></div>
        // The editor host keeps one place in the tree for edit and split: replacing it would leave the
        // live CodeMirror view in a detached node and show an empty pane.
        : showCode ? <div className={splitMarkdown ? "file-viewer-split" : "file-viewer-single"}>
          <div ref={host} className="file-viewer-code" onContextMenu={event => {
            const editor = view.current;
            if (!editor) return;
            event.preventDefault();
            // Like IDEA: a right-click outside the selection moves the cursor there first.
            const pos = editor.posAtCoords({ x: event.clientX, y: event.clientY });
            if (pos !== null && !editor.state.selection.ranges.some(range => !range.empty && pos >= range.from && pos <= range.to)) editor.dispatch({ selection: { anchor: pos } });
            setEditorMenu({ left: event.clientX, top: event.clientY, trigger: event.currentTarget });
          }} />
          {splitMarkdown ? <div ref={previewPaneRef} className="file-viewer-markdown file-viewer-split-preview"><MessageMarkdown text={liveMarkdown ?? fileDraft(tab.key) ?? text?.text ?? ""} announce={message => announce(message)} /></div> : null}
        </div>
        : text ? <div className="file-viewer-markdown"><MessageMarkdown text={liveMarkdown ?? fileDraft(tab.key) ?? text.text} announce={message => announce(message)} /></div> : null}
      {state === "failed" && file ? <p className="field-hint" role="status">{t("文件重新读取失败，显示的是上次内容。")}</p> : null}
    </div>
  </div>;
}
