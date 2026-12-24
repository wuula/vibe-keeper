import { useEffect, useRef, useState } from "react";
import type { AppSnapshot } from "../../lib/model";
import { RemoteHttpError, remoteErrorMessage, remoteRequest, type RemoteSessionList } from "../remote/remote";
import { Icon, Modal } from "../../components/ui";
import { tailscaleAccessStatus, tailscalePageAddress } from "./connectionAddress";
import { translate as t } from "../../i18n";


type Check = { label: string; state: "ok" | "warning" | "error"; detail: string };
function CheckRows({ rows }: { rows: Check[] }) {
  return <ol className="connection-checks">{rows.map((row) => <li key={row.label} className={row.state}><strong>{row.state === "ok" ? "✓" : "!"} {row.label}</strong><p>{row.detail}</p></li>)}</ol>;
}

export function localConnectionChecks(snapshot: AppSnapshot): Check[] {
  const connected = snapshot.connection === "connected";
  const tailscale = tailscalePageAddress(snapshot);
  return [
    { label: t("本机服务"), state: connected ? "ok" : "error", detail: connected ? t("桌面应用已连接本机服务。") : t("本机服务未连接，请先刷新或重新打开应用。") },
    { label: t("局域网入口"), state: connected && snapshot.remoteLanUrl ? "ok" : "warning", detail: connected && snapshot.remoteLanUrl ? t("正在监听 {url}。手机需处于可互通的网络。", { url: snapshot.remoteLanUrl }) : snapshot.remoteError ? t("入口未能启动，请检查网卡地址后重试。") : t("当前未确认有可用的局域网入口。") },
    { label: t("Tailscale 入口"), state: tailscale ? "ok" : "warning", detail: tailscale ? t("本机入口已监听；手机也需连接同一 tailnet。") : connected && snapshot.remoteTailscaleEnabled ? tailscaleAccessStatus(snapshot)?.message ?? t("已开启设置但地址不可用，请检查 Tailscale 登录和连接状态。") : t("未开启或尚未确认，可按需要配置。") },
    // ADR0385: the relay state comes from the Service's live outbound connection.
    { label: t("Cloudflare 中继"), state: snapshot.remoteRelay?.enabled && snapshot.remoteRelay.state === "connected" && connected ? "ok" : "warning", detail: !snapshot.remoteRelay?.enabled || !connected ? t("未开启或尚未部署，可按需要配置。") : snapshot.remoteRelay.state === "connected" ? t("电脑已连接你的 Cloudflare 中继；手机需打开带 # 的完整地址。") : t("电脑尚未连上中继，正在自动重试；可能是网络环境原因（如 workers.dev 被屏蔽或需要代理）。") },
    { label: t("自有服务器转发"), state: "warning", detail: connected && snapshot.remoteExternalUpstream ? t("本机代理上游可用；服务器隧道、域名和手机可达性需在浏览器中自检。") : t("没有已确认的本机代理上游。") },
    { label: t("手机访问与配对"), state: "warning", detail: t("请在手机打开访问地址并点击“连接自检”。桌面检查不能代替手机实际访问。") },
    // ADR0385: a healthy local side does not prove the phone's network can reach it.
    { label: t("网络环境"), state: "warning", detail: t("各项正常但手机仍连不上时，可能是网络环境原因：电脑休眠、网络禁止设备互访、所在地区限制访问部分境外服务或需要代理。请对照各入口下方的说明排查。") },
  ];
}

export function LocalConnectionDiagnostics({ snapshot, refresh }: { snapshot: AppSnapshot; refresh?: () => Promise<void> }) {
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [refreshFailed, setRefreshFailed] = useState(false);
  const running = useRef(false);
  const check = async () => { if (running.current) return; running.current = true; setOpen(true); setBusy(true); setRefreshFailed(false); try { await refresh?.(); } catch { setRefreshFailed(true); } finally { running.current = false; setBusy(false); } };
  return <><button type="button" className="button subtle" disabled={busy} onClick={() => void check()}>{t("连接自检")}</button>{open ? <Modal title={t("本机连接自检")} onClose={() => setOpen(false)}><p className="field-hint">{busy ? t("正在刷新本机状态…") : t("以下为本机观察结果。")}</p><CheckRows rows={refreshFailed ? [{ label: t("本机状态刷新"), state: "error", detail: t("刷新失败，不能确认入口当前状态，请重试。") }] : localConnectionChecks(snapshot)} />{!busy && !refreshFailed ? <>
    <div className="system-summary"><span className={`live-dot ${snapshot.connection}`} /><div><strong>{snapshot.connectionDetail}</strong><small>{t("{platform} · 协议 v{protocol} · {version}", { platform: snapshot.platform, protocol: snapshot.protocol, version: snapshot.version })}</small></div></div>
    <div className="capability-list">{snapshot.capabilities.map((item) => <div key={item.id}><span className={item.available ? "available" : "unavailable"}>{item.available ? <Icon name="check" /> : "!"}</span><span><strong>{item.id}</strong><small>{item.available ? item.detail ?? t("可用") : item.detail ?? item.reason ?? t("不可用")}</small></span></div>)}</div>
  </> : null}<button type="button" className="button subtle" disabled={busy} onClick={() => void check()}>{t("重新检查")}</button></Modal> : null}</>;
}

