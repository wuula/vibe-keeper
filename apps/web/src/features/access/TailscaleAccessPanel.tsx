import { useCallback, useEffect, useRef, useState } from "react";
import { authorizeTailscaleHttps, configureTailscaleAccess, isTauri, loadTailscaleStatus, openTailscale, type TailscaleStatus } from "../../lib/bridge";
import { capability, type AppSnapshot, type TailscaleMode } from "../../lib/model";
import { copyText, ExampleCode, Icon, Modal, type Announce } from "../../components/ui";
import type { Mutate } from "../../app/workspace";
import { tailscaleAccessStatus, tailscalePageAddress } from "./connectionAddress";
import { translate as t } from "../../i18n";


export function TailscaleAccessPanel({ snapshot, mutate, busy, announce }: { snapshot: AppSnapshot; mutate: Mutate; busy: boolean; announce: Announce }) {
  const [tailscale, setTailscale] = useState<TailscaleStatus | null>(null);
  const [readState, setReadState] = useState<"idle" | "checking" | "ready" | "error">("idle");
  const [checkedAt, setCheckedAt] = useState<Date | null>(null);
  const readRequest = useRef({ version: 0, pending: false });
  const [helpOpen, setHelpOpen] = useState(false);
  const [opening, setOpening] = useState(false);
  const [pendingMode, setPendingMode] = useState<TailscaleMode | null>(null);
  const [changeFailed, setChangeFailed] = useState(false);
  const changing = pendingMode !== null;
  const checking = readState === "checking";
  const mode = snapshot.remoteTailscaleMode ?? "https";
  const modeSupported = snapshot.remoteTailscaleMode === "http" || snapshot.remoteTailscaleMode === "https";
  const label = mode.toUpperCase();
  const status = tailscaleAccessStatus(snapshot);
  const check = useCallback(async (manual = false) => {
    if (!isTauri || (manual && readRequest.current.pending)) return;
    const version = ++readRequest.current.version;
    readRequest.current.pending = true;
    setReadState("checking");
    try {
      const value = await loadTailscaleStatus();
      if (version !== readRequest.current.version) return;
      setTailscale(value);
      setCheckedAt(new Date());
      setReadState("ready");
    } catch {
      if (version === readRequest.current.version) setReadState("error");
    } finally {
      if (version === readRequest.current.version) readRequest.current.pending = false;
    }
  }, []);
  useEffect(() => {
    void check();
    return () => { readRequest.current.version += 1; };
  }, [check, mode, status?.state]);
  const diagnostic = checking ? t("正在检查 Tailscale…")
    : readState === "error" ? t("检查失败，请重试。")
    : !isTauri ? t("请在桌面客户端检查 Tailscale 状态。")
    : tailscale?.detail ?? t("正在检查 Tailscale…");
  const migration = status?.state === "migration_required" || (!status && !!snapshot.remoteTailscaleEnabled);
  const enabled = !!snapshot.remoteTailscaleEnabled && !migration;
  const available = isTauri && snapshot.connection === "connected" && !busy && !changing && !!capability(snapshot, "remote.access_v1")?.available;
  const url = changing ? null : tailscalePageAddress(snapshot);
  const authorizeAvailable = snapshot.connection === "connected" && mode === "https" && enabled && !changing && status?.state === "authorization_required" && !!status.authorization_url;
  const feedback = snapshot.connection !== "connected" ? t("本机服务已断开，恢复连接后可继续配置。")
    : changing ? t("正在更新连接…")
    : changeFailed ? t("操作未确认，请核对当前设置后重试。")
    : migration ? t("旧入口待确认，请开启 Tailscale 访问。")
    : !enabled ? null
    : url ? t("{label} 已连接", { label })
    : status?.state === "ready" ? t("正在确认 {label} 访问地址…", { label })
    : status?.message ?? t("正在检查 {label} 连接…", { label });
  const warning = snapshot.connection !== "connected" || changeFailed || (enabled && !changing && (status?.state === "conflict" || status?.state === "unavailable"));
  const configure = async (value: boolean, selected: TailscaleMode = mode) => {
    setPendingMode(selected); setChangeFailed(false);
    try { const confirmed = await mutate(() => configureTailscaleAccess(value, snapshot.remoteRevision ?? 0, selected), value ? t("Tailscale 设置已保存。") : t("Tailscale 访问已关闭。")); setChangeFailed(!confirmed); }
    finally { setPendingMode(null); }
  };
  const authorize = async () => {
    setOpening(true);
    try { await authorizeTailscaleHttps(); announce(t("请在 Tailscale 官方页面完成授权，随后返回这里。"), "info"); }
    catch { announce(t("无法打开授权页面，请重新检查连接后重试。"), "danger"); }
    finally { setOpening(false); }
  };
  return <section className="panel access-optional tailscale-panel" aria-label={t("Tailscale 异地连接")}>
    <header className="access-entry-heading"><span className="large-shield"><Icon name="shield" /></span><div><h3>{t("异地连接：Tailscale（可选）")}</h3><p>{t("电脑和手机连接同一 Tailscale 网络。")}</p></div></header>
    <label className="toggle-row"><span><strong>{t("开启 Tailscale 访问")}</strong></span><button role="switch" aria-label={t("开启 Tailscale 访问")} aria-checked={enabled} className={`switch ${enabled ? "on" : ""}`} disabled={!available} onClick={() => void configure(!enabled)}><span /></button></label>
    <fieldset className="tailscale-modes" disabled={!enabled || !available} aria-busy={changing}><legend>{t("连接方式")}{!enabled && !changing ? <span>{t("开启后可选择")}</span> : null}</legend>
      <label className="tailscale-mode"><input type="radio" name="tailscale-mode" aria-label={t("HTTPS（推荐）")} value="https" checked={(pendingMode ?? mode) === "https"} onChange={() => { if (enabled && available) void configure(true, "https"); }} /><span><strong>HTTPS <em>{t("推荐")}</em></strong><small>{t("可信证书，浏览器功能更完整")}</small></span></label>
      <label className="tailscale-mode"><input type="radio" name="tailscale-mode" aria-label={t("HTTP（备用）")} value="http" checked={(pendingMode ?? mode) === "http"} disabled={!modeSupported} onChange={() => { if (enabled && available) void configure(true, "http"); }} /><span><strong>HTTP <em>{t("备用")}</em></strong><small>{modeSupported ? t("无需 HTTPS 授权，复制可能受限") : t("当前服务不支持，请更新客户端")}</small></span></label>
    </fieldset>
    {feedback ? <div className={`tailscale-connection ${warning ? "warning" : url ? "ready" : ""}`}>
      <p className="tailscale-status" role="status"><i aria-hidden="true" />{feedback}</p>
      {url ? <div className="address-row"><code>{url}</code><button className="button subtle" aria-label={t("复制 Tailscale 地址")} onClick={() => void copyText(url, announce)}><Icon name="copy" />{t("复制地址")}</button></div> : null}
      {authorizeAvailable ? <button className="button primary" disabled={!available || opening} onClick={() => void authorize()}>{opening ? t("正在打开…") : t("前往 Tailscale 授权 HTTPS")}</button> : null}
      {snapshot.connection === "connected" && enabled && !url && !changing && !authorizeAvailable && status?.state !== "starting" ? <button className="button subtle" disabled={!available} onClick={() => void configure(true)}>{t("重试 {label} 连接", { label })}</button> : null}
    </div> : null}
    <p className="field-hint network-hint">{t("Tailscale 连不上时，可能是网络环境原因：手机需登录同一 tailnet 并保持已连接；部分公司、校园网络或限制境外服务的地区会阻断直连或登录服务，只能走中继时延迟会明显升高，甚至无法连接。")}</p>
    <footer className="tailscale-footer">
      <button className="button subtle" disabled={!isTauri} onClick={() => void openTailscale().catch(() => announce(t("无法打开 Tailscale，请手动启动应用。"), "danger"))}>{tailscale?.installed ? t("打开 Tailscale") : t("安装 Tailscale")}</button>
      <button className="text-button" onClick={() => setHelpOpen(true)}>{t("连接说明")}<Icon name="arrow" /></button>
    </footer>
    {helpOpen ? <Modal title={t("Tailscale 连接说明")} wide onClose={() => setHelpOpen(false)}><div className="example-steps">
      <section><h3>{t("1. 连接电脑和手机")}</h3><p>{t("两台设备安装 Tailscale，登录同一网络并保持连接。无需公网 IP、购买域名或配置路由器端口映射。")}</p></section>
      <section><h3>{t("2. 开启访问，再选择连接方式")}</h3><p>{t("先打开“开启 Tailscale 访问”，再选择 HTTPS 或 HTTP。关闭时选项置灰并保留上次选择，再次开启沿用已保存方式。")}</p><p>{t("默认推荐 HTTPS，应用自动配置访问地址与可信证书。首次需要授权时，点击“前往 Tailscale 授权 HTTPS”，在官方页面完成后自动继续；等待授权期间也可手动切换 HTTP。")}</p><p>{t("HTTP 无需 HTTPS 授权，流量仍通过 Tailscale 加密隧道。浏览器可能提示不安全，一键复制可能受限，可手动选择文本复制。")}</p></section>
      <section><h3>{t("3. 打开手机访问地址并配对")}</h3>{url ? <ExampleCode label={t("本机 Tailscale {label} 地址", { label })} value={url} announce={announce} /> : <p>{t("开启后等待连接检查通过，再复制面板中的手机访问地址。")}</p>}<p>{t("手机保持 Tailscale 连接，在浏览器打开地址，输入本页生成的一次性配对码。切换方式会停止旧入口，首次使用另一个 IP 或域名时可能需要重新配对。")}</p></section>
      <section><h3>{t("关闭与恢复")}</h3><p>{t("关闭开关或退出服务会停止当前入口；重启按已保存设置恢复。HTTP 端口保持不变，端口占用、节点或地址变化时按提示处理并重试。连接失败不会自动切换方式。本页“已配对设备”可撤销授权。")}</p></section>
      <section><h3>{t("本机 Tailscale 状态")}</h3>
        <p className="tailscale-diagnostic" role="status" aria-atomic="true"><span>{diagnostic}</span>{readState === "ready" && checkedAt ? <span className="tailscale-check-time">{t("检查完成 · ")}<time dateTime={checkedAt.toISOString()}>{checkedAt.toLocaleTimeString("zh-CN", { hourCycle: "h23" })}</time></span> : null}</p>
        <div className="button-row"><button className="button subtle tailscale-recheck" disabled={!isTauri || checking} aria-busy={checking} onClick={() => void check(true)}><Icon name="refresh" />{checking ? t("检查中…") : t("重新检查状态")}</button></div>
      </section>
    </div></Modal> : null}
  </section>;
}
