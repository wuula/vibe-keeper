import { useEffect, useRef, useState } from "react";
import { Compartment } from "@codemirror/state";
import { MergeView, diff, goToNextChunk, goToPreviousChunk, unifiedMergeView, type DiffConfig } from "@codemirror/merge";
import { EditorView, keymap } from "@codemirror/view";
import { FontSizeControl, fontSizeKeyDown } from "./FontSizeControl";
import { ToolbarChoice, ToolbarIcon, ToolbarMenu, ToolbarMenuItem } from "./ToolbarMenu";
import { translate as t } from "../../i18n";
import { getShortcut, shortcutLabel, shortcutPlatform, subscribeShortcuts, toCodeMirrorKey, useShortcutOverrides } from "../shortcuts/shortcuts";
import { diffSideExtensions } from "./codeView";
import { editorPreferences, subscribeEditorPreferences } from "./editorPreferences";
import { readWorkspaceFile, rootTarget, type WorkspaceRoot } from "../workspace/api";
import { lineChanges, normalizeNewlines } from "../git/diffModel";
import "../git/git.css";

/** ADR0461 (M12-T13): arbitrary two-file or file-vs-clipboard diff tab. */
export type CompareSource =
  | { kind: "file"; root: WorkspaceRoot; relative: string; label: string }
  | { kind: "text"; text: string; label: string; fileName?: string };

export type CompareTabModel = {
  key: string;
  title: string;
  left: CompareSource;
  right: CompareSource;
};

type ResolvedSide =
  | { kind: "text"; text: string; fileName: string }
  | { kind: "unavailable"; reason: string };

async function resolveSource(source: CompareSource): Promise<ResolvedSide> {
  if (source.kind === "text") {
    return { kind: "text", text: normalizeNewlines(source.text), fileName: source.fileName ?? "clipboard.txt" };
  }
  const loaded = await readWorkspaceFile(rootTarget(source.root), source.relative);
  if (!loaded) return { kind: "unavailable", reason: t("无法读取该文件。") };
  if (loaded.kind !== "text") return { kind: "unavailable", reason: t("二进制或过大的文件无法在这里对比。") };
  return { kind: "text", text: normalizeNewlines(loaded.text), fileName: source.relative };
}

