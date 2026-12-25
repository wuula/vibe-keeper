import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { EmptyState, Icon, IconButton, Notice, ToolMark, copyText, toolLabel, type Announce } from "../../components/ui";
import { MessageTime } from "../../components/MessageTime";
import { SessionTime } from "../../components/SessionTime";
import { groupSessionsByProject, toggleCollapsedProject } from "../sessions/sessionProjectGroups";
import { SessionProjectGroup } from "../sessions/SessionProjectGroup";
import { launchMessage, launchStatus, type CreatedRemoteLaunch, type LaunchStatus } from "../projects/projects";
import { remoteOperationId, type RemoteSession } from "./remote";
import { ReplyBody } from "./ReplyBody";
import { mergeHistory, MAX_LOADED_MESSAGES } from "./remoteHistory";
import { remoteReplyGroups } from "./remoteReplyGroups";
import { branchableReplies, useBranch } from "./RemoteBranch";
import { appendPastSessions, listPastSessions, PAST_GROUP_PREVIEW, pastSessionError, readEarlierPastMessages, readPastSession, resumeConfigText, resumePastSession, resumeRefused, resumeUnavailableText, type PastSession, type PastSessionRead } from "./remotePastApi";
import { translate as t, translateCount as tCount } from "../../i18n";

const SEARCH_DELAY_MS = 300;
// An unresolved request stays queryable after leaving the page, so it is never submitted twice.
const unresolved = new Map<string, string>();

/** Layers this page added to the browser history: 1 for the list, 2 for an opened conversation. */
const historyDepth = (state: unknown): number => {
  const depth = state && typeof state === "object" ? (state as { past?: unknown }).past : undefined;
  return depth === 1 || depth === 2 ? depth : 0;
};
const pushDepth = (past: 1 | 2) => {
  try { window.history.pushState({ ...(window.history.state as object | null), vibeRemote: "home", past }, "", window.location.href); }
  catch { /* Without history the page's own buttons still work. */ }
};

