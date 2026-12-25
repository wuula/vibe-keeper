import { useEffect, useId, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { hasCompletionDot } from "./completionTracker";
import { CompletionBadge } from "../attention/CompletionBadge";
import type { RemoteSession } from "./remote";
import { showCompletionIndicator } from "../../lib/model";
import { EmptyState, Icon, IconButton, ReplyStatus, ToolMark, type Announce } from "../../components/ui";
import { SelectDropdown } from "../../components/SelectDropdown";
import { filterRemoteSessions, REMOTE_PAGE_SIZE, type SessionFilter } from "./remoteNavigation";
import { groupSessionsByProject, pageSessionGroups, toggleCollapsedProject } from "../sessions/sessionProjectGroups";
import { SessionProjectGroup } from "../sessions/SessionProjectGroup";
import { SessionTime } from "../../components/SessionTime";
import { RemoteSessionSheet } from "./RemoteSessionSheet";
import { RemotePushToggle } from "./RemotePush";
import { RemoteModelConfigsDialog } from "./RemoteModelConfigs";
import { RemoteConnectionDiagnostics } from "../access/ConnectionDiagnostics";
import type { PendingRemoteLaunch } from "./remotePendingLaunch";
import { translate as t, translateCount as tCount } from "../../i18n";


export function remoteSessionTitle(session: RemoteSession): string {
  return session.display_name || session.working_directory.split(/[\\/]/).filter(Boolean).at(-1) || session.working_directory;
}

export function RemoteSessionList({ sessions, pendingLaunches = [], onDismissPendingLaunch, onOpenPendingLaunch, filter, onFilter, unread, open, discoveryFailed, createAction, onRefresh, onUpdated, onLogout, logoutBusy = false, onNewSameDirectory, onOpenPast, announce }: {
  createAction?: ReactNode;
  sessions: RemoteSession[];
  pendingLaunches?: PendingRemoteLaunch[];
  onDismissPendingLaunch?: (operationId: string) => void;
  onOpenPendingLaunch?: (launch: PendingRemoteLaunch) => void;
  filter: SessionFilter; onFilter: (value: SessionFilter) => void;
  unread: (session: RemoteSession) => boolean; open: (session: RemoteSession) => void; discoveryFailed: boolean;
  onRefresh?: () => void | Promise<unknown>;
  onUpdated?: () => void | Promise<unknown>;
  onLogout?: () => void;
  logoutBusy?: boolean;
  onNewSameDirectory?: (session: RemoteSession) => void;
  /** ADR0581: past conversations of every project, or only of `directory`. */
  onOpenPast?: (directory?: string) => void;
  announce?: Announce;
}) {
  const filtersId = useId();
  const filtersActive = filter.query.trim() !== "" || filter.tool !== "all" || filter.status !== "all";
  const [filtersOpen, setFiltersOpen] = useState(filtersActive);
  const [moreOpen, setMoreOpen] = useState(false);
  const [configsOpen, setConfigsOpen] = useState(false);
  const [sheetSessionId, setSheetSessionId] = useState<string | null>(null);
  const sheetSession = sheetSessionId ? sessions.find((row) => row.session_id === sheetSessionId) ?? null : null;
  useEffect(() => {
    if (!moreOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        setMoreOpen(false);
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [moreOpen]);
  const matches = filterRemoteSessions(sessions, filter);
  const pages = Math.max(1, Math.ceil(matches.length / REMOTE_PAGE_SIZE));
  const page = Math.max(1, Math.min(filter.page, pages));
  const groups = groupSessionsByProject(matches, (session) => session.working_directory);
  const visibleGroups = pageSessionGroups(groups, (page - 1) * REMOTE_PAGE_SIZE, REMOTE_PAGE_SIZE);
  const pendingByPath = new Map<string, PendingRemoteLaunch[]>();
  const standalonePendingGroups: { path: string; launches: PendingRemoteLaunch[] }[] = [];
  const visiblePathSet = new Set(visibleGroups.map((group) => group.path));
  for (const launch of page === 1 ? pendingLaunches : []) {
    const path = launch.directory;
    if (visiblePathSet.has(path)) {
      const list = pendingByPath.get(path) ?? [];
      list.push(launch);
      pendingByPath.set(path, list);
    } else {
      const existing = standalonePendingGroups.find((item) => item.path === path);
      if (existing) existing.launches.push(launch);
      else standalonePendingGroups.push({ path, launches: [launch] });
    }
  }
  const hasVisibleRows = matches.length > 0 || (page === 1 && pendingLaunches.length > 0);
  const renderPendingCard = (launch: PendingRemoteLaunch) => {
    const clickable = !!launch.sessionId && !!onOpenPendingLaunch;
    return <li key={`pending:${launch.operationId}`}>
      <div
        className={`remote-session-card is-launching${clickable ? " is-clickable" : ""}`}
        aria-busy={!launch.slow || undefined}
        onClick={clickable ? () => onOpenPendingLaunch?.(launch) : undefined}
      >
        <div className="remote-session-main">
          <div className="remote-session-title">
            <ToolMark tool={launch.tool} />
            {clickable
              ? <button type="button" className="remote-session-open"><strong>{launch.name}</strong></button>
              : <span className="remote-session-open"><strong>{launch.name}</strong></span>}
            <span className="source-badge embedded" title={t("内置终端")} aria-label={t("内置终端")}>{t("内")}</span>
            <span className={`remote-launch-spinner${launch.slow ? " is-slow" : ""}`} role="status" aria-label={launch.slow ? t("启动较慢，可点刷新查看") : t("正在启动…")}>
              <Icon name="refresh" />
            </span>
          </div>
          <div className="remote-session-footer">
            <small className="remote-session-preview">
              {launch.slow
                ? t("启动较慢，可点刷新查看")
                : clickable
                  ? t("正在电脑内置终端启动，点击可提前进入…")
                  : t("正在电脑内置终端启动，就绪后自动出现…")}
            </small>
          </div>
        </div>
        {launch.slow && onDismissPendingLaunch ? <button
          type="button"
          className="icon-button remote-session-more"
          aria-label={t("移除启动占位")}
          title={t("移除启动占位")}
          onClick={(event) => { event.stopPropagation(); onDismissPendingLaunch(launch.operationId); }}
        >
          <Icon name="close" />
        </button> : null}
      </div>
    </li>;
  };
  const change = (patch: Partial<SessionFilter>) => onFilter({ ...filter, ...patch, page: 1 });
  return <section className="remote-sessions" aria-label={t("AI 会话列表")}>
    <header className="remote-header remote-list-bar">
      <div className="brand">
        <span className="brand-mark"><Icon name="brand" /></span>
        <span className="remote-list-heading">
          <strong>{t("会话")}</strong>
          <span className="count-badge" aria-label={tCount("{count} 个会话", sessions.length)}>{sessions.length}</span>
        </span>
      </div>
      <div className="remote-list-actions" role="toolbar" aria-label={t("会话列表操作")}>
        <IconButton icon="refresh" label={t("刷新")} onClick={() => void (onRefresh ?? onUpdated)?.()} />
        <button
          type="button"
          className={`icon-button${filtersActive ? " filters-active" : ""}`}
          aria-label={t("筛选会话")}
          title={t("筛选会话")}
          aria-expanded={filtersOpen}
          aria-controls={filtersId}
          onClick={() => setFiltersOpen((value) => !value)}
        >
          <Icon name="filter" />
        </button>
        {createAction}
        <button
          type="button"
          className="icon-button"
          aria-label={t("更多操作")}
          title={t("更多操作")}
          aria-haspopup="dialog"
          onClick={() => setMoreOpen(true)}
        >
          <Icon name="more" />
        </button>
      </div>
    </header>
    {filtersOpen ? <div id={filtersId} className="remote-session-filters">
      <label className="search"><Icon name="search" /><input type="search" aria-label={t("搜索手机会话")} placeholder={t("搜索名称、项目或会话 ID")} value={filter.query} onChange={(event) => change({ query: event.target.value })} /></label>
      <SelectDropdown
        className="remote-filter-select"
        label={t("手机按工具筛选")}
        value={filter.tool}
        minMenuWidth={172}
        options={[
          { value: "all", label: t("全部工具") },
          { value: "codex", label: "Codex" },
          { value: "claude", label: "Claude Code" },
          { value: "antigravity", label: "Antigravity CLI" },
          { value: "pi", label: "pi" },
        ]}
        onChange={(tool) => change({ tool })}
      />
      <SelectDropdown
        className="remote-filter-select"
        label={t("手机按状态筛选")}
        value={filter.status}
        minMenuWidth={156}
        options={[
          { value: "all", label: t("全部状态") },
          { value: "in_progress", label: t("进行中") },
          { value: "completed", label: t("已完成") },
          { value: "failed", label: t("失败") },
          { value: "idle", label: t("空闲") },
          { value: "unknown", label: t("未知") },
          { value: "stale", label: t("数据过期") },
        ]}
        onChange={(status) => change({ status })}
      />
    </div> : null}
    {pages > 1 ? <div className="session-pagination" aria-label={t("手机会话分页")}><span>{t("匹配 {matches} 个 · 第 {page}/{pages} 页", { matches: matches.length, page, pages })}</span><div><IconButton icon="chevron-left" label={t("上一页")} disabled={page <= 1} onClick={() => onFilter({ ...filter, page: page - 1 })} /><IconButton icon="arrow" label={t("下一页")} disabled={page >= pages} onClick={() => onFilter({ ...filter, page: page + 1 })} /></div></div> : null}
    {hasVisibleRows ? <div className="session-project-groups">
      {standalonePendingGroups.map((group) => <SessionProjectGroup compact key={`pending-group:${group.path}`} path={group.path} total={group.launches.length} visible={group.launches.length} collapsed={filter.collapsedProjects?.includes(group.path) ?? false} onToggle={() => onFilter({ ...filter, collapsedProjects: toggleCollapsedProject(filter.collapsedProjects ?? [], group.path) })}>
        <ul className="remote-session-list">{group.launches.map(renderPendingCard)}</ul>
      </SessionProjectGroup>)}
      {visibleGroups.map((group) => {
        const pendingForGroup = pendingByPath.get(group.path) ?? [];
        return <SessionProjectGroup compact key={group.path} path={group.path} total={group.total + pendingForGroup.length} visible={group.sessions.length + pendingForGroup.length} collapsed={filter.collapsedProjects?.includes(group.path) ?? false} onToggle={() => onFilter({ ...filter, collapsedProjects: toggleCollapsedProject(filter.collapsedProjects ?? [], group.path) })}>
    <ul className="remote-session-list">{pendingForGroup.map(renderPendingCard)}{group.sessions.map((session) => {
      const title = remoteSessionTitle(session);
      const showCompletion = showCompletionIndicator(session.status, !discoveryFailed && hasCompletionDot(session), session.stale);
      const kind = session.embedded_terminal ? "embedded" : "native";
      return <li key={session.session_id}>
      <div
        className={`remote-session-card${showCompletion ? " completion-unread" : ""}`}
        onClick={() => open(session)}
        onContextMenu={(event) => { event.preventDefault(); setSheetSessionId(session.session_id); }}
      >
        <div className="remote-session-main">
          <div className="remote-session-title">
            <ToolMark tool={session.tool} />
            <button type="button" className="remote-session-open">
              <strong>{title}</strong>
              {showCompletion ? <CompletionBadge /> : null}
              {unread(session) ? <span className="unread-badge">{t("新消息")}</span> : null}
            </button>
            <span
              className={`source-badge ${kind}`}
              title={session.embedded_terminal ? t("内置终端") : t("外部终端")}
              aria-label={session.embedded_terminal ? t("内置终端") : t("外部终端")}
            >
              {session.embedded_terminal ? t("内") : t("外")}
            </span>
            {session.guard_enabled ? <span className="remote-guard-badge" title={t("守护已开启")} aria-label={t("守护已开启")}><Icon name="shield" /></span> : null}
            {session.stale
              ? <span className="remote-session-flag stale">{t("数据已过期")}</span>
              : session.status === "in_progress"
                ? <ReplyStatus status="working" />
                : session.status === "failed"
                  ? <span className="remote-session-flag failed">{t("回合失败")}</span>
                  : null}
          </div>
          <div className="remote-session-footer">
            <small className="remote-session-preview">{session.not_started ? t("尚未开始对话") : session.preview || t("暂无最近内容。")}</small>
            <SessionTime updatedAt={session.updated_at} />
          </div>
        </div>
        <button
          type="button"
          className="icon-button remote-session-more"
          aria-label={t("会话操作：{name}", { name: title })}
          title={t("会话操作")}
          aria-haspopup="dialog"
          onClick={(event) => { event.stopPropagation(); setSheetSessionId(session.session_id); }}
        >
          <Icon name="more" />
        </button>
      </div>
    </li>; })}</ul>
    </SessionProjectGroup>; })}</div> : <EmptyState title={discoveryFailed ? t("会话读取未完成") : sessions.length ? t("没有匹配的会话") : t("没有打开的 AI 会话")} detail={discoveryFailed ? t("会话来源暂时不可用，请稍后刷新。") : sessions.length ? t("调整搜索或筛选条件后重试。") : t("只有被实时确认仍在运行的 AI 会话会出现；可新建会话，或在电脑上打开会话后刷新。")} />}
    {sheetSession ? <RemoteSessionSheet
      session={sheetSession}
      discoveryFailed={discoveryFailed}
      onClose={() => setSheetSessionId(null)}
      onUpdated={onUpdated ?? (() => undefined)}
      onNewSameDirectory={(target) => onNewSameDirectory?.(target)}
      onOpenPast={onOpenPast}
      announce={announce ?? (() => undefined)}
    /> : null}
    {configsOpen ? <RemoteModelConfigsDialog onClose={() => setConfigsOpen(false)} /> : null}
    {moreOpen ? createPortal(
      <div
        className="remote-sheet-backdrop"
        onClick={(event) => {
          if (event.target === event.currentTarget) setMoreOpen(false);
        }}
      >
        <div className="remote-sheet" role="dialog" aria-modal="true" aria-label={t("更多操作")}>
          <div className="remote-sheet-handle" aria-hidden="true" />
          <header className="remote-sheet-head">
            <div className="remote-sheet-title-row">
              <span className="brand-mark remote-sheet-brand"><Icon name="brand" /></span>
              <strong>Vibe Keeper</strong>
            </div>
            <IconButton icon="close" label={t("关闭")} onClick={() => setMoreOpen(false)} />
          </header>
          <div className="remote-sheet-actions">
            {onOpenPast ? <button type="button" className="remote-sheet-action" onClick={() => { setMoreOpen(false); onOpenPast(); }}>
              <Icon name="history" />
              <span className="remote-sheet-action-label">{t("历史对话")}</span>
            </button> : null}
            <button type="button" className="remote-sheet-action" onClick={() => { setMoreOpen(false); setConfigsOpen(true); }}>
              <Icon name="access" />
              <span className="remote-sheet-action-label">{t("模型配置")}</span>
            </button>
            <RemotePushToggle variant="sheet" />
            <RemoteConnectionDiagnostics variant="sheet" />
            {onLogout ? <>
              <div className="remote-sheet-divider" aria-hidden="true" />
              <button
                type="button"
                className="remote-sheet-action danger"
                disabled={logoutBusy}
                onClick={() => { setMoreOpen(false); onLogout(); }}
              >
                <Icon name="close" />
                <span className="remote-sheet-action-label">{t("退出此设备")}</span>
              </button>
            </> : null}
          </div>
        </div>
      </div>,
      document.body,
    ) : null}
  </section>;
}