export default function CompareView({ tab }: { tab: CompareTabModel }) {
  const [swapped, setSwapped] = useState(false);
  const [layout, setLayout] = useState<"split" | "unified">("split");
  const [ignoreWhitespace, setIgnoreWhitespace] = useState(false);
  const [reloads, setReloads] = useState(0);
  const [loaded, setLoaded] = useState<{ left: ResolvedSide; right: ResolvedSide } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const host = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView | null>(null);

  const leftSource = swapped ? tab.right : tab.left;
  const rightSource = swapped ? tab.left : tab.right;

  useEffect(() => {
    let alive = true;
    setLoaded(null); setError(null);
    Promise.all([resolveSource(leftSource), resolveSource(rightSource)]).then(([left, right]) => {
      if (alive) setLoaded({ left, right });
    }, () => { if (alive) setError(t("暂时无法读取要对比的内容。")); });
    return () => { alive = false; };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab.key, swapped, reloads]);

  useEffect(() => {
    const parent = host.current;
    if (!parent || !loaded || loaded.left.kind !== "text" || loaded.right.kind !== "text") return;
    let active = true;
    let destroy = () => {};
    const leftText = loaded.left.text;
    const rightText = loaded.right.text;
    const leftName = loaded.left.fileName;
    const rightName = loaded.right.fileName;

    const wrapCompartment = new Compartment();
    const shortcutsCompartment = new Compartment();
    const navCompartment = new Compartment();
    const wrapping = () => editorPreferences().wrap ? EditorView.lineWrapping : [];
    const navExtension = () => {
      const platform = shortcutPlatform();
      const prev = toCodeMirrorKey(getShortcut("diffPrevChange", platform));
      const next = toCodeMirrorKey(getShortcut("diffNextChange", platform));
      return keymap.of([
        ...(next ? [{ key: next, run: goToNextChunk }] : []),
        ...(prev ? [{ key: prev, run: goToPreviousChunk }] : []),
      ]);
    };
    const diffConfig: DiffConfig = {
      scanLimit: 2000,
      ...(ignoreWhitespace ? { override: (a, b) => lineChanges(a, b, line => line.replace(/[ \t]+/g, " ").trim()) ?? diff(a, b, { scanLimit: 2000 }) } : {}),
    };

    Promise.all([
      diffSideExtensions(leftName, leftText, undefined, { wrap: wrapCompartment, shortcuts: shortcutsCompartment }),
      diffSideExtensions(rightName, rightText, undefined, { wrap: wrapCompartment, shortcuts: shortcutsCompartment }),
    ]).then(([leftExt, rightExt]) => {
      if (!active) return;
      parent.innerHTML = "";
      const nav = navExtension();
      if (layout === "split") {
        const view = new MergeView({
          parent,
          a: { doc: leftText, extensions: [...leftExt, navCompartment.of(nav)] },
          b: { doc: rightText, extensions: [...rightExt, navCompartment.of(nav)] },
          highlightChanges: true,
          gutter: true,
          collapseUnchanged: { margin: 3, minSize: 4 },
          diffConfig,
        });
        editor.current = view.b;
        const stopWrap = subscribeEditorPreferences(() => {
          const next = wrapping();
          view.a.dispatch({ effects: wrapCompartment.reconfigure(next) });
          view.b.dispatch({ effects: wrapCompartment.reconfigure(next) });
        });
        const stopKeys = subscribeShortcuts(() => {
          const nextNav = navExtension();
          view.a.dispatch({ effects: navCompartment.reconfigure(nextNav) });
          view.b.dispatch({ effects: navCompartment.reconfigure(nextNav) });
        });
        destroy = () => { stopWrap(); stopKeys(); view.destroy(); };
      } else {
        const view = new EditorView({
          parent,
          doc: rightText,
          extensions: [...rightExt, navCompartment.of(nav), unifiedMergeView({ original: leftText, highlightChanges: true, gutter: true, mergeControls: false, collapseUnchanged: { margin: 3, minSize: 4 }, diffConfig })],
        });
        editor.current = view;
        const stopWrap = subscribeEditorPreferences(() => view.dispatch({ effects: wrapCompartment.reconfigure(wrapping()) }));
        const stopKeys = subscribeShortcuts(() => view.dispatch({ effects: navCompartment.reconfigure(navExtension()) }));
        destroy = () => { stopWrap(); stopKeys(); view.destroy(); };
      }
    });
    return () => { active = false; editor.current = null; destroy(); };
  }, [loaded, layout, ignoreWhitespace]);

  const move = (forward: boolean) => {
    const view = editor.current;
    if (view) { (forward ? goToNextChunk : goToPreviousChunk)(view); view.focus(); }
  };

  useShortcutOverrides();
  const prevKey = shortcutLabel("diffPrevChange", shortcutPlatform());
  const nextKey = shortcutLabel("diffNextChange", shortcutPlatform());
  const unavailable = loaded && (loaded.left.kind !== "text" || loaded.right.kind !== "text");

  return <section className="git-diff" onKeyDown={fontSizeKeyDown} aria-label={tab.title}>
    <div className="git-diff-toolbar" role="toolbar" aria-label={t("文件对比工具栏")}>
      {/* ADR0463: icon toolbar; whitespace and reload are in "More actions". */}
      <ToolbarChoice label={t("布局")} value={layout} onChange={setLayout} options={[{ value: "split", icon: "split", label: t("并排") }, { value: "unified", icon: "rows", label: t("合并") }]} />
      <ToolbarIcon icon="chevron" className="git-diff-prev" label={t("上一处改动")} shortcut={prevKey} onClick={() => move(false)} />
      <ToolbarIcon icon="chevron" className="git-diff-next" label={t("下一处改动")} shortcut={nextKey} onClick={() => move(true)} />
      <span className="git-diff-spacer" />
      <FontSizeControl />
      <ToolbarIcon icon="switch" label={t("交换左右")} pressed={swapped} onClick={() => setSwapped(v => !v)} />
      <ToolbarMenu>
        <ToolbarMenuItem icon="filter" label={t("忽略空白")} pressed={ignoreWhitespace} onClick={() => setIgnoreWhitespace(v => !v)} />
        <ToolbarMenuItem icon="refresh" label={t("重新读取")} onClick={() => setReloads(v => v + 1)} />
      </ToolbarMenu>
    </div>
    <div className="git-diff-labels">
      <span>{leftSource.label}</span>
      <span>{rightSource.label}</span>
    </div>
    {error ? <p className="field-hint git-hint git-error" role="alert">{error}</p> : null}
    {!loaded && !error ? <p className="field-hint git-hint" role="status">{t("正在读取…")}</p> : null}
    {unavailable ? <p className="field-hint git-hint" role="status">{loaded.left.kind === "unavailable" ? loaded.left.reason : loaded.right.kind === "unavailable" ? loaded.right.reason : ""}</p> : null}
    <div ref={host} className={`git-diff-host layout-${layout}`} hidden={!loaded || !!unavailable} />
  </section>;
}
