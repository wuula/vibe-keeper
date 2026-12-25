import { placeConversationDiagnostics } from "../../lib/conversationDiagnostics";
import { NewSessionButton } from "../projects/NewSessionButton";
import type { CreatedRemoteLaunch } from "../projects/projects";
import type { NewSessionRequest } from "../projects/newSessionState";
import { createPendingRemoteLaunch, LAUNCH_SLOW_THRESHOLD_MS, reconcilePendingLaunches, syntheticSessionForLaunch, type PendingRemoteLaunch } from "./remotePendingLaunch";
import { RemoteSessionList, remoteSessionTitle } from "./RemoteSessionList";
import { RemotePastSessions } from "./RemotePastSessions";
import { branchableReplies, useBranch } from "./RemoteBranch";
import { RemoteInteractions } from "./RemoteInteractions";
import { RemoteSwitchToBuiltIn, switchOffered } from "./RemoteSwitchToBuiltIn";
import { initialSessionFilter, RemoteReadTracker } from "./remoteNavigation";
import { pushRemoteHistory, readRemoteHistoryState, replaceRemoteHistory, syncInitialRemoteHistory } from "./remoteBrowserHistory";
import { ReplyBody } from "./ReplyBody";
import { ReadPoller } from "../../lib/readPoller";
import { mergeHistory, mergeLatestRead, MAX_LOADED_MESSAGES } from "./remoteHistory";
import { RemoteImageStore, prepareImage, MAX_TOTAL_IMAGE_BYTES } from "./remoteImages";
import { RemoteImagePreview } from "./RemoteImagePreview";
import { compactResultMessage, RemoteCompactSheet, type RemoteCompactResult } from "./RemoteComposerMenu";
import { RemoteFileViewer } from "./RemoteFileViewer";
import { localPathCandidates } from "../../components/localPaths";
import { RemoteRecoveryStore } from "./remoteRecovery";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { applySendStatus, beginSend, finishSend, reconcileSends, type ComposerState } from "./remoteConversationState";
import { conversationStatus } from "../../lib/model";
import { remoteOperationId, remoteRequest, remoteErrorMessage, sendStatusLabel, RemoteHttpError, type SendStatus, type RemoteSession, type RemoteSessionRead, type RemoteHistoryPage } from "./remote";
import { EmptyState, Icon, IconButton, Notice, StatusPill, copyText, toolLabel, utf8Length, type Announce } from "../../components/ui";
import { HelpTooltip } from "../../components/HelpTooltip";
import { remoteReplyGroups, type ReplyGroup } from "./remoteReplyGroups";
import { MessageTime } from "../../components/MessageTime";
import { translate as t } from "../../i18n";


function sessionUri(session: RemoteSession, suffix = ""): string {
  return `/v1/sessions/${encodeURIComponent(session.session_id)}${suffix}`;
}

const MAX_MESSAGE_BYTES = 8192;
const VISIBLE_COMPOSER_HEIGHT = 160;
const FAST_READ_INTERVAL_MS = 2000;
const IDLE_READ_INTERVAL_MS = 5000;
/// After a send the native turn may not be marked in progress yet, so keep the fast cadence while
/// the assistant is most likely answering.
const SEND_FAST_WINDOW_MS = 30000;
const COMPACT_POLL_MS = 3000;
/// Slightly longer than the Service waits for the native result (ADR0577).
const COMPACT_POLL_LIMIT_MS = 330_000;

type RemoteDiagnostic = NonNullable<NonNullable<RemoteSessionRead["history"]>["diagnostics"]>[number];
type RemoteTimelineItem = { kind: "message"; group: ReplyGroup } | { kind: "diagnostic"; diagnostic: RemoteDiagnostic };

function sendUnavailableExplanation(active: RemoteSession, conversation: RemoteSession | null): string {
  if (active.stale) return t("会话来源暂时不可用，当前内容已过期；恢复后才能发送。");
  const reason = conversation?.actions.send_unavailable_reason;
  if (active.tool === "antigravity") {
    if (reason === "session_busy") return t("agy 正在回复，结束后可发送新消息；也可以先停止回复。");
    if (reason === "external_terminal") return t("这个 agy 在电脑的外部终端中运行，手机只能查看。可以把它切换到电脑上的 Vibe Keeper 内置终端，之后就能从手机发送。");
    if (reason === "workspace_untrusted") return t("这个目录尚未在电脑上的 agy 中信任，请先在电脑内置终端确认信任后再从手机发送。");
    if (reason === "hook_not_ready") return t("电脑内置终端里的 agy 正在启动，稍候即可从手机发送。");
    return t("只有在电脑上 Vibe Keeper 内置终端中运行的 Antigravity CLI 可以从手机发送；系统终端或外部终端里的会话只能查看。");
  }
  if (reason === "external_integration_disabled") {
    return t("这个 Claude 在电脑的外部终端启动，尚未接入 Vibe Keeper，目前只能查看记录。可以把它切换到电脑上的 Vibe Keeper 内置终端后从手机发送；也可以在电脑上开启外部终端接入，再在该终端重新打开会话。");
  }
  if (reason === "session_busy") {
    return active.tool === "pi"
      ? t("pi 正在回复，结束后可发送新消息；也可以先停止回复。")
      : t("Claude 正在处理任务或等待交互，空闲后可发送新消息；问题和审批请使用上方卡片。");
  }
  if (reason === "hook_not_ready" || reason === "native_input_unavailable") {
    return active.tool === "pi"
      ? t("当前 pi 的消息连接不可用，请在电脑上重新打开这个 pi 会话；仍可继续阅读。")
      : t("当前 Claude 的消息连接不可用，请在电脑重新打开 Claude 会话，并确认使用受支持版本；仍可阅读和处理已接入的问题、审批。");
  }
  if (reason === "identity_unverified") return t("无法确认会话进程身份，发送已暂停；可继续阅读。");
  return t("当前会话暂不支持已确认发送，可继续阅读。");
}

function disabledComposerPlaceholder(active: RemoteSession, conversation: RemoteSession | null): string {
  if (active.stale) return t("会话暂不可用");
  const reason = conversation?.actions.send_unavailable_reason;
  if (reason === "session_busy") return t("正在回复，暂时无法输入");
  if (active.tool === "antigravity" && reason === "hook_not_ready") return t("正在启动，稍候可输入");
  if (active.tool === "antigravity" && reason === "workspace_untrusted") return t("目录未信任，暂时无法输入");
  if ((active.tool === "antigravity" && reason === "external_terminal") || reason === "external_integration_disabled") {
    return t("外部终端会话，仅可查看");
  }
  return t("当前会话仅可查看");
}

