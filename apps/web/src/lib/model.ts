import type { ConversationSource } from "../features/sessions/conversationSources";
import type { SessionConfigBinding, SessionConfigFileState, SessionLaunchConfig } from "../features/model-configs/modelConfigs";
import { translate as t } from "../i18n";
import type { LocalePreference } from "../i18n/locale";

export type Platform = "macos" | "windows";
export type ConnectionState = "connected" | "degraded" | "disconnected";
export type ToolKind = "codex" | "claude" | "antigravity" | "pi";
/** Tools with native session discovery, Hooks, guards, model configs and continuation. */
export type NativeToolKind = "codex" | "claude";
/** Every tool the new-session form can start, in display order (ADR0387). */
export const LAUNCH_TOOLS: readonly ToolKind[] = ["codex", "claude", "antigravity", "pi"];
/** ADR0387/ADR0388: Antigravity CLI and pi only launch with their native configuration for now. */
export const isNativeTool = (tool: ToolKind | null | undefined): tool is NativeToolKind => tool === "codex" || tool === "claude";
/** ADR0391: tools that can be a context-handoff source or target (pi forks natively only to pi). */
/** ADR0391/ADR0403: pi and Antigravity CLI join context handoff (agy as text handoff only). */
export const isContinuationTool = (tool: ToolKind | null | undefined): boolean => isNativeTool(tool) || tool === "pi" || tool === "antigravity";
export type SessionStatus = "working" | "idle" | "failed" | "completed" | "closed" | "unknown";

export function conversationStatus(status: string): SessionStatus {
  if (status === "in_progress") return "working";
  return status === "idle" || status === "failed" || status === "completed" || status === "closed" ? status : "unknown";
}

/** ADR0551 (refines ADR0423): catalog rows only show an in-progress reply indicator; finished replies stay quiet and stale data shows none. */
export type CatalogReplyStatus = "working";
export function catalogReplyStatus(status: SessionStatus | undefined, stale: boolean): CatalogReplyStatus | null {
  return !stale && status === "working" ? "working" : null;
}

/** An unread event from an earlier reply does not prove that the current turn has finished. */
export function showCompletionIndicator(status: string, unread: boolean, stale = false): boolean {
  return status === "completed" && unread && !stale;
}

export type Capability = {
  id: string;
  available: boolean;
  reason?: string;
  detail?: string;
};

export type GuardRuleTrigger = {
  at_ms: number;
  outcome: "scheduled" | "stopped" | "no_match" | "attempts_exhausted";
  rule_kind?: "enter" | "stop";
  rule_id?: string;
  rule_pattern?: string;
  attempt: number;
  due_at_ms?: number;
};

/** Mirrors protocol `ConversationSendUnavailableReason`. */
export type ConversationSendUnavailableReason = "hook_not_ready" | "identity_unverified" | "tool_unavailable" | "native_input_unavailable" | "session_busy" | "external_integration_disabled" | "external_terminal" | "workspace_untrusted";

export type SessionSummary = {
  notStarted?: boolean;
  embeddedTerminal?: boolean;
  stale?: boolean;
  id: string;
  tool: ToolKind;
  name: string;
  project: string;
  launchConfig?: SessionLaunchConfig | null;
  configFileState?: SessionConfigFileState | null;
  sessionConfig?: SessionConfigBinding | null;
  status: SessionStatus;
  guardEnabled: boolean;
  guardAttempt: number;
  updatedLabel: string;
  preview: string;
  canSend?: boolean;
  canGuard?: boolean;
  actions?: { send: boolean; stop: boolean; fork: boolean; guard: boolean; send_unavailable_reason?: ConversationSendUnavailableReason };
  guardState?: "armed" | "waiting" | "awaiting_result" | "paused" | null;
  guardPauseReason?: "target_missing" | "platform_unavailable" | "outcome_unknown" | "attempts_exhausted" | "stop_rule_matched" | "no_retry_rule" | null;
  guardRetryPolicy?: GuardRetryPolicy;
  guardTriggerLog?: GuardRuleTrigger[];
  nativeTurnId?: string;
};

