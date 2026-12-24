import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { hasCompletionDot, type AttentionSnapshot } from "../attention/AttentionState";
import { ReadPoller } from "../../lib/readPoller";
import { nativeEvent } from "../../lib/nativeEvents";
import { isTauri } from "../../lib/bridge";
import { showCompletionIndicator } from "../../lib/model";
import { Icon, IconButton, Notice, toolLabel, statusLabels } from "../../components/ui";
import { sessionTimestamp } from "../../components/SessionTime";
import { groupSessionsByProject, pageSessionGroups, toggleCollapsedProject } from "../sessions/sessionProjectGroups";
import { SessionProjectGroup } from "../sessions/SessionProjectGroup";
import { localeFromCode, translate as t, type Locale } from "../../i18n";
import { registerMessages } from "../../i18n";
import { enUS } from "../../i18n/messages/en-US";

// ADR0519: Desktop windows read English from disk and can switch language at any moment.
registerMessages("en-US", enUS);
import { SystemMenuGuard } from "../workbench/SystemMenuGuard";
import { MiniSessionRow, type MiniActionKind, type MiniSession } from "./MiniSessionRow";
import { CatalogMenu } from "../sessions/CatalogMenu";
import { catalogGroupName, catalogGroupPath, emptyCatalogPreferences, loadCatalogPreferences, CATALOG_PREFERENCES_KEY } from "../sessions/catalogPreferences";
import { AUTO_GROUPS_KEY, loadAutoGroups } from "../sessions/sessionAutoGroups";
import type { CatalogKind } from "../sessions/SessionsPage";
import type { ToolKind } from "../../lib/model";


type MiniSnapshot = { sessions: MiniSession[]; attention: AttentionSnapshot; updatedAtMs: number | null; degraded: boolean; pinned: boolean; navigationError: string | null; locale?: string };
const PAGE_SIZE = 40;

