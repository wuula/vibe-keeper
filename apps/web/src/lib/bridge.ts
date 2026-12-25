import { invoke } from "@tauri-apps/api/core";
import { browserPreview, type AppSnapshot, type NotificationChannelKind, type SessionSnapshot, type ConversationRead, type PairingCode, type PairingStatus, type RetrySettings, type WorkspacePreferences } from "./model";
import { translate as t } from "../i18n";


export const isTauri =
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export type ReleaseUpdateInfo = { currentVersion: string; repository: string | null; releasesUrl: string | null; automaticChecks: boolean; installable: boolean };
export type ReleaseUpdate = { version: string; tag: string; notes: string };
export type ReleaseUpdateResult = { status: "available" | "up_to_date" | "no_release"; release: ReleaseUpdate | null };

export function loadReleaseUpdateInfo(): Promise<ReleaseUpdateInfo> {
  requireNativeBridge();
  return invoke("release_update_info");
}

export function checkReleaseUpdate(): Promise<ReleaseUpdateResult> {
  requireNativeBridge();
  return invoke("release_update_check");
}

export function openReleasePage(tag: string | null = null): Promise<void> {
  requireNativeBridge();
  return invoke("release_update_open", { tag });
}

/** Resolves only on failure to restart; a successful update replaces and restarts the app. */
export function installRelease(tag: string): Promise<void> {
  requireNativeBridge();
  return invoke("release_update_install", { tag });
}

export async function loadSnapshot(): Promise<AppSnapshot> {
  if (!isTauri) {
    return browserPreview();
  }
  return invoke<AppSnapshot>("app_snapshot");
}

export async function loadSessionsSnapshot(): Promise<SessionSnapshot> {
  if (!isTauri) { const preview = browserPreview(); return { sessions: preview.sessions, lastUpdatedAtMs: preview.lastUpdatedAtMs }; }
  return invoke<SessionSnapshot>("app_sessions_snapshot");
}

export type TailscaleStatus = { installed: boolean; connected: boolean; ipv4?: string | null; detail: string };

export async function loadTailscaleStatus(): Promise<TailscaleStatus> {
  requireNativeBridge();
  return invoke<TailscaleStatus>("tailscale_status");
}

export async function openTailscale(): Promise<void> {
  requireNativeBridge();
  await invoke("tailscale_open");
}

export async function authorizeTailscaleHttps(): Promise<void> {
  requireNativeBridge();
  await invoke("tailscale_https_authorize");
}

export async function configureTailscaleAccess(enabled: boolean, revision: number, mode: "https" | "http" = "https"): Promise<void> {
  requireNativeBridge();
  await invoke("access_tailscale_configure", { enabled, revision, mode });
}

export async function saveWorkspacePreferences(preferences: WorkspacePreferences): Promise<WorkspacePreferences> {
  requireNativeBridge();
  const saved = await invoke<WorkspacePreferences | null>("workspace_preferences_save", { preferences });
  // Older Desktop builds acknowledge the Service write but return no body.
  return saved ?? { ...preferences, revision: preferences.revision + 1 };
}

export async function saveSystemNotifications(preferences: WorkspacePreferences): Promise<WorkspacePreferences> {
  requireNativeBridge();
  const saved = await invoke<WorkspacePreferences | null>("workspace_preferences_save", { preferences });
  if (!saved || typeof saved.system_notifications_enabled !== "boolean" || saved.system_notifications_enabled !== preferences.system_notifications_enabled) {
    throw new Error(t("系统通知设置未获确认，请更新桌面和 Service 后重试。"));
  }
  return saved;
}

export async function saveErrorNotifications(preferences: WorkspacePreferences): Promise<WorkspacePreferences> {
  requireNativeBridge();
  const saved = await invoke<WorkspacePreferences | null>("workspace_preferences_save", { preferences });
  if (!saved || typeof saved.system_error_notifications_enabled !== "boolean" || saved.system_error_notifications_enabled !== preferences.system_error_notifications_enabled) {
    throw new Error(t("错误通知设置未获确认，请更新桌面和 Service 后重试。"));
  }
  return saved;
}

export async function openNotificationSettings(): Promise<void> {
  requireNativeBridge();
  await invoke("notification_settings_open");
}

export async function openAccessibilitySettings(): Promise<void> {
  requireNativeBridge();
  await invoke("accessibility_settings_open");
}