export type SessionSnapshot = { sources?: ConversationSource[]; sessions: SessionSummary[]; lastUpdatedAtMs?: number | null; discoveryDurationMs?: number; readDurationMs?: number };

export type TerminalSummary = {
  id: string;
  hostGeneration: string;
  name: string;
  directory: string;
  command: string;
  connected: boolean;
  favorite: boolean;
  output: string[];
  outputGap: boolean;
  state: "creating" | "running" | "ended" | "unknown";
};

export type PairedDevice = {
  id: string;
  name: string;
  lastSeenLabel: string;
  state: "active" | "expired" | "revoked";
  revision?: number;
};

export type TailscaleMode = "https" | "http";
export type TailscaleAccessStatus = {
  state: "disabled" | "migration_required" | "starting" | "authorization_required" | "ready" | "conflict" | "unavailable";
  message: string;
  authorization_url?: string;
};

export type AppSnapshot = {
  preferences?: WorkspacePreferences | null;
  protocol: number;
  platform: Platform;
  version: string;
  connection: ConnectionState;
  connectionDetail: string;
  capabilities: Capability[];
  sessions: SessionSummary[];
  terminals: TerminalSummary[];
  remoteEnabled: boolean;
  remoteLanUrl?: string;
  remoteTailscaleUrl?: string;
  remoteTailscaleEnabled?: boolean;
  remoteTailscaleMode?: TailscaleMode | null;
  remoteTailscaleStatus?: TailscaleAccessStatus | null;
  remoteTailscaleHttps?: TailscaleAccessStatus;
  remoteScope?: "loopback" | "local_network";
  remoteNetwork?: { addresses: string[] } | null;
  remoteCertificate?: { sha256: string; not_after_ms: number } | null;
  remoteError?: boolean;
  remoteRevision?: number;
  remoteExternalOrigin?: string;
  remoteExternalUpstream?: string;
  /** ADR0385 user-owned Cloudflare relay; absent from older Services. */
  remoteRelay?: RelayStatus;
  remoteAddress?: string;
  devices: PairedDevice[];
  lastUpdatedAtMs?: number | null;
};

export function capability(
  snapshot: AppSnapshot,
  id: string,
): Capability | undefined {
  return snapshot.capabilities.find((entry) => entry.id === id);
}

