import { useEffect, useRef, useState } from "react";
import { ReadPoller } from "../../lib/readPoller";
import { RemoteHttpError, remoteErrorMessage, remoteOperationId, remoteRequest, type RemoteSession } from "./remote";
import { Notice } from "../../components/ui";
import { translate as t } from "../../i18n";


type Choice = { id: string; label: string; description: string };
type Question = { id: string; title: string; text: string; options: Choice[]; multiple: boolean; allow_text: boolean; secret: boolean };
export type Interaction = { id: string; revision: number; kind: "question" | "approval"; phase: "waiting" | "submitted"; delivery?: "synchronous" | "asynchronous"; title: string; detail: string; questions: Question[]; decisions: Choice[] };
type Snapshot = { available: boolean; unavailable_reason: string | null; requests: Interaction[] };
type Answer = { question_id: string; option_ids: string[]; text: string | null };
type Draft = { selected: string[]; text: string; custom: boolean };

export function RemoteInteractions({ session, pendingChanged }: { session: RemoteSession; pendingChanged: (sessionId: string, pending: boolean) => void }) {
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const previous = useRef(new Set<string>());
  const poller = useRef<ReadPoller | null>(null);
  const uri = `/v1/sessions/${encodeURIComponent(session.session_id)}/interactions`;
  const onPending = useRef(pendingChanged); onPending.current = pendingChanged;
  useEffect(() => {
    const read = new ReadPoller(async signal => {
      try {
        const result = await remoteRequest<Snapshot>(uri, undefined, signal);
        if (signal.aborted) return;
        if (!Array.isArray(result.requests)) { setSnapshot(null); onPending.current(session.session_id, false); return; }
        const next = new Set(result.requests.map(request => request.id));
        if (result.available && [...previous.current].some(id => !next.has(id))) setNotice(t("原生请求已处理或撤回，旧选项已失效。"));
        previous.current = next;
        setSnapshot(result); setError(null);
        onPending.current(session.session_id, result.requests.some(request => request.delivery !== "asynchronous") || result.unavailable_reason === "unsupported_request");
      } catch (reason) {
        if (!signal.aborted) setError(remoteErrorMessage(reason));
      }
    }, () => 1000);
    poller.current = read; void read.refresh();
    return () => { read.dispose(); poller.current = null; };
  }, [uri, session.session_id]);
  return <div className="remote-interactions" aria-label={t("原生交互")}>
    {error && previous.current.size > 0 ? <Notice tone="warning">{t("交互连接中断，选项暂不可用；恢复后将重新核对请求。")}</Notice> : null}
    {notice ? <p className="muted" role="status">{notice}</p> : null}
    {snapshot?.requests.map(request => <InteractionCard key={request.id} request={request} agy={session.tool === "antigravity"} disabled={!!error || !snapshot.available || session.stale === true}
      submit={async body => {
        const result = await remoteRequest<{ operation_id: string; state: string }>(`${uri}/respond`, body);
        if (result.operation_id !== body.operation_id || !["submitted", "resolved"].includes(result.state)) throw new Error("Unconfirmed response");
        void poller.current?.refresh();
        return result.state;
      }} refresh={() => void poller.current?.refresh()} />)}
    {snapshot?.unavailable_reason?.startsWith("hook_") && snapshot.unavailable_reason !== "hook_not_ready" ? <Notice tone="warning">
      <p>{({ hook_not_installed: t("此 Claude 尚未配置手机问题和审批连接。"), hook_outdated: t("Claude 手机问题和审批连接需要升级。"),
        hook_disabled: t("Claude 已禁用手机问题和审批连接。"),
        hook_configuration_unavailable: t("暂时无法检查 Claude 手机问题和审批的连接配置。") } as Record<string, string>)[snapshot.unavailable_reason] ?? t("Claude 手机问题和审批连接尚未就绪。")}</p>
      <p>{t("此状态仅针对问题和审批，不代表普通消息无法发送。")}</p>
      <p>{t("Vibe Keeper 会自动接入 Claude。请确认电脑应用已更新并保持运行；若仍异常，请检查电脑上的 Claude 配置。")}</p>
    </Notice> : null}
    {snapshot?.unavailable_reason === "native_disconnected" ? <Notice tone="warning">{t("原生交互连接不可用，恢复后将重新核对请求。")}</Notice> : null}
    {snapshot?.unavailable_reason === "unsupported_request" ? <Notice>{t("有原生交互暂未支持，请在电脑上处理该请求。")}</Notice> : null}
    {snapshot?.unavailable_reason === "native_input_unavailable" ? <Notice>{t("此问题当前只能在电脑上回答。手机作答需要在 Vibe Keeper 内置终端中打开会话，且提问后尚未在电脑上操作。")}</Notice> : null}
  </div>;
}

