import { useEffect, useRef, useState } from "react";
import { IconButton, Notice } from "../../components/ui";
import { SettingsCard, SettingsDetail, SettingsGroup, SettingsRow } from "../../components/settings";
import { configureClaudeIntegration, isTauri, loadClaudeIntegration, type ClaudeIntegrationStatus } from "../../lib/bridge";
import type { AppSnapshot, WorkspacePreferences } from "../../lib/model";
import type { Mutate } from "../../app/workspace";
import { EnhancedWindowControlSettings } from "./Preferences";
import { translate as t } from "../../i18n";
import { PiIntegrationRow } from "./ExternalPiIntegration";
import { AgyIntegrationRow } from "./ExternalAgyIntegration";

function confirmedStatus(value: ClaudeIntegrationStatus): ClaudeIntegrationStatus {
  if (!value || typeof value.home !== "string" || !value.home || !Number.isSafeInteger(value.revision) || value.revision < 0
    || typeof value.enabled !== "boolean" || typeof value.configuration !== "string" || typeof value.helper_available !== "boolean") {
    throw new Error("unconfirmed integration status");
  }
  return value;
}

type WindowControl = { preferences?: WorkspacePreferences | null; platform: AppSnapshot["platform"]; mutate: Mutate };

export function TerminalIntegrationSettings({ busy, windowControl }: { busy: boolean; windowControl?: WindowControl }) {
  const [status, setStatus] = useState<ClaudeIntegrationStatus | null>(null);
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);
  const mounted = useRef(false);
  const working = useRef(false);
  const sequence = useRef(0);

  const read = async () => {
    if (!isTauri || working.current) return;
    working.current = true;
    const request = ++sequence.current;
    setPending(true);
    setFailed(false);
    try {
      const next = confirmedStatus(await loadClaudeIntegration(null));
      if (mounted.current && request === sequence.current) setStatus(next);
    } catch {
      if (mounted.current && request === sequence.current) { setStatus(null); setFailed(true); }
    } finally {
      if (mounted.current && request === sequence.current) { working.current = false; setPending(false); }
    }
  };

  useEffect(() => {
    mounted.current = true;
    void read();
    return () => { mounted.current = false; sequence.current++; working.current = false; };
  }, []);

  const configure = async () => {
    if (!isTauri || !status || busy || working.current) return;
    working.current = true;
    const request = ++sequence.current;
    setPending(true);
    setFailed(false);
    try {
      const next = confirmedStatus(await configureClaudeIntegration(status.home, !status.enabled, status.revision));
      if (next.home !== status.home || next.enabled === status.enabled || next.revision <= status.revision) throw new Error("unconfirmed integration update");
      if (mounted.current && request === sequence.current) setStatus(next);
    } catch {
      if (mounted.current && request === sequence.current) { setStatus(null); setFailed(true); }
    } finally {
      if (mounted.current && request === sequence.current) { working.current = false; setPending(false); }
    }
  };

  const health = !isTauri ? t("请在桌面应用中管理外部终端接入。")
    : pending ? t("正在确认接入状态…")
    : !status ? t("接入状态未确认")
    : status.error || !status.helper_available || status.configuration === "unavailable" ? t("接入状态异常")
    : status.enabled && status.configuration === "configured" ? t("已启用")
    : status.enabled ? t("尚未生效，请检查工具设置。") : t("已关闭");

  // ADR0508: one group per AI tool; enhanced window control is a sub-option of Claude's switch.
  return <>
    <SettingsGroup className="tool-settings" label="Claude Code" title="Claude Code">
      <SettingsCard>
        <SettingsRow title={t("外部终端接入")} status={health} hint={<div className="integration-scope">
          <p>{t("开启后，在系统终端或 IDE 里启动的 Claude 也能显示运行状态、收到回复通知、用手机回复和审批，并支持失败自动续接。")}</p>
          <p className="integration-note">{t("会在 ~/.claude/settings.json 加入 Hook，关闭即移除。已打开的会话需重开才生效；内置终端里的 Claude 总是自动接入，不用开。")}</p>
        </div>} control={<>
          {isTauri ? <IconButton icon="refresh" label={t("重新读取接入状态")} disabled={busy || pending} onClick={() => void read()} /> : null}
          <button type="button" role="switch" aria-label={t("接管外部终端中的 Claude Code")} aria-checked={status?.enabled ?? false}
            aria-busy={pending} className={`switch ${status?.enabled ? "on" : ""}`}
            disabled={!isTauri || !status || busy || pending || (!status.enabled && (!status.helper_available || status.configuration === "unavailable"))}
            onClick={() => void configure()}><span /></button>
        </>} />
        {failed ? <SettingsDetail><Notice tone="danger">{t("接入状态读取或保存未确认，请重新读取后再操作。")}</Notice></SettingsDetail> : null}
        {windowControl?.platform === "macos" ? <EnhancedWindowControlSettings {...windowControl} busy={busy} className="settings-subitem" /> : null}
      </SettingsCard>
    </SettingsGroup>
    <SettingsGroup className="tool-settings" label="pi" title="pi">
      <SettingsCard><PiIntegrationRow busy={busy} /></SettingsCard>
    </SettingsGroup>
    <SettingsGroup className="tool-settings" label="Antigravity CLI" title="Antigravity CLI">
      <SettingsCard><AgyIntegrationRow busy={busy} /></SettingsCard>
    </SettingsGroup>
  </>;
}

