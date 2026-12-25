import { useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Icon, Modal, toolLabel } from "../../components/ui";
import type { ToolKind } from "../../lib/model";
import { launchMessage, launchStatus, type CreatedRemoteLaunch, type LaunchStatus } from "../projects/projects";
import { RemoteHttpError, remoteErrorMessage, remoteOperationId, remoteRequest } from "./remote";
import type { ReplyGroup } from "./remoteReplyGroups";
import { translate as t } from "../../i18n";

const LONG_PRESS_MS = 500;

/** ADR0582: finished replies only; everything after the last question may still be growing. */
export function branchableReplies(groups: readonly ReplyGroup[], running: boolean): ReadonlySet<string> {
  const question = groups.map((group) => group.role).lastIndexOf("user");
  return new Set(groups.filter((group, index) => group.role === "assistant" && !!group.text && !group.replying && !!group.lastMessageId && !(running && index > question)).map((group) => group.id));
}

/** The Service refused before creating anything; undefined when it may have started. */
export function branchRefusal(reason: unknown, tool: ToolKind): string | undefined {
  if (!(reason instanceof RemoteHttpError)) return undefined;
  if (reason.status === 409) return t("没有新建：这条回复还没有完成，或对话已经变化。请刷新后再试。");
  if (reason.status === 501) return t("没有新建：电脑上的 {tool} 现在不能从这里分出新对话。可能是项目目录已不存在或未被信任、工具没有登录，或版本较旧。", { tool: toolLabel(tool) });
  if (reason.status === 404 && reason.code === "conversation_not_found") return t("电脑上已找不到这个对话，没有新建。");
  if (reason.status === 404 || reason.status === 405) return t("电脑端版本较旧，请更新后再使用。");
  return reason.status < 500 ? remoteErrorMessage(reason) : undefined;
}

type Source = { session_id: string; tool: ToolKind; working_directory: string; title: string };
type Step = { message: string; busy: boolean; operation?: string; note?: string };

/** One confirmation per conversation page; `button` goes under each reply that can be branched. */
export function useBranch(source: Source | null, onOpened: (launch: CreatedRemoteLaunch) => void): { button: (group: ReplyGroup) => ReactNode; dialog: ReactNode } {
  const [step, setStep] = useState<Step | null>(null);
  const trigger = useRef<HTMLButtonElement | null>(null);
  const current = useRef<string | null>(null);
  const id = source?.session_id ?? null;
  current.current = id;
  useEffect(() => { setStep(null); return () => { current.current = null; }; }, [id]);
  const run = async () => {
    if (!source || !step || step.busy) return;
    const querying = !!step.operation;
    const operation = step.operation ?? remoteOperationId();
    const update = (next: Step) => { if (current.current === source.session_id) setStep(next); };
    setStep({ message: step.message, busy: true, operation });
    try {
      const status: LaunchStatus = querying ? await launchStatus(operation)
        : await remoteRequest(`/v1/sessions/${encodeURIComponent(source.session_id)}/branch`, { operation_id: operation, message_id: step.message });
      if (current.current !== source.session_id) return;
      if (status.state === "opened") {
        setStep(null);
        onOpened({ operationId: operation, directory: source.working_directory, name: source.title, tool: source.tool, terminalId: status.terminal_id ?? undefined, sessionId: status.session_id ?? undefined });
      } else update({ message: step.message, busy: false, operation: status.state === "failed" ? undefined : operation, note: launchMessage(status) });
    } catch (reason) {
      const refused = querying ? undefined : branchRefusal(reason, source.tool);
      update(refused ? { message: step.message, busy: false, note: refused }
        : { message: step.message, busy: false, operation, note: launchMessage({ operation_id: operation, state: "outcome_unknown", error: null }) });
    }
  };
  return {
    button: (group) => <BranchButton onSelect={(node) => { trigger.current = node; setStep({ message: group.lastMessageId!, busy: false }); }} />,
    dialog: step && source ? <Modal title={t("从这里新建对话")} onClose={() => { if (!step.busy) setStep(null); }} returnFocus={trigger} dismissOnEscape>
      <div className="remote-switch-confirm">
        <p>{t("在电脑的内置终端打开一个新对话，保留到这条回复为止的内容。")}</p>
        <ul>
          <li>{t("原来的对话不变，可以继续使用。")}</li>
          <li>{t("只分出对话，代码文件不会回到当时的状态。")}</li>
        </ul>
        {step.note ? <p role="status">{step.note}</p> : null}
        <div className="modal-actions">
          <button type="button" className="button subtle" disabled={step.busy} onClick={() => setStep(null)}>{step.note ? t("关闭") : t("取消")}</button>
          <button type="button" className="button primary" aria-busy={step.busy} disabled={step.busy} onClick={() => void run()}>{step.busy ? t("正在打开…") : step.operation ? t("查询结果") : t("新建对话")}</button>
        </div>
      </div>
    </Modal> : null,
  };
}

/** Icon only: a long press explains it instead of starting it. */
function BranchButton({ onSelect }: { onSelect: (trigger: HTMLButtonElement | null) => void }) {
  const button = useRef<HTMLButtonElement>(null);
  const timer = useRef<number | undefined>(undefined);
  const explained = useRef(false);
  const [hint, setHint] = useState<{ left: number; bottom: number } | null>(null);
  const cancel = () => window.clearTimeout(timer.current);
  useEffect(() => cancel, []);
  useEffect(() => {
    if (!hint) return;
    const hide = () => setHint(null);
    document.addEventListener("pointerdown", hide);
    document.addEventListener("scroll", hide, true);
    window.addEventListener("resize", hide);
    return () => { document.removeEventListener("pointerdown", hide); document.removeEventListener("scroll", hide, true); window.removeEventListener("resize", hide); };
  }, [hint]);
  const explain = () => {
    const box = button.current?.getBoundingClientRect();
    if (!box) return;
    explained.current = true;
    setHint({ left: Math.max(12, Math.min(box.right - 260, window.innerWidth - 272)), bottom: window.innerHeight - box.top + 6 });
  };
  const label = t("从这里新建对话");
  const text = t("从这里新建对话：保留到这条回复为止的内容，在电脑内置终端打开。原对话和代码文件不变。");
  return <>
    <button ref={button} type="button" className="icon-button remote-branch-button" aria-label={label} title={text}
      onPointerDown={(event) => { explained.current = false; cancel(); if (event.pointerType !== "mouse") timer.current = window.setTimeout(explain, LONG_PRESS_MS); }}
      onPointerUp={cancel} onPointerCancel={cancel} onPointerLeave={cancel}
      onContextMenu={(event) => event.preventDefault()}
      onClick={() => { if (explained.current) { explained.current = false; return; } onSelect(button.current); }}><Icon name="branch" /></button>
    {hint ? createPortal(<div role="tooltip" className="help-tooltip remote-branch-hint" style={{ left: hint.left, bottom: hint.bottom }}>{text}</div>, document.body) : null}
  </>;
}
