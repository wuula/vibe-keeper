import { useEffect, useRef, useState } from "react";
import { Compartment } from "@codemirror/state";
import { MergeView, diff, goToNextChunk, goToPreviousChunk, unifiedMergeView, type DiffConfig } from "@codemirror/merge";
import { EditorView, keymap, type KeyBinding } from "@codemirror/view";
import { translate as t } from "../../i18n";
import { getShortcut, shortcutLabel, shortcutPlatform, subscribeShortcuts, toCodeMirrorKey, useShortcutOverrides } from "../shortcuts/shortcuts";
import { diffSideExtensions, editorShortcutExtensions } from "../workbench/codeView";
import { editorPreferences, subscribeEditorPreferences } from "../workbench/editorPreferences";
import { FILE_WRITE_MAX_BYTES, readWorkspaceFile, rootTarget, utf8Base64, workspaceErrorCode, writeFile, type WorkspaceRoot } from "../workspace/api";
import { gitBlob, type GitRepoTarget, type GitRepository } from "./api";
import { rootRelative } from "./changeList";
import { DIFF_MODES, MODE_LAYERS, decodeBase64Text, lineChanges, normalizeNewlines, type DiffLayer, type DiffMode } from "./diffModel";
import { diffDraft, dropDiffDraft, keepDiffDraft } from "./diffDrafts";
import { FontSizeControl, fontSizeKeyDown } from "../workbench/FontSizeControl";
import { ToolbarChoice, ToolbarIcon, ToolbarMenu, ToolbarMenuItem } from "../workbench/ToolbarMenu";
import "./git.css";
import "./messages";

/** ADR0453 §4/§6: a diff opened from the Git view. */
export type DiffTabModel = {
  key: string;
  root: WorkspaceRoot;
  target: GitRepoTarget;
  repository: GitRepository;
  /** Repository-relative path. */
  path: string;
  /** Source path of a rename, read for the HEAD side. */
  originalPath?: string;
  mode: DiffMode;
  /** ADR0453 §5.10: a commit's change to this file (from the Log), compared with `base`. */
  commit?: { oid: string; base: string | null };
};

type Side =
  | { kind: "text"; text: string; exists: boolean; revision?: string; encoding?: "utf8" | "utf8_bom"; eol?: string; oid?: string }
  | { kind: "binary" | "too_large"; size: number };

type Loaded = { left: Side; right: Side };
type Layout = "split" | "unified";

const PREFERENCES_KEY = "vibe.git.diff.v1";
const SCAN_LIMIT = 2000;
const storage = () => { try { return window.localStorage; } catch { return null; } };
function loadPreferences(): { layout: Layout; ignoreWhitespace: boolean } {
  try {
    const value = JSON.parse(storage()?.getItem(PREFERENCES_KEY) ?? "{}") as { layout?: unknown; ignoreWhitespace?: unknown };
    return { layout: value.layout === "unified" ? "unified" : "split", ignoreWhitespace: value.ignoreWhitespace === true };
  } catch { return { layout: "split", ignoreWhitespace: false }; }
}


export function layerName(layer: DiffLayer) {
  return layer === "head" ? t("HEAD") : layer === "index" ? t("暂存区") : t("工作区");
}

function modeName(mode: DiffMode) {
  const [left, right] = MODE_LAYERS[mode];
  return t("{left} ↔ {right}", { left: layerName(left), right: layerName(right) });
}

async function loadBlob(tab: DiffTabModel, oid: string | null, path: string): Promise<Side> {
  if (!oid) return { kind: "text", text: "", exists: false };
  const blob = await gitBlob(tab.target, path, { kind: "commit", oid });
  if (!blob.exists) return { kind: "text", text: "", exists: false };
  if (blob.binary) return { kind: "binary", size: blob.size };
  if (blob.too_large) return { kind: "too_large", size: blob.size };
  return { kind: "text", text: normalizeNewlines(decodeBase64Text(blob.content_base64 ?? "")), exists: true };
}

async function loadLayer(tab: DiffTabModel, layer: DiffLayer): Promise<Side> {
  if (layer === "worktree") {
    const relative = rootRelative(tab.repository.repo, tab.repository.scope, tab.path);
    if (relative === null) return { kind: "text", text: "", exists: false };
    try {
      const file = await readWorkspaceFile(rootTarget(tab.root), relative);
      if (!file) return { kind: "text", text: "", exists: false };
      if (file.kind === "text") return { kind: "text", text: normalizeNewlines(file.text), exists: true, revision: file.revision, encoding: file.encoding, eol: file.eol };
      return { kind: file.kind === "image" ? "binary" : file.kind, size: file.size };
    } catch (error) {
      if (workspaceErrorCode(error) === "not_found") return { kind: "text", text: "", exists: false };
      throw error;
    }
  }
  const path = layer === "head" && tab.originalPath ? tab.originalPath : tab.path;
  const blob = await gitBlob(tab.target, path, layer === "head" ? { kind: "head" } : { kind: "index" });
  if (!blob.exists) return { kind: "text", text: "", exists: false };
  if (blob.binary) return { kind: "binary", size: blob.size };
  if (blob.too_large) return { kind: "too_large", size: blob.size };
  const raw = decodeBase64Text(blob.content_base64 ?? "");
  return { kind: "text", text: normalizeNewlines(raw), exists: true, oid: blob.oid, eol: raw.includes("\r\n") ? "crlf" : "lf" };
}

