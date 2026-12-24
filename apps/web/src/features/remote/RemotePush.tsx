import { useEffect, useState } from "react";
import { Icon, Modal } from "../../components/ui";
import { remoteRequest } from "./remote";
import { b64uDecode } from "./relayTransport";
import { translate as t } from "../../i18n";

type PushInfo = { available: boolean; public_key?: string | null; subscribed: boolean };

const pushSupported = () => typeof window !== "undefined" && window.isSecureContext && "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
const standalone = () => window.matchMedia?.("(display-mode: standalone)").matches || (navigator as Navigator & { standalone?: boolean }).standalone === true;
const ios = () => /iPhone|iPad|iPod/.test(navigator.userAgent);

/**
 * ADR0385 M10-T114: Web Push for phone pages on HTTPS entries (Tailscale HTTPS, own server HTTPS,
 * Cloudflare relay). Hidden on HTTP entries, where browsers do not allow push.
 */
export function RemotePushToggle({ variant = "button" }: { variant?: "button" | "sheet" }) {
  const [info, setInfo] = useState<PushInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [guide, setGuide] = useState(false);
  useEffect(() => {
    if (!pushSupported()) return;
    let active = true;
    remoteRequest<PushInfo>("/v1/push").then((value) => { if (active) setInfo(value); }, () => undefined);
    return () => { active = false; };
  }, []);
  if (!info?.available || !info.public_key) return null;
  const enable = async () => {
    if (ios() && !standalone()) { setGuide(true); return; }
    setBusy(true); setMessage("");
    try {
      const registration = await navigator.serviceWorker.register("/sw.js", { scope: "/" });
      if (await Notification.requestPermission() !== "granted") { setMessage(t("通知权限未开启，请在浏览器或系统设置中允许本站通知。")); return; }
      const subscription = await registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: b64uDecode(info.public_key!) });
      const json = subscription.toJSON();
      await remoteRequest("/v1/push/subscribe", { endpoint: json.endpoint, keys: { p256dh: json.keys?.p256dh, auth: json.keys?.auth } });
      setInfo({ ...info, subscribed: true });
      setMessage(t("已开启通知：回复完成、失败或守护暂停时会推送到这台手机。电脑休眠时不会推送。"));
    } catch {
      setMessage(t("当前浏览器无法开启推送；没有 Google 服务的安卓手机常见此情况，也可能是网络环境原因。可改用 ntfy 等推送渠道。"));
    } finally { setBusy(false); }
  };
  const disable = async () => {
    setBusy(true); setMessage("");
    try {
      const registration = await navigator.serviceWorker.getRegistration("/");
      await (await registration?.pushManager.getSubscription())?.unsubscribe();
      await remoteRequest("/v1/push/unsubscribe", {});
      setInfo({ ...info, subscribed: false });
      setMessage(t("已关闭这台手机的通知。"));
    } catch { setMessage(t("关闭通知未确认，请稍后重试。")); }
    finally { setBusy(false); }
  };
  if (variant === "sheet") {
    return <>
      <div className="remote-sheet-item-group">
        <button type="button" className={`remote-sheet-action${info.subscribed ? " is-active" : ""}`} disabled={busy} onClick={() => void (info.subscribed ? disable() : enable())}>
          <Icon name="bell" />
          <span className="remote-sheet-action-label">{info.subscribed ? t("关闭通知") : t("开启通知")}</span>
          <span className="remote-sheet-action-state">{info.subscribed ? t("已开启") : t("未开启")}</span>
        </button>
        {message ? <p className="remote-sheet-feedback" role="status">{message}</p> : null}
      </div>
      {guide ? <Modal title={t("在 iPhone 上开启通知")} onClose={() => setGuide(false)}>
        <p>{t("iPhone 需要先把本页添加到主屏幕：在 Safari 点“分享”→“添加到主屏幕”，再从主屏幕图标打开本页，点击“开启通知”。")}</p>
      </Modal> : null}
    </>;
  }
  return <>
    <button className="button subtle" disabled={busy} onClick={() => void (info.subscribed ? disable() : enable())}>{info.subscribed ? t("关闭通知") : t("开启通知")}</button>
    {message ? <p className="field-hint remote-push-message" role="status">{message}</p> : null}
    {guide ? <Modal title={t("在 iPhone 上开启通知")} onClose={() => setGuide(false)}>
      <p>{t("iPhone 需要先把本页添加到主屏幕：在 Safari 点“分享”→“添加到主屏幕”，再从主屏幕图标打开本页，点击“开启通知”。")}</p>
    </Modal> : null}
  </>;
}
