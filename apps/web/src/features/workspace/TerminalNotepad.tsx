import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";
import { shortcutPlatform } from "../shortcuts/shortcuts";
import type { NotepadTranslation, TranslateChoice, TranslateLanguage } from "./notepadTranslation";
import { ConfigSelect, ConfigSetup, LanguageSelect, useTranslateConfigs } from "./translateControls";

export const NOTEPAD_MAX_CHARS = 100_000;
export type NotepadPosition = { left: number; top: number };
type Feedback = { text: string; failed?: boolean; undo?: string; side?: "source" | "result" };

/** Keep the panel inside its workspace and below the toolbar. */
function clampPosition(node: HTMLElement, left: number, top: number): NotepadPosition | null {
  const parent = node.offsetParent as HTMLElement | null;
  if (!parent) return null;
  const minTop = (parent.querySelector<HTMLElement>(".terminal-focus-toolbar")?.offsetHeight ?? 0);
  const maxLeft = Math.max(0, parent.clientWidth - node.offsetWidth), maxTop = Math.max(minTop, parent.clientHeight - node.offsetHeight);
  return { left: Math.min(Math.max(0, left), maxLeft), top: Math.min(Math.max(minTop, top), maxTop) };
}

/**
 * ADR0380: floating notepad for drafting multi-line input to an AI tool terminal. It never writes
 * to the terminal; the user copies the text and pastes it themselves. ADR0572 adds the optional
 * translation column beside the draft.
 */
