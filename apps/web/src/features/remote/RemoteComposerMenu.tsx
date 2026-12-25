import { useEffect } from "react";
import { createPortal } from "react-dom";
import { IconButton } from "../../components/ui";
import { translate as t } from "../../i18n";
import type { RemoteSession } from "./remote";

/** ADR0577 `POST …/compact` and `GET …/compact/{operation_id}` response. */
export type RemoteCompactResult = { state: "running" | "completed" | "failed" | "unknown" };

export const compactResultMessage = (state: Exclude<RemoteCompactResult["state"], "running">): string => ({
  completed: t("上下文已压缩。"),
  failed: t("没有压缩：对话内容可能太少，或会话正忙。"),
  unknown: t("压缩结果未确认，请在电脑端核对；不会自动重试。"),
})[state];

/** `null` hides the action; otherwise `reason` says why it cannot run now. */
export function compactAvailability(session: RemoteSession, hasMessages: boolean): { reason?: string } | null {
  if (session.tool === "antigravity") return null;
  if (session.tool === "claude" && !session.embedded_terminal) return { reason: t("需先切换到内置终端") };
  if (session.stale || session.actions.send !== true || session.status === "in_progress") return { reason: t("会话空闲时可用") };
  if (session.not_started || !hasMessages) return { reason: t("还没有对话内容") };
  return {};
}

/** ADR0580: the "/" button opens this confirmation directly; Compact is its only command. */
export function RemoteCompactSheet({ session, hasMessages, onCompact, onClose }: {
  session: RemoteSession;
  hasMessages: boolean;
  onCompact: () => void;
  onClose: () => void;
}) {
  const reason = compactAvailability(session, hasMessages)?.reason;
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => { if (event.key === "Escape") { event.stopPropagation(); onClose(); } };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [onClose]);
  return createPortal(
    <div className="remote-sheet-backdrop" onClick={(event) => { if (event.target === event.currentTarget) onClose(); }}>
      <div className="remote-sheet" role="dialog" aria-modal="true" aria-label="Compact">
        <div className="remote-sheet-handle" aria-hidden="true" />
        <header className="remote-sheet-head">
          <div className="remote-sheet-title-row"><strong>Compact</strong></div>
          <IconButton icon="close" label={t("关闭")} onClick={onClose} />
        </header>
        <div className="remote-sheet-confirm is-neutral">
          <p>{t("将较早的对话总结成摘要，腾出上下文空间；聊天记录仍可查看。可能需要几分钟，期间不能发送消息。")}
            {session.tool === "claude" ? ` ${t("请先确认电脑端输入框里没有未发送的内容。")}` : ""}</p>
          {reason ? <p role="status"><strong>{reason}</strong></p> : null}
          <div className="remote-sheet-confirm-actions">
            <button type="button" className="button subtle" onClick={onClose}>{t("取消")}</button>
            <button type="button" className="button primary" disabled={!!reason} onClick={() => { onCompact(); onClose(); }}>{t("确认压缩")}</button>
          </div>
        </div>
      </div>
    </div>,
    document.body,
  );
}
