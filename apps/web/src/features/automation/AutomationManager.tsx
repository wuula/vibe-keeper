import { useCallback, useEffect, useRef, useState } from "react";
import type { SessionSummary } from "../../lib/model";
import { IconButton, Notice } from "../../components/ui";
import { automationApi, describeTarget, formatTime, outcomeLabels, reasonLabel, scheduleLabel, stateLabels, type AutomationDetail, type AutomationSummary, type TerminalChoice } from "./automation";
import { AutomationForm } from "./AutomationForm";
import type { EmbeddedTerminal } from "../workspace/api";
import { translate as t } from "../../i18n";


/** ADR0511: every scheduled task in one place, opened from the session list button group. */
export function AutomationManager({ sessions, terminals, disabled = false, onTerminalOpened }: { sessions: SessionSummary[]; terminals: TerminalChoice[]; disabled?: boolean; onTerminalOpened?: (terminal: EmbeddedTerminal) => void }) {
  const [tasks, setTasks] = useState<AutomationSummary[]>([]);
  const [ready, setReady] = useState(false);
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const [editor, setEditor] = useState<{ detail?: AutomationDetail } | null>(null);
  const [review, setReview] = useState<AutomationSummary | null>(null);
  const [confirmed, setConfirmed] = useState(false);
  const generation = useRef(0);
  const operation = useRef(false);
  const refresh = useCallback(async () => {
    const request = ++generation.current;
    try {
      const result = await automationApi.list();
      if (!result || !Array.isArray(result.tasks)) throw new Error("unsupported");
      if (request === generation.current) { setTasks(result.tasks); setReady(true); setError(""); }
    } catch {
      if (request === generation.current) { setReady(false); setError(t("定时任务暂不可用：请检查本机服务连接与版本。已有任务状态未能刷新。")); }
    }
  }, []);
  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => { if (!operation.current) await refresh(); if (!stopped) timer = setTimeout(() => void poll(), 5000); };
    void poll();
    return () => { stopped = true; clearTimeout(timer); generation.current++; };
  }, [refresh]);
  async function run(action: () => Promise<unknown>): Promise<boolean> {
    if (operation.current) return false;
    operation.current = true; generation.current++; setPending(true); setError("");
    try { await action(); await refresh(); return true; }
    catch (value) { setError(typeof value === "string" ? value : value instanceof Error ? value.message : t("操作未确认，请刷新核对状态。")); return false; }
    finally { operation.current = false; setPending(false); }
  }
  const busy = pending || disabled;
  if (editor) return <div className="automation-manager form-stack">
    {error && <Notice tone="danger">{error}</Notice>}
    <AutomationForm key={editor.detail?.config.id ?? "new"} sessions={sessions} terminals={terminals} onTerminalOpened={onTerminalOpened} detail={editor.detail} available={ready} busy={busy}
      onCancel={() => setEditor(null)} onSave={async (config, enabled) => { if (await run(() => automationApi.save(config, editor.detail?.summary.revision ?? null, enabled))) setEditor(null); }} />
  </div>;
  return <div className="automation-manager form-stack">
    {error && <Notice tone="danger">{error}</Notice>}
    <div className="automation-toolbar">
      <p className="field-hint">{t("由本机服务后台执行，只发往 Vibe Keeper 内置终端。会话忙碌时跳过，错过的不补发；结果不确定时暂停，需要复核。")}</p>
      <IconButton icon="refresh" label={t("刷新任务")} disabled={busy} onClick={() => void refresh()} />
      <button type="button" className="button primary" disabled={!ready || busy} onClick={() => setEditor({})}>{t("新建定时任务")}</button>
    </div>
    {!tasks.length && ready && <p className="field-hint">{t("还没有定时任务。")}</p>}
    <div className="automation-list">{tasks.map((task) => <article className="automation-task" key={task.id}>
      <div><strong>{scheduleLabel(task.schedule)}</strong><span className="status-pill">{stateLabels()[task.state]}</span></div>
      <p className="automation-task-target">{describeTarget(task.session_id, sessions, terminals)}</p>
      <p className="field-hint">{t("下次：{time} · 已发送 {sent} / {max}", { time: task.enabled && task.state !== "paused" ? formatTime(task.next_due_at_ms) : "—", sent: task.sent_count, max: task.max_sends ?? t("不限") })}</p>
      {task.last_execution && <p className="field-hint">{t("最近：")}{outcomeLabels()[task.last_execution.outcome]} · {formatTime(task.last_execution.at_ms)}</p>}
      {task.pause_reason && <Notice tone="warning">{reasonLabel(task.pause_reason)}</Notice>}
      <div className="automation-actions">
        <button type="button" className="button subtle" disabled={!ready || busy || task.state === "awaiting_result"} onClick={() => void run(async () => { const detail = await automationApi.get(task.id); setEditor({ detail }); })}>{t("编辑与记录")}</button>
        {task.state === "paused" ? <button type="button" className="button subtle" disabled={!ready || busy} onClick={() => { setReview(task); setConfirmed(false); }}>{t("复核恢复")}</button> : <button type="button" className="button subtle" disabled={!ready || busy || task.state === "awaiting_result" || task.state === "completed"} onClick={() => void run(() => automationApi.control(task, "set_enabled", !task.enabled))}>{task.enabled ? t("暂停任务") : t("启用任务")}</button>}
        <button type="button" className="button danger" disabled={!ready || busy || task.state === "awaiting_result"} onClick={() => void run(() => automationApi.control(task, "delete"))}>{t("删除任务")}</button>
      </div>
      {review?.id === task.id && <div className="automation-review">
        <p>{t("复核只恢复未来执行，不重发未确认的消息。请检查原会话，并清理终端中可能残留的未提交文字。")}</p>
        <label className="check-row"><input type="checkbox" checked={confirmed} onChange={(event) => setConfirmed(event.target.checked)} />{t("我已核对原会话，允许后续执行")}</label>
        <div className="automation-actions"><button type="button" className="button primary" disabled={!confirmed || !ready || busy} onClick={() => void run(async () => { await automationApi.control(task, "review", true); setReview(null); })}>{t("确认复核并恢复")}</button><button type="button" className="button subtle" disabled={busy} onClick={() => setReview(null)}>{t("取消复核")}</button></div>
      </div>}
    </article>)}</div>
  </div>;
}
