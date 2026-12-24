import { useEffect, useState } from "react";
import { RemoteApp } from "./RemoteApp";
import { setRelayTransport } from "./remote";
import { isRelayOrigin, prepareRelay } from "./relayTransport";
import { translate as t } from "../../i18n";

/**
 * ADR0385: decides between direct HTTP entries and the end-to-end encrypted relay before the
 * remote app issues its first request. A relay origin opened without a pinned computer key is
 * refused instead of trusting whatever key the relay might offer.
 */
export function RemoteEntry() {
  const [mode, setMode] = useState<"checking" | "ready" | "missing_key">("checking");
  useEffect(() => {
    let active = true;
    let stopWatching = () => {};
    void (async () => {
      const transport = await prepareRelay().catch(() => null);
      if (!active) return;
      if (transport) {
        // ADR0576: a phone often returns to a connection that died without a close event.
        const revive = () => { if (!document.hidden) transport.checkAlive(); };
        document.addEventListener("visibilitychange", revive);
        window.addEventListener("online", revive);
        stopWatching = () => { document.removeEventListener("visibilitychange", revive); window.removeEventListener("online", revive); };
        setRelayTransport(transport); setMode("ready"); return;
      }
      setMode(await isRelayOrigin() ? "missing_key" : "ready");
    })();
    return () => { active = false; stopWatching(); };
  }, []);
  if (mode === "checking") return <main className="remote-shell"><section className="panel" role="status"><p className="muted">{t("正在连接工作空间…")}</p></section></main>;
  if (mode === "missing_key") return <main className="remote-shell"><section className="panel"><h1>{t("请使用电脑上复制的完整地址")}</h1><p>{t("这是 Cloudflare 中继地址，但缺少用于验证电脑身份的部分。请在电脑“远程连接 → Cloudflare 中继”复制完整地址（末尾包含 #vk1…），再在手机浏览器打开。")}</p></section></main>;
  return <RemoteApp />;
}
