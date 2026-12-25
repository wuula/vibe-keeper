import { useEffect, useRef, useState, type ReactNode, type Ref, type RefObject } from "react";
import type { CatalogReplyStatus, SessionStatus, ToolKind } from "../lib/model";
import { translate as t } from "../i18n";
import { isRecordingShortcut } from "../features/shortcuts/shortcuts";
import codexLogo from "../assets/tool-logos/codex-light.svg";
import claudeLogo from "../assets/tool-logos/claude-light.svg";
import antigravityLogo from "../assets/tool-logos/antigravity-light.svg";
import piLogo from "../assets/tool-logos/pi-light.svg";
import { BRAND_GLYPH_PATHS } from "../brand/brandGlyph";

export type IconName = "bell" | "brand" | "keyboard" | "branch" | "broom" | "filter" | "pin" | "edit" | "notepad" | "translate" | "star" | "access" | "arrow" | "check" | "chevron" | "chip" | "copy" | "file" | "folder" | "folder-root" | "gear" | "grid" | "info" | "list" | "message" | "mini-window" | "main-window" | "clock" | "more" | "panel-left" | "panel-right" | "panel-top" | "panel-bottom" | "phone" | "question" | "plus" | "refresh" | "search" | "send" | "shield" | "split" | "switch" | "stop" | "terminal" | "text-file" | "eye" | "code" | "wrap" | "save" | "sparkle" | "history" | "minus" | "rows" | "format" | "annotate" | "wand" | "undo" | "close" | "trash" | "chevron-left" | "follow" | "image" | "stash-apply" | "stash-pop" | "fetch" | "pull" | "push";

