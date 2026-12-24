import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { SessionSummary, ToolKind } from "../../lib/model";
import { Notice, toolLabel } from "../../components/ui";
import { AUTOMATION_TOOLS, automationApi, describeTarget, formatTime, launchAutomationTerminal, outcomeLabels, reasonLabel, validateForm, type AutomationConfig, type AutomationDetail, type Schedule, type Targets, type TerminalChoice } from "./automation";
import type { EmbeddedTerminal } from "../workspace/api";
import { normalizeRecentDirectory, readRecentDirectories, rememberDirectory } from "../projects/newSessionState";
import { translate as t } from "../../i18n";


function localDate(ms: number): string {
  const date = new Date(ms);
  return new Date(ms - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

/** ADR0511: a new task picks an existing built-in terminal or creates one; an edited task keeps its session. */
export function AutomationForm({ sessions, sessionId = "", terminals = [], onTerminalOpened, detail, available, busy, onCancel, onSave }: { sessions: SessionSummary[]; sessionId?: string; terminals?: TerminalChoice[]; onTerminalOpened?: (terminal: EmbeddedTerminal) => void; detail?: AutomationDetail; available: boolean; busy: boolean; onCancel: () => void; onSave: (config: AutomationConfig, enabled: boolean) => Promise<void> }) {
  const original = detail?.config;
  const [id] = useState(() => original?.id ?? crypto.randomUUID());
  const fixed = !!original || !!sessionId;
  const [session, setSession] = useState(original?.session_id ?? sessionId);
  const [source, setSource] = useState<"existing" | "new">("existing");
  const choices = terminals.filter((entry): entry is TerminalChoice & { sessionId: string } => !!entry.sessionId && !!entry.tool && AUTOMATION_TOOLS.includes(entry.tool));
  const [recent, setRecent] = useState(() => readRecentDirectories());
  const [directory, setDirectory] = useState(() => recent[0] ?? "");
  const [newTool, setNewTool] = useState<ToolKind>("claude");
  const [launching, setLaunching] = useState(false);
  const [launched, setLaunched] = useState<string | null>(null);
  const [launchError, setLaunchError] = useState("");
  const [kind, setKind] = useState<Schedule["kind"]>(original?.schedule.kind ?? "once");
  const [text, setText] = useState(original?.text ?? "");
  const pauseReason = detail?.summary.pause_reason ?? null;
  // ADR0508: a task paused only for its removed external pane resumes by saving with the built-in terminal.
  const retarget = pauseReason === "built_in_terminal_required";
  const [enabled, setEnabled] = useState(detail?.summary.enabled === true && !pauseReason);
  const [minutes, setMinutes] = useState(String(original?.schedule.kind === "interval" ? original.schedule.every_ms / 60_000 : 3));
  const [at, setAt] = useState(localDate(original?.schedule.kind === "once" ? original.schedule.at_ms : original?.schedule.kind === "interval" ? original.schedule.start_at_ms : Date.now() + 3600_000));
  const [daily, setDaily] = useState(original?.schedule.kind === "daily" ? `${String(original.schedule.hour).padStart(2, "0")}:${String(original.schedule.minute).padStart(2, "0")}` : "09:00");
  const [zone, setZone] = useState(original?.schedule.kind === "daily" ? original.schedule.time_zone : Intl.DateTimeFormat().resolvedOptions().timeZone);
  const [max, setMax] = useState(original?.max_sends?.toString() ?? "");
  const [targets, setTargets] = useState<Targets | null>(null);
  // Claude and agy type into the verified built-in terminal (ADR0508); Codex and pi keep native
  // input but are offered only while the session runs in a built-in terminal (ADR0538).
  const [target, setTarget] = useState(original?.builtin_target ? "builtin" : "");
  const [targetRefresh, setTargetRefresh] = useState(0);
  const [error, setError] = useState("");
  const claude = session.startsWith("claude:");
  const agy = session.startsWith("antigravity:");
  const terminalInput = claude || agy;
  const sessionLabel = describeTarget(session, sessions, terminals);
  // A newly created terminal is selected as soon as its current session appears.
  const launchedSession = launched ? terminals.find((entry) => entry.key === launched)?.sessionId ?? null : null;
  useEffect(() => {
    if (!launchedSession) return;
    setSession(launchedSession); setSource("existing"); setLaunched(null);
  }, [launchedSession]);
  const chooseSession = (value: string) => { setSession(value); setTarget(""); };
  const chooseDirectory = async () => {
    try {
      const selected = await invoke<string | null>("project_choose_directory");
      if (selected !== null) setDirectory(normalizeRecentDirectory(selected));
    } catch { setLaunchError(t("无法打开文件夹选择，请重试。")); }
  };
  const launch = async () => {
    if (launching || !directory.trim()) return;
    setLaunching(true); setLaunchError("");
    const result = await launchAutomationTerminal(directory.trim(), newTool);
    setLaunching(false);
    if ("error" in result) { setLaunchError(result.error); return; }
    setRecent(rememberDirectory(directory.trim()));
    setLaunched(`${result.terminal.terminal.terminal_id}:${result.terminal.terminal.host_generation}`);
    onTerminalOpened?.(result.terminal);
  };
  useEffect(() => {
    let active = true;
    setTargets(null);
    if (session) void automationApi.targets(session).then((result) => { if (active) { setTargets(result); if (result.builtin) setTarget((current) => current || "builtin"); } }).catch(() => { if (active) setTargets({ unavailable_reason: "built_in_terminal_required" }); });
    return () => { active = false; };
  }, [session, targetRefresh]);
  const builtin = target === "builtin" && targets?.builtin && (!original?.builtin_target || JSON.stringify(original.builtin_target) === JSON.stringify(targets.builtin)) ? targets.builtin : null;
  const targetUnavailable = terminalInput ? !builtin : !targets || !!targets.unavailable_reason;
  function prepare(): { config: AutomationConfig; enabled: boolean } | null {
    const schedule: Schedule = kind === "once" ? { kind, at_ms: new Date(at).getTime() } : kind === "interval" ? { kind, start_at_ms: new Date(at).getTime(), every_ms: Number(minutes) * 60_000 } : { kind, hour: Number(daily.split(":")[0]), minute: Number(daily.split(":")[1]), time_zone: zone.trim() };
    const config: AutomationConfig = { id, session_id: session, schedule, text, max_sends: max.trim() ? Number(max) : null, builtin_target: terminalInput && target === "builtin" ? builtin ?? original?.builtin_target ?? null : null };
    const issue = validateForm(config);
    if (issue) { setError(issue); return null; }
    if (enabled && targetUnavailable) { setError(t("请先选择已核验的内置终端。")); return null; }
    setError("");
    return { config, enabled };
  }
  return <form className="form-stack" onSubmit={(event) => { event.preventDefault(); const draft = prepare(); if (draft) void onSave(draft.config, draft.enabled); }}>
    <h3>{detail ? t("编辑定时任务") : t("新建定时任务")}</h3>
    {error && <Notice tone="danger">{error}</Notice>}
    <fieldset disabled={busy || !available}>
      {fixed ? <p className="field-hint">{t("发送到：")}{sessionLabel}</p> : <div className="automation-target" role="group" aria-label={t("发送到")}>
        <div className="automation-target-sources">
          <label className="check-row"><input type="radio" name={`automation-source-${id}`} checked={source === "existing"} onChange={() => setSource("existing")} />{t("已有内置终端")}</label>
          <label className="check-row"><input type="radio" name={`automation-source-${id}`} checked={source === "new"} onChange={() => { setSource("new"); setSession(""); }} />{t("新建内置终端")}</label>
        </div>
        {source === "existing" ? choices.length
          ? <label>{t("内置终端")}<select aria-label={t("目标内置终端")} value={choices.some((entry) => entry.sessionId === session) ? session : ""} onChange={(event) => chooseSession(event.target.value)}>
            <option value="">{t("请选择内置终端")}</option>
            {choices.map((entry) => <option key={entry.key} value={entry.sessionId}>{t("{name} · {tool} · {directory}", { name: entry.name, tool: toolLabel(entry.tool!), directory: entry.directory })}</option>)}
          </select></label>
          : <p className="field-hint">{t("没有正在运行 AI 的内置终端，请选择“新建内置终端”。")}</p>
        : <>
          <label>{t("目录")}<span className="automation-directory"><select aria-label={t("新终端目录")} value={directory} onChange={(event) => setDirectory(event.target.value)}>
            {!directory && <option value="">{t("请选择目录")}</option>}
            {[...new Set([directory, ...recent].filter(Boolean))].map((value) => <option key={value} value={value}>{value}</option>)}
          </select><button type="button" className="button subtle" onClick={() => void chooseDirectory()}>{t("选择文件夹…")}</button></span></label>
          <label>{t("工具")}<select aria-label={t("新终端工具")} value={newTool} onChange={(event) => setNewTool(event.target.value as ToolKind)}>
            {AUTOMATION_TOOLS.map((tool) => <option key={tool} value={tool}>{toolLabel(tool)}</option>)}
          </select></label>
          {launchError && <Notice tone="danger">{launchError}</Notice>}
          {launched ? <p role="status">{t("终端已打开，正在等待会话出现；部分工具要在终端里发出第一条消息后才会出现。")}</p>
            : <button type="button" className="button subtle" disabled={launching || !directory.trim()} onClick={() => void launch()}>{launching ? t("正在新建…") : t("新建内置终端")}</button>}
        </>}
      </div>}
      <label>{t("任务类型")}<select aria-label={t("任务类型")} value={kind} onChange={(event) => setKind(event.target.value as Schedule["kind"])}>
        <option value="once">{t("单次定时消息")}</option>
        <option value="interval">{t("固定间隔消息")}</option>
        <option value="daily">{t("每日定时消息")}</option>
      </select></label>
      {kind === "interval" && <label>{t("发送间隔（分钟）")}<input aria-label={t("间隔分钟数")} type="number" min={1} max={525600} step={1} required value={minutes} onChange={(event) => setMinutes(event.target.value)} /></label>}
      {(kind === "once" || kind === "interval") && <label>{kind === "once" ? t("发送时间（电脑本地时间）") : t("首次发送时间（电脑本地时间）")}<input aria-label={t("发送时间")} type="datetime-local" required value={at} onChange={(event) => setAt(event.target.value)} /></label>}
      {kind === "daily" && <div className="form-grid"><label>{t("每日时间")}<input aria-label={t("每日时间")} type="time" required value={daily} onChange={(event) => setDaily(event.target.value)} /></label><label>{t("时区（保存后固定）")}<input aria-label={t("每日时区")} required value={zone} placeholder="Asia/Shanghai" onChange={(event) => setZone(event.target.value)} /></label></div>}
      <label>{t("消息正文")}<textarea aria-label={t("自动发送的消息")} required value={text} onChange={(event) => setText(event.target.value)} /></label>
      {terminalInput && <p className="field-hint">{agy ? t("通过内置终端发送（支持多行），无需系统权限。启用前请清空该终端的输入框。") : t("通过内置终端发送，限单行，无需系统权限。启用前请清空该终端的输入框。")}</p>}
      <label>{t("最多发送次数（留空不限）")}<input aria-label={t("最多发送次数")} type="number" min={1} max={4294967295} step={1} value={max} placeholder={t("不限")} onChange={(event) => setMax(event.target.value)} /></label>
      {session && <div className="automation-verify">
        {!targets ? <p role="status">{agy ? t("正在核验 agy 内置终端…") : claude ? t("正在核验 Claude 终端…") : t("正在核验内置终端…")}</p>
          : targets.unavailable_reason ? <Notice tone="warning">{reasonLabel(targets.unavailable_reason)}</Notice>
          : builtin || !terminalInput ? <p className="field-hint">{t("已核验内置终端。")}</p>
          : <Notice tone="warning">{t("该会话所在的内置终端已变化，请删除此任务后重新创建。")}</Notice>}
        <button className="button subtle" type="button" onClick={() => setTargetRefresh((value) => value + 1)}>{t("重新核验终端")}</button>
      </div>}
      <label className="check-row"><input aria-label={t("启用此任务")} type="checkbox" checked={enabled} disabled={(!!pauseReason && !retarget) || (targetUnavailable && !enabled)} onChange={(event) => setEnabled(event.target.checked)} />{t("启用此任务")}</label>
      {pauseReason && <Notice tone="warning">{retarget ? t("{reason} 在内置终端中打开该会话、核验通过后启用并保存即可恢复。", { reason: reasonLabel(pauseReason) }) : t("{reason} 保存后仍需在列表中复核恢复。", { reason: reasonLabel(pauseReason) })}</Notice>}
      <div className="automation-actions"><button className="button primary" type="submit" disabled={enabled && targetUnavailable}>{busy ? t("正在保存…") : t("保存任务")}</button><button className="button subtle" type="button" onClick={onCancel}>{t("返回列表")}</button></div>
    </fieldset>
    {!available && <button className="button subtle" type="button" onClick={onCancel}>{t("返回列表")}</button>}
    {detail && <section className="automation-history" aria-label={t("执行记录")}><h3>{t("最近执行记录")}</h3>{detail.history.length ? [...detail.history].reverse().map((entry) => <p key={entry.operation_id}>{formatTime(entry.at_ms)} · {outcomeLabels()[entry.outcome]}</p>) : <p className="field-hint">{t("尚无执行记录。")}</p>}</section>}
  </form>;
}