/** ADR0581: finished conversations of all four tools; read first, then continue on the computer. */
export function RemotePastSessions({ directory, sessions, onClose, onOpenActive, onResumed, announce }: {
  /** Only this project when opened from a session. */
  directory?: string;
  sessions: readonly RemoteSession[];
  onClose: () => void;
  onOpenActive: (session: RemoteSession) => void;
  onResumed: (launch: CreatedRemoteLaunch) => void;
  announce: Announce;
}) {
  const [selected, setSelected] = useState<PastSession | null>(null);
  const afterLeave = useRef<(() => void) | null>(null);
  const callbacks = useRef(onClose);
  callbacks.current = onClose;
  useEffect(() => {
    if (!historyDepth(window.history.state)) pushDepth(1);
    const onPopState = (event: PopStateEvent) => {
      const depth = historyDepth(event.state);
      if (depth === 2) return;
      setSelected(null);
      if (depth === 1) return;
      callbacks.current();
      afterLeave.current?.();
      afterLeave.current = null;
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, []);
  const back = () => {
    if (historyDepth(window.history.state)) window.history.back();
    else if (selected) setSelected(null);
    else onClose();
  };
  /** Removes this page's history layers first, so Back from the next view returns to the list. */
  const leave = (next: () => void) => {
    const depth = historyDepth(window.history.state);
    if (!depth) { onClose(); next(); return; }
    afterLeave.current = next;
    window.history.go(-depth);
  };
  return <>
    {/* Kept mounted so returning from a conversation keeps the search and scroll position. */}
    <div hidden={!!selected}><PastSessionBrowser directory={directory} onBack={back} onOpen={(session) => { pushDepth(2); setSelected(session); }} /></div>
    {selected ? <PastSessionReader key={selected.session_id} session={selected} active={sessions.find((row) => row.session_id === selected.session_id)}
      onBack={back} onOpenActive={(session) => leave(() => onOpenActive(session))} onResumed={(launch) => leave(() => onResumed(launch))} announce={announce} /> : null}
  </>;
}

function PastSessionBrowser({ directory, onBack, onOpen }: { directory?: string; onBack: () => void; onOpen: (session: PastSession) => void }) {
  const [text, setText] = useState("");
  const [query, setQuery] = useState("");
  const [rows, setRows] = useState<PastSession[] | null>(null);
  const [cursor, setCursor] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState<string[]>([]);
  const [expanded, setExpanded] = useState<string[]>([]);
  const request = useRef<AbortController | null>(null);
  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(text.trim()), SEARCH_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [text]);
  const load = useCallback(async (before?: string) => {
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    setBusy(true);
    setError(null);
    try {
      const page = await listPastSessions({ q: query, directory, before }, controller.signal);
      if (controller.signal.aborted) return;
      setRows((shown) => before && shown ? appendPastSessions(shown, page.sessions) : page.sessions);
      setCursor(page.next_cursor);
    } catch (reason) {
      if (!controller.signal.aborted) setError(pastSessionError(reason));
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  }, [query, directory]);
  useEffect(() => {
    void load();
    return () => request.current?.abort();
  }, [load]);
  const groups = useMemo(() => groupSessionsByProject(rows ?? [], (row) => row.working_directory), [rows]);
  const whole = !!query || !!directory;
  return <section className="remote-sessions remote-past" aria-label={t("历史对话")}>
    <header className="remote-header remote-list-bar">
      <div className="remote-past-heading">
        <button type="button" className="icon-button remote-chat-back" aria-label={t("返回会话列表")} onClick={onBack}><Icon name="arrow" /></button>
        <span className="remote-chat-title"><strong>{t("历史对话")}</strong>{directory ? <small>{directory}</small> : null}</span>
      </div>
      <IconButton icon="refresh" label={t("刷新")} disabled={busy} onClick={() => void load()} />
    </header>
    <div className="remote-session-filters">
      <label className="search"><Icon name="search" /><input type="search" maxLength={200} aria-label={t("搜索历史对话")} placeholder={t("搜索全部历史的标题或项目")} value={text} onChange={(event) => setText(event.target.value)} /></label>
    </div>
    {error ? <Notice tone="warning">{error}</Notice> : null}
    {!rows && busy ? <p className="muted" role="status">{t("正在读取历史对话…")}</p> : null}
    {rows?.length ? <div className="session-project-groups" aria-busy={busy}>{groups.map((group) => {
      const all = whole || expanded.includes(group.path);
      const visible = all ? group.sessions : group.sessions.slice(0, PAST_GROUP_PREVIEW);
      const more = group.sessions.length - visible.length;
      return <SessionProjectGroup compact key={group.path} path={group.path} total={group.sessions.length} visible={visible.length}
        collapsed={collapsed.includes(group.path)} onToggle={() => setCollapsed((paths) => toggleCollapsedProject(paths, group.path))}>
        <ul className="remote-session-list">{visible.map((session) => <li key={session.session_id}>
          <div className="remote-session-card" onClick={() => onOpen(session)}>
            <div className="remote-session-main">
              <div className="remote-session-title"><ToolMark tool={session.tool} /><button type="button" className="remote-session-open"><strong>{session.title}</strong></button></div>
              <div className="remote-session-footer">
                <small className="remote-session-preview">{toolLabel(session.tool)}</small>
                <SessionTime updatedAt={new Date(session.updated_at_ms).toISOString()} />
              </div>
            </div>
          </div>
        </li>)}</ul>
        {more > 0 ? <button type="button" className="text-button remote-past-more" onClick={() => setExpanded((paths) => [...paths, group.path])}>{tCount("还有 {count} 条", more)}</button> : null}
      </SessionProjectGroup>;
    })}</div> : rows && !busy && !error ? <EmptyState title={query ? t("没有匹配的历史对话") : t("没有历史对话")} detail={query ? t("可以换个关键词，搜索范围是标题和项目路径。") : t("正在运行的会话在会话列表中，不在这里显示。")} /> : null}
    {cursor ? <button type="button" className="button subtle remote-history-more" disabled={busy} onClick={() => void load(cursor)}>{busy ? t("正在读取历史对话…") : t("查看更早")}</button> : null}
  </section>;
}

function PastSessionReader({ session, active, onBack, onOpenActive, onResumed, announce }: {
  session: PastSession; active?: RemoteSession; onBack: () => void; onOpenActive: (session: RemoteSession) => void; onResumed: (launch: CreatedRemoteLaunch) => void; announce: Announce;
}) {
  const id = session.session_id;
  const [read, setRead] = useState<PastSessionRead | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [earlier, setEarlier] = useState<{ busy: boolean; error?: string }>({ busy: false });
  const [operation, setOperation] = useState<string | null>(() => unresolved.get(id) ?? null);
  const [submitting, setSubmitting] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const mounted = useRef(true);
  const log = useRef<HTMLDivElement>(null);
  const anchor = useRef<{ height: number; top: number } | null>(null);
  const load = useCallback(async (signal?: AbortSignal) => {
    setError(null);
    try {
      const value = await readPastSession(id, signal);
      if (value.session.session_id !== id || !Array.isArray(value.history?.messages)) throw new Error("Mismatched conversation");
      if (!signal?.aborted && mounted.current) setRead(value);
    } catch (reason) {
      if (!signal?.aborted && mounted.current) setError(pastSessionError(reason));
    }
  }, [id]);
  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    void load(controller.signal);
    return () => { mounted.current = false; controller.abort(); };
  }, [load]);
  useLayoutEffect(() => {
    const node = log.current;
    if (!node || !read) return;
    // Opens at the newest message; loading older ones keeps the reading position.
    node.scrollTop = anchor.current ? anchor.current.top + node.scrollHeight - anchor.current.height : node.scrollHeight;
    anchor.current = null;
  }, [read]);
  const loadEarlier = async () => {
    const cursor = read?.next_cursor;
    if (!cursor || earlier.busy) return;
    setEarlier({ busy: true });
    try {
      const page = await readEarlierPastMessages(id, cursor);
      if (!Array.isArray(page.history?.messages) || page.next_cursor === cursor) throw new Error("Invalid history page");
      if (!mounted.current) return;
      if (log.current) anchor.current = { height: log.current.scrollHeight, top: log.current.scrollTop };
      setRead((old) => old && { ...old, history: mergeHistory(page.history, old.history), next_cursor: page.next_cursor, source_truncated: page.source_truncated });
      setEarlier({ busy: false });
    } catch (reason) { if (mounted.current) setEarlier({ busy: false, error: pastSessionError(reason) }); }
  };
  const settle = (status: LaunchStatus, operationId: string) => {
    if (status.state === "opened") {
      unresolved.delete(id);
      onResumed({ operationId, directory: session.working_directory, name: session.title, tool: session.tool, terminalId: status.terminal_id ?? undefined, sessionId: id });
      return;
    }
    if (status.state === "failed") { unresolved.delete(id); setOperation(null); }
    setMessage(launchMessage(status));
  };
  const resume = async () => {
    if (submitting) return;
    const querying = !!operation;
    const operationId = operation ?? remoteOperationId();
    unresolved.set(id, operationId);
    setOperation(operationId);
    setSubmitting(true);
    setMessage(null);
    try {
      const status = querying ? await launchStatus(operationId) : await resumePastSession(id, operationId);
      if (mounted.current) settle(status, operationId);
      else if (status.state === "opened" || status.state === "failed") unresolved.delete(id);
    } catch (reason) {
      if (!querying && resumeRefused(reason)) {
        // Nothing was opened; the fresh read says why.
        unresolved.delete(id);
        if (mounted.current) { setOperation(null); setMessage(t("没有打开，请查看原因后再试。")); void load(); }
      } else if (mounted.current) {
        setMessage(launchMessage({ operation_id: operationId, state: "outcome_unknown", error: null }));
      }
    } finally { if (mounted.current) setSubmitting(false); }
  };
  const groups = remoteReplyGroups(read?.history.messages ?? [], false);
  const branchable = branchableReplies(groups, active?.status === "in_progress");
  const branch = useBranch({ session_id: id, tool: session.tool, working_directory: session.working_directory, title: read?.session.title ?? session.title }, onResumed);
  const full = (read?.history.messages.length ?? 0) >= MAX_LOADED_MESSAGES;
  const unavailable = read?.resume_unavailable_reason;
  return <section className="remote-chat remote-past-reader" aria-label={t("历史对话")}>
    <header className="remote-chat-head">
      <button type="button" className="icon-button remote-chat-back" aria-label={t("返回历史对话")} onClick={onBack}><Icon name="arrow" /></button>
      <span className="remote-chat-title"><strong>{read?.session.title ?? session.title}</strong><small>{toolLabel(session.tool)} · {session.working_directory}</small></span>
    </header>
    {error ? <Notice tone="warning"><p>{error}</p><button type="button" className="text-button" onClick={() => void load()}>{t("重试")}</button></Notice> : null}
    <div className="remote-chat-body"><div className="remote-chat-log" ref={log}>
      {read?.next_cursor && !full ? <button type="button" className="button subtle remote-history-more" disabled={earlier.busy} onClick={() => void loadEarlier()}>{earlier.busy ? t("正在加载更早记录…") : t("加载更早记录")}</button> : null}
      {full ? <p className="field-hint">{t("本页已达到历史消息数量上限。")}</p> : null}
      {earlier.error ? <Notice tone="warning">{earlier.error}</Notice> : null}
      {!read && !error ? <p className="muted remote-chat-loading" role="status">{t("正在读取原生记录…")}</p> : null}
      {groups.map((group) => <article key={group.id} className={`chat-bubble ${group.role}`}>
        <ReplyBody text={group.text} replying={false} announce={announce} onReveal={() => undefined} />
        <div className="chat-bubble-meta">
          <span>{group.role === "user" ? t("你") : toolLabel(session.tool)}</span>
          <MessageTime recordedAt={group.recordedAt} />
          <span className="chat-bubble-actions">{branchable.has(group.id) ? branch.button(group) : null}<button type="button" className="icon-button" aria-label={t("复制{what}", { what: group.role === "user" ? t("问题") : t("回答") })} onClick={() => void copyText(group.text, announce)}><Icon name="copy" /></button></span>
        </div>
      </article>)}
      {read && !groups.length ? <EmptyState title={t("暂无原生记录")} detail={t("这个会话还没有可读取的 user/assistant 消息。")} /> : null}
    </div></div>
    {branch.dialog}
    {message && !submitting ? <Notice tone="warning">{message}</Notice> : null}
    <footer className="remote-past-resume">
      {active ? <><p>{resumeUnavailableText("already_open")}</p><button type="button" className="button primary" onClick={() => onOpenActive(active)}>{t("进入会话")}</button></>
        : operation && !submitting ? <button type="button" className="button primary" onClick={() => void resume()}>{t("查询结果")}</button>
          : unavailable && !submitting ? <p role="status">{resumeUnavailableText(unavailable)}</p>
            : <><p>{resumeConfigText(read?.session ?? session)}</p><button type="button" className="button primary" aria-busy={submitting} disabled={!read || submitting} onClick={() => void resume()}>{submitting ? t("正在打开…") : t("继续对话")}</button></>}
    </footer>
  </section>;
}
