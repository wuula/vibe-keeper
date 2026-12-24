import { invoke } from "@tauri-apps/api/core";
import { isTauri, type ConversationProcessIdentity } from "../../lib/bridge";
import { activeI18n, translate as t } from "../../i18n";
import { toolLabel } from "../../components/ui";
import type { SessionSummary, ToolKind } from "../../lib/model";
import { launchEmbedded, queryEmbedded, type EmbeddedTerminal, type WorkspaceOperation } from "../workspace/api";


export type Schedule = { kind: "once"; at_ms: number } | { kind: "interval"; start_at_ms: number; every_ms: number } | { kind: "daily"; hour: number; minute: number; time_zone: string };
export type BuiltinTarget = { terminal_id: string; host_generation: string; process: ConversationProcessIdentity };
export type AutomationConfig = { id: string; session_id: string; schedule: Schedule; text: string; max_sends: number | null; builtin_target?: BuiltinTarget | null };
export type Execution = { operation_id: string; due_at_ms: number; at_ms: number; outcome: "sent" | "skipped_busy" | "missed" | "failed" | "outcome_unknown" | "limit_reached"; reason: string | null };
export type AutomationSummary = Omit<AutomationConfig, "text" | "builtin_target"> & { revision: number; enabled: boolean; state: "disabled" | "scheduled" | "observing" | "awaiting_result" | "paused" | "completed"; next_due_at_ms: number | null; sent_count: number; pause_reason: string | null; last_execution: Execution | null };
export type AutomationDetail = { summary: AutomationSummary; config: AutomationConfig; history: Execution[] };
export type Targets = { unavailable_reason: string | null; builtin?: BuiltinTarget | null };
async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauri) throw new Error(t("自动化仅在电脑端配置。"));
  return invoke<T>(command, args);
}
/** ADR0511: a running built-in terminal whose current session (if any) can receive scheduled messages. */
export type TerminalChoice = { key: string; sessionId: string | null; tool: ToolKind | null; name: string; directory: string };
export const AUTOMATION_TOOLS: readonly ToolKind[] = ["claude", "antigravity", "codex", "pi"];
/** Where a task sends: tool · name · built-in/external terminal, or a vanished session. */
export function describeTarget(sessionId: string, sessions: readonly SessionSummary[], terminals: readonly TerminalChoice[]): string {
  const terminal = terminals.find((entry) => entry.sessionId === sessionId);
  if (terminal) return t("{tool} · {name} · 内置终端", { tool: terminal.tool ? toolLabel(terminal.tool) : t("终端"), name: terminal.name });
  const session = sessions.find((entry) => entry.id === sessionId && !entry.stale);
  if (session) return t("{tool} · {name} · 外部终端", { tool: toolLabel(session.tool), name: session.name });
  return t("会话已消失 · {id}", { id: sessionId.slice(-8) });
}
/** ADR0511: create a built-in terminal through the receipt-backed launch; pending is queried
 *  for about 10 seconds and an unconfirmed outcome is reported, never retried. */
