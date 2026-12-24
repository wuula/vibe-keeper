import { useEffect, useRef, useState } from "react";
import { Icon, Modal } from "../../components/ui";
import { translate as t } from "../../i18n";
import { launchStatus, type LaunchStatus } from "../projects/projects";
import { RemoteHttpError, remoteOperationId, remoteRequest, type RemoteSession } from "./remote";

/** ADR0488: whether the phone offers moving this external session into a built-in terminal. */
export function switchOffered(session: Pick<RemoteSession, "tool" | "actions" | "stale">): boolean {
  if (session.stale) return false;
  const reason = session.actions.send_unavailable_reason;
  return (session.tool === "antigravity" && reason === "external_terminal")
    || (session.tool === "claude" && reason === "external_integration_disabled");
}

type SwitchState = { operation: string | null; busy: boolean; status: LaunchStatus | null; refused: string | null };
const idle: SwitchState = { operation: null, busy: false, status: null, refused: null };
// Leaving the conversation unmounts the control; unresolved receipts stay queryable so reopening
// never submits a second switch.
const unresolved = new Map<string, SwitchState>();

/** The user-facing result of one switch, by receipt state and error. */
export function switchMessage(status: LaunchStatus): string {
  if (status.state === "opened") return t("已切换：这个会话已在电脑的 Vibe Keeper 内置终端中接着打开，稍后即可从手机发送。");
  if (status.state === "failed") {
    if (status.error === "terminal_unavailable") return t("未能结束电脑外部终端里的会话，没有做任何切换；请刷新后再试。");
    if (status.error === "launch_failed") return t("已结束电脑外部终端里的会话，但内置终端没能启动；对话记录仍在，请在电脑上重新打开。");
    return t("切换失败，请刷新后再试。");
  }
  if (status.state === "not_found") return t("找不到这次切换的结果，请刷新列表核对会话状态。");
  if (status.state === "pending") return t("正在切换…");
  return t("切换结果未确认，请查询结果并核对电脑；不会自动重试。");
}

/** Refusals happen before anything on the computer changes. */
function refusalMessage(error: unknown): string {
  if (error instanceof RemoteHttpError) {
    if (error.status === 409) return t("会话已变化或正在回复，没有做任何切换；请刷新后再试。");
    if (error.status === 501) return t("暂时不能切换：agy 可能还没有信任这个目录，或电脑上的 Vibe Keeper 无法接入该工具。请在电脑上处理；没有做任何切换。");
    if (error.status === 404 || error.status === 405) return t("当前服务不支持切换到内置终端，请更新电脑客户端。");
    if (error.status === 401 || error.status === 403) return t("此设备的授权已失效，请重新配对。");
  }
  return "";
}

export function RemoteSwitchToBuiltIn({ session, latestMessageId, onSwitched, variant = "default" }: { session: RemoteSession; latestMessageId?: string; onSwitched: () => void; variant?: "default" | "sheet" }) {
  const key = session.session_id;
  const [state, setState] = useState<SwitchState>(() => unresolved.get(key) ?? idle);
  const [confirming, setConfirming] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; setState(unresolved.get(key) ?? idle); return () => { mounted.current = false; }; }, [key]);
  const publish = (next: SwitchState) => {
    if (next.operation) unresolved.set(key, next); else unresolved.delete(key);
    if (mounted.current) setState(next);
  };
  const run = async () => {
    setConfirming(false);
    const current = unresolved.get(key);
    if (current?.busy) return;
    const querying = !!current?.operation;
    const operation = current?.operation ?? remoteOperationId();
    publish({ operation, busy: true, status: current?.status ?? null, refused: null });
    try {
      const status = querying ? await launchStatus(operation)
        : await remoteRequest<LaunchStatus>(`/v1/sessions/${encodeURIComponent(key)}/switch-to-built-in`, { operation_id: operation, ...(latestMessageId ? { expected_latest_message_id: latestMessageId } : {}) });
      const final = status.state === "opened" || status.state === "failed";
      publish({ operation: final ? null : operation, busy: false, status, refused: null });
      if (status.state === "opened") onSwitched();
    } catch (error) {
      const refused = querying ? "" : refusalMessage(error);
      // A known refusal changed nothing; anything else may have started the switch.
      if (refused) publish({ operation: null, busy: false, status: null, refused });
      else publish({ operation, busy: false, status: { operation_id: operation, state: "outcome_unknown", error: "outcome_unknown" }, refused: null });
    }
  };
  const querying = !!state.operation && !state.busy;
  const message = state.refused ?? (state.status ? switchMessage(state.status) : "");
  return <div className={variant === "sheet" ? "remote-sheet-item-group" : "remote-switch"}>
    <button ref={trigger} type="button" className={variant === "sheet" ? "remote-sheet-action" : "button subtle"} aria-busy={state.busy} disabled={state.busy}
      onClick={() => querying ? void run() : setConfirming(true)}>
      {variant === "sheet" ? <Icon name="switch" /> : null}
      <span className={variant === "sheet" ? "remote-sheet-action-label" : undefined}>{state.busy ? t("正在切换…") : querying ? t("查询切换结果") : t("切换到内置终端")}</span>
    </button>
    {message && !state.busy ? <p className={variant === "sheet" ? "remote-sheet-feedback" : "remote-switch-result"} role="status">{message}</p> : null}
    {confirming ? <Modal title={t("切换到内置终端")} onClose={() => setConfirming(false)} returnFocus={trigger} dismissOnEscape>
      <div className="remote-switch-confirm">
        <p>{t("将结束电脑外部终端里的这个会话，并在电脑上的 Vibe Keeper 内置终端中接着打开同一对话。之后就可以从手机发送消息。")}</p>
        <ul>
          <li>{t("外部终端窗口会保留，回到命令行提示符。")}</li>
          <li>{t("外部终端输入框里还没发送的文字会丢失。")}</li>
          <li>{t("只在会话空闲时切换；结果不确定时不会自动重试。")}</li>
        </ul>
        <div className="modal-actions">
          <button type="button" className="button subtle" onClick={() => setConfirming(false)}>{t("取消")}</button>
          <button type="button" className="button primary" onClick={() => void run()}>{t("确认切换")}</button>
        </div>
      </div>
    </Modal> : null}
  </div>;
}
