import { RemoteConnectionDiagnostics } from "../access/ConnectionDiagnostics";
import { RemoteEvents } from "./remoteEvents";
import { ReadPoller } from "../../lib/readPoller";
import { RemoteImageStore } from "./remoteImages";
import { RemoteRecoveryStore, validRecoveryScope } from "./remoteRecovery";
import { mergeConversationSources } from "../sessions/conversationSources";
import { useEffect, useRef, useState } from "react";
import { Icon, Notice, Toast, type Announce, type ToastMessage } from "../../components/ui";
import { BUNDLE_CHECK_INTERVAL_MS, RemoteHttpError, remoteErrorMessage, entryScriptPath, remoteRequest, remoteDeadline, type RemoteSessionList } from "./remote";
import { RemoteSessions } from "./RemoteSessions";
import { translate as t } from "../../i18n";
import { prefetchMessageMarkdown } from "../../components/LazyMessageMarkdown";


/// Detects that the Service now serves a different web build than the one this tab loaded. An open
/// page would otherwise keep the previous behaviour after a Service update until a manual reload.
function useOutdatedBundle(): boolean {
  const [outdated, setOutdated] = useState(false);
  useEffect(() => {
    if (outdated) return;
    const loaded = document.querySelector('script[type="module"][src]')?.getAttribute("src");
    if (!loaded) return;
    const poller = new ReadPoller(async (signal) => {
      try {
        const html = await remoteDeadline(async (requestSignal) => {
          const response = await fetch("/remote", { signal: requestSignal, cache: "no-store", credentials: "same-origin", headers: { accept: "text/html" } });
          return response.ok ? response.text() : "";
        }, false, signal);
        const served = entryScriptPath(html);
        if (!signal.aborted && served !== null && served !== loaded) setOutdated(true);
      } catch { /* A transient or offline check keeps the current page usable. */ }
    }, () => BUNDLE_CHECK_INTERVAL_MS);
    void poller.refresh();
    return () => poller.dispose();
  }, [outdated]);
  return outdated;
}

/** ADR0521: fetch the Markdown renderer once the first screen is idle, ahead of opening a reply. */
function usePrefetchMarkdown(): void {
  useEffect(() => {
    if (typeof window.requestIdleCallback === "function") {
      const id = window.requestIdleCallback(prefetchMessageMarkdown, { timeout: 4000 });
      return () => window.cancelIdleCallback(id);
    }
    const timer = window.setTimeout(prefetchMessageMarkdown, 1500);
    return () => window.clearTimeout(timer);
  }, []);
}