export function browserPreview(): AppSnapshot {
  return {
    preferences: { revision: 0, retry_delay_ms: 1000, max_attempts: 3, guard_continuations: {}, enhanced_guard_enabled: false, system_notifications_enabled: false, error_notifications_enabled: true, system_error_notifications_enabled: true, notification_channels: emptyNotificationChannels(), session_names: {}, terminal_names: {}, favorite_terminals: ["terminal-preview-main"], guard_rules: [], guard_exclusions: [], exit_strategy: "keep_running", locale: "auto", appearance: "auto" },
    protocol: 1,
    platform: "macos",
    version: "0.1.0-preview",
    connection: "connected",
    connectionDetail: t("本机服务运行正常"),
    capabilities: [
      { id: "terminal.managed", available: true },
      { id: "terminal.shared_input_v1", available: true },
      { id: "terminal.history_v1", available: true },
      { id: "window.discovery", available: true },
      { id: "window.focus", available: true },
      {
        id: "window.text_input",
        available: true,
        detail: t("仅可唯一确认输入目标的终端窗口"),
      },
      { id: "conversation.native_history_v1", available: true },
      { id: "conversation.stop_v1", available: true },
      { id: "conversation.close_v1", available: true },
      { id: "conversation.terminate_v1", available: true },
      { id: "conversation.fork_v1", available: true },
      {
        id: "remote.access_v1",
        available: false,
        reason: "policy_disabled",
        detail: t("远程访问尚未开启"),
      },
    ],
    sessions: [
      {
        id: "codex:preview:atlas",
        tool: "codex",
        name: t("Vibe Keeper · Windows 版本"),
        project: "~/Projects/vibe-keeper",
        status: "working",
        guardEnabled: true,
        guardState: "armed",
        guardAttempt: 0,
        updatedLabel: "2026-10-09T05:30:00Z",
        preview: t("正在验证窗口身份与跨平台契约…"),
      },
      {
        id: "claude:preview:design",
        tool: "claude",
        name: t("产品界面梳理"),
        project: "~/Projects/product-notes",
        status: "idle",
        guardEnabled: true,
        guardState: "armed",
        guardAttempt: 0,
        updatedLabel: "2026-10-09T05:22:00Z",
        preview: t("已完成信息架构，等待下一条消息。"),
      },
      {
        id: "codex:preview:ide",
        tool: "codex",
        name: t("VS Code · API 重构"),
        project: "~/Projects/api-service",
        status: "unknown",
        guardEnabled: false,
        guardAttempt: 0,
        updatedLabel: "2026-10-09T05:06:00Z",
        preview: t("已发现 IDE 窗口；输入目标无法唯一确认。"),
      },
      {
        id: "claude:preview:unadapted-terminal",
        tool: "claude",
        name: t("WezTerm · 未适配终端"),
        project: "~/Projects/terminal-lab",
        status: "unknown",
        guardEnabled: false,
        guardAttempt: 0,
        updatedLabel: "2026-10-09T04:59:00Z",
        preview: t("窗口已识别并保留在列表中；控制适配尚不可用。"),
      },
    ],
    terminals: [
      {
        id: "terminal-preview-main",
        hostGeneration: "00000000-0000-4000-8000-000000000001",
        name: "vibe-keeper / zsh",
        directory: "~/Projects/vibe-keeper",
        command: "codex",
        connected: true,
        favorite: true,
        output: [
          "$ cargo test --workspace",
          "running 52 tests",
          "test result: ok. 52 passed; 0 failed",
          "$ _",
        ],
        outputGap: false,
        state: "running",
      },
      {
        id: "terminal-preview-docs",
        hostGeneration: "00000000-0000-4000-8000-000000000002",
        name: "product-notes / zsh",
        directory: "~/Projects/product-notes",
        command: "claude",
        connected: true,
        favorite: false,
        output: ["$ claude", "Ready for your next prompt.", "> _"],
        outputGap: false,
        state: "running",
      },
    ],
    remoteEnabled: false,
    devices: [
      {
        id: "device-preview-iphone",
        name: "iPhone 15 Pro",
        lastSeenLabel: t("2 天前"),
        state: "expired",
      },
    ],
    lastUpdatedAtMs: Date.now(),
  };
}

export type ConversationRead = {
  /** Bounded native error for the current failed turn; ordinary transcript text never populates it. */
  error_detail?: string;
  record_too_large?: boolean;
  conversation: {
    not_started?: boolean;
    session_id: string;
    status: string;
    actions: { send: boolean; stop: boolean; fork: boolean; guard: boolean };
    native_turn_id?: string;
  };
  history?: {
    messages: { id: string; role: "user" | "assistant"; text: string; native_turn_id?: string; recorded_at?: string }[];
    diagnostics?: { id: string; kind: "error"; text: string; native_turn_id?: string; recorded_at?: string; after_message_id?: string }[];
    truncated: boolean;
  };
};

