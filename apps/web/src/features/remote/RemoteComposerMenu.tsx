import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { Icon, IconButton } from "../../components/ui";
import { translate as t } from "../../i18n";
import type { RemoteSession } from "./remote";

/** ADR0577 `POST …/compact` and `GET …/compact/{operation_id}` response. */
export type RemoteCompactResult = { state: "running" | "completed" | "failed" | "unknown" };

export const compactResultMessage = (state: Exclude<RemoteCompactResult["state"], "running">): string => ({
  completed: t("上下文已压缩。"),
  failed: t("没有压缩：对话内容可能太少，或会话正忙。"),
  unknown: t("压缩结果未确认，请在电脑端核对；不会自动重试。"),
})[state];

/** Quick prompts are ordinary messages the user can edit; they are not the native commands. */
export const quickPrompts = (): { label: string; text: string }[] => [
  { label: t("检查当前改动"), text: t("请检查当前未提交的代码改动，按严重程度列出问题和修改建议，先不要修改文件。") },
  { label: t("生成项目说明"), text: t("请阅读这个项目，生成或更新给 AI 助手看的项目说明文件，写清常用命令、目录结构和约定。") },
];

export const appendPrompt = (draft: string, text: string): string => draft.trim() ? `${draft.trimEnd()}\n${text}` : text;

/** `null` hides the action; otherwise `reason` says why it cannot run now. */
export function compactAvailability(session: RemoteSession, hasMessages: boolean): { reason?: string } | null {
  if (session.tool === "antigravity") return null;
  if (session.tool === "claude" && !session.embedded_terminal) return { reason: t("需先切换到内置终端") };
  if (session.stale || session.actions.send !== true || session.status === "in_progress") return { reason: t("会话空闲时可用") };
  if (session.not_started || !hasMessages) return { reason: t("还没有对话内容") };
  return {};
}

export function RemoteComposerMenu({ session, hasMessages, imageDisabled, onImage, onPrompt, onCompact, onClose }: {
  session: RemoteSession;
  hasMessages: boolean;
  imageDisabled: boolean;
  onImage: () => void;
  onPrompt: (text: string) => void;
  onCompact: () => void;
  onClose: () => void;
}) {
  const [confirming, setConfirming] = useState(false);
  const compact = compactAvailability(session, hasMessages);
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => { if (event.key === "Escape") { event.stopPropagation(); onClose(); } };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [onClose]);
  return createPortal(
    <div className="remote-sheet-backdrop" onClick={(event) => { if (event.target === event.currentTarget) onClose(); }}>
      <div className="remote-sheet" role="dialog" aria-modal="true" aria-label={t("更多功能")}>
        <div className="remote-sheet-handle" aria-hidden="true" />
        <header className="remote-sheet-head">
          <div className="remote-sheet-title-row"><strong>{t("更多功能")}</strong></div>
          <IconButton icon="close" label={t("关闭")} onClick={onClose} />
        </header>
        <div className="remote-sheet-actions">
          <button type="button" className="remote-sheet-action" disabled={imageDisabled} onClick={() => { onImage(); onClose(); }}>
            <Icon name="plus" /><span className="remote-sheet-action-label">{t("添加图片")}</span>
          </button>
          {quickPrompts().map((prompt) => <button key={prompt.label} type="button" className="remote-sheet-action" onClick={() => { onPrompt(prompt.text); onClose(); }}>
            <Icon name="message" /><span className="remote-sheet-action-label">{prompt.label}</span>
            <span className="remote-sheet-action-state">{t("填入输入框")}</span>
          </button>)}
          {!compact ? null : confirming && !compact.reason ? <div className="remote-sheet-confirm is-neutral" role="group" aria-label={t("确认压缩")}>
            <p>{t("将较早的对话总结成摘要，腾出上下文空间；聊天记录仍可查看。可能需要几分钟，期间不能发送消息。")}
              {session.tool === "claude" ? ` ${t("请先确认电脑端输入框里没有未发送的内容。")}` : ""}</p>
            <div className="remote-sheet-confirm-actions">
              <button type="button" className="button subtle" onClick={() => setConfirming(false)}>{t("取消")}</button>
              <button type="button" className="button primary" onClick={() => { onCompact(); onClose(); }}>{t("确认压缩")}</button>
            </div>
          </div> : <button type="button" className="remote-sheet-action" disabled={!!compact.reason} onClick={() => setConfirming(true)}>
            <Icon name="broom" /><span className="remote-sheet-action-label">{t("压缩上下文")}</span>
            {compact.reason ? <span className="remote-sheet-action-state">{compact.reason}</span> : null}
          </button>}
        </div>
      </div>
    </div>,
    document.body,
  );
}
