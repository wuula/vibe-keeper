import { useEffect, useRef, useState } from "react";
import { Notice } from "../../components/ui";
import { translate as t } from "../../i18n";
import { configureClaudeIntegration, isTauri, loadClaudeIntegration } from "../../lib/bridge";
import type { ConversationSendUnavailableReason } from "../../lib/model";

/** The Service names this only for a live external Claude that external integration would fix (ADR0381). */
export const EXTERNAL_INTEGRATION_DISABLED: ConversationSendUnavailableReason = "external_integration_disabled";

export function isExternalUnintegrated(session: { tool?: string; actions?: { send_unavailable_reason?: ConversationSendUnavailableReason } } | null | undefined): boolean {
  return session?.tool === "claude" && session.actions?.send_unavailable_reason === EXTERNAL_INTEGRATION_DISABLED;
}

const DISMISSED_KEY = "vibe-keeper.external-claude-hint.dismissed";

export function externalHintDismissed(): boolean {
  try { return globalThis.localStorage?.getItem(DISMISSED_KEY) === "1"; } catch { return false; }
}

function dismissExternalHint(): boolean {
  try { globalThis.localStorage?.setItem(DISMISSED_KEY, "1"); return true; } catch { return false; }
}

type Phase = "idle" | "confirming" | "saving" | "enabled" | "failed";

/** Explains why an external Claude is read-only and, on the desktop, enables integration in place. */
export function ExternalIntegrationNotice({ remote = false, onEnabled }: { remote?: boolean; onEnabled?: () => void }) {
  const [phase, setPhase] = useState<Phase>("idle");
  const mounted = useRef(true);
  useEffect(() => () => { mounted.current = false; }, []);

  if (remote || !isTauri) {
    return <Notice tone="warning">{t("这个 Claude 在电脑的外部终端启动，尚未接入 Vibe Keeper，目前只能查看记录。请在电脑上的 Vibe Keeper 中开启外部终端接入，再在该终端重新打开会话。")}</Notice>;
  }
  if (phase === "enabled") {
    return <Notice>{t("已开启外部终端接入。请在该终端退出 Claude（/exit），再用 claude --resume 打开这个会话，即可完整使用。")}</Notice>;
  }

  const enable = async () => {
    setPhase("saving");
    try {
      const status = await loadClaudeIntegration(null);
      const next = status.enabled ? status : await configureClaudeIntegration(status.home, true, status.revision);
      if (!next.enabled || next.error) throw new Error("integration not confirmed");
      if (!mounted.current) return;
      setPhase("enabled");
      onEnabled?.();
    } catch {
      if (mounted.current) setPhase("failed");
    }
  };

  return <Notice tone="warning">
    <span>{t("这个 Claude 在外部终端启动，尚未接入 Vibe Keeper，所以无法使用失败续接、定时消息和远程发送。")}</span>
    {phase === "confirming" || phase === "saving"
      ? <span className="external-integration-confirm">
        <span>{t("开启后会在 ~/.claude/settings.json 写入 Vibe Keeper 的 Hook，影响所有外部启动的 Claude，可随时在设置中关闭。")}</span>
        <span className="external-integration-actions">
          <button type="button" className="button primary" disabled={phase === "saving"} aria-busy={phase === "saving"} onClick={() => void enable()}>{t("确认开启")}</button>
          <button type="button" className="button subtle" disabled={phase === "saving"} onClick={() => setPhase("idle")}>{t("取消")}</button>
        </span>
      </span>
      : <span className="external-integration-actions">
        <button type="button" className="button subtle" onClick={() => setPhase("confirming")}>{t("开启外部终端接入")}</button>
      </span>}
    {phase === "failed" ? <span role="alert">{t("开启未确认，请到设置的“AI 工具”页重新读取后再试。")}</span> : null}
  </Notice>;
}

/** One-time, non-blocking hint shown when the first external un-integrated Claude is discovered. */
export function ExternalIntegrationBanner({ visible }: { visible: boolean }) {
  const [dismissed, setDismissed] = useState(externalHintDismissed);
  if (!visible || dismissed || !isTauri) return null;
  return <div className="external-integration-banner">
    <ExternalIntegrationNotice />
    <button type="button" className="text-button" onClick={() => { dismissExternalHint(); setDismissed(true); }}>{t("不再提示")}</button>
  </div>;
}
