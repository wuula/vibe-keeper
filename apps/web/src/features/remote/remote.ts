import { RelayError, type RelayTransport } from "./relayTransport";
import type { ConversationSource } from "../sessions/conversationSources";
import type { ConversationSendUnavailableReason, ToolKind } from "../../lib/model";
import type { SessionConfigBinding, SessionConfigFileState, SessionLaunchConfig } from "../model-configs/modelConfigs";
import { translate as t } from "../../i18n";

export type RemoteSessionStatus = "idle" | "in_progress" | "failed" | "completed" | "closed" | "unknown";
export type RemoteSessionActions = { send: boolean; stop: boolean; fork: boolean; guard: boolean; send_unavailable_reason?: ConversationSendUnavailableReason };
export type RemoteSession = {
  completion_pending?: boolean;
  not_started?: boolean;
  embedded_terminal?: boolean;
  guard_enabled?: boolean;
  display_name?: string;
  latest_message_id?: string;
  stale?: boolean;
  session_id: string;
  tool: ToolKind;
  working_directory: string;
  launch_config?: SessionLaunchConfig | null;
  config_file_state?: SessionConfigFileState | null;
  session_config?: SessionConfigBinding | null;
  created_at?: string;
  updated_at?: string;
  preview: string;
  status: RemoteSessionStatus;
  actions: RemoteSessionActions;
  native_turn_id?: string;
};
export type RemoteSessionList = { conversations: RemoteSession[]; sources?: ConversationSource[] };
export type RemoteSessionHistory = {
  messages: { id: string; role: "user" | "assistant"; text: string; native_turn_id?: string; recorded_at?: string }[];
  diagnostics?: { id: string; kind: "error"; text: string; native_turn_id?: string; recorded_at?: string; after_message_id?: string }[];
  truncated: boolean;
};
/** ADR0491 `GET /v1/files?path=` response; ADR0504 adds `video`. */
export type RemoteFileView = { name: string; size: number; kind: "image" | "video" | "text" | "binary" | "too_large" | "unavailable"; mime?: string; data?: string; text?: string; truncated?: boolean };
/** ADR0504 `POST /v1/files/locate` response: the first candidate that exists. */
export type RemoteFileLocation = { path?: string };
/** ADR0504 `GET /v1/files/chunk` response: ≤2 MiB of a video, base64. */
export type RemoteFileChunk = { size: number; offset: number; data: string };
export type RemoteHistoryPage = { history: RemoteSessionHistory; next_cursor: string | null; source_truncated: boolean };
export type RemoteSessionRead = { image_send?: boolean; next_cursor?: string | null; source_truncated?: boolean; error_detail?: string; record_too_large?: boolean; conversation: RemoteSession; history?: RemoteSessionHistory };
/// The remote page is served from a web bundle embedded in the Service, so a tab that stays open
/// keeps running the build it loaded. Checking the served entry module tells the page whether it
/// is outdated instead of silently keeping the previous behaviour.
export const BUNDLE_CHECK_INTERVAL_MS = 30_000;
/** Returns the module script a Vite document loads; its path identifies the served build. */
export function entryScriptPath(html: string): string | null {
  for (const tag of html.match(/<script\b[^>]*>/gi) ?? []) {
    if (!/\btype="module"/i.test(tag)) continue;
    const src = /\bsrc="([^"]*)"/i.exec(tag)?.[1];
    if (src) return src;
  }
  return null;
}
export function remoteOperationId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}
export class RemoteHttpError extends Error { constructor(public status: number, public code?: string) { super(t("远程请求未完成")); } }
export class RemoteTimeoutError extends Error {
  constructor(public mutation: boolean) { super(mutation ? t("操作结果未确认") : t("读取超时")); }
}
export async function remoteDeadline<T>(work: (signal: AbortSignal) => Promise<T>, mutation = false, signal?: AbortSignal): Promise<T> {
  const controller = new AbortController();
  let timedOut = false;
  const cancel = () => controller.abort(signal?.reason);
  signal?.addEventListener("abort", cancel, { once: true });
  if (signal?.aborted) cancel();
  const timer = setTimeout(() => { timedOut = true; controller.abort(); }, mutation ? 35_000 : 20_000);
  try { return await work(controller.signal); }
  catch (reason) { if (timedOut) throw new RemoteTimeoutError(mutation); throw reason; }
  finally { clearTimeout(timer); signal?.removeEventListener("abort", cancel); }
}
let relay: RelayTransport | null = null;
/** ADR0385: in relay mode every `/v1/*` request travels sealed through the user's Cloudflare relay. */
export function setRelayTransport(transport: RelayTransport | null): void { relay = transport; }
export const relayMode = (): boolean => relay !== null;