export type PairingCode = { code: string; expires_in_seconds: number; pairing_id?: string };
export type PairingStatus = { pairing_id: string; state: "waiting" | "paired" | "expired" | "exhausted" | "unavailable"; device_id?: string; device_name?: string };
export type GuardRetrySchedule = { kind: "interval"; min_ms: number; max_ms: number } | { kind: "at"; at_ms: number };
export type GuardRetryPolicy = {
  enter: { id: string; pattern: string; schedule: GuardRetrySchedule; max_attempts: number | null }[];
  stop: { id: string; pattern: string }[];
};
export const defaultGuardRetryPolicy = (): GuardRetryPolicy => ({ enter: [{ id: "default", pattern: "*", schedule: { kind: "interval", min_ms: 1000, max_ms: 1000 }, max_attempts: null }], stop: [] });
export type RetrySettings = { retryDelayMs: number; maxAttempts: number; retryPolicy?: GuardRetryPolicy };
export type GuardRule = { id: string; pattern: string; excluded?: boolean; retry_delay_ms?: number; max_attempts?: number };
export type RelayState = "off" | "connecting" | "connected" | "unauthorized" | "offline";
/** `url` carries `#vk1.<desktop public key>`; the fragment pins the computer and never reaches a server. */
export type RelayStatus = { enabled: boolean; state: RelayState; host?: string; url?: string; custom_domain?: string; has_api_token: boolean };
/** ADR0385 added Discord, Slack, Telegram and ntfy next to DingTalk and WeCom. */
export const NOTIFICATION_CHANNEL_KINDS = ["dingtalk", "wecom", "discord", "slack", "telegram", "ntfy", "web_push"] as const;
export type NotificationChannelKind = typeof NOTIFICATION_CHANNEL_KINDS[number];
/** `secret`: DingTalk signing key, Telegram bot token or ntfy access token; `target`: Telegram chat id or ntfy topic. */
export type WebhookChannel = { enabled: boolean; error_notifications_enabled: boolean; webhook_url: string; secret: string; target: string };
export type NotificationChannels = Record<NotificationChannelKind, WebhookChannel>;
const emptyChannel = (): WebhookChannel => ({ enabled: false, error_notifications_enabled: true, webhook_url: "", secret: "", target: "" });
export const emptyNotificationChannels = (): NotificationChannels =>
  Object.fromEntries(NOTIFICATION_CHANNEL_KINDS.map((kind) => [kind, emptyChannel()])) as NotificationChannels;
export const notificationChannels = (preferences?: WorkspacePreferences | null): NotificationChannels =>
  Object.fromEntries(NOTIFICATION_CHANNEL_KINDS.map((kind) => {
    const stored = preferences?.notification_channels?.[kind];
    return [kind, {
      ...emptyChannel(),
      ...stored,
      error_notifications_enabled: stored?.error_notifications_enabled ?? preferences?.error_notifications_enabled ?? true,
    }];
  })) as NotificationChannels;
export const systemErrorNotificationsEnabled = (preferences?: WorkspacePreferences | null): boolean =>
  preferences?.system_error_notifications_enabled ?? preferences?.error_notifications_enabled ?? true;