export function RemoteApp() {
  usePrefetchMarkdown();
  const [recoveryScope, setRecoveryScope] = useState<string | null>(null);
  // null keeps the pairing form hidden until the Service checks the existing Cookie.
  const [authenticated, setAuthenticated] = useState<boolean | null>(null);
  const [sessions, setSessions] = useState<RemoteSessionList["conversations"]>([]);
  const [discoveryFailed, setDiscoveryFailed] = useState(false);
  const [unavailable, setUnavailable] = useState(false);
  const [code, setCode] = useState("");
  const [name, setName] = useState(t("我的浏览器"));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [pairError, setPairError] = useState("");
  const [recoveryWarning, setRecoveryWarning] = useState("");
  const [status, setStatus] = useState<ToastMessage | null>(null);
  const outdated = useOutdatedBundle();
  const toastTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const refreshVersion = useRef(0);
  const listPoller = useRef<ReadPoller | null>(null);
  const eventsLive = useRef(false);
  const fastRefreshUntil = useRef(0);
  const [liveEvents, setLiveEvents] = useState(false);
  const [invalidation, setInvalidation] = useState(0);
  const [reconnection, setReconnection] = useState(0);
  useEffect(() => {
    if (!authenticated || busy) return;
    const events = new RemoteEvents({
      live: value => { eventsLive.current = value; setLiveEvents(value); },
      invalidate: recover => {
        listPoller.current?.invalidate();
        setInvalidation(value => value + 1);
        if (recover) setReconnection(value => value + 1);
      },
      unauthorized: () => {
        ++refreshVersion.current; listPoller.current?.pause();
        setRecoveryScope(null); setAuthenticated(false); setSessions([]); setError("");
        void listPoller.current?.resume();
      },
    });
    return () => events.dispose();
  }, [authenticated, recoveryScope, busy]);
  const announce: Announce = (message, tone = "success") => { clearTimeout(toastTimer.current); setStatus({ text: message, tone }); toastTimer.current = setTimeout(() => setStatus(null), 4000); };
  useEffect(() => () => clearTimeout(toastTimer.current), []);
  const read = async (signal: AbortSignal) => {
    const version = ++refreshVersion.current;
    try {
      const result = await remoteRequest<RemoteSessionList>("/v1/sessions", undefined, signal, headers => {
        if (!signal.aborted && version === refreshVersion.current) setRecoveryScope(validRecoveryScope(headers.get("x-vibe-device-scope")));
      });
      if (signal?.aborted || version !== refreshVersion.current) return;
      setDiscoveryFailed(!!result.sources?.some((source) => !source.available));
      setSessions((previous) => mergeConversationSources(previous, result.conversations, result.sources, (row) => row.session_id)); setUnavailable(false); setAuthenticated(true); setPairError(""); setError(result.sources?.some((source) => !source.available) ? t("部分会话来源暂时不可用，上次记录已标记过期；其他会话仍可使用。") : "");
    } catch (reason) {
      if (signal?.aborted || version !== refreshVersion.current) return;
      if (reason instanceof RemoteHttpError && reason.status === 401) { setRecoveryScope(null); setAuthenticated(false); setSessions([]); setUnavailable(false); setError(""); return; }
      if (reason instanceof RemoteHttpError && (reason.status === 404 || reason.status === 501)) { setAuthenticated(true); setSessions([]); setUnavailable(true); setError(""); return; }
      setSessions((previous) => previous.map((row) => ({ ...row, stale: true })));
      setDiscoveryFailed(true); setError(remoteErrorMessage(reason));
    }
  };
  const refresh = () => listPoller.current?.refresh();
  const boostRefresh = (durationMs = 15_000) => {
    fastRefreshUntil.current = Math.max(fastRefreshUntil.current, Date.now() + durationMs);
    void listPoller.current?.refresh();
  };
  useEffect(() => {
    const poller = new ReadPoller(read, () => Date.now() < fastRefreshUntil.current ? 1000 : eventsLive.current ? 30_000 : 5000);
    listPoller.current = poller;
    void poller.refresh();
    return () => { ++refreshVersion.current; poller.dispose(); };
  }, []);
  const pair = async () => {
    if (busy) return;
    listPoller.current?.pause(); ++refreshVersion.current;
    setBusy(true); setError(""); setPairError("");
    try { await remoteRequest("/v1/pair", { code: code.trim(), display_name: name.trim() }); setCode(""); }
    catch (reason) { setPairError(reason instanceof RemoteHttpError && reason.status === 401
      ? t("配对码无效或已失效。请核对输入；仍无法连接时，在电脑上重新生成。")
      : t("连接暂未确认，请检查网络。恢复后页面会自动检查已有授权。")); }
    finally { setBusy(false); void listPoller.current?.resume(); }
  };
  const logout = async () => {
    if (busy) return;
    listPoller.current?.pause(); ++refreshVersion.current; setBusy(true);
    try {
      await remoteRequest("/v1/logout", {});
      ++refreshVersion.current; setAuthenticated(false); setSessions([]); setError(""); setRecoveryWarning("");
      if (recoveryScope) {
        const cleared = await Promise.allSettled([
          Promise.resolve().then(() => new RemoteRecoveryStore(recoveryScope).clear()),
          new RemoteImageStore().clear(recoveryScope),
        ]);
        if (cleared.some(result => result.status === "rejected")) setRecoveryWarning(t("设备已退出，但本地恢复记录未能完全清除；请清除浏览器站点数据。"));
      }
      setRecoveryScope(null); setUnavailable(false);
    }
    catch { setError(t("退出未确认，请重试或从桌面应用撤销此设备。")); }
    finally { setBusy(false); void listPoller.current?.resume(); }
  };
  const showSessions = authenticated === true && !unavailable;
  return <main className="remote-app">
    {!showSessions ? <header className="remote-header"><div className="brand"><span className="brand-mark"><Icon name="brand" /></span><span>Vibe Keeper<small>{t("远程 AI 会话")}</small></span></div>{authenticated ? <div className="button-row"><button className="button subtle" onClick={() => void refresh()}><Icon name="refresh" />{t("刷新")}</button><RemoteConnectionDiagnostics /><button className="button subtle" disabled={busy} onClick={() => void logout()}>{t("退出此设备")}</button></div> : <div className="button-row">{authenticated === false ? <span className="connection-pill">{t("设备配对")}</span> : null}<RemoteConnectionDiagnostics /></div>}</header> : null}
    {outdated ? <div className="remote-update" role="status"><span><strong>{t("服务已发布新版本")}</strong>{t("当前页面仍在运行旧版本，刷新后才能使用新的即时回显与近实时刷新。")}</span><button type="button" className="button primary" onClick={() => window.location.reload()}>{t("刷新页面")}</button></div> : null}
    {recoveryWarning ? <Notice tone="warning">{recoveryWarning}</Notice> : null}
    {pairError || error ? <Notice tone="warning">{pairError || error}</Notice> : null}
    {authenticated === null ? <section className="panel" role="status">
      <p className="muted">{t("正在检查连接与设备授权…")}</p>
      {error ? <button type="button" className="button subtle" onClick={() => void refresh()}>{t("重试读取会话")}</button> : null}
    </section> : !authenticated ? <section className="panel remote-pair">
      <span className="large-shield"><Icon name="access" /></span><p className="eyebrow">YOUR SESSIONS, WITH YOU</p>
      <h1>{t("连接你的工作空间")}</h1><p className="muted">{t("首次连接：在电脑的「远程连接」生成配对码。")}</p>
      <form className="form-stack" onSubmit={(event) => { event.preventDefault(); void pair(); }}>
        <label>{t("配对码")}<input className="remote-code" value={code} onChange={(event) => setCode(event.target.value)} maxLength={64} inputMode="numeric" autoComplete="one-time-code" autoCapitalize="characters" spellCheck={false} required placeholder={t("输入 8 位数字配对码")} aria-describedby="pairing-code-hint" /></label>
        <p className="field-hint" id="pairing-code-hint">{t("5 分钟有效，最多尝试 5 次；可直接粘贴。")}</p>
        <label>{t("设备名称")}<input value={name} maxLength={80} required onChange={(event) => setName(event.target.value)} autoComplete="off" /></label>
        <button className="button primary" disabled={busy || !code.trim() || !name.trim()}>{busy ? t("连接中…") : t("配对并连接")}</button>
      </form>
      <p className="field-hint">{t("配对后，同一浏览器和访问地址通常可直接进入，授权最长保留 90 天（经 HTTP 明文入口配对为 7 天）。更换浏览器或地址、清除站点数据、过期或撤销后，需要重新配对。")}</p>
      <p className="field-hint">{t("可查看和发送 AI 消息、回答问题，并停止当前回复及关闭该会话守护。电脑可随时撤销设备权限。")}</p>
    </section> : unavailable ? <Notice tone="warning">{t("当前服务版本没有提供 AI 会话接口。请在桌面应用更新并重启服务后重新配对。")}</Notice> : <RemoteSessions liveEvents={liveEvents} invalidation={invalidation} reconnection={reconnection} key={recoveryScope ?? "memory"} recoveryScope={recoveryScope} discoveryFailed={discoveryFailed} sessions={sessions} refresh={refresh} boostRefresh={boostRefresh} onLogout={() => void logout()} logoutBusy={busy} announce={announce} />}
    {status ? <Toast toast={status} onClose={() => setStatus(null)} /> : null}
  </main>;
}
