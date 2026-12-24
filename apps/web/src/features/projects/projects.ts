import type { ToolKind } from "../../lib/model";
import { invoke } from "@tauri-apps/api/core";
import { RemoteHttpError, remoteRequest, remoteErrorMessage } from "../remote/remote";
import type { ModelConfigSummary } from "../model-configs/modelConfigs";
import { translate as t } from "../../i18n";
import type { WorkspaceTarget } from "../workspace/api";


export type LaunchWorkspaceRoot = { root_id: string; name: string; path: string; available: boolean };
export type ProjectList = {
  recent_only?: boolean;
  revision: number;
  projects: { project: { project_id: string; name: string; path: string }; available: boolean }[];
  workspace_roots?: LaunchWorkspaceRoot[];
  tools: { tool: ToolKind; available: boolean; install_command?: string | null }[];
  model_configs?: ModelConfigSummary[];
};
export type LaunchRequest = { operation_id: string; tool: ToolKind; model_config?: { config_id: string; revision: number }; config_source?: WorkspaceTarget } & (
  | { project_id: string; workspace_root_id?: never; directory?: never }
  | { workspace_root_id: string; project_id?: never; directory?: never }
  | { directory: string; project_id?: never; workspace_root_id?: never }
);
export type LaunchStatus = {
  operation_id: string;
  state: "pending" | "opened" | "failed" | "outcome_unknown" | "not_found";
  error: string | null;
  terminal_id?: string | null;
  session_id?: string | null;
};
export type CreatedRemoteLaunch = {
  operationId: string;
  directory: string;
  name: string;
  tool: ToolKind;
  terminalId?: string;
  sessionId?: string;
};
export const listProjects = (remote: boolean): Promise<ProjectList> => remote ? remoteRequest("/v1/projects") : invoke("project_list");
// ADR0532: only the phone launches through these; the computer opens a built-in terminal.
export const launchSession = (request: LaunchRequest): Promise<LaunchStatus> => remoteRequest("/v1/sessions", request);
export type ShellLaunchRequest = { operation_id: string; directory: string };
export const launchStatus = (operationId: string): Promise<LaunchStatus> => remoteRequest(`/v1/session-launches/${encodeURIComponent(operationId)}`);
export function projectError(error: unknown): string {
  if (typeof error === "string") return error;
  if (error instanceof RemoteHttpError && [404, 405, 501].includes(error.status)) return t("当前服务不支持新建会话，请在电脑更新客户端。");
  return remoteErrorMessage(error);
}
export function launchMessage(status: LaunchStatus): string {
  if (status.state === "opened") return t("已在电脑的内置终端打开，会话就绪后会出现在列表中。首次登录或项目信任请在电脑完成。");
  if (status.state === "pending") return t("服务正在打开终端，请稍后查询结果。");
  if (status.state === "not_found") return t("尚无可查询的启动记录，不能据此确认未打开终端；请核对电脑，不会自动重试。");
  if (status.state === "outcome_unknown") return t("终端启动结果未确认，请核对电脑或查询结果；不会自动再次打开。");
  return ({ model_routing_unavailable: t("此工具或平台尚未通过模型路由验证，请使用普通会话。"), capacity_exceeded: t("已达到 64 个内置终端上限，请关闭一个终端后重试。"), model_config_unavailable: t("模型配置已删除、与工具不匹配或文件不可用，请重新选择。"), model_config_changed: t("模型配置已更新，请刷新后重新选择。"), project_unavailable: t("工作空间或最近目录已移除或不可用，请刷新目录列表。"), tool_unavailable: t("AI 工具或配置目录不可用，请在电脑检查后重试。"), launch_failed: t("终端未能启动，请检查电脑环境后重试。") } as Record<string, string>)[status.error ?? ""] ?? t("终端未能启动，请检查电脑后重试。");
}
