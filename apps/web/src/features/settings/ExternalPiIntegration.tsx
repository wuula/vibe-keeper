import { useEffect, useRef, useState } from "react";
import { CopyButton, IconButton, Notice, writeClipboard } from "../../components/ui";
import { SettingsDetail, SettingsRow } from "../../components/settings";
import { translate as t } from "../../i18n";
import { configurePiIntegration, isTauri, loadPiIntegration, type PiIntegrationError, type PiIntegrationStatus } from "../../lib/bridge";

/** ADR0392: external pi integration is the user's choice; a Vibe file in the pi extensions directory. */
const STATES = ["not_installed", "installed", "outdated", "conflict", "unavailable"];

export function confirmedPiStatus(value: PiIntegrationStatus): PiIntegrationStatus {
  if (!value || !STATES.includes(value.state) || (value.unintegrated_processes !== undefined && value.unintegrated_processes !== null && !Number.isSafeInteger(value.unintegrated_processes))) {
    throw new Error("unconfirmed pi integration status");
  }
  return value;
}

/** ADR0418: deduplicate concurrent in-flight status reads (StrictMode double-mount, banner + settings). */
let pendingPiRead: Promise<PiIntegrationStatus> | null = null;
function readPiIntegrationShared(): Promise<PiIntegrationStatus> {
  if (!pendingPiRead) {
    pendingPiRead = loadPiIntegration().finally(() => { pendingPiRead = null; });
  }
  return pendingPiRead;
}

export const piIntegrationEnabled = (status: PiIntegrationStatus | null) => status?.state === "installed" || status?.state === "outdated";

const reasons = (): Record<PiIntegrationError, string> => ({
  permission_denied: t("没有写入 pi 扩展目录的权限。"),
  foreign_file: t("pi 扩展目录里已有一个同名文件，但不是 Vibe Keeper 写入的，为避免覆盖你的文件没有改动它。"),
  directory_unavailable: t("pi 扩展目录不可用（可能是同名文件或无法访问的位置）。"),
  write_failed: t("写入扩展文件失败。"),
  helper_unavailable: t("Vibe Keeper 的辅助程序不可用，请重新安装或更新应用。"),
  tool_unavailable: t("未找到 pi，请先安装 pi 并确认它在 PATH 中。"),
});

/** Copy-paste steps for installing the generated global copy by hand. */
export function piManualCommands(status: PiIntegrationStatus): string | null {
  if (!status.manual_source || !status.extension_path) return null;
  const directory = status.extension_path.replace(/[\\/][^\\/]+$/, "");
  if (status.extension_path.startsWith("/")) {
    const quote = (value: string) => `'${value.replaceAll("'", "'\\''")}'`;
    return `mkdir -p ${quote(directory)}\ncp ${quote(status.manual_source)} ${quote(status.extension_path)}`;
  }
  const quote = (value: string) => `'${value.replaceAll("'", "''")}'`;
  return `New-Item -ItemType Directory -Force -Path ${quote(directory)} | Out-Null\nCopy-Item -LiteralPath ${quote(status.manual_source)} -Destination ${quote(status.extension_path)}`;
}

/** Why automatic installation failed, and how to do it by hand. */
export function PiManualInstall({ status }: { status: PiIntegrationStatus }) {
  const commands = piManualCommands(status);
  const reason = status.error ? reasons()[status.error] : status.state === "conflict" ? reasons().foreign_file : null;
  return <Notice tone="warning">
    <span className="pi-notice-line">{reason ? t("自动安装未完成：{reason}", { reason }) : t("自动安装未完成。")}</span>
    {commands ? <>
      <span className="pi-notice-line">{t("可以在终端里手动安装：")}</span>
      <span className="code-with-copy"><pre className="pi-manual-install" aria-label={t("手动安装命令")}>{commands}</pre><CopyButton label={t("复制命令")} copy={() => writeClipboard(commands)} /></span>
      <span className="pi-notice-line">{t("然后在正在运行的 pi 中输入 /reload，或退出后重新打开。卸载时删除该文件即可。")}</span>
    </> : null}
  </Notice>;
}

