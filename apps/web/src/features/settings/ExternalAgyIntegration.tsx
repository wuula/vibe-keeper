import { useEffect, useRef, useState } from "react";
import { CopyButton, IconButton, Notice, writeClipboard } from "../../components/ui";
import { SettingsDetail, SettingsRow } from "../../components/settings";
import { translate as t } from "../../i18n";
import { configureAgyIntegration, isTauri, loadAgyIntegration, type AgyIntegrationError, type AgyIntegrationStatus } from "../../lib/bridge";

/** ADR0402: external agy integration is the user's choice; a Vibe plugin installed with agy's own command. */
const STATES = ["not_installed", "installed", "outdated", "conflict", "unavailable"];

export function confirmedAgyStatus(value: AgyIntegrationStatus): AgyIntegrationStatus {
  if (!value || !STATES.includes(value.state) || (value.unintegrated_processes !== undefined && value.unintegrated_processes !== null && !Number.isSafeInteger(value.unintegrated_processes))) {
    throw new Error("unconfirmed agy integration status");
  }
  return value;
}

/** ADR0418: deduplicate concurrent in-flight status reads (StrictMode double-mount, banner + settings). */
let pendingAgyRead: Promise<AgyIntegrationStatus> | null = null;
function readAgyIntegrationShared(): Promise<AgyIntegrationStatus> {
  if (!pendingAgyRead) {
    pendingAgyRead = loadAgyIntegration().finally(() => { pendingAgyRead = null; });
  }
  return pendingAgyRead;
}

export const agyIntegrationEnabled = (status: AgyIntegrationStatus | null) => status?.state === "installed" || status?.state === "outdated";

const reasons = (): Record<AgyIntegrationError, string> => ({
  foreign_plugin: t("agy 里已有一个名为 vibe-keeper 的插件，但不是 Vibe Keeper 生成的，为避免覆盖你的插件没有改动它。"),
  command_failed: t("agy plugin 命令没有成功完成，或完成后未能确认插件状态。"),
  helper_unavailable: t("Vibe Keeper 的辅助程序不可用，请重新安装或更新应用。"),
  tool_unavailable: t("未找到 Antigravity CLI，请先安装 agy 并确认它在 PATH 中。"),
  unsupported: t("当前系统暂不支持 Antigravity CLI 接入。"),
});

const quote = (value: string) => `'${value.replaceAll("'", "'\\''")}'`;

/** Copy-paste steps for installing the generated plugin by hand. */
export function agyManualCommands(status: AgyIntegrationStatus): string | null {
  return status.manual_source ? `agy plugin install ${quote(status.manual_source)}` : null;
}

/** Why automatic installation failed, and how to do it by hand. */
export function AgyManualInstall({ status }: { status: AgyIntegrationStatus }) {
  const commands = status.state === "conflict" ? null : agyManualCommands(status);
  const reason = status.error ? reasons()[status.error] : status.state === "conflict" ? reasons().foreign_plugin : null;
  return <Notice tone="warning">
    <span className="pi-notice-line">{reason ? t("自动安装未完成：{reason}", { reason }) : t("自动安装未完成。")}</span>
    {commands ? <>
      <span className="pi-notice-line">{t("可以在终端里手动安装：")}</span>
      <span className="code-with-copy"><pre className="pi-manual-install" aria-label={t("手动安装命令")}>{commands}</pre><CopyButton label={t("复制命令")} copy={() => writeClipboard(commands)} /></span>
      <span className="pi-notice-line">{t("已在运行的 agy 需要退出后重新打开。卸载时运行 agy plugin uninstall vibe-keeper。")}</span>
    </> : null}
  </Notice>;
}

