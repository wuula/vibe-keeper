import { remotePageAddress } from "./connectionAddress";
import { useRef, useState, type ReactNode } from "react";
import { configureAccess, configureLanAccess, isTauri, revokeAccess } from "../../lib/bridge";
import { PairingPanel } from "./PairingPanel";
import { usePairing } from "./PairingCode";
import { LocalConnectionDiagnostics } from "./ConnectionDiagnostics";
import { capability, type AppSnapshot } from "../../lib/model";
import { TailscaleAccessPanel } from "./TailscaleAccessPanel";
import { ExternalAccessPanel } from "./ExternalAccessPanel";
import { RelayAccessPanel } from "./RelayAccessPanel";
import { CopyButton, copyText, Icon, Notice } from "../../components/ui";
import type { Mutate } from "../../app/workspace";
import { translate as t } from "../../i18n";


function AccessStep({ index, title, hint, className, children }: { index: number; title: string; hint?: string; className?: string; children: ReactNode }) {
  const id = `access-step-${index}`;
  return <section className="access-step" aria-labelledby={id}>
    <header className="access-step-heading"><span aria-hidden="true">{index}</span><h2 id={id}>{title}</h2>{hint ? <p>{hint}</p> : null}</header>
    <div className={`access-step-body ${className ?? ""}`.trim()}>{children}</div>
  </section>;
}


