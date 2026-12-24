import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { isTauri } from "../../lib/bridge";
import { nativeEvent } from "../../lib/nativeEvents";
import { ReadPoller } from "../../lib/readPoller";
import { translate as t } from "../../i18n";
import { notifyWorkspaceChanged } from "../workspace/changeEvents";


export type AttentionEvent = { id: number; session_id: string; kind: "completed" | "failed" | "guard_paused"; at_ms: number; read: boolean };
export type PendingNotification = { id: number; title: string; body: string; created_at_ms: number; channels: string[] };
export type AttentionSnapshot = { completion_session_ids?: string[]; events: AttentionEvent[]; pending_notifications: PendingNotification[]; muted: boolean; degraded: boolean; last_observed_at_ms: number | null };
const empty: AttentionSnapshot = { completion_session_ids: [], events: [], pending_notifications: [], muted: true, degraded: false, last_observed_at_ms: null };
type Update = { readId?: number; throughId?: number; sessionId?: string; completedThroughId?: number };
export const completionBoundary = (snapshot: AttentionSnapshot, id: string) => Math.max(0, ...snapshot.events.filter((event) => event.session_id === id && event.kind === "completed" && !event.read).map((event) => event.id));
export const hasCompletionDot = (snapshot: AttentionSnapshot, id: string) => snapshot.completion_session_ids?.includes(id) ?? false;
const Context = createContext({ snapshot: empty, error: "", busy: false, refresh: async () => {}, update: async (_args: Update) => false, clearPending: async (_throughId: number) => false, boundary: (_id: string): number => 0, hasCompletion: (_id: string): boolean => false });
export const useAttention = () => useContext(Context);

export function AttentionProvider({ children }: { children: ReactNode }) {
  const [snapshot, setSnapshot] = useState(empty);
  const [error, setError] = useState("");
  const [mutationError, setMutationError] = useState("");
  const [busy, setBusy] = useState(false);
  const current = useRef(snapshot);
  const version = useRef(0);
  const alive = useRef(true);
  const queue = useRef(Promise.resolve());
  const poller = useRef<ReadPoller | null>(null);
  const accept = useCallback((next: AttentionSnapshot) => {
    if (!next || !Array.isArray(next.events)) throw new Error("Unavailable");
    const normalized = { ...next, completion_session_ids: Array.isArray(next.completion_session_ids) ? next.completion_session_ids : [], pending_notifications: Array.isArray(next.pending_notifications) ? next.pending_notifications : [] };
    // ADR0453: a newly finished AI turn usually changed files; let the Git view refresh.
    const before = new Set(current.current.completion_session_ids);
    if (normalized.completion_session_ids.some(id => !before.has(id))) notifyWorkspaceChanged();
    if (alive.current) { current.current = normalized; setSnapshot(normalized); setError(""); }
  }, []);
  useEffect(() => {
    alive.current = true;
    if (!isTauri) return;
    const reader = new ReadPoller(async (signal) => {
      const request = version.current;
      try { const next = await invoke<AttentionSnapshot>("attention_snapshot"); if (!signal.aborted && request === version.current) accept(next); }
      catch { if (!signal.aborted && request === version.current) setError(t("提醒暂时不可用，请确认桌面版本与本机服务状态。")); }
    }, () => 1000);
    const stop = nativeEvent("attention-changed", () => { void reader.refresh(); });
    poller.current = reader;
    void reader.refresh();
    return () => { alive.current = false; ++version.current; stop(); reader.dispose(); poller.current = null; };
  }, [accept]);
  const refresh = useCallback(async () => { await queue.current; await poller.current?.refresh(); }, []);
  const update = useCallback((args: Update): Promise<boolean> => {
    let result = false;
    const work = queue.current.then(async () => {
      if (!isTauri || !alive.current) return;
      ++version.current; setBusy(true); setMutationError("");
      try { accept(await invoke<AttentionSnapshot>("attention_update", args)); result = true; }
      catch { if (alive.current) setMutationError(t("提醒更新未完成，请重试。")); }
      finally { ++version.current; if (alive.current) setBusy(false); }
    });
    queue.current = work;
    return work.then(() => result);
  }, [accept]);
  const clearPending = useCallback((throughId: number): Promise<boolean> => {
    let result = false;
    const work = queue.current.then(async () => {
      if (!isTauri || !alive.current) return;
      ++version.current; setBusy(true); setMutationError("");
      try { accept(await invoke<AttentionSnapshot>("notification_queue_clear", { throughId })); result = true; }
      catch { if (alive.current) setMutationError(t("消息队列清除未完成，请重试。")); }
      finally { ++version.current; if (alive.current) setBusy(false); }
    });
    queue.current = work;
    return work.then(() => result);
  }, [accept]);
  const boundary = useCallback((id: string) => completionBoundary(current.current, id), []);
  const hasCompletion = useCallback((id: string) => hasCompletionDot(current.current, id), []);
  return <Context.Provider value={{ snapshot, error: mutationError || error, busy, refresh, update, clearPending, boundary, hasCompletion }}>{children}</Context.Provider>;
}