export const MAX_WEBHOOK_URL_LEN = 2048;
export const MAX_WEBHOOK_SECRET_LEN = 256;
const CONTROL = /[\u0000-\u001f\u007f]/;
const SAFE_SEGMENT = /^[A-Za-z0-9_-]+$/;
const channelTargets: Record<"dingtalk" | "wecom", { host: string; path: string; param: string }> = {
  dingtalk: { host: "oapi.dingtalk.com", path: "/robot/send", param: "access_token" },
  wecom: { host: "qyapi.weixin.qq.com", path: "/cgi-bin/webhook/send", param: "key" },
};
function validPathWebhook(value: string, hosts: string[], prefix: string, segments: number): boolean {
  if (!value || value.length > MAX_WEBHOOK_URL_LEN || value.trim() !== value || !value.startsWith("https://")) return false;
  const rest = value.slice("https://".length);
  const slash = rest.indexOf("/");
  if (slash < 0 || !hosts.includes(rest.slice(0, slash))) return false;
  const path = rest.slice(slash);
  if (!path.startsWith(prefix)) return false;
  const parts = path.slice(prefix.length).split("/");
  return parts.length === segments && parts.every((part) => SAFE_SEGMENT.test(part));
}
function validHttpsOrigin(value: string): boolean {
  if (!value || value.length > 512 || value.trim() !== value || !value.startsWith("https://")) return false;
  const [host, port, extra] = value.slice("https://".length).split(":");
  if (extra !== undefined || !host || host.length > 253 || !host.includes(".")) return false;
  if (!host.split(".").every((label) => /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/.test(label))) return false;
  return port === undefined || (/^\d{1,5}$/.test(port) && Number(port) > 0 && Number(port) <= 65535);
}
/** Mirrors `NotificationChannelKind::valid_webhook_url` in the protocol crate. */
export function validChannelUrl(kind: NotificationChannelKind, value: string): boolean {
  if (kind === "telegram" || kind === "web_push") return value === "";
  if (kind === "ntfy") return validHttpsOrigin(value);
  if (kind === "discord") return validPathWebhook(value, ["discord.com", "discordapp.com"], "/api/webhooks/", 2);
  if (kind === "slack") return validPathWebhook(value, ["hooks.slack.com"], "/services/", 3);
  if (!value || value.length > MAX_WEBHOOK_URL_LEN || value.trim() !== value) return false;
  const target = channelTargets[kind];
  const prefix = `https://${target.host}${target.path}?${target.param}=`;
  if (!value.startsWith(prefix)) return false;
  const token = value.slice(prefix.length);
  return token.length > 0 && !/[&#?=\s]/.test(token) && !CONTROL.test(token);
}
/** Mirrors `valid_webhook_secret`: bounded text, a Telegram bot token, or a whitespace-free ntfy token. */
export function validChannelSecret(value: string, kind: NotificationChannelKind = "dingtalk"): boolean {
  if (value.length > MAX_WEBHOOK_SECRET_LEN || CONTROL.test(value)) return false;
  if (kind === "telegram") return /^\d{5,16}:[A-Za-z0-9_-]{30,64}$/.test(value);
  if (kind === "ntfy") return !/\s/.test(value);
  if (kind === "web_push") return value === "";
  return true;
}
/** Mirrors `valid_target`: Telegram chat id or @channel, ntfy topic, empty for other channels. */
export function validChannelTarget(kind: NotificationChannelKind, value: string): boolean {
  if (kind === "telegram") return /^-?\d{1,20}$/.test(value) || /^@[A-Za-z][A-Za-z0-9_]{4,31}$/.test(value);
  if (kind === "ntfy") return /^[A-Za-z0-9_-]{1,64}$/.test(value);
  return value === "";
}
/** An enabled channel is deliverable only when every provider field is valid. */
export const channelDeliverable = (kind: NotificationChannelKind, channel: WebhookChannel): boolean =>
  validChannelUrl(kind, channel.webhook_url) && validChannelSecret(channel.secret, kind) && validChannelTarget(kind, channel.target);
export type WorkspacePreferences = {
  revision: number;
  retry_delay_ms: number;
  max_attempts: number;
  guard_continuations: Record<string, string>;
  enhanced_guard_enabled: boolean;
  system_notifications_enabled?: boolean;
  /** Compatibility fallback used only when a per-channel failed-reply filter is absent. */
  error_notifications_enabled?: boolean;
  system_error_notifications_enabled?: boolean;
  notification_channels?: NotificationChannels;
  session_names: Record<string, string>;
  terminal_names: Record<string, string>;
  favorite_terminals: string[];
  guard_rules: GuardRule[];
  guard_exclusions: string[];
  exit_strategy: "keep_running" | "stop_guards" | "stop_all";
  /** Interface language; older services omit it and follow the system language. */
  locale?: LocalePreference;
  /** Retired appearance choice (ADR0362); kept for wire compatibility, ignored since ADR0497 (light only). */
  appearance?: "auto" | "dark" | "light";
};