const iconPaths: Record<IconName, ReactNode> = {
  // ADR0536: the same mark as the app icon, read from the shared brand glyph.
  brand: <>{BRAND_GLYPH_PATHS.map((d) => <path key={d} d={d} />)}</>,
  bell: <><path d="M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15Z" /><path d="M10 20.5a2 2 0 0 0 4 0" /></>,
  keyboard: <><rect x="3" y="6" width="18" height="12" rx="2" /><path d="M7 10h.01M11 10h.01M15 10h.01M17 14H7" /></>,
  branch: <><circle cx="6" cy="5" r="2" /><circle cx="6" cy="19" r="2" /><circle cx="18" cy="7" r="2" /><path d="M6 7v10M18 9c0 5-6 4-11.5 8.5" /></>,
  broom: <><path d="m14 10 7-7M12 8l4 4M3 18l6-7a3 3 0 0 1 4 0l2 2a3 3 0 0 1 0 4l-5 5-7-4Z" /><path d="m6 19 5-6m-2 8 5-6" /></>,
  filter: <path d="M3 5h18l-7 8v6l-4 2v-8Z" />,
  pin: <><path d="m9 3 6 0-1 6 4 4H6l4-4-1-6ZM12 13v8" /></>,
  edit: <><path d="m15 4 5 5M4 20l5-1L21 7a2 2 0 0 0-5-5L4 15Z" /></>,
  star: <path d="m12 3 2.8 5.7 6.3.9-4.6 4.5 1.1 6.3-5.6-3-5.6 3 1.1-6.3L3 9.6l6.2-.9Z" />,
  access: <><circle cx="8" cy="12" r="3" /><path d="M11 12h10m-3 0v-3m-3 3V9" /></>,
  arrow: <path d="m9 5 7 7-7 7" />,
  check: <path d="m5 12 4 4L19 6" />,
  chevron: <path d="m8 10 4 4 4-4" />,
  chip: <><rect x="5" y="5" width="14" height="14" rx="2" /><rect x="9" y="9" width="6" height="6" rx="1" /><path d="M9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3M19 9h3m-3 6h3" /></>,
  copy: <><rect x="8" y="8" width="12" height="13" rx="2" /><path d="M16 8V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h3" /></>,
  file: <><path d="M6 3h8l4 4v14H6Z" /><path d="M14 3v5h5" /></>,
  folder: <path d="M3 7V5a2 2 0 0 1 2-2h5l2 3h7a2 2 0 0 1 2 2v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" />,
  "folder-root": <><path d="M3 7V5a2 2 0 0 1 2-2h5l2 3h7a2 2 0 0 1 2 2v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" /><path d="M9 16v-4h6v4M12 12V9" /></>,
  gear: <><circle cx="12" cy="12" r="3" /><path d="M19 12a7 7 0 0 0-.1-1l2-1.5-2-3.4-2.4 1A8 8 0 0 0 15 6l-.3-2.5h-4L10.4 6a8 8 0 0 0-1.8 1.1l-2.3-1-2 3.4 2 1.5a7 7 0 0 0 0 2l-2 1.5 2 3.4 2.3-1A8 8 0 0 0 10.4 18l.3 2.5h4L15 18a8 8 0 0 0 1.6-1.1l2.4 1 2-3.4-2-1.5a7 7 0 0 0 .1-1Z" /></>,
  grid: <><rect x="3" y="3" width="7" height="7" rx="2" /><rect x="14" y="3" width="7" height="7" rx="2" /><rect x="3" y="14" width="7" height="7" rx="2" /><rect x="14" y="14" width="7" height="7" rx="2" /></>,
  info: <><circle cx="12" cy="12" r="9" /><path d="M12 11v6" /><circle cx="12" cy="7" r=".5" /></>,
  list: <><path d="M8 6h12M8 12h12M8 18h12" /><circle cx="4" cy="6" r="1" /><circle cx="4" cy="12" r="1" /><circle cx="4" cy="18" r="1" /></>,
  message: <><path d="M5 5.5h14a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H11l-5 3v-3.5a2 2 0 0 1-2-2v-7.5a2 2 0 0 1 2-2Z" /><path d="M8 10h8M8 13h5" /></>,
  clock: <><circle cx="12" cy="12" r="9" /><path d="M12 7v5l3 2" /></>,
  "mini-window": <><rect x="3" y="4" width="18" height="16" rx="2" /><rect x="11" y="11" width="7" height="6" rx="1" /></>,
  "main-window": <><path d="M10 4H5a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-5" /><path d="M14 4h6v6M20 4l-8 8" /></>,
  more: <><circle cx="5" cy="12" r="1.2" /><circle cx="12" cy="12" r="1.2" /><circle cx="19" cy="12" r="1.2" /></>,
  "panel-left": <><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M9 4v16" /></>,
  "panel-right": <><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M15 4v16" /></>,
  "panel-top": <><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M3 11h18" /></>,
  "panel-bottom": <><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M3 13h18" /></>,
  phone: <><rect x="6" y="2" width="12" height="20" rx="2" /><path d="M10 5h4M11 19h2" /></>,
  question: <><path d="M8 7a4 4 0 0 1 8 0c0 3-4 3-4 6" /><circle cx="12" cy="18" r=".75" /></>,
  plus: <path d="M12 5v14M5 12h14" />,
  refresh: <><path d="M20 7v5h-5M4 17v-5h5" /><path d="M6 6a8 8 0 0 1 14 6M4 12a8 8 0 0 0 14 6" /></>,
  search: <><circle cx="10.5" cy="10.5" r="6.5" /><path d="m16 16 4 4" /></>,
  send: <><path d="M12 19V5m-6 6 6-6 6 6" /></>,
  shield: <><path d="M12 3 4.5 6v5.5c0 4.2 3 7.6 7.5 9.5 4.5-1.9 7.5-5.3 7.5-9.5V6L12 3Z" /><path d="m8.5 12 2.3 2.3 4.7-5" /></>,
  split: <><rect x="3" y="4" width="18" height="16" rx="2.5" /><path d="M12 4v16" /></>,
  switch: <path d="M4 7h16m-4-4 4 4-4 4M20 17H4m4-4-4 4 4 4" />,
  stop: <rect x="6" y="6" width="12" height="12" rx="2" />,
  terminal: <><rect x="2.5" y="4" width="19" height="16" rx="3" /><path d="m7 9 3 3-3 3m6 0h4" /></>,
  translate: <><path d="M3.5 6h10M8.500 3.500V6M11.500 6c-1 3.800-3.900 6.700-7.500 8M5.500 6c1 3.200 3.300 5.700 6.500 7.200" /><path d="m12 20.500 4.500-10.500L21 20.500M13.600 17h5.800" /></>,
  // Spiral-bound notepad: drafting text, distinct from "edit" (rename) and "text-file" (logs).
  notepad: <><rect x="5" y="4.5" width="14" height="16.5" rx="2" /><path d="M9 2.5v4M12 2.5v4M15 2.5v4M8.5 11h7M8.5 14.5h7M8.5 18h4" /></>,
  "text-file": <><path d="M6 3h8l4 4v14H6Z" /><path d="M14 3v5h5M9 12h6M9 15h6M9 18h4" /></>,
  // M11-T36: editor toolbar icons.
  eye: <><path d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12Z" /><circle cx="12" cy="12" r="3" /></>,
  code: <path d="m8 7-5 5 5 5M16 7l5 5-5 5" />,
  wrap: <path d="M4 6h16M4 12h13a3 3 0 0 1 0 6h-4m2-2.5L12.5 18l2.5 2.5M4 18h5" />,
  save: <><path d="M6 3h10l4 4v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z" /><path d="M8 3v5h7V3M8 21v-7h8v7" /></>,
  sparkle: <><path d="m11 3 1.9 5.1L18 10l-5.1 1.9L11 17l-1.9-5.1L4 10l5.1-1.9Z" /><path d="M19 14v6M16 17h6" /></>,
  history: <><path d="M3.5 12a8.5 8.5 0 1 0 2.5-6L3.5 8.5" /><path d="M3.5 3.5v5h5M12 7.5V12l3 2" /></>,
  minus: <path d="M5 12h14" />,
  rows: <><rect x="3" y="4" width="18" height="16" rx="2.5" /><path d="M7 9h10M7 12h10M7 15h6" /></>,
  format: <path d="M4 5h16M9 10h11M9 14h11M4 19h16M4 9.5 6.5 12 4 14.5" />,
  annotate: <><circle cx="7" cy="8" r="3" /><path d="M2.5 19a4.5 4.5 0 0 1 9 0M14 7h7M14 12h7M14 17h7" /></>,
  wand: <><path d="m4 20 11-11M13 7l2-2 2 2-2 2" /><path d="M19 3v3M17.5 4.5h3M20 11v3M18.5 12.5h3M9 3v3M7.5 4.5h3" /></>,
  undo: <><path d="M9 14 4 9l5-5" /><path d="M4 9h10.5a5.5 5.5 0 0 1 0 11H11" /></>,
  // ADR0468: shared close/delete/paging/follow and stash row icons.
  close: <path d="M6 6l12 12M18 6 6 18" />,
  trash: <><path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13" /><path d="M10 11v6M14 11v6" /></>,
  "chevron-left": <path d="m15 5-7 7 7 7" />,
  follow: <><path d="M12 4v11m-5-5 5 5 5-5" /><path d="M5 20h14" /></>,
  // ADR0580: attach images on the phone composer.
  image: <><rect x="3" y="4" width="18" height="16" rx="2.5" /><circle cx="8.5" cy="9.500" r="1.5" /><path d="m4 18 5.5-5 3.5 3 3-2.500 4.500 4" /></>,
  "stash-apply": <><path d="M12 3v11m-4-4 4 4 4-4" /><path d="M4 14v5a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-5" /></>,
  "stash-pop": <><path d="M12 14V3M8 7l4-4 4 4" /><path d="M4 14v5a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-5" /></>,
  fetch: <><path d="M7 17.5A4.5 4.5 0 0 1 6.6 8.5 6 6 0 0 1 18 9a4 4 0 0 1 .5 8" /><path d="M12 11v9m-3-3 3 3 3-3" /></>,
  pull: <><path d="M12 3v12m-5-5 5 5 5-5" /><path d="M5 20h14" /></>,
  push: <><path d="M12 21V9m-5 5 5-5 5 5" /><path d="M5 4h14" /></>,
};

