import { useState } from "react";
import type { AppSnapshot } from "../../lib/model";
import { Modal } from "../../components/ui";
import { PairingCodeView, type PairingController } from "./PairingCode";
import { translate as t } from "../../i18n";


export function PairingPanel({ snapshot, pairing, announce }: {
  snapshot: AppSnapshot; pairing: PairingController; announce: (message: string) => void;
}) {
  const [helpOpen, setHelpOpen] = useState(false);
  return <section className="panel pairing-card">
    <header className="pairing-heading">
      <div className="pairing-title-row"><h3>{t("配对码")}</h3><button type="button" className="text-button" onClick={() => setHelpOpen(true)}>{t("配对说明")}</button></div>
      <p>{snapshot.remoteEnabled ? t("在手机打开已开启入口的访问地址，输入配对码即可连接。") : t("先开启任一访问入口，再生成配对码。")}</p>
    </header>
    <div className="pairing-body">
      <PairingCodeView pairing={pairing} announce={announce} />
    </div>
    {helpOpen ? <Modal title={t("配对说明")} onClose={() => setHelpOpen(false)}><div className="pairing-help">
      <p>{t("配对码 5 分钟有效，最多尝试 5 次；成功配对或生成新码后，旧码失效。")}</p>
      <p>{t("同一浏览器和地址通常无需重复配对，授权最长 90 天；经局域网或自有服务器 HTTP 明文入口配对的设备为 7 天。更换浏览器或地址、清除站点数据、授权过期或撤销后，需重新配对。")}</p>
      <p>{t("Claude 会话会自动接入，无需额外接收设置。安装前已打开的 Claude 请重新打开一次；已有接收限制会保留，未确认的消息不会自动重发。")}</p>
    </div></Modal> : null}
  </section>;
}