function remoteTimeline(groups: ReplyGroup[], placement: ReturnType<typeof placeConversationDiagnostics>): RemoteTimelineItem[] {
  const items: RemoteTimelineItem[] = [];
  for (const group of groups) {
    items.push({ kind: "message", group });
    for (const diagnostic of group.lastMessageId ? placement.after.get(group.lastMessageId) ?? [] : []) {
      items.push({ kind: "diagnostic", diagnostic });
    }
  }
  for (const diagnostic of placement.tail) items.push({ kind: "diagnostic", diagnostic });
  return items;
}

export function RemoteSessions({ sessions, refresh, boostRefresh, onLogout, logoutBusy = false, announce, discoveryFailed = false, recoveryScope = null, liveEvents = false, invalidation = 0, reconnection = 0 }: { liveEvents?: boolean; invalidation?: number; reconnection?: number; recoveryScope?: string | null; discoveryFailed?: boolean; sessions: RemoteSession[]; refresh: () => void | Promise<unknown>; boostRefresh?: (durationMs?: number) => void; onLogout?: () => void; logoutBusy?: boolean; announce: Announce }) {
  const storageFailed = useRef(false);
  const [recovery] = useState(() => { try { return recoveryScope ? new RemoteRecoveryStore(recoveryScope) : null; } catch { storageFailed.current = true; return null; } });
  const imageStore = useRef(new RemoteImageStore());
  const fileInput = useRef<HTMLInputElement>(null);
  const recovered = useRef(new Set<string>());
  const [filter, setFilter] = useState(initialSessionFilter);
  const completionRead = useRef<{ id: string; record: RemoteSessionRead } | null>(null);
  const readTracker = useRef(new RemoteReadTracker());
  useEffect(() => { readTracker.current.observe(sessions); render((value) => value + 1); }, [sessions, discoveryFailed]);
  const [active, setActive] = useState<RemoteSession | null>(null);
  const [past, setPast] = useState<{ directory?: string } | null>(null);
  const [newSessionRequest, setNewSessionRequest] = useState<NewSessionRequest>();
  const [pendingLaunches, setPendingLaunches] = useState<PendingRemoteLaunch[]>([]);
  useEffect(() => {
    setPendingLaunches((previous) => {
      const next = reconcilePendingLaunches(previous, sessions);
      return next.length === previous.length ? previous : next;
    });
  }, [sessions]);
  useEffect(() => {
    const activePending = pendingLaunches.filter((item) => !item.slow);
    if (!activePending.length) return;
    const earliest = Math.min(...activePending.map((item) => item.startedAt + LAUNCH_SLOW_THRESHOLD_MS));
    const timer = window.setTimeout(() => {
      const now = Date.now();
      setPendingLaunches((previous) => previous.map((item) => !item.slow && now - item.startedAt >= LAUNCH_SLOW_THRESHOLD_MS ? { ...item, slow: true } : item));
    }, Math.max(0, earliest - Date.now()));
    return () => window.clearTimeout(timer);
  }, [pendingLaunches]);
  const handleRemoteLaunched = (launch: CreatedRemoteLaunch) => {
    setPendingLaunches((previous) => [
      createPendingRemoteLaunch(launch, sessionsRef.current),
      ...previous.filter((item) => item.operationId !== launch.operationId),
    ]);
    boostRefresh?.(LAUNCH_SLOW_THRESHOLD_MS);
  };
  const [menuOpen, setMenuOpen] = useState(false);
  const closeMenu = useCallback(() => setMenuOpen(false), []);
  const [compacting, setCompacting] = useState<ReadonlySet<string>>(new Set());
  const [viewingPaths, setViewingPaths] = useState<string[] | null>(null);
  const activeDirectory = active?.working_directory;
  useEffect(() => { setViewingPaths(null); setMenuOpen(false); }, [active?.session_id]);
  const activeId = useRef<string | undefined>(undefined);
  activeId.current = active?.session_id;
  const sessionsRef = useRef(sessions);
  sessionsRef.current = sessions;
  const pendingBack = useRef<"home" | "session" | null>(null);
  const pendingOpen = useRef<RemoteSession | null>(null);
  const [interactionSession, setInteractionSession] = useState<string | null>(null);
  const interactionPending = !!active && interactionSession === active.session_id;
  type SessionMemory = ComposerState & { imageBusy?: boolean; preparingSend?: boolean; imageError?: string; loadedEarlier?: boolean; loadingEarlier?: boolean; historyError?: string; stop?: { turn: string; phase: "stopping" | "confirmed" | "unknown" | "failed"; message?: string }; record: RemoteSessionRead | null; readError: string | null; reading: boolean; follow: boolean; scrollTop: number; recentSendAt: number | null };
  const memories = useRef(new Map<string, SessionMemory>());
  const mounted = useRef(true);
  const [, render] = useState(0);
  const detailPoller = useRef<{ id: string; poller: ReadPoller } | null>(null);
  // ADR0491/0504: relative paths try the session directory, then folders of absolute paths this
  // conversation already named; the Service picks the first that exists when the user opens it.
  const openPath = useCallback((path: string) => {
    const texts = (activeId.current ? memories.current.get(activeId.current)?.record?.history?.messages ?? [] : []).map(message => message.text);
    const candidates = localPathCandidates(path, activeDirectory, texts);
    if (candidates.length) {
      if (activeId.current && readRemoteHistoryState(window.history.state)?.vibeRemote !== "file") {
        pushRemoteHistory(window.history, { vibeRemote: "file", sessionId: activeId.current }, window.location.href);
      }
      setViewingPaths(candidates);
    }
    else announce(t("无法确定文件位置：会话没有工作目录。"), "warning");
  }, [activeDirectory, announce]);
  const closeFileViewer = useCallback(() => {
    setViewingPaths(null);
    if (readRemoteHistoryState(window.history.state)?.vibeRemote === "file") {
      pendingBack.current = "session";
      try { window.history.back(); } catch { pendingBack.current = null; }
    }
  }, []);
  const log = useRef<HTMLDivElement>(null);
  const prepend = useRef<{ id: string; height: number; top: number } | null>(null);
  const composer = useRef<HTMLTextAreaElement>(null);
  const memory = (id: string): SessionMemory => {
    const known = memories.current.get(id);
    if (known) return known;
    let saved: ComposerState | undefined;
    try { saved = id ? recovery?.load(id) : undefined; } catch { storageFailed.current = true; }
    for (const send of saved?.sends ?? []) if (send.phase === "failed") recovered.current.add(`${id}\0${send.id}`);
    const value: SessionMemory = { draft: "", sends: [], ...saved, record: null, readError: null, reading: false, follow: true, scrollTop: 0, recentSendAt: null };
    memories.current.set(id, value);
    return value;
  };
  const update = (id: string, apply: (previous: SessionMemory) => SessionMemory) => {
    if (!mounted.current) return;
    const previous = memory(id);
    const next = apply(previous);
    memories.current.set(id, next);
    if (recoveryScope) {
      const retained = new Set([...(next.images ?? []), ...next.sends.flatMap(send => send.images ?? [])].map(image => image.id));
      for (const image of [...(previous.images ?? []), ...previous.sends.flatMap(send => send.images ?? [])]) {
        // An unknown send retains its attachments even after the editable draft is removed.
        if (!retained.has(image.id)) void imageStore.current.remove(recoveryScope, id, image.id).catch(() => undefined);
      }
    }
    try { if (id) recovery?.save(id, next, active?.session_id === id); } catch { storageFailed.current = true; }
    render((value) => value + 1);
  };
  const state = active ? memory(active.session_id) : memory("");
  useEffect(() => {
    let restored: RemoteSession | null = null;
    try {
      const id = recovery?.active();
      if (id) restored = sessionsRef.current.find(row => row.session_id === id) ?? null;
      if (restored) setActive(restored);
    } catch { storageFailed.current = true; render(value => value + 1); }
    syncInitialRemoteHistory(window.history, restored?.session_id ?? null, window.location.href);
  }, [recovery]);
  useEffect(() => {
    const onPopState = (event: PopStateEvent) => {
      const next = readRemoteHistoryState(event.state);
      const backTarget = pendingBack.current;
      if (backTarget) {
        if (backTarget === "home" && next?.vibeRemote === "session") {
          try { window.history.back(); return; } catch { pendingBack.current = null; }
        }
        pendingBack.current = null;
        const queued = pendingOpen.current;
        pendingOpen.current = null;
        if (queued) {
          if (readRemoteHistoryState(window.history.state)?.vibeRemote !== "home") {
            replaceRemoteHistory(window.history, { vibeRemote: "home" }, window.location.href);
          }
          pushRemoteHistory(window.history, { vibeRemote: "session", sessionId: queued.session_id }, window.location.href);
          return;
        }
        if (backTarget === "session" && next?.vibeRemote === "session") return;
        if (backTarget === "home" && (!next || next.vibeRemote === "home")) return;
      }
      if (!next || next.vibeRemote === "home") {
        setViewingPaths(null);
        try { recovery?.select(null); } catch { storageFailed.current = true; }
        setActive(null);
        return;
      }
      if (next.vibeRemote === "session") {
        setViewingPaths(null);
        if (activeId.current === next.sessionId) return;
        const target = sessionsRef.current.find(row => row.session_id === next.sessionId) ?? null;
        if (target) {
          try { recovery?.save(target.session_id, memory(target.session_id), true); } catch { storageFailed.current = true; }
          setActive(target);
        } else {
          try { recovery?.select(null); } catch { storageFailed.current = true; }
          setActive(null);
          replaceRemoteHistory(window.history, { vibeRemote: "home" }, window.location.href);
        }
        return;
      }
      // Forward into an unpersisted file entry stays in the session view without storing paths in history.
      setViewingPaths(null);
      if (activeId.current !== next.sessionId) {
        const target = sessionsRef.current.find(row => row.session_id === next.sessionId) ?? null;
        if (target) {
          try { recovery?.save(target.session_id, memory(target.session_id), true); } catch { storageFailed.current = true; }
          setActive(target);
        } else {
          try { recovery?.select(null); } catch { storageFailed.current = true; }
          setActive(null);
          replaceRemoteHistory(window.history, { vibeRemote: "home" }, window.location.href);
        }
      }
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, [recovery]);
  const { record, readError, reading, draft, follow, recentSendAt } = state;
  const sending = state.sends.some((send) => send.phase === "sending");
  const pending = state.sends.filter((send) => send.phase !== "failed" && !send.matchedId);
  const failures = state.sends.filter((send) => send.phase === "failed");
  const conversation = record?.conversation ?? active;
  const tooLong = utf8Length(draft) > MAX_MESSAGE_BYTES;
  const sendCapable = conversation?.actions.send === true && !active?.stale;
  const imageCapable = record?.image_send === true && !!recoveryScope;
  const compactBusy = !!active && compacting.has(active.session_id);
  const canSend = sendCapable && !compactBusy && !!record?.history && !readError && !sending && !interactionPending && !state.imageBusy && !state.preparingSend && (draft.trim().length > 0 || !!state.images?.length) && (!state.images?.length || imageCapable) && !tooLong;
  const launching = !!active && pendingLaunches.some((item) => item.sessionId === active.session_id);
  const eventFeedLive = useRef(liveEvents);
  eventFeedLive.current = liveEvents;
  const fastRefresh = useRef(false);
  fastRefresh.current = pending.length > 0 || recentSendAt !== null || conversation?.status === "in_progress"
    || (active?.tool === "antigravity" && conversation?.not_started === true && !sendCapable)
    || (launching && !sendCapable);
  const fresh = !!record && !active?.stale && !readError;
  const diagnostics = record?.history?.diagnostics ?? [];
  const terminalErrorCovered = diagnostics.some((diagnostic) =>
    (!!conversation?.native_turn_id && diagnostic.native_turn_id === conversation.native_turn_id)
    || (!!record?.error_detail && diagnostic.text === record.error_detail));
  const replyFailed = fresh && !terminalErrorCovered && (conversation?.status === "failed" || !!record?.error_detail);
  const running = conversation?.status === "in_progress";
  const awaitingReply = fresh && (running || (sending && !["failed", "closed"].includes(conversation?.status ?? "unknown"))
    || (recentSendAt !== null && conversation?.status === "idle" && state.sends.some(send => send.phase === "confirmed" && !send.answered)));
  const placement = placeConversationDiagnostics(record?.history?.messages ?? [], diagnostics);
  const groups = remoteReplyGroups(record?.history?.messages ?? [], awaitingReply && !interactionPending, conversation?.native_turn_id, pending.at(-1)?.id, new Set(placement.after.keys()));
  const placeholder = groups.at(-1)?.text === "" ? groups.pop() : undefined;
  const timeline = remoteTimeline(groups, placement);
  const stop = state.stop?.turn === conversation?.native_turn_id ? state.stop : undefined;
  const canStop = fresh && running && conversation?.actions.stop === true && !!conversation.native_turn_id
    && (!stop || stop.phase === "failed");
  const setFollow = (value: boolean) => { if (active) update(active.session_id, (old) => ({ ...old, follow: value })); };
  const scrollToLatest = useCallback(() => {
    // Read the live preference: a scroll event may have paused following before React renders.
    if (active && memories.current.get(active.session_id)?.follow !== false && log.current) {
      log.current.scrollTop = log.current.scrollHeight;
    }
  }, [active?.session_id]);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; memories.current.clear(); };
  }, []);
  useEffect(() => {
    setActive((current) => current ? sessions.find((session) => session.session_id === current.session_id) ?? current : current);
  }, [sessions]);
  useEffect(() => {
    if (!active || recentSendAt === null) return;
    const id = active.session_id;
    const timer = setTimeout(() => update(id, (old) => ({ ...old, recentSendAt: null })), Math.max(0, SEND_FAST_WINDOW_MS - (Date.now() - recentSendAt)));
    return () => clearTimeout(timer);
  }, [active?.session_id, recentSendAt]);
  useEffect(() => {
    const target = active;
    if (!target) return;
    const poller = new ReadPoller(async (signal) => {
      update(target.session_id, (old) => ({ ...old, reading: true }));
      try {
        const value = await remoteRequest<RemoteSessionRead>(sessionUri(target), undefined, signal);
        if (value.conversation.session_id !== target.session_id) throw new Error("Mismatched session");
        if (!signal.aborted) {
          update(target.session_id, old => {
            const merged = mergeLatestRead(old.record, value, !!old.loadedEarlier);
            completionRead.current = { id: target.session_id, record: merged };
            return { ...old, record: merged, readError: null, sends: reconcileSends(old.sends, value.history?.messages ?? []) };
          });
        }
      } catch (reason) { if (!signal.aborted) update(target.session_id, (old) => ({ ...old, readError: remoteErrorMessage(reason) })); }
      finally { if (!signal.aborted) update(target.session_id, (old) => ({ ...old, reading: false })); }
    }, () => fastRefresh.current ? FAST_READ_INTERVAL_MS : eventFeedLive.current ? 30_000 : IDLE_READ_INTERVAL_MS);
    detailPoller.current = { id: target.session_id, poller };
    void poller.refresh();
    return () => { poller.dispose(); detailPoller.current = null; };
  }, [active?.session_id]);
  useEffect(() => {
    const loaded = completionRead.current;
    if (!active || active.stale || document.hidden || !record?.history || loaded?.id !== active.session_id || loaded.record !== record) return;
    readTracker.current.markRead(active.session_id, record.conversation.latest_message_id ?? record.history.messages.at(-1)?.id);
    render((value) => value + 1);
  }, [record, active?.session_id]);
  useEffect(scrollToLatest, [record, state.sends, follow, scrollToLatest]);
  useEffect(() => { if (active && log.current && !follow) log.current.scrollTop = memory(active.session_id).scrollTop; }, [active?.session_id]);
  useEffect(() => {
    const node = composer.current;
    if (!node) return;
    node.style.height = "auto";
    node.style.height = `${Math.min(node.scrollHeight, VISIBLE_COMPOSER_HEIGHT)}px`;
  }, [draft, active?.session_id]);

  useLayoutEffect(() => {
    const anchor = prepend.current;
    if (anchor && log.current && anchor.id === active?.session_id) {
      log.current.scrollTop = anchor.top + log.current.scrollHeight - anchor.height;
      prepend.current = null;
    }
  }, [record]);
  const loadEarlier = async () => {
    const target = active;
    if (!target) return;
    const current = memory(target.session_id);
    const cursor = current.record?.next_cursor;
    if (!cursor || current.loadingEarlier || (current.record?.history?.messages.length ?? 0) >= MAX_LOADED_MESSAGES) return;
    const id = target.session_id;
    update(id, old => ({ ...old, loadingEarlier:true, historyError:undefined, follow:false }));
    try {
      const page = await remoteRequest<RemoteHistoryPage>(sessionUri(target, `/history?before=${encodeURIComponent(cursor)}`));
      if (!Array.isArray(page.history?.messages) || page.history.messages.length > 50 || page.next_cursor === cursor) throw new Error("Invalid history page");
      if (memory(id).record?.next_cursor !== cursor) return;
      if (activeId.current === id && log.current) prepend.current = { id, height:log.current.scrollHeight, top:log.current.scrollTop };
      update(id, old => ({ ...old, loadedEarlier:true, record: old.record && old.record.history ? { ...old.record, history:mergeHistory(page.history,old.record.history), next_cursor:page.next_cursor, source_truncated:page.source_truncated } : old.record }));
    } catch (reason) { update(id, old => ({ ...old, historyError:remoteErrorMessage(reason) })); }
    finally { update(id, old => ({ ...old, loadingEarlier:false })); }
  };
  /** ADR0581: the continued conversation keeps its identity, so its chat opens immediately. */
  const openResumed = (launch: CreatedRemoteLaunch) => {
    handleRemoteLaunched(launch);
    const target = syntheticSessionForLaunch(createPendingRemoteLaunch(launch, []));
    if (target) open({ ...target, not_started: false });
  };
  const branch = useBranch(active ? { session_id: active.session_id, tool: active.tool, working_directory: active.working_directory, title: remoteSessionTitle(active) } : null, openResumed);
  const open = (session: RemoteSession) => {
    try { recovery?.save(session.session_id, memory(session.session_id), true); } catch { storageFailed.current = true; }
    if (pendingBack.current === "home") {
      pendingOpen.current = session;
      setActive(session);
      return;
    }
    const current = readRemoteHistoryState(window.history.state);
    if (current?.vibeRemote !== "session" || current.sessionId !== session.session_id) {
      if (current?.vibeRemote !== "home") replaceRemoteHistory(window.history, { vibeRemote: "home" }, window.location.href);
      pushRemoteHistory(window.history, { vibeRemote: "session", sessionId: session.session_id }, window.location.href);
    }
    setActive(session);
  };
  const close = () => {
    setViewingPaths(null);
    try { recovery?.select(null); } catch { storageFailed.current = true; }
    setActive(null);
    pendingOpen.current = null;
    const current = readRemoteHistoryState(window.history.state);
    if (current?.vibeRemote === "session" || current?.vibeRemote === "file") {
      pendingBack.current = "home";
      try { window.history.back(); } catch { pendingBack.current = null; }
    }
  };
  const selectImages = async (files: File[]) => {
    const target = active;
    if (!target || !recoveryScope || !imageCapable || memory(target.session_id).imageBusy || memory(target.session_id).preparingSend) return;
    const id = target.session_id;
    update(id, old => ({ ...old, imageBusy: true, imageError: undefined }));
    try {
      const current = memory(id).images ?? [];
      if (current.length + files.length > 4) throw new Error("count");
      const additions: Awaited<ReturnType<typeof prepareImage>>[] = [];
      let total = current.reduce((sum, image) => sum + image.size, 0);
      for (const file of files) {
        const image = await prepareImage(file, remoteOperationId());
        total += image.ref.size;
        if (total > MAX_TOTAL_IMAGE_BYTES) throw new Error("size");
        additions.push(image);
      }
      for (const image of additions) {
        if (!mounted.current) return;
        await imageStore.current.put(recoveryScope, id, image.ref, image.dataUrl);
      }
      update(id, old => ({ ...old, images: [...current, ...additions.map(image => image.ref)], draftRevision: (old.draftRevision ?? 0) + 1 }));
    } catch { update(id, old => ({ ...old, imageError: t("图片处理或保存失败。请使用 PNG、JPEG、WebP，最多 4 张，处理后每张 2 MiB、合计 4 MiB。") })); }
    finally { update(id, old => ({ ...old, imageBusy: false })); }
  };
  const promoteSession = (fromId: string, toSessionId: string) => {
    if (!toSessionId || toSessionId === fromId) return;
    const previous = memories.current.get(fromId);
    memories.current.delete(fromId);
    try { recovery?.save(fromId, { draft: "", sends: [] }, false); } catch { storageFailed.current = true; }
    const currentTarget = activeId.current === fromId ? active : sessions.find(row => row.session_id === fromId) ?? null;
    const nextSession: RemoteSession = sessions.find(row => row.session_id === toSessionId) ?? {
      ...(currentTarget ?? {
        session_id: toSessionId,
        tool: "antigravity",
        working_directory: "",
        preview: "",
        status: "in_progress",
        actions: { send: false, stop: false, fork: false, guard: false },
      }),
      session_id: toSessionId,
      not_started: false,
      status: "in_progress",
    };
    update(toSessionId, old => ({ ...old, follow: true, recentSendAt: previous?.recentSendAt ?? Date.now() }));
    if (activeId.current === fromId) {
      try { recovery?.save(toSessionId, memory(toSessionId), true); } catch { storageFailed.current = true; }
      const current = readRemoteHistoryState(window.history.state);
      if (current?.vibeRemote === "session" || current?.vibeRemote === "file") {
        replaceRemoteHistory(window.history, { vibeRemote: current.vibeRemote, sessionId: toSessionId }, window.location.href);
      }
      setActive(nextSession);
    }
  };
  const send = async () => {
    const target = active;
    if (!target || !canSend || memory(target.session_id).preparingSend || memory(target.session_id).sends.some(item => item.phase === "sending")) return;
    const id = target.session_id;
    const snapshot = memory(id);
    update(id, old => ({ ...old, preparingSend: true, imageError: undefined }));
    let images: string[] = [];
    try {
      images = await Promise.all((snapshot.images ?? []).map(async image => {
        const data = recoveryScope && await imageStore.current.get(recoveryScope, id, image.id);
        if (!data) throw new Error("Missing image");
        return data;
      }));
    } catch {
      update(id, old => ({ ...old, preparingSend: false, imageError: t("图片无法恢复，请移除后重新选择；消息尚未发送。") }));
      return;
    }
    if (!mounted.current) return;
    const operationId = remoteOperationId();
    update(id, old => ({ ...old, ...beginSend(old, operationId, old.record?.history?.messages ?? []), preparingSend: false, follow: true, recentSendAt: Date.now() }));
    try {
      const result = await remoteRequest<{ accepted: boolean; native_action_id: string; session_id?: string }>(sessionUri(target, images.length ? "/image-messages" : "/messages"), { operation_id: operationId, text: snapshot.draft, ...(images.length ? { images } : {}) });
      if (result?.accepted !== true || !result.native_action_id) throw new Error("Unconfirmed send");
      update(id, old => ({ ...old, ...finishSend(old, operationId, true) }));
      const promoted = result.session_id && result.session_id !== id ? result.session_id : null;
      if (promoted) promoteSession(id, promoted);
      if (mounted.current) { announce(t("消息已确认发送。")); if (!promoted && detailPoller.current?.id === id) void detailPoller.current.poller.refresh(); void Promise.resolve(refresh()).catch(() => undefined); }
    } catch (reason) {
      const error = reason instanceof RemoteHttpError && [400, 401, 403, 404, 409, 413, 429, 501].includes(reason.status) ? remoteErrorMessage(reason) : undefined;
      update(id, old => { const next = finishSend(old, operationId, false); return { ...old, ...next,
        sends: next.sends.map(item => item.id === operationId ? { ...item, error } : item) }; });
      if (mounted.current) announce(t("发送结果未确认，草稿已保留。"), "warning");
    }
  };
  /** ADR0577: requested once; afterwards only the original operation is queried. */
  const compactContext = async () => {
    const target = active;
    if (!target || compacting.has(target.session_id)) return;
    const id = target.session_id;
    const operationId = remoteOperationId();
    setCompacting(old => new Set(old).add(id));
    let state: RemoteCompactResult["state"] = "running";
    try {
      try {
        state = (await remoteRequest<RemoteCompactResult>(sessionUri(target, "/compact"), { operation_id: operationId })).state;
      } catch (reason) {
        // A definite refusal ends here; a lost answer may still have started the compaction.
        if (reason instanceof RemoteHttpError && reason.status < 500) {
          if (mounted.current) announce(reason.status === 404 && !reason.code ? t("电脑端版本较旧，请更新后再压缩。") : remoteErrorMessage(reason), "warning");
          return;
        }
        if (reason instanceof RemoteHttpError && reason.status === 501) {
          if (mounted.current) announce(remoteErrorMessage(reason), "warning");
          return;
        }
      }
      if (state === "running" && mounted.current) announce(t("已开始压缩上下文。"));
      const deadline = Date.now() + COMPACT_POLL_LIMIT_MS;
      while (state === "running" && mounted.current) {
        if (Date.now() >= deadline) { state = "unknown"; break; }
        await new Promise(resolve => setTimeout(resolve, COMPACT_POLL_MS));
        try { state = (await remoteRequest<RemoteCompactResult>(sessionUri(target, `/compact/${operationId}`))).state; } catch { /* Keep querying until the limit. */ }
      }
      if (!mounted.current || state === "running") return;
      announce(compactResultMessage(state), state === "completed" ? undefined : "warning");
      if (detailPoller.current?.id === id) void detailPoller.current.poller.refresh();
    } finally {
      if (mounted.current) setCompacting(old => { const next = new Set(old); next.delete(id); return next; });
    }
  };
  const stopReply = async () => {
    const target = active;
    const turn = conversation?.native_turn_id;
    if (!target || !turn || !canStop || memory(target.session_id).stop?.phase === "stopping") return;
    const id = target.session_id;
    update(id, old => ({ ...old, stop: { turn, phase: "stopping" } }));
    try {
      const result = await remoteRequest<{ accepted: boolean }>(sessionUri(target, "/stop"), { operation_id: remoteOperationId(), native_turn_id: turn });
      if (result?.accepted !== true) throw new Error("Unconfirmed stop");
      update(id, old => ({ ...old, stop: { turn, phase: "confirmed", message: t("已请求停止，守护已关闭。") }, recentSendAt: null }));
    } catch (reason) {
      const known = reason instanceof RemoteHttpError && [400, 401, 403, 404, 409, 429, 501].includes(reason.status);
      update(id, old => ({ ...old, stop: { turn, phase: known ? "failed" : "unknown",
        message: known ? remoteErrorMessage(reason) : t("停止结果未确认，请核对电脑端；不会自动再次停止。") } }));
    } finally {
      if (mounted.current) {
        if (detailPoller.current?.id === id) void detailPoller.current.poller.refresh();
        void Promise.resolve(refresh()).catch(() => undefined);
      }
    }
  };
  const querySend = async (operationId: string, quiet = false) => {
    const target = active;
    if (!target || memory(target.session_id).sends.find((send) => send.id === operationId)?.checking) return;
    const id = target.session_id;
    update(id, (old) => ({ ...old, sends: old.sends.map((send) => send.id === operationId ? { ...send, checking: true, queryError: undefined } : send) }));
    try {
      const result = await remoteRequest<SendStatus>(sessionUri(target, `/operations/${encodeURIComponent(operationId)}`));
      if (result.operation_id !== operationId || !["pending", "succeeded", "failed", "outcome_unknown", "not_found"].includes(result.state)) throw new Error("Invalid receipt");
      update(id, (old) => ({ ...old, ...applySendStatus(old, result) }));
      const promoted = result.state === "succeeded" && result.session_id && result.session_id !== id ? result.session_id : null;
      if (promoted) promoteSession(id, promoted);
      if (mounted.current && !quiet) announce(sendStatusLabel(result.state));
      if (promoted) void Promise.resolve(refresh()).catch(() => undefined);
      else if (result.state === "succeeded" && detailPoller.current?.id === id) void detailPoller.current.poller.refresh();
    } catch (reason) {
      const queryError = reason instanceof RemoteHttpError && [404, 501].includes(reason.status) ? t("当前服务不支持发送结果查询，请更新服务。") : remoteErrorMessage(reason);
      update(id, (old) => ({ ...old, sends: old.sends.map((send) => send.id === operationId ? { ...send, queryError } : send) }));
    } finally {
      update(id, (old) => ({ ...old, sends: old.sends.map((send) => send.id === operationId ? { ...send, checking: false } : send) }));
    }
  };
  useEffect(() => {
    if (!active) return;
    for (const send of memory(active.session_id).sends) {
      const key = `${active.session_id}\0${send.id}`;
      if (recovered.current.delete(key)) void querySend(send.id);
    }
  }, [active?.session_id]);
  useEffect(() => {
    detailPoller.current?.poller.invalidate();
  }, [invalidation]);
  useEffect(() => {
    if (!active || document.hidden) return;
    const id = active.session_id;
    const unknown = memory(id).sends.filter(send => send.phase === "failed");
    void Promise.allSettled(unknown.map(send => querySend(send.id, true))).then(() => {
      if (mounted.current && detailPoller.current?.id === id) detailPoller.current.poller.invalidate();
    });
  }, [reconnection]);
  const storageWarning = storageFailed.current ? <Notice tone="warning">{t("浏览器无法保存恢复记录，刷新可能丢失草稿和未确认消息。")}</Notice> : null;
  if (!active && past) return <>{storageWarning}<RemotePastSessions directory={past.directory} sessions={sessions} onClose={() => setPast(null)} onOpenActive={open} onResumed={openResumed} announce={announce} /></>;
  if (!active) return <>{storageWarning}<RemoteSessionList onOpenPast={(directory) => setPast({ directory })} createAction={<NewSessionButton remote compact openRequest={newSessionRequest} onCreated={refresh} onRemoteLaunched={handleRemoteLaunched} announce={announce} />} sessions={sessions} pendingLaunches={pendingLaunches} onDismissPendingLaunch={(operationId) => setPendingLaunches((previous) => previous.filter((item) => item.operationId !== operationId))} onOpenPendingLaunch={(launch) => { const synthetic = syntheticSessionForLaunch(launch); if (synthetic) open(synthetic); }} filter={filter} onFilter={setFilter} unread={(session) => readTracker.current.unread(session)} open={open} discoveryFailed={discoveryFailed} onRefresh={refresh} onUpdated={refresh} onLogout={onLogout} logoutBusy={logoutBusy} onNewSameDirectory={(target) => setNewSessionRequest((previous) => ({ sequence: (previous?.sequence ?? 0) + 1, preset: { directory: target.working_directory, tool: target.tool } }))} announce={announce} /></>;

  const branchable = conversation?.not_started ? new Set<string>() : branchableReplies(groups, conversation?.status === "in_progress");
  const bubble = (group: (typeof groups)[number]) => <article key={`${active.session_id}:${group.id}`} className={`chat-bubble ${group.role}${group.replying ? " replying" : ""}`} aria-busy={group.replying || undefined}>
    <ReplyBody text={group.text} replying={!!group.replying} announce={announce} onReveal={scrollToLatest} onOpenPath={openPath} />
    <div className="chat-bubble-meta">
      <span>{group.role === "user" ? t("你") : toolLabel(active.tool)}</span>
      <MessageTime recordedAt={group.recordedAt} pending={!group.text}
        ongoing={!pending.length && group.role === "assistant" && group === groups.at(-1) && conversation?.status === "in_progress"} />
      {group.text ? <span className="chat-bubble-actions">
        {branchable.has(group.id) ? branch.button(group) : null}
        <button type="button" className="icon-button" aria-label={t("复制{what}", { what: group.role === "user" ? t("问题") : t("回答") })} onClick={() => void copyText(group.text, announce)}><Icon name="copy" /></button>
      </span> : null}
    </div>
  </article>;

  const helpDetails: string[] = [];
  if (!sendCapable) helpDetails.push(sendUnavailableExplanation(active, conversation));
  if (record && !imageCapable) helpDetails.push(t("当前会话或服务不支持图片发送，可继续发送文字。"));
  if (running && !conversation?.actions.stop) {
    helpDetails.push(active.tool === "claude"
      ? t("无法确认 Claude 的精确停止目标。Windows 需要可验证的独立控制台；macOS Terminal/iTerm2 需要增强窗口控制、辅助功能权限和选中的目标窗格。请在电脑端中断。")
      : t("当前工具暂不支持远程停止，请在电脑端中断回复。"));
  }
  if (record?.source_truncated || (record?.history?.truncated && record.next_cursor === undefined)) {
    helpDetails.push(t("当前显示最近记录，部分较早内容已省略；完整历史可在电脑端原会话查看。"));
  }
  helpDetails.push(t("发送必须得到 Service 确认，结果未确认时保留草稿且不自动重发。"));
  const showSwitch = !sendCapable && !!conversation && switchOffered({ ...conversation, stale: active.stale });

  return <section className="remote-chat" aria-label={t("AI 会话")}>
    {branch.dialog}
    {viewingPaths ? <RemoteFileViewer candidates={viewingPaths} onClose={closeFileViewer} announce={announce} /> : null}
    {storageWarning}
    <header className="remote-chat-head">
      <button type="button" className="icon-button remote-chat-back" aria-label={t("返回会话列表")} onClick={close}><Icon name="arrow" /></button>
      <span className="remote-chat-title"><strong>{remoteSessionTitle(active)}</strong><small>{toolLabel(active.tool)}{compactBusy ? t("· 正在压缩上下文…") : readError ? t("· 同步失败") : reading ? t("· 正在同步…") : t(" · 近实时同步")}</small></span>
      <StatusPill status={conversationStatus((conversation ?? active).status)} />
      <IconButton
        icon="refresh"
        label={t("刷新")}
        className="remote-chat-refresh"
        onClick={() => {
          void detailPoller.current?.poller.refresh();
          void Promise.resolve(refresh()).catch(() => undefined);
        }}
      />
      <HelpTooltip label={t("会话说明")} align="end" className={!sendCapable ? "remote-chat-help is-readonly" : "remote-chat-help"}>
        {helpDetails.map((detail) => <p key={detail}>{detail}</p>)}
      </HelpTooltip>
    </header>
    {readError ? <Notice tone="warning">{readError}</Notice> : null}
    {record && !record.history ? <Notice tone="warning">{t("当前服务未提供最近对话记录，请更新同版本服务。")}</Notice> : null}
    <div className="remote-chat-body">
      <div className="remote-chat-log" ref={log} onScroll={() => {
        const node = log.current;
        if (!node) return;
        if (node.scrollTop < 80 && !memory(active.session_id).historyError) void loadEarlier();
        const bottom = Math.max(0, node.scrollHeight - node.clientHeight);
        const top = Math.max(0, Math.min(node.scrollTop, bottom));
        // Any upward movement pauses following, including the first few pixels of a slow swipe.
        // Content growth and browser overscroll alone must not turn following off.
        update(active.session_id, old => ({ ...old, scrollTop: top,
          follow: old.follow && (top >= old.scrollTop || bottom - top <= 1) }));
      }}>
        {record?.next_cursor ? <button type="button" className="button subtle remote-history-more" disabled={state.loadingEarlier || (record.history?.messages.length ?? 0) >= MAX_LOADED_MESSAGES} onClick={() => void loadEarlier()}>{state.loadingEarlier ? t("正在加载更早记录…") : t("加载更早记录")}</button> : null}
        {(record?.history?.messages.length ?? 0) >= MAX_LOADED_MESSAGES ? <p className="field-hint">{t("本页已达到历史消息数量上限。")}</p> : null}
        {state.historyError ? <Notice tone="warning">{state.historyError}<button type="button" className="text-button" onClick={() => { update(active.session_id,old=>({...old,record:null,loadedEarlier:false,historyError:undefined,follow:true})); void detailPoller.current?.poller.refresh(); }}>{t("重新读取最近记录")}</button></Notice> : null}
        {!record && !readError ? <p className="muted remote-chat-loading">{t("正在读取原生记录…")}</p> : null}
        {[...timeline.map((item) => item.kind === "message" ? bubble(item.group) : <article key={item.diagnostic.id} className="chat-bubble assistant reply-error conversation-diagnostic" role="alert">
          <strong>{t("回复出错了")}</strong><p>{item.diagnostic.text}</p><MessageTime recordedAt={item.diagnostic.recorded_at} />
        </article>), ...pending.map((item) => <article key={item.id} className={`chat-bubble user pending ${item.phase}`} aria-busy={item.phase === "sending"}>
          <div className="chat-bubble-text">{item.text}</div><RemoteImagePreview scope={recoveryScope} session={active.session_id} images={item.images} />
          <div className="chat-bubble-meta"><span>{t("你 · ")}{item.phase === "sending" ? t("正在发送…") : t("已确认发送，等待原生记录…")}</span></div>
          <MessageTime pending />
        </article>), ...(placeholder ? [bubble(placeholder)] : [])]}
        {active && !conversation?.not_started ? <RemoteInteractions key={active.session_id} session={active} pendingChanged={(id, pending) => setInteractionSession(old => pending ? id : old === id ? null : old)} /> : null}
        {replyFailed ? <article className="chat-bubble assistant reply-error" role="alert">
          <strong>{t("回复出错了")}</strong><p>{record?.error_detail || t("本次回复未能完成，请稍后重试或在电脑端查看错误详情。")}</p>
        </article> : null}
        {fresh && conversation?.status === "unknown" ? <p className="muted" role="status">{t("暂时无法确认回复状态，正在同步。")}</p> : null}
        {state.stop?.message ? <p className="remote-stop-message" role="status">{state.stop.message}</p> : null}
        {record?.history?.messages.length === 0 && diagnostics.length === 0 && pending.length === 0 && !awaitingReply && !replyFailed ? <EmptyState title={record.conversation.not_started ? t("尚未开始对话") : t("暂无原生记录")} detail={record.conversation.not_started ? t("发送第一条消息，即可开始对话。") : t("这个会话还没有可读取的 user/assistant 消息。")} /> : null}
      </div>
      {follow ? null : <button type="button" className="remote-chat-latest" aria-label={t("回到最新")} title={t("回到最新")} onClick={() => setFollow(true)}><Icon name="follow" /></button>}
    </div>
    {showSwitch ? <div className="remote-chat-switch"><RemoteSwitchToBuiltIn session={active} latestMessageId={conversation.latest_message_id} onSwitched={() => { if (detailPoller.current?.id === active.session_id) void detailPoller.current.poller.refresh(); void Promise.resolve(refresh()).catch(() => undefined); }} /></div> : null}
    {failures.map((item) => <Notice key={item.id} tone="warning"><p>{item.error ? t("发送失败：{error} 草稿已保留。", { error: item.error }) : item.resultState ? sendStatusLabel(item.resultState) : t("发送结果未确认，草稿已保留；请核对会话后再决定，不会自动重发。")}</p><button type="button" className="button subtle" disabled={item.checking} onClick={() => void querySend(item.id)}>{item.checking ? t("正在查询…") : t("查询发送结果")}</button>{item.queryError ? <p>{item.queryError}</p> : null}<RemoteImagePreview scope={recoveryScope} session={active.session_id} images={item.images} />{item.images?.length ? <button type="button" className="text-button" disabled={state.imageBusy || state.preparingSend} onClick={() => update(active.session_id, old => ({ ...old, draft: item.text, images: item.images, draftRevision: (old.draftRevision ?? 0) + 1 }))}>{t("将此消息恢复到编辑框")}</button> : null}{draft !== item.text ? <><p className="failed-send-text">{item.text}</p><button type="button" className="text-button" onClick={() => void copyText(item.text, announce)}>{t("复制未确认消息")}</button></> : null}</Notice>)}
    {state.imageError ? <Notice tone="warning">{state.imageError}</Notice> : null}
    {tooLong ? <Notice tone="warning">{t("消息最多 8192 字节，请缩短后发送。")}</Notice> : null}
    {state.imageBusy ? <p className="field-hint">{t("正在处理并保存图片…")}</p> : null}
    <RemoteImagePreview scope={recoveryScope} session={active.session_id} images={state.images} onRemove={state.imageBusy || state.preparingSend ? undefined : id => update(active.session_id, old => ({ ...old, images: old.images?.filter(image => image.id !== id), draftRevision: (old.draftRevision ?? 0) + 1 }))} />
    <input ref={fileInput} type="file" accept="image/png,image/jpeg,image/webp" multiple hidden aria-label={t("选择图片")} onChange={event => { const files = Array.from(event.target.files ?? []); event.target.value = ""; if (files.length) void selectImages(files); }} />
    <form className={`chat-composer${!sendCapable ? " is-disabled" : ""}`} aria-disabled={!sendCapable || undefined} onSubmit={(event) => { event.preventDefault(); void send(); }}>
      <button type="button" className="icon-button" aria-label={t("添加图片")} title={t("添加图片")} disabled={!imageCapable || !sendCapable || !!state.imageBusy || state.preparingSend || (state.images?.length ?? 0) >= 4} onClick={() => fileInput.current?.click()}><Icon name="image" /></button>
      {active.tool === "antigravity" ? null : <button type="button" className="icon-button chat-command" aria-label="Compact" title="Compact" aria-haspopup="dialog" disabled={!sendCapable || compactBusy || state.preparingSend} onClick={() => setMenuOpen(true)}><span aria-hidden="true">/</span></button>}
      <textarea ref={composer} aria-label={t("消息内容")} value={draft} maxLength={MAX_MESSAGE_BYTES} rows={1} placeholder={sendCapable ? t("输入消息…") : launching ? t("正在启动，稍候可输入") : disabledComposerPlaceholder(active, conversation)} disabled={!sendCapable || state.preparingSend} onChange={(event) => { const value = event.target.value; update(active.session_id, (old) => ({ ...old, draft: value, draftRevision: (old.draftRevision ?? 0) + 1 })); }} />
      {running ? <button type="button" className="chat-send chat-stop" aria-label={t("停止回复并关闭守护")} title={conversation?.actions.stop ? t("停止回复并关闭守护") : t("当前工具暂不支持远程停止，请在电脑端中断")} aria-busy={stop?.phase === "stopping"} disabled={!canStop} onClick={() => void stopReply()}><span aria-hidden="true" className="stop-square" /></button> : null}
      <button type="submit" className="chat-send" aria-label={t("发送")} aria-busy={sending} disabled={!canSend}><Icon name="send" /></button>
    </form>
    {menuOpen ? <RemoteCompactSheet session={{ ...active, ...conversation, embedded_terminal: active.embedded_terminal, stale: active.stale }} hasMessages={!!record?.history?.messages.length}
      onClose={closeMenu} onCompact={() => void compactContext()} /> : null}
  </section>;
}