export async function launchAutomationTerminal(directory: string, tool: ToolKind, wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms))): Promise<{ terminal: EmbeddedTerminal } | { error: string }> {
  const id = crypto.randomUUID();
  let result: WorkspaceOperation;
  try {
    result = await launchEmbedded({ operation_id: id, tool, directory });
    for (let attempt = 0; result.state === "pending" && attempt < 20; attempt += 1) {
      await wait(500);
      result = await queryEmbedded(id);
    }
  } catch { return { error: t("终端创建结果未确认，请刷新会话列表核对；不会自动重试。") }; }
  if (result.state === "opened" && result.terminal) return { terminal: result.terminal };
  if (result.state === "failed") return { error: t("终端未能启动，请检查目录和工具后重试。") };
  return { error: t("终端创建结果未确认，请刷新会话列表核对；不会自动重试。") };
}
export const automationApi = {
  list: () => call<{ tasks: AutomationSummary[] }>("automation_list"),
  get: (id: string) => call<AutomationDetail>("automation_get", { id }),
  targets: (sessionId: string) => call<Targets>("automation_targets", { sessionId }),
  save: (config: AutomationConfig, revision: number | null, enabled: boolean) => call<AutomationSummary>("automation_save", { config, revision, enabled }),
  control: (task: AutomationSummary, action: "set_enabled" | "delete" | "review", enabled = false) => call("automation_control", { id: task.id, revision: task.revision, action, enabled }),
};
export const stateLabels = (): Record<AutomationSummary["state"], string> => ({ disabled: t("已关闭"), scheduled: t("等待定时"), observing: t("等待连续空闲"), awaiting_result: t("正在确认发送"), paused: t("已暂停，需复核"), completed: t("已完成") });
export const outcomeLabels = (): Record<Execution["outcome"], string> => ({ sent: t("已确认发送"), skipped_busy: t("会话非空闲，已跳过"), missed: t("错过时间，未补发"), failed: t("发送失败"), outcome_unknown: t("送达未确认，已暂停"), limit_reached: t("已达发送上限") });
export function reasonLabel(reason: string | null): string {
  if (!reason) return "";
  return ({ authenticated_hook_required: t("需要已安装并生效的 Claude Hook，以及已确认的会话进程。"), built_in_terminal_required: t("定时消息只支持在 Vibe Keeper 内置终端中运行的会话，外部终端里的会话不支持。"), target_missing: t("目标会话已消失，请确认原会话后复核。"), outcome_unknown: t("请先查看原会话，确认输入结果并清理未提交文字，再复核恢复。"), send_failed: t("发送失败，请检查会话、权限和目标后复核。"), storage_unavailable: t("本地任务保存失败，请检查服务后复核。") } as Record<string, string>)[reason] ?? t("请检查会话和服务状态。");
}
export const formatTime = (ms: number | null) => ms === null ? "—" : activeI18n().formatDateTime(ms);
export function scheduleLabel(schedule: Schedule): string {
  switch (schedule.kind) {
    case "once": return t("单次 · {time}", { time: formatTime(schedule.at_ms) });
    case "interval": return t("每 {minutes} 分钟", { minutes: schedule.every_ms / 60_000 });
    case "daily": return t("每日 {time} · {zone}", { time: `${String(schedule.hour).padStart(2, "0")}:${String(schedule.minute).padStart(2, "0")}`, zone: schedule.time_zone });
  }
}
export function validateForm(config: AutomationConfig, now = Date.now()): string | null {
  if (!config.session_id || !config.text.trim() || new TextEncoder().encode(config.text).length > 8192 || config.text.includes("\0")) return t("请选择目标终端，填写不超过 8192 字节的消息。");
  if (config.session_id.startsWith("claude:") && /[\u0000-\u001f\u007f-\u009f]/u.test(config.text)) return t("Claude 终端消息只支持单行，不能包含换行或控制字符。");
  if (config.session_id.startsWith("antigravity:") && /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f]/u.test(config.text)) return t("agy 定时消息不能包含换行、制表符以外的控制字符。");
  if (config.max_sends !== null && (!Number.isInteger(config.max_sends) || config.max_sends < 1 || config.max_sends > 4294967295)) return t("发送上限必须为正整数，留空表示不限。");
  const schedule = config.schedule;
  if (schedule.kind === "interval" && (!Number.isSafeInteger(schedule.every_ms) || schedule.every_ms < 60_000 || schedule.every_ms > 31_536_000_000)) return t("定时间隔应为 1–525600 分钟。");
  if (schedule.kind === "once" && (!Number.isFinite(schedule.at_ms) || schedule.at_ms <= now)) return t("单次发送时间必须在未来。");
  if (schedule.kind === "interval" && !Number.isFinite(schedule.start_at_ms)) return t("请选择开始时间。");
  if (schedule.kind === "daily") {
    if (!Number.isInteger(schedule.hour) || !Number.isInteger(schedule.minute) || schedule.hour < 0 || schedule.hour > 23 || schedule.minute < 0 || schedule.minute > 59) return t("请选择每日发送时间。");
    try { new Intl.DateTimeFormat("en", { timeZone: schedule.time_zone }).format(); } catch { return t("请填写有效的 IANA 时区，例如 Asia/Shanghai。"); }
  }
  return null;
}
