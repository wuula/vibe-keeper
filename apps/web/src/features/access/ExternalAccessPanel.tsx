import { remotePageAddress } from "./connectionAddress";
import { useState } from "react";
import { configureExternalAccess, isTauri } from "../../lib/bridge";
import type { AppSnapshot } from "../../lib/model";
import { CopyButton, copyText, ExampleCode, Icon, Modal, Notice } from "../../components/ui";
import type { Mutate } from "../../app/workspace";
import { translate as t } from "../../i18n";


function ExternalAccessExampleDialog({ port, domain, https, onClose, announce }: { port: string | null; domain: string; https: boolean; onClose: () => void; announce: (message: string) => void }) {
  const tunnel = `ssh -NT -o ExitOnForwardFailure=yes -R 127.0.0.1:42831:127.0.0.1:${port ?? t("本机端口")} user@server`;
  // ADR0385: a bare Caddy site address obtains an HTTPS certificate automatically.
  const proxy = `${https ? "" : "http://"}${domain} {\n  reverse_proxy 127.0.0.1:42831\n}`;
  const upstream = port ? `127.0.0.1:${port}` : t("本机端口（先保存入口后显示）");
  return <Modal title={t("自有服务器转发配置示例")} wide onClose={onClose}>
    <div className="example-steps">
      <p>{t("应用只把远程访问监听在运行 Vibe Keeper 这台电脑的回环地址上，不会自动连接或改动你的服务器。公网访问需要你在自有服务器上完成 SSH 隧道和反向代理两步转发，再回到“自有服务器转发”填写域名，推荐使用 HTTPS。")}</p>
      <section>
        <h3>{t("1. 在服务器上建立 SSH 反向隧道")}</h3>
        <p>{t("把服务器自己的 127.0.0.1:42831 转发到这台电脑的本机回环上游（{upstream}）；服务器上的反向代理再去访问 127.0.0.1:42831 就能连到本机服务。", { upstream })}</p>
        <ExampleCode label={t("SSH 反向隧道")} value={tunnel} announce={announce} />
        <p className="field-hint">{t("user@server 换成你的服务器登录账号。命令要一直保持运行（可交给 systemd 或 autossh），隧道断开后外部入口会立即失效。若服务器端口 42831 已被占用，请把命令里的两处 42831 和下一步反向代理里的 42831 一起改掉。")}</p>
      </section>
      <section>
        <h3>{t("2. 在服务器上配置反向代理（推荐 HTTPS）")}</h3>
        <p>{t("用 Caddy 之类的工具把域名指向服务器的回环端口 42831，Caddy 会为域名自动申请 HTTPS 证书；把域名换成你准备在第 3 步保存的同一个地址。")}</p>
        <ExampleCode label={t("Caddy 反向代理")} value={proxy} announce={announce} />
        <p className="field-hint">{t("用 Nginx 等其他工具也可以，只要反代到 127.0.0.1:42831 并保留浏览器原始的 Host 请求头（Nginx 需 proxy_set_header Host $host）。服务器端口只绑定回环，不要直接把它暴露到公网。")}</p>
      </section>
      <section>
        <h3>{t("3. 在“自有服务器转发”里填写并保存入口")}</h3>
        <p>{t("输入同一个地址（推荐 https://{domain}，也可用 http://）后保存。保存只写入本机配置，不代表外部连通性已验证；入口未生效时请先核对隧道进程、反向代理、证书和域名解析。", { domain })}</p>
        <p className="field-hint">{t("还没有本机回环上游端口时，先保存一次入口，这里会显示实际端口和可复制的上游地址。远端浏览器访问时仍需一次性配对码，在本页“已配对设备”撤销设备会断开授权。")}</p>
      </section>
    </div>
  </Modal>;
}

export function ExternalAccessPanel({ snapshot, mutate, busy, announce }: { snapshot: AppSnapshot; mutate: Mutate; busy: boolean; announce: (message: string) => void }) {
  const [origin, setOrigin] = useState(snapshot.remoteExternalOrigin ?? "");
  const [failed, setFailed] = useState(false);
  const [exampleOpen, setExampleOpen] = useState(false);
  const port = snapshot.remoteExternalUpstream?.match(/:(\d+)$/)?.[1] ?? null;
  const domain = snapshot.remoteExternalOrigin?.replace(/^https?:\/\//, "") ?? "vibe.example.com";
  const savedHttps = !!snapshot.remoteExternalOrigin?.startsWith("https://");
  const url = snapshot.connection === "connected" && snapshot.remoteEnabled && snapshot.remoteExternalUpstream && snapshot.remoteExternalOrigin ? remotePageAddress(snapshot.remoteExternalOrigin) : null;
  // ADR0385: an HTTPS origin saved before HTTPS support stays inactive (no upstream) until saved again.
  const state = !savedHttps ? t("已配置（HTTP 明文，新配对设备 7 天有效）") : snapshot.connection === "connected" && !snapshot.remoteExternalUpstream ? t("HTTPS 入口未生效，升级前保存的入口需重新保存") : t("已配置");
  const save = async () => {
    const ok = await mutate(() => configureExternalAccess(origin.trim() || null, snapshot.remoteRevision ?? 0), t("自有服务器入口设置已保存。"));
    setFailed(!ok);
  };
  return <section className="panel access-optional external-access-panel" aria-label={t("自有服务器转发")}>
    <header className="access-entry-heading"><span className="large-shield"><Icon name="terminal" /></span><div><h3>{t("自有服务器转发（可选）")}</h3><p>{t("在自有服务器上配置反向代理（推荐 HTTPS）和 SSH 隧道。应用只开放本机回环上游，不会自动连接服务器。")}</p></div></header>
    {snapshot.remoteExternalUpstream ? <div className="address-row"><code>{snapshot.remoteExternalUpstream}</code><CopyButton label={t("复制代理上游地址")} copy={() => copyText(snapshot.remoteExternalUpstream!, announce)} /></div> : null}
    <form className="form-stack" onSubmit={(event) => { event.preventDefault(); void save(); }}><label>{t("服务器入口地址（HTTP 或 HTTPS，留空可清除）")}<input type="url" value={origin} maxLength={512} placeholder="https://vibe.example.com" onChange={(event) => setOrigin(event.target.value)} /></label><div className="button-row"><button className="button subtle" disabled={!isTauri || busy || snapshot.connection !== "connected"}>{t("保存入口")}</button><button type="button" className="button subtle" onClick={() => setExampleOpen(true)}>{t("查看配置示例")}</button></div></form>
    {failed ? <Notice tone="danger">{t("入口设置未确认。请刷新状态后核对，不会自动重试。")}</Notice> : null}
    {snapshot.remoteExternalOrigin ? <p className="field-hint">{t("{state} {origin}；外部连通性尚未验证。", { state, origin: snapshot.remoteExternalOrigin })}</p> : null}
    {url ? <div className="address-row"><code>{url}</code><CopyButton label={t("复制服务器访问地址")} copy={() => copyText(url, announce)} /></div> : null}
    <p className="field-hint network-hint">{t("服务器连不上时，可能是网络环境原因：请检查服务器防火墙和云厂商安全组是否放行端口、隧道是否在运行；在中国大陆的服务器使用域名通常需要 ICP 备案，否则 80/443 端口可能被拦截。")}</p>
    {exampleOpen ? <ExternalAccessExampleDialog port={port} domain={domain} https={!snapshot.remoteExternalOrigin || savedHttps} onClose={() => setExampleOpen(false)} announce={announce} /> : null}
  </section>;
}