export function RemoteConnectionDiagnostics({ variant = "button" }: { variant?: "button" | "sheet" }) {
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [rows, setRows] = useState<Check[]>([]);
  const running = useRef<AbortController | null>(null);
  useEffect(() => () => running.current?.abort(), []);
  const close = () => { running.current?.abort(); running.current = null; setOpen(false); setBusy(false); };
  const check = async () => {
    if (running.current) return;
    const controller = new AbortController(); running.current = controller;
    setOpen(true); setBusy(true); setRows([]);
    const result: Check[] = [];
    try {
      const status = await remoteRequest<{ enabled: boolean; pairing_available: boolean }>("/v1/status", undefined, controller.signal);
      if (typeof status?.enabled !== "boolean") throw new Error("Invalid status");
      result.push({ label: t("浏览器到本机服务"), state: status.enabled ? "ok" : "warning", detail: status.enabled ? t("当前浏览器已连通此访问入口。") : t("入口当前未开启，请在桌面检查设置。") });
      try {
        const sessions = await remoteRequest<RemoteSessionList>("/v1/sessions", undefined, controller.signal);
        if (!Array.isArray(sessions?.conversations)) throw new Error("Invalid sessions");
        result.push({ label: t("设备配对"), state: "ok", detail: t("当前浏览器授权有效。") });
        const failed = sessions.sources?.some((source) => !source.available);
        result.push({ label: t("会话来源"), state: failed ? "warning" : "ok", detail: failed ? t("部分工具来源不可用，请在电脑检查工具和会话，再刷新。") : t("会话列表读取成功，当前 {count} 个活动会话。", { count: sessions.conversations.length }) });
      } catch (reason) {
        const auth = reason instanceof RemoteHttpError && reason.status === 401;
        result.push({ label: auth ? t("设备配对") : t("会话接口"), state: auth ? "warning" : "error", detail: auth ? t("请在桌面生成配对码后重新配对。{status}", { status: status.pairing_available ? t("当前有有效配对码。") : t("当前没有有效配对码。") }) : reason instanceof RemoteHttpError && [404, 501].includes(reason.status) ? t("此服务版本缺少会话接口，请更新本机服务。") : remoteErrorMessage(reason) });
      }
    } catch (reason) { result.push({ label: t("浏览器到本机服务"), state: "error", detail: remoteErrorMessage(reason) }); }
    finally {
      // ADR0385: explain that failures may come from the network environment.
      if (result.some((row) => row.state === "error")) result.push({ label: t("网络环境"), state: "warning", detail: t("连接失败也可能是网络环境原因：电脑已休眠或离线、当前网络不允许访问该地址，或所在地区需要代理才能访问。可换一个网络（如切换 Wi-Fi 与移动数据）后重试。") });
      if (!controller.signal.aborted) { setRows(result); setBusy(false); running.current = null; }
    }
  };
  return <>{variant === "sheet"
    ? <button type="button" className="remote-sheet-action" disabled={busy} onClick={() => void check()}><Icon name="access" /><span className="remote-sheet-action-label">{t("连接自检")}</span></button>
    : <button type="button" className="button subtle" disabled={busy} onClick={() => void check()}>{t("连接自检")}</button>}{open ? <Modal title={t("浏览器连接自检")} onClose={close}>{busy ? <p>{t("正在检查连接与设备授权…")}</p> : <CheckRows rows={rows} />}<div className="modal-actions"><button type="button" className="button subtle" disabled={busy} onClick={() => void check()}>{t("重新检查")}</button></div></Modal> : null}</>;
}
