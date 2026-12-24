import { useEffect, useRef, useState } from "react";
import { copyText, Icon, Notice } from "../../components/ui";
import { isTauri, pairAccess, pairingStatus } from "../../lib/bridge";
import { capability, type AppSnapshot, type PairingStatus } from "../../lib/model";
import { ReadPoller } from "../../lib/readPoller";
import { translate as t } from "../../i18n";


type Attempt = {
  id?: string;
  code: string | null;
  expires: number;
  state: PairingStatus["state"];
  final: boolean;
  deviceName?: string;
};

export function usePairing(snapshot: AppSnapshot, busy: boolean) {
  const [attempt, setAttempt] = useState<Attempt | null>(null);
  const [generating, setGenerating] = useState(false);
  const [generationError, setGenerationError] = useState(false);
  const [statusError, setStatusError] = useState(false);
  const [now, setNow] = useState(Date.now());
  const alive = useRef(true);
  const locked = useRef(false);
  const epoch = useRef(0);
  const live = snapshot.connection === "connected" && snapshot.remoteEnabled;
  const available = isTauri && live && !!capability(snapshot, "remote.access_v1")?.available && !busy;
  useEffect(() => { alive.current = true; return () => { alive.current = false; ++epoch.current; }; }, []);
  useEffect(() => {
    if (live) return;
    ++epoch.current;
    setAttempt(previous => previous ? { ...previous, code: null, id: undefined, state: "unavailable", final: true } : null);
    setStatusError(false);
  }, [live]);
  useEffect(() => {
    if (!attempt?.code) return;
    const timer = setInterval(() => {
      const time = Date.now(); setNow(time);
      setAttempt(previous => previous && time >= previous.expires && previous.code
        ? { ...previous, code: null, state: "expired", final: !previous.id } : previous);
    }, 1000);
    return () => clearInterval(timer);
  }, [attempt?.code, attempt?.expires]);
  const id = attempt?.id;
  const final = attempt?.final;
  useEffect(() => {
    if (!id || final || !live) return;
    const version = epoch.current;
    const poller = new ReadPoller(async signal => {
      try {
        const result = await pairingStatus(id);
        if (signal.aborted || version !== epoch.current) return;
        if (result?.pairing_id !== id || !["waiting", "paired", "expired", "exhausted", "unavailable"].includes(result.state)
          || (result.state === "paired" && !result.device_id)) throw new Error("Pairing status unconfirmed");
        setStatusError(false);
        setAttempt(previous => {
          if (previous?.id !== id) return previous;
          if (result.state === "waiting") return previous;
          return { ...previous, code: null, state: result.state, final: true, deviceName: result.device_name };
        });
      } catch { if (!signal.aborted && version === epoch.current) setStatusError(true); }
    }, () => 2000);
    void poller.refresh();
    return () => poller.dispose();
  }, [id, final, live]);
  const generate = async () => {
    if (!available || locked.current) return;
    locked.current = true;
    const version = ++epoch.current;
    setGenerating(true); setGenerationError(false); setStatusError(false); setAttempt(null);
    try {
      const value = await pairAccess();
      if (!alive.current || version !== epoch.current) return;
      if (!value.code || value.code.length > 64 || !Number.isFinite(value.expires_in_seconds) || value.expires_in_seconds <= 0) throw new Error("Pairing result unconfirmed");
      const time = Date.now(); setNow(time);
      setAttempt({ id: value.pairing_id, code: value.code, expires: time + value.expires_in_seconds * 1000, state: "waiting", final: false });
    } catch { if (alive.current && version === epoch.current) setGenerationError(true); }
    finally { locked.current = false; if (alive.current) setGenerating(false); }
  };
  const hide = () => { ++epoch.current; setAttempt(null); setGenerationError(false); setStatusError(false); };
  return { attempt, generating, generationError, statusError, available, generate, hide,
    remaining: attempt ? Math.max(0, Math.ceil((attempt.expires - now) / 1000)) : 0 };
}

export type PairingController = ReturnType<typeof usePairing>;

export function PairingCodeView({ pairing, announce }: { pairing: PairingController; announce: (message: string) => void }) {
  const { attempt, generating, generationError, statusError, available, remaining } = pairing;
  const code = attempt?.code;
  return <section className="pairing-details" aria-label={t("配对操作")}>
    {code ? <div className="pairing-code">
      <div className="pairing-code-header">
        <span>{t("等待手机配对")}</span>
        <div className="pairing-code-meta">
          <span className="pairing-expiry"><strong>{Math.floor(remaining / 60)}:{String(remaining % 60).padStart(2, "0")}</strong>{t(" 后过期")}</span>
          <button className="icon-button" aria-label={t("隐藏配对码")} title={t("隐藏配对码")} onClick={pairing.hide}><Icon name="close" /></button>
        </div>
      </div>
      <div className="pairing-code-content">
        <output aria-label={t("设备配对码")} className={/^\d{8}$/.test(code) ? "pairing-code-digits" : undefined}>{code.replace(/^(\d{4})(\d{4})$/, "$1 $2")}</output>
        <button className="button primary" onClick={() => void copyText(code, announce)}><Icon name="copy" />{t("复制配对码")}</button>
      </div>
    </div> : null}
    {attempt?.state === "paired" ? <Notice><strong>{t("已与「{name}」配对。", { name: attempt.deviceName || t("新设备") })}</strong><br />{t("可以在手机上查看和操作 AI 会话。")}</Notice> : null}
    {attempt?.state === "expired" ? <Notice tone="warning">{t("配对码已过期，请重新生成。")}</Notice> : null}
    {attempt?.state === "exhausted" ? <Notice tone="warning">{t("尝试次数已用完，请重新生成配对码。")}</Notice> : null}
    {attempt?.state === "unavailable" ? <Notice tone="warning">{t("当前配对码已不可用，请重新生成。")}</Notice> : null}
    {generationError ? <Notice tone="danger">{t("配对码生成未确认，请检查连接后重试。")}</Notice> : null}
    {statusError ? <Notice tone="warning">{t("暂时无法确认配对状态，正在重新检查；请同时查看手机是否已连接。")}</Notice> : null}
    {code && !attempt?.id ? <p className="field-hint">{t("当前服务暂不提供配对结果，请在手机确认是否已连接。")}</p> : null}
    <div className="pairing-actions">
      <button type="button" className={`button ${code ? "subtle" : "primary"}`} disabled={!available || generating} onClick={() => void pairing.generate()}>
        {generating ? t("生成中…") : attempt ? attempt.state === "paired" ? t("配对另一台设备") : t("重新生成配对码") : t("生成配对码")}
      </button>
    </div>
  </section>;
}
