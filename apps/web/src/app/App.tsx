import { ReleaseUpdatesProvider, ReleaseUpdateNotice } from "../features/updates/ReleaseUpdates";
import { ModelConfigsPage } from "../features/model-configs/ModelConfigsPage";
import { HelpPage } from "../features/help/HelpPage";
import { invoke } from "@tauri-apps/api/core";
import { nativeEvent } from "../lib/nativeEvents";
import { AttentionProvider } from "../features/attention/AttentionState";
import { GlobalSettings } from "../features/settings/GlobalSettings";
import { mergeConversationSources, sessionSource } from "../features/sessions/conversationSources";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { isTauri, loadSessionsSnapshot, loadSnapshot } from "../lib/bridge";
import { browserPreview, defaultGuardRetryPolicy, type AppSnapshot, type SessionSnapshot, type WorkspacePreferences } from "../lib/model";
import { AccessPage } from "../features/access/AccessPage";
import { SessionsPage, type MiniActionRequest, type SessionNavigation } from "../features/sessions/SessionsPage";
import { SystemMenuGuard } from "../features/workbench/SystemMenuGuard";
import { Icon, Modal, Notice, Toast, type Announce, type IconName, type ToastMessage } from "../components/ui";
import { I18nProvider, clientLanguageTag, resolveLocale, setActiveLocale } from "../i18n";
import { registerMessages } from "../i18n";
import { enUS } from "../i18n/messages/en-US";

// ADR0519: Desktop windows read English from disk and can switch language at any moment.
registerMessages("en-US", enUS);
import { translate as t } from "../i18n";

import { BackgroundClosures } from "../features/sessions/backgroundClosures";
import { isRecordingShortcut, matchesShortcut, setShortcutPlatform, shortcutLabel, useShortcutOverrides } from "../features/shortcuts/shortcuts";
import { applyWorkbenchDisplayPreferences, editorPreferences, subscribeEditorPreferences } from "../features/workbench/editorPreferences";
import { freshRead } from "../lib/freshRead";

type View = "sessions" | "remote" | "help" | "model-configs";
const viewMeta = (): Record<View, { label: string; kicker: string; title: string; description: string }> => ({
  "model-configs": { label: t("模型配置"), kicker: "VIBE KEEPER · MODEL CONFIGURATIONS", title: t("模型配置"), description: t("为不同任务保存模型配置，启动新会话时自由选择。") },
  help: { label: t("常见问题"), kicker: "VIBE KEEPER · FAQ", title: t("常见问题"), description: t("关于 Vibe Keeper 的常见问题、功能说明与使用建议。") },
  sessions: { label: t("AI 会话"), kicker: "VIBE KEEPER · AI SESSIONS", title: t("会话与守护，一处管理。"), description: t("每一个任务，都值得稳稳地继续。") },
  remote: { label: t("远程连接"), kicker: "VIBE KEEPER · REMOTE ACCESS", title: t("远程连接"), description: t("从手机或其他设备连接这台电脑，继续你的任务。") },
});

export function App() { return <ReleaseUpdatesProvider><AttentionProvider><Workspace /></AttentionProvider></ReleaseUpdatesProvider>; }

export function settingsShortcutLabel(platform: AppSnapshot["platform"]): string {
  return shortcutLabel("openSettings", platform);
}