export function Icon({ name }: { name: IconName }) {
  return <svg className="icon" viewBox="0 0 24 24" aria-hidden="true">{iconPaths[name]}</svg>;
}

/**
 * ADR0468: an icon-only button. The accessible name is the original text and is also the hover
 * hint; `pressed` marks a toggle (filled while on).
 */
export function IconButton({ icon, label, title, pressed, disabled, danger, className = "", buttonRef, onClick }: { icon: IconName; label: string; title?: string; pressed?: boolean; disabled?: boolean; danger?: boolean; className?: string; buttonRef?: Ref<HTMLButtonElement>; onClick: () => void }) {
  return <button ref={buttonRef} type="button" className={`icon-button${danger ? " danger" : ""} ${className}`.trim()} aria-label={label} title={title ?? label} aria-pressed={pressed} disabled={disabled} onClick={onClick}><Icon name={icon} /></button>;
}

/** ADR0468: copy icon that turns into a check mark (and "Copied") for a moment after success. */
export function CopyButton({ label, copy, className = "" }: { label: string; copy: () => Promise<boolean>; className?: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const name = copied ? t("已复制") : label;
  return <button type="button" className={`icon-button copy-button${copied ? " copied" : ""} ${className}`.trim()} aria-label={name} title={name} onClick={() => void copy().then(ok => {
    window.clearTimeout(timer.current);
    setCopied(ok);
    if (ok) timer.current = window.setTimeout(() => setCopied(false), 1500);
  })}><Icon name={copied ? "check" : "copy"} /></button>;
}

/** Writes text to the clipboard without a toast; true on success. */
export async function writeClipboard(text: string) {
  try { await navigator.clipboard.writeText(text); return true; }
  catch { return false; }
}


export function Modal({ title, onClose, children, wide = false, className = "", returnFocus, dismissOnEscape = false }: { title: string; onClose: () => void; children: ReactNode; wide?: boolean; className?: string; returnFocus?: RefObject<HTMLElement | null>; dismissOnEscape?: boolean }) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const node = dialog.current;
    // WebKit does not move focus to a button on mouse click, so the trigger must be passed
    // explicitly; otherwise closing would restore focus to whatever was focused before.
    const previous = returnFocus?.current ?? (document.activeElement as HTMLElement | null);
    node?.showModal();
    return () => { node?.close(); previous?.focus(); };
  }, []);
  return <dialog ref={dialog} className={`modal ${wide ? "wide" : ""} ${className}`} aria-label={title} onCancel={(event) => { event.preventDefault(); if (dismissOnEscape && !isRecordingShortcut()) onClose(); }}>
    <div className="modal-surface"><div className="modal-heading"><h2>{title}</h2><IconButton icon="close" label={t("关闭{title}", { title })} title={t("关闭")} onClick={onClose} /></div>{children}</div>
  </dialog>;
}

