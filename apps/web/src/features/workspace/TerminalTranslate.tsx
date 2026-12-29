import { useEffect, useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";
import { looksChinese, requestTranslation, setSelectionChoice, useSelectionChoice, type TranslateChoice } from "./notepadTranslation";
import { ConfigSelect, ConfigSetup, LanguageSelect, useTranslateConfigs } from "./translateControls";

/** Viewport point next to the selection, and the selected text at that moment. */
export type SelectionTranslate = { left: number; top: number; text: string };
export type TranslatePosition = { left: number; top: number };

const clamp = (value: number, size: number, limit: number) => Math.max(8, Math.min(value, limit - size - 8));

// Above the line: below it, a click meant to clear the selection could hit the button and send text.
const BUTTON = 26;

/** ADR0573: small button beside a fresh mouse selection. Nothing is sent until it is clicked. */
export function TranslateSelectionButton({ anchor, onOpen, onDismiss }: { anchor: SelectionTranslate; onOpen: () => void; onDismiss: () => void }) {
  const dismiss = useRef(onDismiss); dismiss.current = onDismiss;
  useEffect(() => {
    const hide = () => dismiss.current();
    window.addEventListener("resize", hide);
    document.addEventListener("wheel", hide, { capture: true, passive: true });
    return () => { window.removeEventListener("resize", hide); document.removeEventListener("wheel", hide, true); };
  }, []);
  // The press must not move focus: the terminal keeps its selection and keyboard.
  return createPortal(<button type="button" tabIndex={-1} className="terminal-translate-button" aria-label={t("翻译选中文本")} title={t("翻译选中文本")}
    style={{ left: clamp(anchor.left + 8, BUTTON, window.innerWidth), top: anchor.top >= BUTTON + 20 ? anchor.top - BUTTON - 12 : anchor.top + 14 }}
    onMouseDown={event => event.preventDefault()} onClick={event => { if (event.isTrusted) onOpen(); }}><Icon name="translate" /></button>, document.body);
}

type Outcome = { choice: TranslateChoice; text?: string; failure?: string; alreadyChinese?: boolean };

/**
 * ADR0573: translation of the selected terminal text; read-only, never written to the terminal.
 * ADR0591: stays open until its × is pressed and can be dragged by the top bar. `moved` is where the
 * user left it; `hidden` keeps the answer while another terminal is shown.
 */
export function TerminalTranslatePopover({ anchor, moved, hidden, onMove, onClose }: {
  anchor: SelectionTranslate; moved: TranslatePosition | null; hidden: boolean; onMove: (position: TranslatePosition) => void; onClose: () => void;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const choice = useSelectionChoice();
  const { configs, failed, load } = useTranslateConfigs(true);
  const config = configs?.find(row => row.config_id === choice.configId);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [pending, setPending] = useState(false);
  const [copied, setCopied] = useState<"done" | "failed" | null>(null);
  const [position, setPosition] = useState({ left: anchor.left, top: anchor.top });
  const latest = useRef(0);
  const started = useRef(false);
  const source = anchor.text;

  const run = async (next: TranslateChoice, force = false) => {
    const id = ++latest.current;
    started.current = true;
    setCopied(null);
    if (!force && next.language === "zh-CN" && looksChinese(source)) { setPending(false); setOutcome({ choice: next, alreadyChinese: true }); return; }
    setPending(true); setOutcome(null);
    const answer = await requestTranslation(source, next, true);
    if (latest.current === id) { setPending(false); setOutcome({ choice: next, ...answer }); }
  };
  // Opening the popover is the request: translate as soon as the remembered configuration is confirmed.
  useEffect(() => { if (config && !started.current) void run(choice); });
  useEffect(() => () => { latest.current += 1; }, []);

  useLayoutEffect(() => { panel.current!.focus({ preventScroll: true }); }, []);
  const wanted = moved ?? { left: anchor.left, top: anchor.top + 12 };
  useLayoutEffect(() => {
    const node = panel.current!;
    const fit = () => {
      if (!node.offsetWidth) return;
      const left = clamp(wanted.left, node.offsetWidth, window.innerWidth), top = clamp(wanted.top, node.offsetHeight, window.innerHeight);
      setPosition(current => left === current.left && top === current.top ? current : { left, top });
    };
    fit();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(fit);
    observer?.observe(node);
    window.addEventListener("resize", fit);
    return () => { observer?.disconnect(); window.removeEventListener("resize", fit); };
  }, [wanted.left, wanted.top]);
  const stopDrag = useRef<(() => void) | null>(null);
  useEffect(() => () => stopDrag.current?.(), []);
  const startDrag = (event: ReactPointerEvent<HTMLElement>) => {
    if (event.button !== 0 || (event.target as HTMLElement).closest("button, label")) return;
    event.preventDefault();
    const node = panel.current!, start = node.getBoundingClientRect();
    const dx = event.clientX - start.left, dy = event.clientY - start.top;
    const move = (next: PointerEvent) => onMove({ left: clamp(next.clientX - dx, node.offsetWidth, window.innerWidth), top: clamp(next.clientY - dy, node.offsetHeight, window.innerHeight) });
    const stop = () => {
      stopDrag.current = null;
      window.removeEventListener("pointermove", move); window.removeEventListener("pointerup", stop); window.removeEventListener("pointercancel", stop);
    };
    stopDrag.current?.(); stopDrag.current = stop;
    window.addEventListener("pointermove", move); window.addEventListener("pointerup", stop); window.addEventListener("pointercancel", stop);
  };

  const choose = (next: TranslateChoice) => { setSelectionChoice(next); if (configs?.some(row => row.config_id === next.configId)) void run(next); };
  const copy = async (text: string) => {
    try { await invoke("workspace_clipboard_write", { text }); setCopied("done"); } catch { setCopied("failed"); }
  };
  const text = outcome?.text;
  return createPortal(<div ref={panel} className="terminal-translate" role="dialog" aria-label={t("划词翻译")} tabIndex={-1} hidden={hidden} style={position}
    // Unclaimed, Escape would leave macOS full screen.
    onKeyDown={event => { event.stopPropagation(); if (event.key === "Escape" && !event.nativeEvent.isComposing) event.preventDefault(); }}>
    <div className="terminal-notepad-bar" title={t("拖动标题栏可移动")} onPointerDown={startDrag}>
      <LanguageSelect value={choice.language} onChange={language => choose({ ...choice, language })} />
      <span className="workspace-toolbar-spacer" aria-hidden="true" />
      <button type="button" className="icon-button" aria-label={t("关闭翻译")} title={t("关闭翻译")} onClick={onClose}><Icon name="close" /></button>
    </div>
    <p className="terminal-translate-source" title={source.slice(0, 1000)}>{source.slice(0, 1000)}</p>
    {failed || (configs && !config) ? <ConfigSetup configs={configs} failed={failed} onReload={load} onChoose={configId => { started.current = true; setSelectionChoice({ ...choice, configId }); }} />
      : <div className="terminal-translate-result" aria-live="polite">
        {pending || !configs ? <span className="terminal-translate-muted">{t("正在翻译…")}</span>
          : outcome?.failure ? <><span className="terminal-translate-failure" role="alert">{outcome.failure}</span><button type="button" className="text-button" onClick={() => void run(choice)}>{t("重试")}</button></>
          : outcome?.alreadyChinese ? <><span className="terminal-translate-muted">{t("原文看起来已是中文。")}</span><button type="button" className="text-button" onClick={() => choose({ ...choice, language: "en" })}>{t("译成英语")}</button><button type="button" className="text-button" onClick={() => void run(choice, true)}>{t("仍然翻译")}</button></>
          : text !== undefined ? text
          : <button type="button" className="button primary" onClick={() => void run(choice)}>{t("翻译")}</button>}
      </div>}
    {configs && config ? <div className="terminal-notepad-foot">
      <ConfigSelect className="terminal-notepad-config" configs={configs} value={config.config_id} onChange={configId => setSelectionChoice({ ...choice, configId })} />
      {copied === "failed" ? <span className="terminal-translate-failure" role="status">{t("复制失败")}</span> : null}
      <button type="button" className="text-button terminal-notepad-copy-result" disabled={!text} onClick={() => { if (text) void copy(text); }}><Icon name={copied === "done" ? "check" : "copy"} />{copied === "done" ? t("已复制") : t("复制译文")}</button>
    </div> : null}
  </div>, document.body);
}
