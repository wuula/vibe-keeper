import { invoke } from "@tauri-apps/api/core";
import type { ToolKind } from "../../lib/model";
import type { WorkspaceTarget } from "../workspace/api";
import { translate as t } from "../../i18n";
export type ContinuationMode = "native_fork" | "text_handoff" | "blank";
export type ContinuationSource = { runtime_generation?: string | null; session_id: string; terminal: { terminal_id: string; host_generation: string } | null };
export type ContinuationPrepare = { source: ContinuationSource; failure_operation_id: string | null; tool: ToolKind; directory: string; model_config: { config_id: string; revision: number } | null; config_source: WorkspaceTarget | null };
export type ContinuationPlan = { plan_id: string; revision: number; expires_at_ms: number; prepared_at_ms: number; source: ContinuationSource; modes: { mode: ContinuationMode; available: boolean; reason: string | null }[]; preview: { text: string; message_count: number; bytes: number; truncated: boolean; first_message_id: string | null; last_message_id: string | null } };
export type ContinuationOperation = { operation_id: string; state: "pending" | "opened" | "failed" | "outcome_unknown" | "not_found"; mode: ContinuationMode | null; error: string | null; terminal: { terminal_id: string; host_generation: string } | null; session_confirmation: { state: "pending" | "unavailable" } | { state: "verified"; session_id: string } };
export const prepareContinuation = (request: ContinuationPrepare) => invoke<ContinuationPlan>("continuation_prepare", { request });
export const launchContinuation = (operation_id: string, plan: ContinuationPlan, mode: ContinuationMode) => invoke<ContinuationOperation>("continuation_launch", { request: { operation_id, plan_id: plan.plan_id, expected_revision: plan.revision, mode, context_share_confirmed: mode !== "blank" } });
export const queryContinuation = (operation_id: string) => invoke<ContinuationOperation>("continuation_operation", { request: { operation_id } });
export const discardContinuation = (plan: ContinuationPlan) => invoke("continuation_discard", { request: { plan_id: plan.plan_id, expected_revision: plan.revision } });
const TEXT_FALLBACK_REASONS = new Set([
  "native_continuation_unavailable", "history_attachments_unsupported", "history_compacted",
  "history_incomplete", "history_too_large", "target_config_unsupported", "native_import_unavailable",
]);
export const textFallbackAvailable = (reason: unknown): boolean => typeof reason === "string" && TEXT_FALLBACK_REASONS.has(reason);
export function continuationReason(reason: unknown): string {
  const key = typeof reason === "string" ? reason : "unclassified";
  return ({
    native_continuation_unavailable: t("此工具或配置目录不支持原生分支，可改用文字交接或空白新建。"),
    native_version_unavailable: t("工具信息读取失败或准备后发生变化，请重新准备。"),
    history_attachments_unsupported: t("历史包含图片或附件，暂时无法导入；可改用文字交接或空白新建。"),
    history_compacted: t("历史已经压缩或回退，无法完整导入；可改用文字交接或空白新建。"),
    history_incomplete: t("历史记录不完整或格式不受支持，无法完整导入；可改用文字交接或空白新建。"),
    history_too_large: t("历史超过 16 MiB 导入上限；可改用文字交接或空白新建。"),
    target_config_unsupported: t("目标配置含有暂不支持携带历史的高级设置或认证方式；可改用文字交接或空白新建。"),
    native_import_unavailable: t("原生工具未能完成上下文导入；请检查工具是否支持迁移，或选择交接说明或空白新建。"),
    model_config_changed: t("模型配置已更新，请刷新后重新选择。"),
    model_config_unavailable: t("模型配置已删除、与工具不匹配或文件不可用，请重新选择。"),
    CapacityExceeded: t("上下文准备容量不足，请关闭不用的窗口或稍后重新检查。"),
    source_busy: t("来源忙碌、等待审批或状态未知。请在原窗口完成后重新准备；不会自动停止任务。"),
    source_unverified: t("无法核验来源会话，请返回选择明确会话。"),
    source_changed: t("来源已变化，请重新准备并检查预览。"),
    config_changed: t("目标配置已变化，请重新选择并准备。"),
    config_unavailable: t("目标配置不可用，请修复或重新选择配置。"),
    auth_or_model_denied: t("目标授权或模型权限被拒绝，请先修复配置。"),
    history_incompatible: t("目标服务无法接受部分历史状态，请明确选择兼容方式。"),
    rate_or_capacity_limited: t("服务限额或容量不足，请等待，或明确选择另一保存配置。"),
    network_failed: t("网络请求失败，请检查连接后由原版工具重试。"),
    launch_preflight_failed: t("窗口准备失败，请检查目录、权限与终端环境后重新准备。"),
    outcome_unknown: t("操作结果未知，只能查询原操作，不会重新启动或发送。"),
    pending: t("操作仍在进行，请查询原操作。"),
  } as Record<string, string>)[key] ?? t("暂时无法确认原因，请核对原会话和操作状态后重新准备。");
}
export function boundedHandoff(text: string): string {
  let result = ""; let bytes = 0;
  for (const character of text) {
    const size = new TextEncoder().encode(character).length;
    if (bytes + size > 32 * 1024) break;
    result += character; bytes += size;
  }
  return result;
}
