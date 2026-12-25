import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { Notice } from "../../components/ui";
import { translate as t } from "../../i18n";
import { base64Utf8, scratchRead } from "../workspace/api";
import { createCodeView, revealPosition, type CodeCursor } from "./codeView";
import type { FileReveal } from "./FileViewer";
import { editorPreferences, subscribeEditorPreferences } from "./editorPreferences";
import { shortcutLabel, shortcutPlatform, useShortcutOverrides } from "../shortcuts/shortcuts";
import { WrapToggle } from "./WrapToggle";
import { FontSizeControl, fontSizeKeyDown } from "./FontSizeControl";
import { FindButton } from "./FindButton";
import type { EditorView } from "@codemirror/view";
import { editScratch, flushScratch, loadedScratch, scratchStatus, scratchStored, scratchText, subscribeScratch } from "./scratchTexts";

/**
 * ADR0439: editor of one scratch text. Every edit is written to the Service's application
 * directory after a short pause; ⌘S / Ctrl+S opens "save as" (ADR0442: also File › Save As…).
 */
export default function ScratchEditor({ index, title, onSaveAs, reveal }: { index: number; title: string; onSaveAs: (index: number) => void; reveal?: FileReveal }) {
  const [text, setText] = useState<string | null>(() => scratchText(index) ?? (scratchStored(index) ? null : ""));
  const [failed, setFailed] = useState(false);
  const status = useSyncExternalStore(subscribeScratch, () => scratchStatus(index), () => scratchStatus(index));
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const [cursor, setCursor] = useState<CodeCursor | null>(null);
  const wrap = useSyncExternalStore(subscribeEditorPreferences, () => editorPreferences().wrap, () => editorPreferences().wrap);
  const saveAs = useRef(onSaveAs);
  saveAs.current = onSaveAs;

  useEffect(() => {
    if (text !== null) return;
    let alive = true;
    void scratchRead(index).then(result => {
      if (!alive) return;
      const content = base64Utf8(result.content_base64);
      loadedScratch(index, content); setText(content);
    }).catch(() => { if (alive) setFailed(true); });
    return () => { alive = false; };
  }, [index, text === null]);

  useEffect(() => {
    if (text === null || !host.current) return;
    let active = true;
    let created: { view: EditorView; destroy: () => void } | null = null;
    void createCodeView(host.current, scratchText(index) ?? text, `${title}.txt`, () => active, {
      lineSeparator: "\n",
      onChange: view => editScratch(index, view.state.doc.toString()),
      onSave: () => saveAs.current(index),
    }, next => setCursor(next)).then(result => {
      if (!result) return;
      // Plain text creates the view before this effect can be cleaned up; drop a stale one.
      if (!active) { result.destroy(); return; }
      created = result; view.current = result.view; result.view.focus();
    });
    const blur = () => void flushScratch(index);
    window.addEventListener("blur", blur);
    return () => {
      active = false;
      window.removeEventListener("blur", blur);
      void flushScratch(index);
      if (created && view.current === created.view) view.current = null;
      created?.destroy();
    };
  }, [index, text === null]);

  const lastReveal = useRef<number | null>(null);
  useEffect(() => {
    if (!reveal || reveal.token === lastReveal.current || !view.current) return;
    lastReveal.current = reveal.token;
    if (reveal.line === undefined) view.current.focus();
    else revealPosition(view.current, reveal.line, reveal.column, reveal.length);
  }, [reveal?.token, text === null]); // eslint-disable-line react-hooks/exhaustive-deps

  useShortcutOverrides();
  const saveAsKey = shortcutLabel("saveAs", shortcutPlatform());
  const statusText = status === "pending" || status === "saving" ? t("正在自动保存…")
    : status === "failed" ? t("自动保存失败，内容仍在编辑器中，继续编辑会重试。")
    : status === "too_large" ? t("内容超过 2MB，无法自动保存。") : t("已自动保存");
  return <div className="file-viewer scratch-editor" onKeyDown={fontSizeKeyDown} role="region" aria-label={t("临时文本「{name}」", { name: title })}>
    <div className="file-viewer-bar">
      <span className="file-viewer-path" title={saveAsKey ? t("临时文本自动保存在应用目录中，可用 {key} 另存为到其他位置。", { key: saveAsKey }) : t("临时文本自动保存在应用目录中，可在标签菜单中另存为到其他位置。")}>{title}</span>
      {cursor ? <span className="file-viewer-meta file-viewer-cursor">{cursor.selections > 1 ? t("{count} 个光标", { count: cursor.selections }) : t("行 {line}，列 {column}", { line: cursor.line, column: cursor.column })}</span> : null}
      <span className={`file-viewer-meta${status === "failed" || status === "too_large" ? " scratch-status-warning" : ""}`} role="status">{t("临时文本")} · {statusText}</span>
      {text !== null && !failed ? <FontSizeControl /> : null}
      {text !== null && !failed ? <FindButton view={() => view.current} /> : null}
      {text !== null && !failed ? <WrapToggle wrap={wrap} /> : null}
    </div>
    <div className="file-viewer-body">
      {failed ? <Notice tone="warning">{t("临时文本读取失败，请关闭后重试。")}</Notice>
        : text === null ? <p className="field-hint workbench-empty-hint" role="status">{t("正在读取临时文本…")}</p>
        : <div ref={host} className="file-viewer-code" />}
    </div>
  </div>;
}
