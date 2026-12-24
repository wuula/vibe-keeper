import { useState } from "react";
import { configureRelay, deployRelay, isTauri } from "../../lib/bridge";
import type { AppSnapshot, RelayState } from "../../lib/model";
import { copyText, Icon, Modal, Notice, type Announce } from "../../components/ui";
import type { Mutate } from "../../app/workspace";
import { translate as t } from "../../i18n";

const stateText = (state: RelayState): string => ({
  off: t("中继已关闭"),
  connecting: t("正在连接中继…"),
  connected: t("中继已连接，可复制地址在手机打开"),
  unauthorized: t("中继拒绝了电脑的连接凭据，请重新部署"),
  offline: t("暂时连不上中继，正在自动重试；可能是网络环境原因"),
})[state];

/** ADR0385: the relay runs as a Worker in the user's own Cloudflare account, end-to-end encrypted. */
export function RelayAccessPanel({ snapshot, mutate, busy, announce }: { snapshot: AppSnapshot; mutate: Mutate; busy: boolean; announce: Announce }) {
  const relay = snapshot.remoteRelay;
  const [token, setToken] = useState("");
  const [domain, setDomain] = useState(relay?.custom_domain ?? "");
  const [failure, setFailure] = useState("");
  const [helpOpen, setHelpOpen] = useState(false);
  const [resetOpen, setResetOpen] = useState(false);
  const connected = snapshot.connection === "connected";
  const supported = connected && relay !== undefined;
  const deployed = !!relay?.host;
  const needsToken = !relay?.has_api_token;
  const run = async (operation: () => Promise<void>, success: string) => {
    let message = "";
    setFailure("");
    const ok = await mutate(async () => {
      try { await operation(); } catch (reason) { message = typeof reason === "string" ? reason : ""; throw reason; }
    }, success);
    if (!ok) setFailure(message || t("操作未确认，未自动重试。请核对当前状态后再决定下一步。"));
    else setToken("");
  };
  const deploy = (reset = false) => run(
    () => deployRelay(token.trim() || null, domain.trim() || null, reset),
    reset ? t("已重置电脑身份并重新部署中继，请在手机重新打开新地址。") : t("Cloudflare 中继已部署并开启。"),
  );
  const toggle = () => run(() => configureRelay(!relay?.enabled, snapshot.remoteRevision ?? 0), relay?.enabled ? t("Cloudflare 中继已关闭。") : t("Cloudflare 中继已开启。"));
  const url = relay?.enabled ? relay.url : undefined;
  return <section className="panel access-optional relay-panel" aria-label={t("Cloudflare 中继")}>
    <header className="access-entry-heading"><span className="large-shield"><Icon name="shield" /></span><div><h3>{t("Cloudflare 中继（可选）")}</h3><p>{t("部署在你自己的 Cloudflare 账号中，手机不用安装 App；通信端到端加密，中继看不到配对码和对话内容。")}</p></div></header>
    {!supported ? <Notice tone="warning">{connected ? t("本机服务暂不支持 Cloudflare 中继，请更新并重启客户端。") : snapshot.connectionDetail}</Notice> : null}
    {deployed ? <label className="toggle-row"><span><strong>{t("开启 Cloudflare 中继")}</strong><small>{relay?.host}</small></span><button role="switch" aria-label={t("开启 Cloudflare 中继")} aria-checked={!!relay?.enabled} className={`switch ${relay?.enabled ? "on" : ""}`} disabled={!supported || !isTauri || busy} onClick={() => void toggle()}><span /></button></label> : null}
    {deployed && relay?.enabled ? <p className={`tailscale-status relay-status ${relay.state}`} role="status"><i aria-hidden="true" />{stateText(relay.state)}</p> : null}
    {url ? <>
      <div className="address-row"><code>{url}</code><button className="button subtle" aria-label={t("复制中继地址")} onClick={() => void copyText(url, announce)}><Icon name="copy" />{t("复制地址")}</button></div>
      <p className="field-hint">{t("请把完整地址（包括 # 后面的部分）发到手机打开，再输入配对码。# 后面的内容用于验证这台电脑，不会发送给任何服务器。")}</p>
    </> : null}
    <form className="form-stack" onSubmit={(event) => { event.preventDefault(); void deploy(); }}>
      {needsToken || !deployed ? <label>{t("Cloudflare API Token")}<input type="password" autoComplete="off" spellCheck={false} value={token} maxLength={256} placeholder={deployed ? t("留空则使用已保存的令牌") : ""} disabled={!supported || busy} onChange={(event) => setToken(event.target.value)} /></label> : null}
      <label>{t("自定义域名（可选）")}<input type="text" autoComplete="off" spellCheck={false} value={domain} maxLength={253} placeholder="relay.example.com" disabled={!supported || busy} onChange={(event) => setDomain(event.target.value)} /></label>
      <div className="button-row">
        <button className="button primary" disabled={!supported || !isTauri || busy || (needsToken && !token.trim())}>{deployed ? t("重新部署") : t("部署并开启")}</button>
        {deployed ? <button type="button" className="button subtle" disabled={!supported || !isTauri || busy || (needsToken && !token.trim())} onClick={() => setResetOpen(true)}>{t("重置电脑身份")}</button> : null}
        <button type="button" className="text-button" onClick={() => setHelpOpen(true)}>{t("如何创建 API Token")}<Icon name="arrow" /></button>
      </div>
    </form>
    {failure ? <Notice tone="danger">{failure}</Notice> : null}
    <p className="field-hint network-hint">{t("中继连不上时，可能是网络环境原因：workers.dev 在中国大陆通常无法访问，请绑定托管在同一 Cloudflare 账号的自定义域名；部分地区还需要电脑配置代理。")}</p>
    <p className="field-hint">{t("手机网页由你账号中的 Worker 下发：掌握该 Cloudflare 账号的人或 Cloudflare 本身仍可能篡改页面，请妥善保管账号。")}</p>
    {helpOpen ? <Modal title={t("创建 Cloudflare API Token")} wide onClose={() => setHelpOpen(false)}><div className="example-steps">
      <section><h3>{t("1. 注册并登录 Cloudflare")}</h3><p>{t("免费账号即可。首次使用请在控制台打开一次 Workers 页面，开通 workers.dev 子域。")}</p></section>
      <section><h3>{t("2. 创建令牌")}</h3><p>{t("在“我的个人资料 → API 令牌”中创建令牌，选择“编辑 Cloudflare Workers”模板，账户选择你的账号。需要自定义域名时，区域资源选择该域名所在的站点。")}</p></section>
      <section><h3>{t("3. 粘贴并部署")}</h3><p>{t("把令牌粘贴到这里并点击“部署并开启”。令牌只保存在这台电脑的系统凭据中，用于以后重新部署；应用不会把它发送给 Cloudflare 以外的任何地方。")}</p></section>
    </div></Modal> : null}
    {resetOpen ? <Modal title={t("重置电脑身份")} onClose={() => setResetOpen(false)}>
      <p>{t("重置后会生成新的电脑密钥并重新部署中继，已打开过旧地址的手机需要重新复制新地址打开并配对。")}</p>
      <div className="button-row"><button className="button primary" disabled={busy} onClick={() => { setResetOpen(false); void deploy(true); }}>{t("确认重置")}</button><button className="button subtle" onClick={() => setResetOpen(false)}>{t("取消")}</button></div>
    </Modal> : null}
  </section>;
}