/** The settings row: off by default, toggled only by the user. */
export function AgyIntegrationRow({ busy }: { busy: boolean }) {
  const [status, setStatus] = useState<AgyIntegrationStatus | null>(null);
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);
  const mounted = useRef(false);
  const sequence = useRef(0);

  const run = async (action: () => Promise<AgyIntegrationStatus>) => {
    if (!isTauri) return;
    const request = ++sequence.current;
    setPending(true); setFailed(false);
    try {
      const next = confirmedAgyStatus(await action());
      if (mounted.current && request === sequence.current) setStatus(next);
    } catch {
      if (mounted.current && request === sequence.current) { setStatus(null); setFailed(true); }
    } finally {
      if (mounted.current && request === sequence.current) setPending(false);
    }
  };

  useEffect(() => {
    mounted.current = true;
    void run(readAgyIntegrationShared);
    return () => { mounted.current = false; sequence.current++; };
  }, []);

  const enabled = agyIntegrationEnabled(status);
  const health = !isTauri ? t("请在桌面应用中管理外部终端接入。")
    : pending ? t("正在确认接入状态…")
    : !status ? t("接入状态未确认")
    : status.state === "unavailable" ? t("接入状态异常")
    : status.state === "conflict" ? t("有同名插件冲突")
    : status.state === "outdated" ? t("已启用，但插件未能更新")
    : enabled ? t("已启用") : t("已关闭");

  return <>
    <SettingsRow title={t("外部终端接入")} status={health} hint={<div className="integration-scope">
      <p>{t("开启后，在系统终端或 IDE 里启动的 agy 也会出现在会话列表，能查看对话、收到回复通知。")}</p>
      <p className="integration-note">{t("会安装 vibe-keeper 插件（{path}，只上报会话状态），关闭即卸载。已打开的 agy 需重开才生效；内置终端里的 agy 总是自动接入，不用开。", { path: status?.plugin_path ?? "~/.gemini/config/plugins/vibe-keeper" })}</p>
    </div>} control={<>
      {isTauri ? <IconButton icon="refresh" label={t("重新读取 Antigravity CLI 接入状态")} disabled={busy || pending} onClick={() => void run(readAgyIntegrationShared)} /> : null}
      <button type="button" role="switch" aria-label={t("接管外部终端中的 Antigravity CLI")} aria-checked={enabled} aria-busy={pending} className={`switch ${enabled ? "on" : ""}`}
        disabled={!isTauri || !status || busy || pending || (!enabled && status.state !== "not_installed")}
        onClick={() => void run(() => configureAgyIntegration(!enabled))}><span /></button>
    </>} />
    {status && (status.error || status.state === "conflict") ? <SettingsDetail><AgyManualInstall status={status} /></SettingsDetail> : null}
    {failed ? <SettingsDetail><Notice tone="danger">{t("接入状态读取或保存未确认，请重新读取后再操作。")}</Notice></SettingsDetail> : null}
  </>;
}

const DISMISSED_KEY = "vibe-keeper.external-agy-hint.dismissed";
const POLL_MS = 30_000;

function dismissed(): boolean {
  try { return globalThis.localStorage?.getItem(DISMISSED_KEY) === "1"; } catch { return false; }
}

type Phase = "idle" | "confirming" | "saving" | "enabled" | "failed";

/** ADR0414: shown when agy runs in an external terminal without reporting to Vibe; never names a session. */
export function ExternalAgyBanner() {
  const [status, setStatus] = useState<AgyIntegrationStatus | null>(null);
  const [hidden, setHidden] = useState(dismissed);
  const [phase, setPhase] = useState<Phase>("idle");
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    if (!isTauri || hidden) return () => { mounted.current = false; };
    const read = () => {
      if (document.hidden) return;
      readAgyIntegrationShared().then(next => { if (mounted.current) setStatus(confirmedAgyStatus(next)); }, () => undefined);
    };
    read();
    const timer = setInterval(read, POLL_MS);
    return () => { mounted.current = false; clearInterval(timer); };
  }, [hidden]);

  const count = status?.unintegrated_processes ?? 0;
  if (!isTauri || hidden || !status || (count === 0 && phase !== "failed")) return null;

  const enable = async () => {
    setPhase("saving");
    try {
      const next = confirmedAgyStatus(await configureAgyIntegration(true));
      if (!mounted.current) return;
      setStatus(next);
      setPhase(agyIntegrationEnabled(next) && !next.error ? "enabled" : "failed");
    } catch {
      if (mounted.current) setPhase("failed");
    }
  };

  const body = phase === "enabled" || (agyIntegrationEnabled(status) && phase === "idle")
    ? <Notice>{t("已开启外部终端中的 Antigravity CLI 接入。请退出正在运行的 agy 后重新打开，它就会出现在会话列表中。")}</Notice>
    : phase === "failed"
      ? <AgyManualInstall status={status} />
      : <Notice tone="warning">
        <span>{t("检测到 {count} 个在外部终端运行的 Antigravity CLI 尚未接入 Vibe Keeper，所以不会出现在会话列表中。", { count })}</span>
        {phase === "confirming" || phase === "saving"
          ? <span className="external-integration-confirm">
            <span>{t("开启后会通过 agy plugin install 安装 Vibe Keeper 插件，影响所有外部启动的 agy，可随时在设置中关闭。")}</span>
            <span className="external-integration-actions">
              <button type="button" className="button primary" disabled={phase === "saving"} aria-busy={phase === "saving"} onClick={() => void enable()}>{t("确认开启")}</button>
              <button type="button" className="button subtle" disabled={phase === "saving"} onClick={() => setPhase("idle")}>{t("取消")}</button>
            </span>
          </span>
          : <span className="external-integration-actions">
            <button type="button" className="button subtle" onClick={() => setPhase("confirming")}>{t("开启外部终端中的 Antigravity CLI 接入")}</button>
          </span>}
      </Notice>;

  return <div className="external-integration-banner">
    {body}
    <button type="button" className="text-button" onClick={() => { try { globalThis.localStorage?.setItem(DISMISSED_KEY, "1"); } catch { /* memory only */ } setHidden(true); }}>{t("不再提示")}</button>
  </div>;
}