function errorCode(text: string): string | undefined {
  try {
    const value: unknown = JSON.parse(text);
    return value && typeof value === "object" && "error" in value && value.error && typeof value.error === "object" && "code" in value.error && typeof value.error.code === "string" && /^[a-z_]{1,64}$/.test(value.error.code) ? value.error.code : undefined;
  } catch { return undefined; }
}

export function remoteRequest<T>(path: string, body?: object, signal?: AbortSignal, observed?: (headers: Headers) => void): Promise<T> {
  return remoteDeadline(async (requestSignal) => {
    if (relay) {
      const response = await relay.request(body ? "POST" : "GET", path, body ? JSON.stringify(body) : undefined, body ? "application/json" : undefined, requestSignal);
      if (response.status < 200 || response.status >= 300) throw new RemoteHttpError(response.status, errorCode(response.body));
      const value = response.status === 204 || !response.body ? undefined as T : JSON.parse(response.body) as T;
      observed?.(new Headers(response.headers));
      return value;
    }
    const response = await fetch(path, { method: body ? "POST" : "GET", credentials: "same-origin", cache: "no-store", headers: body ? { "Content-Type": "application/json" } : {}, body: body ? JSON.stringify(body) : undefined, signal: requestSignal });
    if (!response.ok) {
      const value: unknown = await response.json().catch(() => null);
      const code = value && typeof value === "object" && "error" in value && value.error && typeof value.error === "object" && "code" in value.error && typeof value.error.code === "string" && /^[a-z_]{1,64}$/.test(value.error.code) ? value.error.code : undefined;
      throw new RemoteHttpError(response.status, code);
    }
    const value = response.status === 204 ? undefined as T : await response.json() as T;
    observed?.(response.headers);
    return value;
  }, body !== undefined, signal);
}

export function remoteErrorMessage(reason: unknown): string {
  if (reason instanceof RelayError) {
    if (reason.code === "desktop_offline") return t("电脑未连接中继：请确认电脑已开机、未休眠且 Vibe Keeper 正在运行。连接失败也可能是网络环境原因。");
    if (reason.code === "identity_mismatch") return t("这台电脑的中继身份已重置，请在电脑上重新复制中继地址并在手机打开。");
    if (reason.code === "relay_busy") return t("中继连接过多，请稍后重试。");
    return t("与中继的连接已中断，已保留当前内容；可能是网络环境原因，正在重试。");
  }
  if (reason instanceof RemoteTimeoutError) return reason.mutation ? t("操作结果未确认，请核对会话；不会自动重发。") : t("读取超时，已保留当前内容，正在重试。");
  if (reason instanceof RemoteHttpError) {
    if (reason.status === 401) return t("设备认证已失效，请重新配对。");
    if (reason.code === "conversation_outcome_unknown") return t("操作结果未确认，请核对会话；不会自动重发。");
    if (reason.code === "conversation_not_found") return t("会话当前不可用，请刷新会话列表。");
    if (reason.code === "conversation_stale_request") return t("当前回合已改变，请刷新后再操作。");
    if (reason.code === "conversation_capability_unavailable") return t("当前会话暂不支持此操作，请在电脑端处理。");
    if (reason.status === 403) return t("当前设备无权执行此操作，请重新配对。");
    if (reason.status === 409) return t("会话状态已改变，请同步后再操作。");
    if (reason.status === 429) return t("请求过于频繁，请稍后重试。");
    if (reason.status === 503) return t("会话服务暂时不可用，已保留当前内容，正在重试。");
    if (reason.status === 400) return t("请求未被接受，请检查输入后重试。");
  }
  return t("连接暂时中断，已保留当前内容；请检查网络。");
}

export type SendStatus = { operation_id: string; state: "pending" | "succeeded" | "failed" | "outcome_unknown" | "not_found"; native_action_id?: string; session_id?: string };
export const sendStatusLabel = (state: SendStatus["state"]): string => ({ pending: t("服务仍在处理，请稍后再查询。"), succeeded: t("消息已确认发送。"), failed: t("服务已确认本次操作失败。"), outcome_unknown: t("服务仍无法确认发送结果，请核对会话。"), not_found: t("没有可查询记录，不能据此判断消息未发送。") })[state];
