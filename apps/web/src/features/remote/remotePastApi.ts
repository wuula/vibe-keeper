import type { ToolKind } from "../../lib/model";
import type { SessionLaunchConfig } from "../model-configs/modelConfigs";
import type { LaunchStatus } from "../projects/projects";
import { RemoteHttpError, remoteErrorMessage, remoteRequest, type RemoteHistoryPage } from "./remote";
import { translate as t } from "../../i18n";

/** ADR0581: a finished conversation in one of the four tools' own records on the computer. */
export type PastSession = { session_id: string; tool: ToolKind; title: string; working_directory: string; updated_at_ms: number; launch_config?: SessionLaunchConfig | null };
export type PastSessionList = { sessions: PastSession[]; next_cursor: string | null };
export type ResumeUnavailableReason = "directory_missing" | "tool_unavailable" | "workspace_untrusted" | "already_open" | "unconfirmed";
export type PastSessionRead = RemoteHistoryPage & { session: PastSession; resume_unavailable_reason?: ResumeUnavailableReason | null };
export type PastSessionQuery = { q?: string; directory?: string; before?: string };

/** Conversations shown per project before "还有 N 条". */
export const PAST_GROUP_PREVIEW = 3;

const path = (id: string, action = "") => `/v1/past-sessions/${encodeURIComponent(id)}${action}`;
export function pastSessionsUri(query: PastSessionQuery): string {
  const parameters = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) if (value) parameters.set(key, value);
  const text = parameters.toString();
  return `/v1/past-sessions${text ? `?${text}` : ""}`;
}
export const listPastSessions = (query: PastSessionQuery, signal?: AbortSignal): Promise<PastSessionList> => remoteRequest(pastSessionsUri(query), undefined, signal);
export const readPastSession = (id: string, signal?: AbortSignal): Promise<PastSessionRead> => remoteRequest(path(id), undefined, signal);
export const readEarlierPastMessages = (id: string, before: string): Promise<RemoteHistoryPage> => remoteRequest(`/v1/sessions/${encodeURIComponent(id)}/history?before=${encodeURIComponent(before)}`);
export const resumePastSession = (id: string, operationId: string): Promise<LaunchStatus> => remoteRequest(path(id, "/resume"), { operation_id: operationId });

/** A new page may repeat a conversation whose record changed meanwhile; the first one stays. */
export function appendPastSessions(shown: readonly PastSession[], next: readonly PastSession[]): PastSession[] {
  const known = new Set(shown.map((row) => row.session_id));
  return [...shown, ...next.filter((row) => !known.has(row.session_id))];
}

export function pastSessionError(reason: unknown): string {
  if (reason instanceof RemoteHttpError) {
    if (reason.code === "conversation_not_found") return t("电脑上已找不到这个对话，请返回后刷新。");
    if (reason.status === 404 || reason.status === 405) return t("电脑端版本较旧，请更新后再查看历史对话。");
    if (reason.status === 501) return t("这个对话的记录过大或格式不受支持，请在电脑上查看。");
  }
  return remoteErrorMessage(reason);
}

/** The Service refused before opening anything, so a new attempt is safe. */
export const resumeRefused = (reason: unknown): boolean => reason instanceof RemoteHttpError && reason.status !== 503 && (reason.status < 500 || reason.status === 501);

export function resumeUnavailableText(reason: ResumeUnavailableReason): string {
  return {
    directory_missing: t("原来的项目目录已不存在，只能查看。"),
    tool_unavailable: t("电脑上找不到这个 AI 工具，只能查看。"),
    workspace_untrusted: t("agy 还没有信任这个目录，请先在电脑上打开一次并确认信任。"),
    already_open: t("这个对话正在电脑上打开，请从会话列表进入。"),
    unconfirmed: t("无法确认这个对话是否已在电脑上打开，为避免重复打开，暂时只能查看。"),
  }[reason] ?? t("现在不能继续这个对话，请在电脑上处理。");
}

/** Which configuration the reopened conversation uses. */
export function resumeConfigText(session: PastSession): string {
  if (session.launch_config?.source === "saved") return t("将在电脑的内置终端中打开，使用模型配置“{name}”。", { name: session.launch_config.name });
  if (session.tool === "antigravity" || session.tool === "pi") return t("将在电脑的内置终端中打开。记录里没有当时的模型配置，会使用电脑默认配置。");
  return t("将在电脑的内置终端中打开，使用原来的配置。");
}