export function MiniWindow({ onLocale }: { onLocale?: (locale: Locale) => void }) {
  const [snapshot, setSnapshot] = useState<MiniSnapshot | null>(null);
  const [readError, setReadError] = useState("");
  const [actionError, setActionError] = useState("");
  const [busy, setBusy] = useState(false);
  const [page, setPage] = useState(1);
  const [collapsedProjects, setCollapsedProjects] = useState<string[]>([]);
  // ADR0495: the session list's filters, kept in this window only.
  const [filtersOpen, setFiltersOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [tool, setTool] = useState<"all" | ToolKind>("all");
  const [kind, setKind] = useState<CatalogKind>("all");
  const [refreshing, setRefreshing] = useState(false);
  // ADR0495: group names and moves the main window saved (shared local storage) apply here too.
  const readPreferences = () => { try { return loadCatalogPreferences(window.localStorage); } catch { return emptyCatalogPreferences(); } };
  const [preferences, setPreferences] = useState(readPreferences);
  // ADR0513: the main window's workspace/Git automatic groups, shared the same way.
  const readAutoGroups = () => { try { return loadAutoGroups(window.localStorage); } catch { return {}; } };
  const [autoGroups, setAutoGroups] = useState(readAutoGroups);
  useEffect(() => {
    const changed = (event: StorageEvent) => {
      if (event.key === null || event.key === CATALOG_PREFERENCES_KEY) setPreferences(readPreferences());
      if (event.key === null || event.key === AUTO_GROUPS_KEY) setAutoGroups(readAutoGroups());
    };
    window.addEventListener("storage", changed);
    return () => window.removeEventListener("storage", changed);
  }, []);
  const autoGroup = (path: string) => Object.hasOwn(autoGroups, path) ? autoGroups[path] : path;
  const groupPath = (session: MiniSession) => session.embedded ? autoGroup(session.project) : catalogGroupPath(`native:${session.id}`, autoGroup(session.project), preferences);
  const sessions = snapshot?.sessions ?? [];
  const search = query.trim().toLowerCase();
  const matching = sessions.filter((session) => (tool === "all" || session.tool === tool)
    && (!search || `${session.name} ${session.project} ${session.id} ${catalogGroupName(groupPath(session), preferences)}`.toLowerCase().includes(search)));
  const kinds: { kind: CatalogKind; label: string; count: number }[] = [
    { kind: "all", label: t("全部"), count: matching.length },
    { kind: "embedded", label: t("内置终端"), count: matching.filter((session) => session.embedded).length },
    { kind: "native", label: t("系统终端"), count: matching.filter((session) => !session.embedded).length },
  ];
  const filteredSessions = useMemo(() => matching.filter((session) => kind === "all" || (kind === "embedded") === !!session.embedded), [snapshot?.sessions, search, tool, kind, preferences, autoGroups]);
  const filtered = search !== "" || tool !== "all" || kind !== "all";
  const projectGroups = useMemo(() => groupSessionsByProject(filteredSessions, groupPath), [filteredSessions, autoGroups]);
  const version = useRef(0);
  const refreshNow = useRef<() => Promise<unknown>>(async () => undefined);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    if (!isTauri) return;
    const poller = new ReadPoller(async (signal) => {
      const request = version.current;
      setPreferences(readPreferences());
      setAutoGroups(current => { const next = readAutoGroups(); return JSON.stringify(next) === JSON.stringify(current) ? current : next; });
      try {
        const next = await invoke<MiniSnapshot>("mini_snapshot");
        if (!next || !Array.isArray(next.sessions)) throw new Error("Unavailable");
        if (!signal.aborted && request === version.current) {
          setSnapshot(next);
          setReadError("");
          // `onLocale` is a stable state setter from the host, so it is safe to capture once.
          const locale = localeFromCode(next.locale);
          if (locale) onLocale?.(locale);
        }
      } catch { if (!signal.aborted && request === version.current) setReadError(t("暂时无法读取状态，上次结果已过期。")); }
    }, () => 3000);
    const stop = nativeEvent("attention-changed", () => { void poller.refresh(); });
    refreshNow.current = () => poller.refresh();
    void poller.refresh();
    return () => { alive.current = false; ++version.current; stop(); poller.dispose(); };
  }, []);
  const action = async (work: () => Promise<void>) => {
    if (busy) return;
    ++version.current; setBusy(true); setActionError("");
    try { await work(); }
    catch (error) { if (alive.current) setActionError(typeof error === "string" ? error : t("操作未完成，请重试。")); }
    finally { ++version.current; if (alive.current) setBusy(false); }
  };
  // ADR0495: menu/header actions that need main's dialogs or state are forwarded and run there.
  const forward = (kind: MiniActionKind, target: { sessionId?: string; path?: string } = {}) => void action(async () => { await invoke("mini_main_action", { kind, ...target }); });
  const unreadTargets = sessions.filter((session) => !session.stale && session.nativeTurnId && hasCompletionDot(snapshot!.attention, session.id)).map((session) => [session.id, session.nativeTurnId!] as [string, string]);
  const pendingNotifications = (snapshot?.attention.pending_notifications?.length ?? 0) > 0;
  // ADR0492/ADR0495: the same broom as the session list: unread completions, then every pending notification.
  const clearUnread = () => void action(async () => {
    let cleared = true;
    if (unreadTargets.length) { try { await invoke("completion_clear", { targets: unreadTargets }); } catch { cleared = false; } }
    try { await invoke("notification_queue_clear", { throughId: Number.MAX_SAFE_INTEGER }); } catch { cleared = false; }
    await refreshNow.current();
    if (!cleared) throw t("未读标记清理失败，请重试。");
  });
  const refresh = async () => {
    if (refreshing) return;
    setRefreshing(true); setActionError("");
    try { await invoke("mini_refresh"); }
    catch (error) { if (alive.current) setActionError(typeof error === "string" ? error : t("操作未完成，请重试。")); }
    finally { await refreshNow.current(); if (alive.current) setRefreshing(false); }
  };
  if (!isTauri) return <main className="mini-window"><p>{t("精简小窗仅在桌面应用中提供。")}</p></main>;
  const pages = Math.max(1, Math.ceil(filteredSessions.length / PAGE_SIZE));
  const currentPage = Math.min(page, pages);
  const visibleGroups = pageSessionGroups(projectGroups, (currentPage - 1) * PAGE_SIZE, PAGE_SIZE);
  return <><SystemMenuGuard /><main className="mini-window" aria-label={t("精简小窗")}>
    {/* ADR0495: only the session list's header buttons sit above the list; this window's own pin replaces "mini window". */}
    <header className="mini-header">
      <div className="workbench-catalog-actions" role="toolbar" aria-label={t("会话列表操作")}>
        <button type="button" className="icon-button" aria-label={t("一键清理未读")} title={t("一键清理未读")} disabled={!snapshot || busy || (!unreadTargets.length && !pendingNotifications)} onClick={clearUnread}><Icon name="broom" /></button>
        <button type="button" className={`icon-button${refreshing ? " is-loading" : ""}`} aria-label={t("刷新列表")} title={t("刷新列表")} aria-busy={refreshing} disabled={refreshing} onClick={() => void refresh()}><Icon name="refresh" /></button>
        <button type="button" className={`icon-button${filtered ? " filters-active" : ""}`} aria-label={t("筛选会话")} title={t("筛选会话")} aria-expanded={filtersOpen} aria-controls="mini-filters" onClick={() => setFiltersOpen((value) => !value)}><Icon name="filter" /></button>
        <button type="button" className="icon-button" aria-label={t("新建会话")} title={t("新建会话")} disabled={!snapshot || busy} onClick={() => forward("new_session")}><Icon name="plus" /></button>
        <IconButton icon="pin" className="compact" label={snapshot?.pinned ? t("取消置顶") : t("置顶")} pressed={snapshot?.pinned ?? true} disabled={!snapshot || busy} onClick={() => void action(async () => {
          const pinned = await invoke<boolean>("mini_pin", { enabled: !snapshot?.pinned });
          if (alive.current) setSnapshot((old) => old ? { ...old, pinned } : old);
        })} />
        {/* ADR0512: the main window is hidden while this one is open; this brings it back and closes the mini window. */}
        <span className="catalog-actions-divider" aria-hidden="true" />
        <button type="button" className="icon-button" aria-label={t("回到主窗口")} title={t("回到主窗口")} disabled={busy} onClick={() => void action(async () => { await invoke("mini_show_main"); })}><Icon name="main-window" /></button>
      </div></header>
    {actionError || snapshot?.navigationError ? <Notice tone="warning">{actionError || snapshot?.navigationError}</Notice> : null}
    {readError || snapshot?.degraded ? <Notice tone="warning">{readError || t("部分来源暂时不可用，过期状态不代表任务已经完成。")}</Notice> : null}
    {/* ADR0494: the same compact groups and two-line rows as the session list. */}
    <div className="mini-list session-workspace"><div className="compact-catalog">
      {filtersOpen ? <div id="mini-filters" className="session-catalog-header"><div className="panel-toolbar"><div className="toolbar-actions">
        <select aria-label={t("按工具筛选")} value={tool} onChange={(event) => { setTool(event.target.value as "all" | ToolKind); setPage(1); }}><option value="all">{t("全部工具")}</option><option value="codex">Codex</option><option value="claude">Claude Code</option><option value="antigravity">Antigravity CLI</option><option value="pi">pi</option></select>
        <label className="search"><Icon name="search" /><input type="search" placeholder={t("搜索终端、会话、项目或 ID")} aria-label={t("搜索会话")} value={query} onChange={(event) => { setQuery(event.target.value); setPage(1); }} /></label>
      </div></div>
      <div className="catalog-kind-tabs" role="group" aria-label={t("终端分类")}>
        {kinds.map((item) => <button type="button" key={item.kind} aria-label={t("{label}，{count} 项", { label: item.label, count: item.count })} aria-pressed={kind === item.kind} onClick={() => { setKind(item.kind); setPage(1); }}><span>{item.label}</span><span className="count-badge" aria-hidden="true">{item.count}</span></button>)}
      </div></div> : null}
      <div className="session-project-groups">{visibleGroups.map((group) => <SessionProjectGroup key={group.path} compact unit="item" path={group.path} displayName={catalogGroupName(group.path, preferences)} total={group.total} visible={group.sessions.length} collapsed={collapsedProjects.includes(group.path)} onToggle={() => setCollapsedProjects((current) => toggleCollapsedProject(current, group.path))}
        actions={<CatalogMenu label={t("会话组操作")} contextScope=".session-project-heading"><button type="button" disabled={busy} onClick={() => forward("rename_group", { path: group.path })}><Icon name="edit" /><span className="catalog-action-label">{t("修改名称")}</span></button></CatalogMenu>}>
      <div className="session-list mini-project-sessions">{group.sessions.map((row) => {
        const stale = row.stale || !!readError;
        const unread = showCompletionIndicator(row.status, hasCompletionDot(snapshot!.attention, row.id), stale);
        const details = [row.name, t("工具：{tool}", { tool: toolLabel(row.tool) }), t("项目：{project}", { project: row.project }), t("状态：{status}{stale}", { status: statusLabels()[row.status], stale: stale ? t("（数据已过期）") : "" }), t("最近更新：{time}", { time: sessionTimestamp(row.updatedLabel)?.detail ?? t("未知") }), ...(unread ? [t("回复完成 · 未查看")] : [])].join("\n");
        return <MiniSessionRow key={row.id} row={row} stale={stale} unread={unread} details={details} busy={busy} onOpen={() => void action(async () => { await invoke("mini_session_open", { sessionId: row.id }); })} onAction={(kind) => forward(kind, { sessionId: row.id })} />;
      })}</div>
    </SessionProjectGroup>)}</div></div></div>
    {!snapshot?.updatedAtMs ? <p className="muted mini-empty">{t("等待首次会话观察…")}</p> : null}
    {snapshot?.updatedAtMs && !visibleGroups.length ? <p className="muted mini-empty">{filtered && sessions.length ? t("没有匹配的终端或会话") : t("当前没有打开的 AI 会话。")}</p> : null}
    {pages > 1 ? <nav className="mini-pagination" aria-label={t("精简会话分页")}><IconButton icon="chevron-left" className="compact" label={t("上一页")} disabled={currentPage === 1} onClick={() => setPage(currentPage - 1)} /><span>{currentPage} / {pages}</span><IconButton icon="arrow" className="compact" label={t("下一页")} disabled={currentPage === pages} onClick={() => setPage(currentPage + 1)} /></nav> : null}
  </main></>;
}