function Workspace() {
  const [closures] = useState(() => new BackgroundClosures());
  const closureState = useSyncExternalStore(closures.subscribe, closures.getSnapshot, closures.getSnapshot);
  const [baseSnapshot, setSnapshot] = useState<AppSnapshot | null>(() => isTauri ? null : browserPreview());
  const [sessionSnapshot, setSessionSnapshot] = useState<SessionSnapshot | null>(() => isTauri ? null : browserPreview());
  const [sessionsError, setSessionsError] = useState(false);
  const [sessionsLoading, setSessionsLoading] = useState(isTauri);
  const snapshot = baseSnapshot ? { ...baseSnapshot, sessions: sessionSnapshot?.sessions ?? [] } : null;
  const [sessionOpenRequest, setSessionOpenRequest] = useState<{ id: string; sequence: number }>();
  // ADR0495: a menu or header action forwarded from the mini window, run by the session list.
  const [miniActionRequest, setMiniActionRequest] = useState<MiniActionRequest>();
  const [sessionCatalogCount, setSessionCatalogCount] = useState(() => isTauri ? 0 : browserPreview().sessions.length);
  const [view, setView] = useState<View>("sessions");
  const sessionNavigation = useRef<SessionNavigation>({ query: "", tool: "all", page: 1, scrollY: 0 });
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [toast, setToast] = useState<ToastMessage | null>(null);
  const [busy, setBusy] = useState(false);
  const reading = useRef<Promise<void> | null>(null);
  const sessionsReading = useRef<Promise<void> | null>(null);
  useEffect(() => {
    applyWorkbenchDisplayPreferences(editorPreferences());
    return subscribeEditorPreferences(() => applyWorkbenchDisplayPreferences(editorPreferences()));
  }, []);
  const sessionsReadStartedAt = useRef(0);
  const readVersion = useRef(0);
  const mutating = useRef(false);
  const toastTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const mounted = useRef(true);
  const refresh = useCallback(() => {
    if (mutating.current) return Promise.resolve();
    if (reading.current) return reading.current;
    const version = readVersion.current;
    const task = (async () => {
      try {
        const next = await loadSnapshot();
        if (mounted.current && version === readVersion.current) {
          setSnapshot((previous) => next.connection === "connected" || !previous ? next : { ...previous, connection: next.connection, connectionDetail: next.connectionDetail, capabilities: next.capabilities });
          setError(null);
        }
      } catch {
        if (mounted.current && version === readVersion.current) {
          setError(t("无法读取本地服务状态。请刷新重连，终端进程仍会继续运行。"));
          setSnapshot((previous) => previous ? { ...previous, connection: "disconnected", connectionDetail: t("读取已中断，当前显示上次成功读取的记录") } : null);
        }
      }
      finally { reading.current = null; }
    })();
    reading.current = task;
    return task;
  }, []);
  const refreshSessions = useCallback(() => {
    if (mutating.current) return Promise.resolve();
    if (sessionsReading.current) return sessionsReading.current;
    const version = readVersion.current;
    setSessionsLoading(true);
    const task = (async () => {
      try {
        const startedAt = closures.beginRead();
        const next = await loadSessionsSnapshot();
        if (mounted.current && version === readVersion.current) {
          const available = !next.sources?.some(source => !source.available);
          // Degraded sources cannot prove absence; they must not release a
          // successful close's tombstone. Still reject out-of-order responses.
          if (closures.observe("native", next.sessions.map(row => `native:${row.id}`), startedAt, available)) {
            setSessionSnapshot(previous => ({ ...next, lastUpdatedAtMs: available ? next.lastUpdatedAtMs : previous?.lastUpdatedAtMs, sessions: mergeConversationSources(previous?.sessions ?? [], next.sessions, next.sources, row => row.id) }));
            setSessionsError(!available);
          }
        }
      } catch {
        if (mounted.current && version === readVersion.current) { setSessionsError(true); setSessionSnapshot((previous) => previous ? { ...previous, sessions: previous.sessions.map((session) => ({ ...session, stale: true })) } : previous); }
      } finally {
        sessionsReading.current = null;
        if (mounted.current) setSessionsLoading(false);
      }
    })();
    sessionsReading.current = task;
    sessionsReadStartedAt.current = performance.now();
    return task;
  }, [closures]);
  const refreshAll = useCallback(() => Promise.all([refresh(), refreshSessions()]), [refresh, refreshSessions]);
  const openSession = async (id: string, isCurrent = () => true) => {
    try {
      const startedAt = closures.beginRead();
      const next = await loadSessionsSnapshot();
      const row = next.sessions.find((session) => session.id === id && !session.stale);
      if (closures.getSnapshot().records.some(record => record.key === `native:${id}` && record.state !== "failed")) return false;
      if (!isCurrent() || !row || next.sources?.some((source) => source.source_id === sessionSource(id) && !source.available)) return false;
      if (!closures.observe("native", next.sessions.map(row => `native:${row.id}`), startedAt, !next.sources?.some(source => !source.available))) return false;
      setSessionSnapshot((previous) => ({ ...next, sessions: mergeConversationSources(previous?.sessions ?? [], next.sessions, next.sources, (session) => session.id) }));
      setView("sessions");
      setSessionOpenRequest((old) => ({ id, sequence: (old?.sequence ?? 0) + 1 }));
      return true;
    } catch { return false; }
  };
  const navigate = useRef(openSession);
  navigate.current = openSession;
  useEffect(() => {
    if (!isTauri) return;
    let stopped = false;
    let latest = 0;
    const read = async () => {
      try {
        const failed = await invoke<boolean>("session_navigation_failure").catch(() => false);
        if (!stopped && failed === true) announce(t("通知对应的会话暂不可用，请在列表中刷新后查看。"), "warning");
        const request = await invoke<{ id: string; sequence: number } | null>("session_navigation");
        if (stopped || !request || request.sequence <= latest) return;
        latest = request.sequence;
        const opened = await navigate.current(request.id, () => !stopped && request.sequence === latest);
        if (!stopped) {
          if (!opened) announce(t("通知对应的会话暂不可用，请在列表中刷新后查看。"), "warning");
          await invoke("session_navigation_result", { sequence: request.sequence, opened });
        }
      } catch { /* A later explicit request can retry without operating on a guessed target. */ }
    };
    const stop = nativeEvent("session-navigation", () => { void read(); });
    void read();
    return () => { stopped = true; stop(); };
  }, []);
  useEffect(() => {
    if (!isTauri) return;
    let stopped = false;
    const take = async () => {
      const request = await invoke<MiniActionRequest | null>("mini_main_action_take").catch(() => null);
      if (stopped || !request) return;
      setView("sessions");
      setMiniActionRequest(request);
    };
    const stop = nativeEvent("mini-action", () => { void take(); });
    void take();
    return () => { stopped = true; stop(); };
  }, []);
  const onRenameSaved = (sessionId: string, preferences: WorkspacePreferences, name?: string) => {
    setSnapshot((previous) => previous ? { ...previous, preferences } : previous);
    if (name !== undefined) {
      setSessionSnapshot((previous) => previous ? {
        ...previous,
        sessions: previous.sessions.map((session) => session.id === sessionId ? { ...session, name } : session),
      } : previous);
    }
  };
  useEffect(() => {
    mounted.current = true;
    let stopped = false;
    const timers: ReturnType<typeof setTimeout>[] = [];
    const poll = async (read: () => Promise<void>, index: number, initial = false) => {
      // The first snapshot also bootstraps the native Service, even for a background launch.
      if ((initial || !document.hidden) && !mutating.current) await read();
      if (!stopped) timers[index] = setTimeout(() => void poll(read, index), 5000);
    };
    const onVisible = () => { if (!document.hidden && !mutating.current) void refreshAll(); };
    if (isTauri) {
      document.addEventListener("visibilitychange", onVisible);
      void poll(refresh, 0, true);
      void poll(refreshSessions, 1, true);
    }
    return () => { mounted.current = false; stopped = true; document.removeEventListener("visibilitychange", onVisible); timers.forEach(clearTimeout); clearTimeout(toastTimer.current); };
  }, [refresh, refreshSessions, refreshAll]);
  useShortcutOverrides();
  const platformRef = useRef<AppSnapshot["platform"]>(snapshot?.platform ?? "macos");
  platformRef.current = snapshot?.platform ?? "macos";
  const settingsOpenRef = useRef(settingsOpen);
  settingsOpenRef.current = settingsOpen;
  useEffect(() => { if (snapshot?.platform) setShortcutPlatform(snapshot.platform); }, [snapshot?.platform]);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || isRecordingShortcut()) return;
      if (!matchesShortcut(event, "openSettings", platformRef.current)) return;
      if (!settingsOpenRef.current && document.querySelector("dialog[open]")) return;
      event.preventDefault(); event.stopPropagation();
      setSettingsOpen(open => !open);
    };
    window.addEventListener("keydown", onKey, true); return () => window.removeEventListener("keydown", onKey, true);
  }, []);
  const announce: Announce = useCallback((message, tone = "success") => { clearTimeout(toastTimer.current); setToast({ text: message, tone }); toastTimer.current = setTimeout(() => setToast(null), 4000); }, []);
  const refreshAfterMutation = useCallback(async () => {
    await Promise.all([reading.current, sessionsReading.current].filter(Boolean));
    await refreshAll();
  }, [refreshAll]);
  const refreshSessionsNow = useCallback(async () => {
    void refresh();
    const inFlight = sessionsReading.current;
    await freshRead(inFlight ? { promise: inFlight, startedAt: sessionsReadStartedAt.current } : null, refreshSessions, performance.now());
  }, [refresh, refreshSessions]);
  const mutate = async (operation: () => Promise<unknown>, success: string, options: { deferRefresh?: boolean; refresh?: "all" | "base"; updatePreferences?: boolean } = {}) => {
    if (mutating.current) return false;
    ++readVersion.current;
    mutating.current = true; setBusy(true); setError(null);
    try {
      const result = await operation();
      if (options.updatePreferences) {
        const preferences = result as WorkspacePreferences;
        setSnapshot((previous) => previous ? { ...previous, preferences } : previous);
      }
      mutating.current = false;
      ++readVersion.current;
      const refreshTask = options.refresh === "base" ? Promise.resolve(reading.current).then(refresh) : refreshAfterMutation();
      if (options.refresh === "base" && sessionsReading.current) void sessionsReading.current.then(refreshSessions);
      if (!options.deferRefresh) await refreshTask;
      else void refreshTask.catch(() => undefined);
      announce(success);
      return true;
    } catch {
      setError(t("操作未确认，未自动重试。请核对当前状态后再决定下一步。"));
      mutating.current = false;
      ++readVersion.current;
      const refreshTask = options.refresh === "base" ? Promise.resolve(reading.current).then(refresh) : refreshAfterMutation();
      if (options.refresh === "base" && sessionsReading.current) void sessionsReading.current.then(refreshSessions);
      if (!options.deferRefresh) await refreshTask;
      else void refreshTask.catch(() => undefined);
      return false;
    } finally { mutating.current = false; setBusy(false); }
  };
  const locale = resolveLocale(snapshot?.preferences?.locale, clientLanguageTag());
  // I18nProvider keeps the module-level locale in sync for the tree it renders, but this component
  // is its parent, so its own t(...) calls (shell, navigation and page headings) would otherwise read
  // the previous render's locale. Sync before building this element tree.
  setActiveLocale(locale);
  if (!snapshot) return <I18nProvider locale={locale}><SystemMenuGuard announce={announce} /><main className="loading-page"><span className="brand-mark"><Icon name="brand" /></span><h1>Vibe Keeper</h1><p>{error ?? t("正在连接本地服务…")}</p>{error ? <button className="button primary" onClick={() => void refresh()}>{t("重新连接")}</button> : <span className="loader" />}</main></I18nProvider>;
  const retrySettings = { retryDelayMs: snapshot.preferences?.retry_delay_ms ?? 1000, maxAttempts: snapshot.preferences?.max_attempts ?? 3, retryPolicy: defaultGuardRetryPolicy() };
  const current = viewMeta()[view];
  const connected = snapshot.connection === "connected";
  return <I18nProvider locale={locale}><SystemMenuGuard announce={announce} /><div className="app-shell">
    <aside className="sidebar"><div className="brand"><span className="brand-mark" title={`Vibe Keeper v${snapshot.version}`}><Icon name="brand" /></span></div>
      <nav id="workspace-navigation" aria-label={t("主要导航")}><NavButton active={view === "sessions"} icon="grid" label={t("AI 会话")} count={sessionCatalogCount} onClick={() => setView("sessions")} /><NavButton active={view === "model-configs"} icon="access" label={t("模型配置")} onClick={() => setView("model-configs")} /><NavButton active={view === "remote"} icon="phone" label={t("远程连接")} onClick={() => setView("remote")} /><NavButton active={view === "help"} icon="question" label={t("常见问题")} onClick={() => setView("help")} /></nav><div className="sidebar-spacer" />
      <button className="nav-button settings-button" aria-label={t("全局设置")} title={settingsShortcutLabel(snapshot.platform) ? `${t("全局设置")} (${settingsShortcutLabel(snapshot.platform)})` : t("全局设置")} onClick={event => { event.currentTarget.focus(); setSettingsOpen(true); }}><Icon name="gear" /><span>{t("全局设置")}</span></button>
    </aside>
    <main className={`workspace${view === "sessions" ? "" : " compact-workspace"}`}><header className="topbar"><div className="breadcrumb"><span>{t("工作空间")}</span><b>/</b>{view === "sessions" ? <h1>{current.label}</h1> : <strong>{current.label}</strong>}</div><div className="topbar-actions"><button className="mobile-settings icon-button" aria-label={t("全局设置")} title={t("全局设置")} onClick={event => { event.currentTarget.focus(); setSettingsOpen(true); }}><Icon name="gear" /></button><span className="connection-pill" title={snapshot.connectionDetail}><span className={`live-dot ${snapshot.connection}`} />{connected ? t("本机已连接") : t("需要检查")}</span>{isTauri ? <button type="button" className="icon-button" aria-label={t("精简小窗")} title={t("精简小窗")} onClick={() => void invoke("mini_open").catch(() => announce(t("无法打开精简小窗，请重试。"), "danger"))}><Icon name="mini-window" /></button> : null}</div></header>
      <div className={`page${view === "sessions" ? " sessions-page" : ""}`}>{view !== "sessions" ? <div className="page-heading"><div><p className="eyebrow">{current.kicker}</p><h1>{current.title}</h1><p className="page-description">{current.description}</p></div></div> : null}
        <ReleaseUpdateNotice />
        {!isTauri ? <div className="preview-notice">{t("界面预览 · 运行 Desktop 后连接本机真实会话")}</div> : null}
        {error ? <Notice tone="danger">{error} <button type="button" className="text-button retry-link" onClick={() => void refresh()}><Icon name="refresh" />{t("刷新状态")}</button></Notice> : null}
        {closureState.issues.map(issue => <Notice key={issue.key} tone="warning"><strong>{issue.target.kind === "native" ? issue.target.session.name : issue.target.entry.terminal.display_name}</strong>{" · "}{issue.target.kind === "native" ? t("关闭结果未确认，请核对原会话；相关自动任务可能已停用，未自动重试。") : t("结束结果未确认，终端仍在列表中；可核对后再次结束，不会自动重试。")} <button type="button" className="text-button" aria-label={t("关闭提示")} title={t("关闭提示")} onClick={() => closures.dismiss(issue.key)}><Icon name="close" /></button></Notice>)}
        {view === "sessions" ? <SessionsPage closures={closures} openRequest={sessionOpenRequest} miniAction={miniActionRequest} snapshot={snapshot} mutate={mutate} busy={busy || sessionsError || !sessionSnapshot} refresh={refreshSessionsNow} reconcile={refreshAfterMutation} announce={announce} retrySettings={retrySettings} navigation={sessionNavigation} onRenameSaved={onRenameSaved} onCatalogCountChange={setSessionCatalogCount} discovery={{ loading: sessionsLoading, error: sessionsError, timestamp: sessionSnapshot?.lastUpdatedAtMs }} /> : null}
        {view === "model-configs" ? <ModelConfigsPage /> : null}
        {view === "help" ? <HelpPage /> : null}
        {view === "remote" ? <AccessPage snapshot={snapshot} mutate={mutate} busy={busy} announce={announce} refresh={refresh} /> : null}
      </div>
    </main>
    {settingsOpen ? <Modal title={t("全局设置")} className="global-settings-modal" dismissOnEscape onClose={() => setSettingsOpen(false)}><GlobalSettings preferences={snapshot.preferences} platform={snapshot.platform} mutate={mutate} busy={busy} /></Modal> : null}
    {toast ? <Toast toast={toast} onClose={() => setToast(null)} /> : null}
  </div></I18nProvider>;
}

function NavButton({ active, icon, label, count, onClick }: { active: boolean; icon: IconName; label: string; count?: number; onClick: () => void }) { return <button className={`nav-button ${active ? "active" : ""}`} title={label} aria-label={label} aria-current={active ? "page" : undefined} onClick={onClick}><Icon name={icon} /><span>{label}</span>{count !== undefined ? <b>{count}</b> : null}</button>; }