export function AccessPage({ snapshot, mutate, busy, announce, refresh }: { snapshot: AppSnapshot; mutate: Mutate; busy: boolean; announce: (message: string) => void; refresh?: () => Promise<void> }) {
  const devicesRef = useRef<HTMLElement>(null);
  const [revokeFailed, setRevokeFailed] = useState(false);
  const revokeDevice = async (deviceId: string, revision: number) => {
    setRevokeFailed(false);
    const confirmed = await mutate(() => revokeAccess(deviceId, revision), t("设备访问权限已撤销。"));
    setRevokeFailed(!confirmed);
  };
  const configurationBusy = busy || snapshot.connection !== "connected";
  const addresses = snapshot.remoteNetwork?.addresses ?? [];
  const [selectedAddress, setSelectedAddress] = useState(addresses[0] ?? "");
  const address = addresses.includes(selectedAddress) ? selectedAddress : addresses[0] ?? "";
  const pairing = usePairing(snapshot, busy);
  const available = isTauri && snapshot.connection === "connected" && !busy && !!capability(snapshot, "remote.access_v1")?.available;
  const lanEnabled = !!snapshot.remoteLanUrl;
  const lanUrl = snapshot.connection === "connected" && snapshot.remoteEnabled ? remotePageAddress(snapshot.remoteLanUrl) : null;
  return <div className="access-layout">
    {/* ADR0375: keep-awake was removed; remind users that a sleeping computer drops remote access. */}
    <div className="access-page-top">
      <Notice>{t("使用远程连接时，请确保电脑不进入休眠：合盖、睡眠或系统自动休眠后，手机将无法连接，正在运行的任务也会暂停。需要长时间离开时，请在系统设置中关闭自动休眠。")}</Notice>
      <p className="field-hint network-hint">{t("连不上时，除了检查设置，也可能是网络环境原因，各入口下方有对应说明；可用“连接自检”逐项排查。")}</p>
      <div className="access-page-actions" role="group" aria-label={t("远程连接工具")}>
        <LocalConnectionDiagnostics snapshot={snapshot} refresh={refresh} />
        <button type="button" className="button subtle" onClick={() => { devicesRef.current?.focus({ preventScroll: true }); devicesRef.current?.scrollIntoView({ block: "start" }); }}>{t("管理已配对设备")}</button>
      </div>
    </div>
    {/* ADR0374: the page reads top to bottom in usage order: open an entry, pair a phone, other settings. */}
    <AccessStep index={1} title={t("开启访问入口")} hint={t("任选一种方式，可同时开启。")} className="access-entry-grid">
      <section className="panel access-hero"><header className="access-entry-heading"><span className="large-shield"><Icon name="access" /></span><div><h3>{t("局域网浏览")}</h3><p>{t("手机与电脑处于可互通的局域网时，使用本机 HTTP 地址访问。")}</p></div></header>
        <Notice tone="warning">{t("局域网 HTTP 会明文传输配对码、设备授权和会话内容，请只在可信网络中使用；经此入口新配对的设备 7 天后需重新配对。")}</Notice>
        <label>{t("本机网络地址")}<select aria-label={t("本机网络地址")} value={address} disabled={lanEnabled || busy} onChange={(event) => setSelectedAddress(event.target.value)}>{addresses.length ? addresses.map((ip) => <option key={ip} value={ip}>{ip}</option>) : <option value="">{t("未发现局域网地址")}</option>}</select></label>
        {!address ? <Notice tone="warning">{snapshot.connection !== "connected" ? snapshot.connectionDetail : !capability(snapshot, "remote.access_v1")?.available ? t("本机服务暂不支持远程访问，请更新并重启客户端。") : t("未发现可用的局域网 IPv4 地址；请检查电脑网络连接后重新检查。")} {refresh ? <button className="text-button" disabled={busy} onClick={() => void refresh()}>{t("重新检查地址")}</button> : null}</Notice> : null}
        <label className="toggle-row"><span><strong>{t("开启局域网浏览")}</strong><small>{lanEnabled ? t("已监听所选本机地址") : t("默认关闭")}</small></span><button role="switch" aria-label={t("开启局域网浏览")} aria-checked={lanEnabled} className={`switch ${lanEnabled ? "on" : ""}`} disabled={!available || (!lanEnabled && !address)} onClick={() => void mutate(() => lanEnabled ? configureAccess(false) : configureLanAccess(address), lanEnabled ? t("局域网入口已关闭。") : t("局域网入口已开启。")) }><span /></button></label>
        {lanUrl ? <div className="address-row"><code>{lanUrl}</code><CopyButton label={t("复制局域网地址")} copy={() => copyText(lanUrl, announce)} /></div> : null}
        {snapshot.remoteError && !lanEnabled ? <Notice tone="warning">{t("局域网入口不可用，请核对本机地址。")}</Notice> : null}
        {/* ADR0385: connection failures may come from the network environment, not the settings. */}
        <p className="field-hint network-hint">{t("局域网连不上时，可能是网络环境原因：手机和电脑需在同一网络且网络允许设备互访；公共 Wi-Fi、访客网络常开启设备隔离（AP 隔离），手机开着 VPN 或代理也可能绕开局域网。")}</p>
      </section>
      <TailscaleAccessPanel snapshot={snapshot} mutate={mutate} busy={busy} announce={announce} />
      <RelayAccessPanel snapshot={snapshot} mutate={mutate} busy={busy} announce={announce} />
      <ExternalAccessPanel snapshot={snapshot} mutate={mutate} busy={busy} announce={announce} />
    </AccessStep>
    <AccessStep index={2} title={t("配对手机")} className="access-pairing-grid">
      <PairingPanel snapshot={snapshot} pairing={pairing} announce={announce} />
      <section className="panel access-devices" aria-label={t("已配对设备")} ref={devicesRef} tabIndex={-1}>
        <h3>{t("已配对设备")}</h3>
        <div className="device-list">{snapshot.devices.map((device) => <div key={device.id}>
          <span className="device-icon">▣</span>
          <span><strong>{device.name}</strong><small>{device.lastSeenLabel} · {device.state === "active" ? t("已授权") : device.state === "revoked" ? t("已撤销") : t("已过期")}</small></span>
          <button className="button subtle" disabled={!isTauri || configurationBusy || device.state !== "active" || device.revision === undefined} onClick={() => void revokeDevice(device.id, device.revision!)}>{t("撤销")}</button>
        </div>)}</div>
        {revokeFailed ? <Notice tone="danger">{t("操作未确认，未自动重试。请核对当前状态后再决定下一步。")}</Notice> : null}
        {!snapshot.devices.length ? <p className="field-hint">{t("暂无已配对设备。")}</p> : null}
      </section>
    </AccessStep>
  </div>;
}