export function TerminalNotepad({ tool, text, position, inert, open, translation, choice, onChange, onMove, onClose, onToggleTranslation, onChoice, onTranslate, onCancelTranslation }: {
  tool: string; text: string; position: NotepadPosition | null; inert?: boolean;
  onChange: (text: string) => void; onMove: (position: NotepadPosition) => void; onClose: () => void;
  /** ADR0591: whether the translation column shows; remembered for every terminal. */
  open: boolean;
  translation: NotepadTranslation; choice: TranslateChoice; onToggleTranslation: () => void; onChoice: (choice: TranslateChoice) => void;
  onTranslate: (choice: TranslateChoice, force: boolean) => void; onCancelTranslation: () => void;
}) {
  const { configs, failed: configsFailed, load: loadConfigs } = useTranslateConfigs(open);
  const panel = useRef<HTMLElement>(null);
  const area = useRef<HTMLTextAreaElement>(null);
  const [feedback, setFeedback] = useState<Feedback | null>(null);
  useEffect(() => { area.current?.focus(); }, []);
  useEffect(() => {
    if (!feedback) return;
    const timer = setTimeout(() => setFeedback(null), feedback.undo !== undefined ? 6000 : 2500);
    return () => clearTimeout(timer);
  }, [feedback]);
  useEffect(() => {
    if (!position) return;
    const fit = () => {
      const node = panel.current, next = node && clampPosition(node, position.left, position.top);
      if (next && (next.left !== position.left || next.top !== position.top)) onMove(next);
    };
    fit();
    window.addEventListener("resize", fit);
    return () => window.removeEventListener("resize", fit);
  }, [position, onMove, open]);
  const empty = !text;
  const copy = async (text: string, side: "source" | "result") => {
    if (!text) return;
    try { await invoke("workspace_clipboard_write", { text }); setFeedback({ text: t("已复制，可在终端中粘贴。"), side }); }
    catch { setFeedback({ text: t("无法访问剪贴板，请检查系统权限后重试。"), failed: true, side }); }
  };
  const clear = () => {
    if (empty) return;
    setFeedback({ text: t("已清空。"), undo: text });
    onChange(""); area.current?.focus();
  };
  // Drag by the title bar; the panel stays inside the terminal workspace.
  const startDrag = (event: ReactPointerEvent<HTMLElement>) => {
    const node = panel.current, parent = node?.offsetParent as HTMLElement | null;
    if (!node || !parent || event.button !== 0 || (event.target as HTMLElement).closest("button")) return;
    event.preventDefault();
    const start = node.getBoundingClientRect(), bounds = parent.getBoundingClientRect();
    const dx = event.clientX - start.left, dy = event.clientY - start.top;
    const move = (next: PointerEvent) => {
      const position = clampPosition(node, next.clientX - dx - bounds.left, next.clientY - dy - bounds.top);
      if (position) onMove(position);
    };
    const stop = () => { window.removeEventListener("pointermove", move); window.removeEventListener("pointerup", stop); window.removeEventListener("pointercancel", stop); };
    window.addEventListener("pointermove", move); window.addEventListener("pointerup", stop); window.addEventListener("pointercancel", stop);
  };
  const source = text.trim();
  const config = configs?.find(row => row.config_id === choice.configId);
  const result = source ? translation.result : undefined;
  const stale = !!result && (result.source !== text || result.language !== choice.language);
  const alreadyChinese = choice.language === "zh-CN" && !!source && translation.alreadyChinese === text;
  const canTranslate = !!source && !!config;
  const start = (next = choice, force = false) => { if (source && config) onTranslate(next, force); };
  const changeLanguage = (language: TranslateLanguage) => {
    const next = { ...choice, language };
    onChoice(next);
    if (translation.result || translation.pending) start(next);
  };
  const chooseConfig = (configId: string | null) => onChoice({ ...choice, configId });
  const feedbackLine = (side: "source" | "result") => feedback && (feedback.side ?? "source") === side
    ? <span role="status" className={feedback.failed ? "warning" : undefined}>{feedback.text}{feedback.undo !== undefined ? <button type="button" className="text-button" onClick={() => { onChange(feedback.undo!); setFeedback(null); area.current?.focus(); }}>{t("撤销清空")}</button> : null}</span> : null;
  return <section ref={panel} className={`terminal-notepad${open ? " is-translating" : ""}`} aria-label={t("编辑框")} inert={inert} style={position ? { left: position.left, top: position.top, right: "auto", bottom: "auto" } : undefined}
    onKeyDown={event => {
      if (event.nativeEvent.isComposing) return;
      if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); onClose(); }
      else if (open && event.key === "Enter" && (shortcutPlatform() === "macos" ? event.metaKey : event.ctrlKey)) { event.preventDefault(); event.stopPropagation(); if (!translation.pending) start(); }
    }}>
    <header className="terminal-notepad-head" onPointerDown={startDrag} title={t("拖动标题栏可移动")}>
      <strong>{t("编辑框")}</strong>
      <span className="terminal-notepad-tool">{tool}</span>
      <span className="workspace-toolbar-spacer" aria-hidden="true" />
      <button type="button" className="icon-button" aria-label={t("翻译分栏")} title={t("翻译分栏")} aria-pressed={open} onClick={() => { onToggleTranslation(); area.current?.focus(); }}><Icon name="translate" /></button>
      <button type="button" className="text-button" disabled={empty} onClick={clear}><Icon name="broom" />{t("清空")}</button>
      <button type="button" className="icon-button" aria-label={t("关闭编辑框")} title={t("关闭编辑框")} onClick={onClose}><Icon name="close" /></button>
    </header>
    <div className="terminal-notepad-panes">
      <div className="terminal-notepad-pane">
        {open ? <div className="terminal-notepad-bar"><span>{t("原文 · 自动检测语言")}</span></div> : null}
        <textarea ref={area} aria-label={t("编辑框内容")} value={text} maxLength={NOTEPAD_MAX_CHARS} spellCheck={false}
          placeholder={t("在此编辑多行内容，完成后复制并粘贴到 {tool} 的输入框。", { tool })} onChange={event => onChange(event.target.value)} />
        <footer className="terminal-notepad-foot">
          {feedbackLine("source") ?? (open ? null : <span className="field-hint">{t("内容只保存在本窗口，关闭后保留；不会自动写入终端。")}</span>)}
          <span className="terminal-notepad-count">{t("{count} 字", { count: Array.from(text).length })}</span>
          <button type="button" className="text-button" disabled={empty} onClick={() => void copy(text, "source")}><Icon name="copy" />{t("复制")}</button>
        </footer>
      </div>
      {open ? <div className="terminal-notepad-pane is-result" role="group" aria-label={t("译文")}>
        <div className="terminal-notepad-bar">
          <LanguageSelect value={choice.language} onChange={changeLanguage} />
          <span className="workspace-toolbar-spacer" aria-hidden="true" />
          {translation.pending ? <button type="button" className="button subtle" onClick={onCancelTranslation}>{t("取消")}</button>
            : <button type="button" className="button primary" disabled={!canTranslate} title={shortcutPlatform() === "macos" ? "⌘Enter" : "Ctrl+Enter"} onClick={() => start()}>{t("翻译")}</button>}
        </div>
        {configsFailed || (configs && !config) ? <ConfigSetup configs={configs} failed={configsFailed} onChoose={chooseConfig} onReload={loadConfigs} />
          : <textarea readOnly className={stale || translation.pending ? "is-stale" : undefined} aria-label={t("译文内容")} value={result?.text ?? ""} spellCheck={false} placeholder={translation.pending ? t("正在翻译…") : t("译文会显示在这里。")} />}
        {translation.pending && result ? <div className="terminal-notepad-notice" role="status">{t("正在翻译…")}</div>
          : translation.pending ? null
          : translation.failure && source ? <div className="terminal-notepad-notice warning" role="alert"><span>{translation.failure}</span><button type="button" className="text-button" disabled={!canTranslate} onClick={() => start()}>{t("重试")}</button></div>
          : alreadyChinese ? <div className="terminal-notepad-notice" role="status"><span>{t("原文看起来已是中文。")}</span><button type="button" className="text-button" onClick={() => { const next = { ...choice, language: "en" as const }; onChoice(next); start(next); }}>{t("译成英语")}</button><button type="button" className="text-button" onClick={() => start(choice, true)}>{t("仍然翻译")}</button></div>
          : stale ? <div className="terminal-notepad-notice warning" role="status">{result.source !== text ? t("原文已修改，译文不是最新。") : t("目标语言已更改，译文不是最新。")}</div> : null}
        <footer className="terminal-notepad-foot">
          {feedbackLine("result") ?? (configs && config ? <ConfigSelect className="terminal-notepad-config" configs={configs} value={config.config_id} onChange={chooseConfig} /> : null)}
          <button type="button" className="text-button terminal-notepad-copy-result" aria-label={t("复制译文")} disabled={!result} onClick={() => { if (result) void copy(result.text, "result"); }}><Icon name="copy" />{t("复制")}</button>
        </footer>
      </div> : null}
    </div>
  </section>;
}
