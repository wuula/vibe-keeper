import { useCallback, useEffect, useLayoutEffect, useRef, useState, type CSSProperties } from "react";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";
import { RemoteHttpError, remoteOperationId, remoteRequest } from "../remote/remote";
import { launchStatus, type LaunchStatus } from "../projects/projects";

type TerminalState = { busy: boolean; status: LaunchStatus | null; error: boolean; operation: string | null };
const idle: TerminalState = { busy: false, status: null, error: false, operation: null };
// Folding/pagination unmounts cards. Preserve unresolved receipts so reopening never resubmits.
const unresolved = new Map<string, TerminalState>();
const observers = new Map<string, Set<(state: TerminalState) => void>>();
function publish(key: string, state: TerminalState) {
  if (state.operation) unresolved.set(key, state); else unresolved.delete(key);
  observers.get(key)?.forEach(observe => observe(state));
}

/** Phone action: a built-in plain terminal on the computer in this session's directory (ADR0531). */
export function OpenDirectoryTerminal({ sessionId, path, disabled = false, variant = "icon" }: { sessionId: string; path: string; disabled?: boolean; variant?: "icon" | "sheet" }) {
  const key = sessionId;
  const [state, setState] = useState(() => unresolved.get(key) ?? idle);
  const [dismissedState, setDismissedState] = useState<TerminalState | null>(null);
  const [feedbackStyle, setFeedbackStyle] = useState<CSSProperties>({});
  const control = useRef<HTMLSpanElement>(null);
  const feedback = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const listeners = observers.get(key) ?? new Set();
    listeners.add(setState); observers.set(key, listeners);
    setState(unresolved.get(key) ?? idle);
    return () => { listeners.delete(setState); if (!listeners.size) observers.delete(key); };
  }, [key]);
  const { busy, status, error } = state;
  const act = async () => {
    const current = unresolved.get(key);
    if (current?.busy) return;
    const querying = !!current?.operation;
    const id = current?.operation ?? remoteOperationId();
    publish(key, { busy: true, status: current?.status ?? null, error: false, operation: id });
    try {
      const request = { operation_id: id, session_id: sessionId, expected_directory: path };
      const result = querying ? await launchStatus(id) : await remoteRequest<LaunchStatus>("/v1/directory-terminals", request);
      publish(key, { busy: false, status: result, error: false, operation: result.state === "opened" || result.state === "failed" ? null : id });
    } catch (cause) {
      if (cause instanceof RemoteHttpError && [404, 405, 501].includes(cause.status) && !querying) {
        publish(key, { busy: false, status: null, error: true, operation: null });
      } else publish(key, { busy: false, status: { operation_id: id, state: "outcome_unknown", error: "outcome_unknown" }, error: false, operation: id });
    }
  };
  const query = state.operation !== null;
  const label = query ? t("查询启动结果") : t("以相同配置新建终端");
  const message = error ? t("当前服务不支持打开普通终端，请更新电脑客户端。")
    : status?.state === "opened" ? t("已在电脑的内置终端打开此目录的普通终端。")
    : status?.state === "failed" ? (status.error === "project_unavailable" ? t("会话目录已变化或不可用，请刷新列表。") : status.error === "capacity_exceeded" ? t("已达到 64 个内置终端上限，请关闭一个终端后重试。") : t("终端未能启动，请检查电脑后重试。"))
    : status ? t("终端启动结果未确认，请查询结果并核对电脑；不会自动重试。") : "";
  const showFeedback = !!message && !busy && dismissedState !== state;
  const positionFeedback = useCallback(() => {
    if (!control.current) return;
    const anchor = control.current.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const margin = 12;
    const gap = 6;
    const width = Math.min(240, Math.max(0, vw - margin * 2));
    const measuredHeight = feedback.current?.getBoundingClientRect().height ?? 72;
    const left = Math.max(margin, Math.min(anchor.right - width, vw - width - margin));
    const openBelow = anchor.bottom + gap + measuredHeight <= vh - margin || anchor.bottom <= vh / 2;
    if (openBelow) {
      setFeedbackStyle({ left, top: Math.min(anchor.bottom + gap, vh - margin - measuredHeight), width });
    } else {
      setFeedbackStyle({ left, bottom: Math.max(margin, vh - anchor.top + gap), width });
    }
  }, []);
  useLayoutEffect(() => {
    if (!showFeedback || variant === "sheet") return;
    positionFeedback();
  }, [showFeedback, variant, message, positionFeedback]);
  useEffect(() => {
    if (!showFeedback || variant === "sheet") return;
    // Dismiss presentation only: unresolved receipts must remain queryable.
    const dismiss = () => setDismissedState(state);
    const outside = (event: PointerEvent) => {
      if (
        event.target instanceof Node &&
        !control.current?.contains(event.target) &&
        !feedback.current?.contains(event.target)
      ) dismiss();
    };
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") dismiss(); };
    const timer = status?.state === "opened" ? window.setTimeout(dismiss, 3_000) : undefined;
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape);
    document.addEventListener("scroll", positionFeedback, true);
    window.addEventListener("resize", positionFeedback);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape);
      document.removeEventListener("scroll", positionFeedback, true);
      window.removeEventListener("resize", positionFeedback);
    };
  }, [showFeedback, state, status?.state, positionFeedback]);
  if (variant === "sheet") {
    return <div className="remote-sheet-item-group">
      <button type="button" className={`remote-sheet-action directory-terminal-button${busy ? " is-loading" : ""}`} aria-label={t("{action}：{path}", { action: label, path })} title={t("{action}：{path}", { action: label, path })} aria-busy={busy} disabled={busy || (!query && disabled)} onClick={() => void act()}>
        <Icon name={busy ? "refresh" : "terminal"} />
        <span className="remote-sheet-action-label">{label}</span>
      </button>
      {showFeedback ? <p className="remote-sheet-feedback" role="status">{message}</p> : null}
    </div>;
  }
  return <span ref={control} className="directory-terminal-control" onClick={event => event.stopPropagation()}>
    <button type="button" className={`icon-button directory-terminal-button${busy ? " is-loading" : ""}`} title={t("{action}：{path}", { action: label, path })} aria-label={t("{action}：{path}", { action: label, path })} aria-busy={busy} disabled={busy || (!query && disabled)} onClick={() => void act()}><Icon name={busy ? "refresh" : "terminal"} /></button>
    {showFeedback ? <span ref={feedback} className="directory-terminal-feedback" role="status" style={feedbackStyle}>
      <span>{message}</span>
      <button type="button" className="directory-terminal-dismiss" aria-label={t("关闭提示")} title={t("关闭提示")} onClick={() => { setDismissedState(state); control.current?.querySelector("button")?.focus(); }}><Icon name="close" /></button>
    </span> : null}
  </span>;
}