export async function saveNotificationChannels(preferences: WorkspacePreferences): Promise<WorkspacePreferences> {
  requireNativeBridge();
  const saved = await invoke<WorkspacePreferences | null>("workspace_preferences_save", { preferences });
  const requested = preferences.notification_channels;
  if (!saved || !saved.notification_channels || JSON.stringify(saved.notification_channels) !== JSON.stringify(requested)) {
    throw new Error(t("消息通知通道设置未获确认，请更新桌面和 Service 后重试。"));
  }
  return saved;
}

export async function sendChannelTest(channel: NotificationChannelKind): Promise<void> {
  requireNativeBridge();
  await invoke("notification_channel_test", { channel });
}

const notificationStates = ["not_determined", "denied", "authorized", "provisional", "unknown", "unbundled", "system_settings"] as const;
export type NotificationPermission = {
  state: typeof notificationStates[number];
  alerts_enabled: boolean | null;
};

export async function loadNotificationPermission(request: boolean): Promise<NotificationPermission> {
  requireNativeBridge();
  const result = await invoke<NotificationPermission | null>("notification_permission", { request });
  if (!result || !notificationStates.includes(result.state) || (result.alerts_enabled !== null && typeof result.alerts_enabled !== "boolean")) {
    throw new Error(t("系统通知权限未获确认，请更新桌面后重新检查。"));
  }
  return result;
}

export async function sendTestNotification(): Promise<void> {
  requireNativeBridge();
  await invoke("notification_test");
}

function requireNativeBridge() {
  if (!isTauri) throw new Error(t("终端操作仅在 Desktop 中可用"));
}

export type ConversationProcessIdentity = { process_id: number; started_at: string };

export async function closeConversation(sessionId: string): Promise<void> {
  requireNativeBridge();
  await invoke("conversation_close", { sessionId });
}

export async function previewConversationTermination(sessionId: string): Promise<ConversationProcessIdentity> {
  requireNativeBridge();
  const result = await invoke<{ process: ConversationProcessIdentity }>("conversation_terminate_preview", { sessionId });
  return result.process;
}

export async function terminateConversation(sessionId: string, process: ConversationProcessIdentity): Promise<void> {
  requireNativeBridge();
  await invoke("conversation_terminate", { sessionId, process });
}

export async function reviewGuard(sessionId: string): Promise<void> {
  requireNativeBridge();
  await invoke("guard_review", { sessionId });
}

export async function configureGuard(
  sessionId: string,
  enabled: boolean,
  continuation?: string,
  settings: RetrySettings = { retryDelayMs: 1000, maxAttempts: 3 },
  managedTerminal?: { terminal_id: string; host_generation: string },
  context?: import("../features/workspace/api").UuidActionContext,
): Promise<void> {
  requireNativeBridge();
  if (context) {
    await invoke("uuid_guard_configure", { request: { context, request: {
      operation_id: crypto.randomUUID(), session_id: sessionId, enabled,
      managed_terminal: null, continuation: continuation ?? null,
      retry_delay_ms: settings.retryDelayMs, max_attempts: settings.maxAttempts, retry_policy: settings.retryPolicy ?? null,
    } } });
    return;
  }
  await invoke("guard_configure", {
    sessionId,
    enabled,
    managedTerminal: managedTerminal ?? null,
    continuation: continuation ?? null,
    retryDelayMs: settings.retryDelayMs,
    maxAttempts: settings.maxAttempts,
    retryPolicy: settings.retryPolicy ?? null,
  });
}

export async function configureAccess(enabled: boolean): Promise<void> {
  requireNativeBridge();
  await invoke("access_configure", { enabled });
}

export async function pairAccess(): Promise<PairingCode> {
  requireNativeBridge();
  return invoke<PairingCode>("access_pair");
}

export async function pairingStatus(pairingId: string): Promise<PairingStatus> {
  if (!isTauri) throw new Error("Native bridge unavailable");
  return invoke<PairingStatus>("access_pair_status", { pairingId });
}

export async function revokeAccess(deviceId: string, revision: number): Promise<void> {
  requireNativeBridge();
  await invoke("access_revoke", { deviceId, revision });
}