/** Transient toast tone: success confirms a result, info/warning/danger explain one without a decision (ADR0360). */
export type ToastTone = "success" | "info" | "warning" | "danger";
export type Announce = (message: string, tone?: ToastTone) => void;
export type ToastMessage = { text: string; tone: ToastTone };

export function Toast({ toast, onClose }: { toast: ToastMessage; onClose: () => void }) {
  return <div className={`toast ${toast.tone}`} role={toast.tone === "danger" ? "alert" : "status"}><Icon name={toast.tone === "success" ? "check" : "info"} />{toast.text}<button type="button" aria-label={t("关闭提示")} title={t("关闭提示")} onClick={onClose}><Icon name="close" /></button></div>;
}

export function Notice({ children, tone = "info" }: { children: ReactNode; tone?: "info" | "danger" | "warning" }) {
  return <div className={`notice ${tone}`} role={tone === "danger" ? "alert" : "status"}>{children}</div>;
}

export function ExampleCode({ label, value, announce }: { label: string; value: string; announce: Announce }) {
  return <div className="example-code">
    <div className="example-code-head"><span>{label}</span><CopyButton label={t("复制{label}", { label })} copy={() => copyText(value, announce)} /></div>
    <pre>{value}</pre>
  </div>;
}
const toolLabels: Record<ToolKind, string> = { codex: "Codex", claude: "Claude Code", antigravity: "Antigravity CLI", pi: "pi" };
const toolLogos: Record<ToolKind, string> = { codex: codexLogo, claude: claudeLogo, antigravity: antigravityLogo, pi: piLogo };
export const toolLabel = (tool: ToolKind) => toolLabels[tool] ?? tool;
export function ToolMark({ tool }: { tool: ToolKind }) { return <span className={`tool-mark ${tool}`}><img className="tool-logo" src={toolLogos[tool] ?? codexLogo} alt={toolLabel(tool)} draggable={false} /></span>; }
export const statusLabels = (): Record<SessionStatus, string> => ({ working: t("工作中"), idle: t("等待输入"), failed: t("回合失败"), completed: t("回合已完成"), closed: t("会话已关闭"), unknown: t("状态未知") });
export function StatusPill({ status }: { status: SessionStatus }) { return <span className={`status-pill ${status}`}><i />{statusLabels()[status]}</span>; }
/** ADR0551 (refines ADR0423): catalog rows show a compact pulsing `•••` indicator only while replying; finished replies stay quiet. */
export function ReplyStatus({ status }: { status: CatalogReplyStatus | null | undefined }) {
  if (status !== "working") return null;
  return <span className="reply-status working" role="status" title={t("回复中")} aria-label={t("回复中")}><span className="reply-status-dots" aria-hidden="true"><i /><i /><i /></span></span>;
}
export function EmptyState({ title, detail }: { title: string; detail: string }) { return <div className="empty-state"><span><Icon name="terminal" /></span><h3>{title}</h3><p>{detail}</p></div>; }
export async function copyText(text: string, announce: Announce) {
  try { await navigator.clipboard.writeText(text); announce(t("已复制到剪贴板。")); return true; }
  catch { announce(t("无法访问剪贴板，请选择文本后复制。"), "danger"); return false; }
}
export const utf8Length = (text: string) => new TextEncoder().encode(text).length;