type ResponseBody = { operation_id: string; request_id: string; expected_revision: number; decision_id: string | null; answers: Answer[] };
function InteractionCard({ request, agy, disabled, submit, refresh }: { request: Interaction; agy: boolean; disabled: boolean; submit: (body: ResponseBody) => Promise<string>; refresh: () => void }) {
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const [phase, setPhase] = useState<"editing" | "sending" | "submitted" | "resolved" | "unknown" | "stale">("editing");
  const sending = useRef(false);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const draft = (id: string): Draft => drafts[id] ?? { selected: [], text: "", custom: false };
  const update = (id: string, value: Partial<Draft>) => setDrafts(old => ({ ...old, [id]: { ...draft(id), ...value } }));
  const locked = disabled || phase !== "editing" || request.phase === "submitted";
  const valid = request.questions.every(q => { const d = draft(q.id); return d.custom ? d.text.trim().length > 0 && new TextEncoder().encode(agy ? d.text.trim() : d.text).length <= (agy ? 4096 : 8192) && (!agy || !/[\u0000-\u001f\u007f-\u009f]/u.test(d.text.trim())) : d.selected.length > 0; });
  const send = async (decision: string | null) => {
    if (locked || sending.current || (request.kind === "question" && !valid)) return;
    sending.current = true; setPhase("sending");
    try {
      const outcome = await submit({ operation_id: remoteOperationId(), request_id: request.id, expected_revision: request.revision, decision_id: decision,
        answers: request.kind === "question" ? request.questions.map(q => { const d = draft(q.id); return { question_id: q.id, option_ids: d.custom ? [] : d.selected, text: d.custom ? d.text : null }; }) : [] });
      if (alive.current) setPhase(outcome === "resolved" ? "resolved" : "submitted");
    } catch (reason) { if (alive.current) setPhase(reason instanceof RemoteHttpError && reason.code === "interaction_stale" ? "stale" : "unknown"); }
  };
  return <section className="interaction-card" aria-label={request.title}>
    <h3>{request.title}</h3>
    <p role="status">{phase === "stale" ? t("原生请求已过期，请核对最新状态。") : phase === "unknown" ? t("回答结果未确认，不会自动重发。") : phase === "sending" ? t("正在提交…") : phase === "resolved" ? t("原生已确认回答。") : phase === "submitted" || request.phase === "submitted" ? t("已提交，等待原生处理确认…") : request.delivery === "asynchronous" ? t("可补充回答，AI 仍在继续执行") : request.kind === "question" ? t("等待你回答") : t("等待你审批")}</p>
    {request.detail ? <pre className="interaction-detail">{request.detail}</pre> : null}
    {request.questions.map(q => { const d = draft(q.id); return <fieldset key={q.id} disabled={locked}>
      <legend>{q.text}</legend>
      {q.multiple ? <p className="muted">{t("可选择多项")}</p> : null}
      {q.options.map(o => <label className="interaction-option" key={o.id}>
        <input type={q.multiple ? "checkbox" : "radio"} name={`${request.id}-${q.id}`} checked={!d.custom && d.selected.includes(o.id)}
          onChange={() => update(q.id, { custom: false, selected: q.multiple ? d.selected.includes(o.id) ? d.selected.filter(id => id !== o.id) : [...d.selected, o.id] : [o.id] })} />
        <span><strong>{o.label}</strong>{o.description ? <small>{o.description}</small> : null}</span>
      </label>)}
      {q.allow_text ? <>
        <label className="interaction-option"><input type="radio" name={`${request.id}-${q.id}`} checked={d.custom} onChange={() => update(q.id, { custom: true })} /><span>{t("自定义回答")}</span></label>
        {agy && d.custom ? <p className="muted">{t("自定义回答仅支持单行，最多 4096 字节。")}</p> : null}
        {d.custom ? q.secret ? <input aria-label={t("{question} 自定义回答", { question: q.text })} type="password" autoComplete="off" value={d.text} maxLength={8192} onChange={e => update(q.id, { text: e.target.value })} /> :
          <textarea aria-label={t("{question} 自定义回答", { question: q.text })} value={d.text} rows={3} maxLength={8192} onChange={e => update(q.id, { text: e.target.value })} /> : null}
      </> : null}
    </fieldset>; })}
    <div className="interaction-actions">
      {request.kind === "question" ? <button className="button primary" disabled={locked || !valid} onClick={() => void send(null)}>{t("提交回答")}</button> :
        request.decisions.map(d => <button key={d.id} type="button" className="button" disabled={locked} onClick={() => void send(d.id)}><span>{d.label}</span>{d.description ? <small>{d.description}</small> : null}</button>)}
      {phase === "unknown" || phase === "stale" ? <button type="button" className="button subtle" onClick={refresh}>{t("核对原生请求")}</button> : null}
    </div>
  </section>;
}