export async function readConversation(sessionId: string, target?: import("../features/workspace/api").UuidTarget): Promise<ConversationRead> {
  if (isTauri && target) return invoke<ConversationRead>("uuid_read", { target });
  if (!isTauri) return {
    conversation: { session_id: sessionId, status: "unknown", actions: { send: false, stop: false, fork: false, guard: false } },
    history: { truncated: false, messages: [
      { id: "preview-user", role: "user", text: t("检查一下当前任务的进展。") },
      { id: "preview-assistant", role: "assistant", text: browserPreview().sessions.find((session) => session.id === sessionId)?.preview ?? t("暂无记录") },
    ] },
  };
  return invoke<ConversationRead>("conversation_read", { sessionId });
}

export async function configureLanAccess(address: string): Promise<void> {
  requireNativeBridge();
  await invoke("access_lan_configure", { address });
}

export async function configureExternalAccess(origin: string | null, revision: number): Promise<void> {
  requireNativeBridge();
  await invoke("access_external_configure", { origin, revision });
}

/** ADR0385: the API token goes straight to the local Service, which keeps it in the credential store. */
export async function deployRelay(apiToken: string | null, customDomain: string | null, resetIdentity = false): Promise<void> {
  requireNativeBridge();
  await invoke("access_relay_deploy", { apiToken, customDomain, resetIdentity });
}

export async function configureRelay(enabled: boolean, revision: number): Promise<void> {
  requireNativeBridge();
  await invoke("access_relay_configure", { enabled, revision });
}

export type ClaudeIntegrationStatus = { home: string; revision: number; enabled: boolean; configuration: string; helper_available: boolean; error: string | null; managed_homes: string[] };
export async function loadClaudeIntegration(home: string | null): Promise<ClaudeIntegrationStatus> {
  requireNativeBridge(); return invoke("claude_integration_status", { home });
}
export async function configureClaudeIntegration(home: string, enabled: boolean, expectedRevision: number): Promise<ClaudeIntegrationStatus> {
  requireNativeBridge(); return invoke("claude_integration_configure", { home, enabled, expectedRevision });
}

/** ADR0392: the user-chosen global Vibe extension for pi started in external terminals. */
export type PiIntegrationState = "not_installed" | "installed" | "outdated" | "conflict" | "unavailable";
export type PiIntegrationError = "permission_denied" | "foreign_file" | "directory_unavailable" | "write_failed" | "helper_unavailable" | "tool_unavailable";
export type PiIntegrationStatus = { home: string | null; extension_path: string | null; manual_source: string | null; state: PiIntegrationState; unintegrated_processes: number | null; error: PiIntegrationError | null };
export async function loadPiIntegration(): Promise<PiIntegrationStatus> {
  requireNativeBridge(); return invoke("pi_integration_status");
}
export async function configurePiIntegration(enabled: boolean): Promise<PiIntegrationStatus> {
  requireNativeBridge(); return invoke("pi_integration_configure", { enabled });
}
/** ADR0402: the user-chosen global agy plugin for agy started outside Vibe Keeper. */
export type AgyIntegrationState = "not_installed" | "installed" | "outdated" | "conflict" | "unavailable";
export type AgyIntegrationError = "foreign_plugin" | "command_failed" | "helper_unavailable" | "tool_unavailable" | "unsupported";
export type AgyIntegrationStatus = { plugin_path: string | null; manual_source: string | null; state: AgyIntegrationState; unintegrated_processes?: number | null; error: AgyIntegrationError | null };
export async function loadAgyIntegration(): Promise<AgyIntegrationStatus> {
  requireNativeBridge(); return invoke("agy_integration_status");
}
export async function configureAgyIntegration(enabled: boolean): Promise<AgyIntegrationStatus> {
  requireNativeBridge(); return invoke("agy_integration_configure", { enabled });
}

/** ADR0358: Codex `[tui].terminal_title` thread-id item for title-based source detection. */
export type CodexTitleConfigStatus = { state: "configured" | "missing" | "unavailable"; revision: string; path: string };
export async function loadCodexTitleConfig(): Promise<CodexTitleConfigStatus> {
  requireNativeBridge(); return invoke("codex_title_config_status");
}
export async function enableCodexTitleConfig(expectedRevision: string): Promise<CodexTitleConfigStatus> {
  requireNativeBridge(); return invoke("codex_title_config_enable", { expectedRevision });
}