export default function DiffView({ tab, onDirtyChange, onOpenFile }: {
  tab: DiffTabModel;
  onDirtyChange: (key: string, dirty: boolean) => void;
  onOpenFile: (root: WorkspaceRoot, relative: string) => void;
}) {
  const [mode, setMode] = useState<DiffMode>(tab.mode);
  const [preferences, setPreferences] = useState(loadPreferences);
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reloads, setReloads] = useState(0);
  const [dirty, setDirty] = useState(diffDraft(tab.key) !== undefined);
  const [saveState, setSaveState] = useState<{ busy: boolean; message: string | null }>({ busy: false, message: null });
  const [confirmReload, setConfirmReload] = useState(false);
  const host = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView | null>(null);
  const revision = useRef<string | undefined>(undefined);
  const baseline = useRef("");
  const [leftLayer, rightLayer] = MODE_LAYERS[mode];
  const relative = rootRelative(tab.repository.repo, tab.repository.scope, tab.path);
  const right = loaded?.right;
  // ADR0453 §4 / ADR0467: only the working-tree side is editable (it saves to disk).
  const editable = !tab.commit && rightLayer === "worktree" && right?.kind === "text" && right.exists && right.eol !== "mixed" && relative !== null;

  useEffect(() => { onDirtyChange(tab.key, dirty); }, [dirty]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => { storage()?.setItem(PREFERENCES_KEY, JSON.stringify(preferences)); }, [preferences]);

  useEffect(() => {
    let alive = true;
    setLoaded(null); setError(null);
    const sides = tab.commit
      ? [loadBlob(tab, tab.commit.base, tab.originalPath ?? tab.path), loadBlob(tab, tab.commit.oid, tab.path)]
      : [loadLayer(tab, leftLayer), loadLayer(tab, rightLayer)];
    Promise.all(sides).then(([left, right]) => {
      if (alive) setLoaded({ left, right });
    }, () => { if (alive) setError(t("暂时无法读取这个文件的版本。")); });
    return () => { alive = false; };
  }, [mode, reloads]); // eslint-disable-line react-hooks/exhaustive-deps

  const saveRef = useRef<() => Promise<void>>(async () => {});
  saveRef.current = async () => {
    const view = editor.current;
    if (!view || !editable || right?.kind !== "text" || !revision.current) return;
    const text = view.state.doc.toString();
    if (relative === null) return;
    const content = right.eol === "crlf" ? text.replace(/\n/g, "\r\n") : text;
    const encoded = utf8Base64(content);
    if (encoded.bytes > FILE_WRITE_MAX_BYTES) { setSaveState({ busy: false, message: t("文件过大，无法在这里保存。") }); return; }
    setSaveState({ busy: true, message: null });
    try {
      const result = await writeFile(rootTarget(tab.root), relative, revision.current, encoded.base64, right.encoding ?? "utf8");
      revision.current = result.revision;
      baseline.current = text;
      dropDiffDraft(tab.key);
      setDirty(false);
      setSaveState({ busy: false, message: null });
    } catch (failure) {
      setSaveState({ busy: false, message: workspaceErrorCode(failure) === "conflict" ? t("文件已在外部修改，请重新读取后再保存。") : t("保存结果未确认，请重新读取文件核对；不会自动重试。") });
    }
  };

  useEffect(() => {
    const parent = host.current;
    if (!loaded || !parent || loaded.left.kind !== "text" || loaded.right.kind !== "text") return;
    let active = true;
    let destroy = () => {};
    const leftText = loaded.left.text;
    const draft = diffDraft(tab.key);
    const rightText = editable && draft && draft.revision === loaded.right.revision ? draft.text : loaded.right.text;
    revision.current = loaded.right.revision ?? loaded.right.oid;
    baseline.current = loaded.right.text;
    const navCompartment = new Compartment();
    const wrapCompartment = new Compartment();
    const leftShortcuts = new Compartment();
    const rightShortcuts = new Compartment();
    const navExtension = () => {
      const platform = shortcutPlatform();
      const bindings: KeyBinding[] = [];
      const nextKey = toCodeMirrorKey(getShortcut("diffNextChange", platform));
      const prevKey = toCodeMirrorKey(getShortcut("diffPrevChange", platform));
      if (nextKey) bindings.push({ key: nextKey, run: goToNextChunk });
      if (prevKey) bindings.push({ key: prevKey, run: goToPreviousChunk });
      return keymap.of(bindings);
    };
    const wrapping = () => editorPreferences().wrap ? EditorView.lineWrapping : [];
    const diffConfig: DiffConfig = { scanLimit: SCAN_LIMIT, ...(preferences.ignoreWhitespace ? { override: (a: string, b: string) => lineChanges(a, b) ?? diff(a, b, { scanLimit: SCAN_LIMIT }) } : {}) };
    const editing = editable ? {
      lineSeparator: "\n",
      onChange: (view: EditorView) => {
        const changed = view.state.doc.toString() !== baseline.current;
        if (changed && revision.current) keepDiffDraft(tab.key, view.state.doc.toString(), revision.current); else dropDiffDraft(tab.key);
        setDirty(changed);
      },
      onSave: () => void saveRef.current(),
    } : undefined;
    const name = tab.path.split("/").pop() ?? tab.path;
    void Promise.all([
      diffSideExtensions(name, leftText, undefined, { wrap: wrapCompartment, shortcuts: leftShortcuts }),
      diffSideExtensions(name, rightText, editing, { wrap: wrapCompartment, shortcuts: rightShortcuts }),
    ]).then(([leftExtensions, rightExtensions]) => {
      if (!active) return;
      const nav = navExtension();
      if (preferences.layout === "split") {
        const view = new MergeView({
          parent,
          a: { doc: leftText, extensions: [...leftExtensions, navCompartment.of(nav)] },
          b: { doc: rightText, extensions: [...rightExtensions, navCompartment.of(nav)] },
          highlightChanges: true,
          gutter: true,
          collapseUnchanged: { margin: 3, minSize: 4 },
          diffConfig,
          ...(editable ? { revertControls: "a-to-b" as const } : {}),
        });
        editor.current = view.b;
        const stopWrap = subscribeEditorPreferences(() => {
          const next = wrapping();
          view.a.dispatch({ effects: wrapCompartment.reconfigure(next) });
          view.b.dispatch({ effects: wrapCompartment.reconfigure(next) });
        });
        const stopKeys = subscribeShortcuts(() => {
          const nextNav = navExtension();
          view.a.dispatch({ effects: [navCompartment.reconfigure(nextNav), leftShortcuts.reconfigure(editorShortcutExtensions())] });
          view.b.dispatch({ effects: [navCompartment.reconfigure(nextNav), rightShortcuts.reconfigure(editorShortcutExtensions(editing?.onSave))] });
        });
        destroy = () => { stopWrap(); stopKeys(); view.destroy(); };
      } else {
        const view = new EditorView({
          parent,
          doc: rightText,
          extensions: [...rightExtensions, navCompartment.of(nav), unifiedMergeView({ original: leftText, highlightChanges: true, gutter: true, mergeControls: editable, collapseUnchanged: { margin: 3, minSize: 4 }, diffConfig })],
        });
        editor.current = view;
        const stopWrap = subscribeEditorPreferences(() => view.dispatch({ effects: wrapCompartment.reconfigure(wrapping()) }));
        const stopKeys = subscribeShortcuts(() => view.dispatch({ effects: [navCompartment.reconfigure(navExtension()), rightShortcuts.reconfigure(editorShortcutExtensions(editing?.onSave))] }));
        destroy = () => { stopWrap(); stopKeys(); view.destroy(); };
      }
      setDirty(editable && rightText !== baseline.current);
    });
    return () => { active = false; editor.current = null; destroy(); };
  }, [loaded, preferences.layout, preferences.ignoreWhitespace]); // eslint-disable-line react-hooks/exhaustive-deps

  const reload = () => {
    dropDiffDraft(tab.key); setDirty(false); setConfirmReload(false);
    setSaveState({ busy: false, message: null }); setReloads(value => value + 1);
  };
  const move = (forward: boolean) => {
    const view = editor.current;
    if (view) { (forward ? goToNextChunk : goToPreviousChunk)(view); view.focus(); }
  };
  const sideNote = (side: Side | undefined, layer: DiffLayer) => {
    if (side?.kind !== "text" || side.exists) return null;
    if (tab.commit) return side === loaded?.left ? t("这个提交新增了文件") : t("这个提交删除了文件");
    return layer === "worktree" ? t("工作区中没有这个文件（已删除）") : layer === "index" ? t("暂存区中没有这个文件") : t("HEAD 中没有这个文件（新文件）");
  };
  const unavailable = loaded && (loaded.left.kind !== "text" || loaded.right.kind !== "text");
  const label = (layer: DiffLayer, isRight: boolean) => tab.commit
    ? `${isRight ? tab.commit.oid.slice(0, 7) : tab.commit.base?.slice(0, 7) ?? t("（无父提交）")} · ${t("只读")}`
    : `${layerName(layer)} · ${isRight && editable ? t("可编辑") : t("只读")}`;

  useShortcutOverrides();
  const prevKey = shortcutLabel("diffPrevChange", shortcutPlatform());
  const nextKey = shortcutLabel("diffNextChange", shortcutPlatform());
  return <section className="git-diff" onKeyDown={fontSizeKeyDown} aria-label={t("「{name}」的改动", { name: tab.path })}>
    <div className="git-diff-toolbar" role="toolbar" aria-label={t("改动对比工具栏")}>
      {tab.commit ? <span className="git-diff-commit">{tab.commit.base ? `${tab.commit.base.slice(0, 7)} → ${tab.commit.oid.slice(0, 7)}` : tab.commit.oid.slice(0, 7)}</span> : <select aria-label={t("对比的版本")} value={mode} disabled={dirty} title={dirty ? t("请先保存或放弃修改") : undefined} onChange={event => setMode(event.target.value as DiffMode)}>
        {DIFF_MODES.map(value => <option key={value} value={value}>{modeName(value)}</option>)}
      </select>}
      {/* ADR0463: icon toolbar; whitespace and reload are in "More actions". */}
      <ToolbarChoice label={t("布局")} value={preferences.layout} onChange={layout => setPreferences(current => ({ ...current, layout }))} options={[{ value: "split", icon: "split", label: t("并排") }, { value: "unified", icon: "rows", label: t("合并") }]} />
      <ToolbarIcon icon="chevron" className="git-diff-prev" label={t("上一处改动")} shortcut={prevKey} onClick={() => move(false)} />
      <ToolbarIcon icon="chevron" className="git-diff-next" label={t("下一处改动")} shortcut={nextKey} onClick={() => move(true)} />
      <span className="git-diff-spacer" />
      <FontSizeControl />
      {editable ? <ToolbarIcon icon="save" className={dirty ? "is-dirty" : ""} label={saveState.busy ? t("正在保存…") : t("保存")} disabled={!dirty || saveState.busy} onClick={() => void saveRef.current()} /> : null}
      {relative !== null ? <ToolbarIcon icon="file" label={t("打开文件")} onClick={() => onOpenFile(tab.root, relative)} /> : null}
      <ToolbarMenu>
        <ToolbarMenuItem icon="filter" label={t("忽略空白")} pressed={preferences.ignoreWhitespace} onClick={() => setPreferences(current => ({ ...current, ignoreWhitespace: !current.ignoreWhitespace }))} />
        <ToolbarMenuItem icon="refresh" label={t("重新读取")} onClick={() => { if (dirty) setConfirmReload(true); else reload(); }} />
      </ToolbarMenu>
    </div>
    {preferences.layout === "split" ? <div className="git-diff-labels">
      <span>{label(leftLayer, false)}{sideNote(loaded?.left, leftLayer) ? ` — ${sideNote(loaded?.left, leftLayer)}` : ""}</span>
      <span>{label(rightLayer, true)}{sideNote(loaded?.right, rightLayer) ? ` — ${sideNote(loaded?.right, rightLayer)}` : ""}</span>
    </div> : <div className="git-diff-labels unified"><span>{t("{left} → {right}", { left: layerName(leftLayer), right: layerName(rightLayer) })} · {editable ? t("可编辑") : t("只读")}</span></div>}
    {confirmReload ? <div className="git-diff-confirm" role="alertdialog" aria-label={t("放弃未保存的修改")}>
      <span>{t("重新读取会放弃未保存的修改。")}</span>
      <button type="button" className="button subtle" onClick={reload}>{t("放弃并重新读取")}</button>
      <button type="button" className="button subtle" onClick={() => setConfirmReload(false)}>{t("取消")}</button>
    </div> : null}
    {saveState.message ? <p className="field-hint git-hint git-error" role="alert">{saveState.message}</p> : null}
    {error ? <p className="field-hint git-hint git-error" role="alert">{error}</p> : null}
    {!loaded && !error ? <p className="field-hint git-hint" role="status">{t("正在读取…")}</p> : null}
    {unavailable ? <p className="field-hint git-hint" role="status">{t("二进制或过大的文件无法在这里对比。")}</p> : null}
    <div ref={host} className={`git-diff-host layout-${preferences.layout}`} hidden={!loaded || !!unavailable} />
  </section>;
}