/** The settings row: off by default, toggled only by the user. */
export function PiIntegrationRow({ busy }: { busy: boolean }) {
  const [status, setStatus] = useState<PiIntegrationStatus | null>(null);
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);
  const mounted = useRef(false);
  const sequence = useRef(0);

  const run = async (action: () => Promise<PiIntegrationStatus>) => {
    if (!isTauri) return;
    const request = ++sequence.current;
    setPending(true); setFailed(false);
    try {
      const next = confirmedPiStatus(await action());
      if (mounted.current && request === sequence.current) setStatus(next);
    } catch {
      if (mounted.current && request === sequence.current) { setStatus(null); setFailed(true); }
    } finally {
      if (mounted.current && request === sequence.current) setPending(false);
    }
  };

  useEffect(() => {
    mounted.current = true;
    void run(readPiIntegrationShared);
    return () => { mounted.current = false; sequence.current++; };
  }, []);

  const enabled = piIntegrationEnabled(status);
  const health = !isTauri ? t("请在桌面应用中管理外部终端接入。")
    : pending ? t("正在确认接入状态…")
    : !status ? t("接入状态未确认")
    : status.state === "unavailable" ? t("接入状态异常")
    : status.state === "conflict" ? t("有同名文件冲突")
    : status.state === "outdated" ? t("已启用，但扩展文件未能更新")
    : enabled ? t("已启用") : t("已关闭");

  return <>
    <SettingsRow title={t("外部终端接入")} status={health} hint={<div className="integration-scope">
      <p>{t("开启后，在系统终端或 IDE 里启动的 pi 也会出现在会话列表，能收到回复通知、用手机停止回复，并支持失败守护。")}</p>
      <p className="integration-note">{t("会添加扩展文件 {path}，关闭即删除。已打开的 pi 需重开或输入 /reload 才生效；内置终端里的 pi 总是自动接入，不用开。", { path: status?.extension_path ?? "~/.pi/agent/extensions/vibe-keeper.ts" })}</p>
    </div>} control={<>
      {isTauri ? <IconButton icon="refresh" label={t("重新读取 pi 接入状态")} disabled={busy || pending} onClick={() => void run(readPiIntegrationShared)} /> : null}
      <button type="button" role="switch" aria-label={t("接管外部终端中的 pi")} aria-checked={enabled} aria-busy={pending} className={`switch ${enabled ? "on" : ""}`}
        disabled={!isTauri || !status || busy || pending || (!enabled && status.state !== "not_installed")}
        onClick={() => void run(() => configurePiIntegration(!enabled))}><span /></button>
    </>} />
    {status && (status.error || status.state === "conflict") ? <SettingsDetail><PiManualInstall status={status} /></SettingsDetail> : null}
    {failed ? <SettingsDetail><Notice tone="danger">{t("接入状态读取或保存未确认，请重新读取后再操作。")}</Notice></SettingsDetail> : null}
  </>;
}

const DISMISSED_KEY = "vibe-keeper.external-pi-hint.dismissed";
const POLL_MS = 30_000;

function dismissed(): boolean {
  try { return globalThis.localStorage?.getItem(DISMISSED_KEY) === "1"; } catch { return false; }
}

type Phase = "idle" | "confirming" | "saving" | "enabled" | "failed";

/** Shown when pi runs in an external terminal without reporting to Vibe; never names a session. */
export function ExternalPiBanner() {
  const [status, setStatus] = useState<PiIntegrationStatus | null>(null);
  const [hidden, setHidden] = useState(dismissed);
  const [phase, setPhase] = useState<Phase>("idle");
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    if (!isTauri || hidden) return () => { mounted.current = false; };
    const read = () => {
      if (document.hidden) return;
      readPiIntegrationShared().then(next => { if (mounted.current) setStatus(confirmedPiStatus(next)); }, () => undefined);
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
      const next = confirmedPiStatus(await configurePiIntegration(true));
      if (!mounted.current) return;
      setStatus(next);
      setPhase(piIntegrationEnabled(next) && !next.error ? "enabled" : "failed");
    } catch {
      if (mounted.current) setPhase("failed");
    }
  };

  const body = phase === "enabled" || (piIntegrationEnabled(status) && phase === "idle")
    ? <Notice>{t("已开启外部终端中的 pi 接入。请在正在运行的 pi 中输入 /reload，或退出后重新打开，它就会出现在会话列表中。")}</Notice>
    : phase === "failed"
      ? <PiManualInstall status={status} />
      : <Notice tone="warning">
        <span>{t("检测到 {count} 个在外部终端运行的 pi 尚未接入 Vibe Keeper，所以不会出现在会话列表中。", { count })}</span>
        {phase === "confirming" || phase === "saving"
          ? <span className="external-integration-confirm">
            <span>{t("开启后会在 pi 的扩展目录写入 Vibe Keeper 的扩展文件，影响所有外部启动、有界面的 pi，可随时在设置中关闭。")}</span>
            <span className="external-integration-actions">
              <button type="button" className="button primary" disabled={phase === "saving"} aria-busy={phase === "saving"} onClick={() => void enable()}>{t("确认开启")}</button>
              <button type="button" className="button subtle" disabled={phase === "saving"} onClick={() => setPhase("idle")}>{t("取消")}</button>
            </span>
          </span>
          : <span className="external-integration-actions">
            <button type="button" className="button subtle" onClick={() => setPhase("confirming")}>{t("开启外部终端中的 pi 接入")}</button>
          </span>}
      </Notice>;

  return <div className="external-integration-banner">
    {body}
    <button type="button" className="text-button" onClick={() => { try { globalThis.localStorage?.setItem(DISMISSED_KEY, "1"); } catch { /* memory only */ } setHidden(true); }}>{t("不再提示")}</button>
  </div>;
}
