import { invoke } from "@tauri-apps/api/core";
import { Icon, ReplyStatus, ToolMark } from "../../components/ui";
import { translate as t } from "../../i18n";
import { catalogReplyStatus, type SessionStatus, type ToolKind } from "../../lib/model";
import { CatalogMenu } from "../sessions/CatalogMenu";
import type { ReplyPreviewExcerpt } from "../sessions/replyPreviews";
import { useExcerptText } from "../sessions/useReplyPreview";

export type MiniSession = {
  id: string; tool: ToolKind; name: string; project: string; status: SessionStatus; updatedLabel: string; stale: boolean;
  embedded?: boolean; unintegrated?: boolean; guardEnabled?: boolean; nativeTurnId?: string;
};
export type MiniActionKind = "guard" | "settings" | "same_directory" | "close" | "rename_group" | "new_session";

/**
 * ADR0494: the same two-line row as the session list (CompactSessionRow): tool, name, source and
 * reply-state badges, a corner unread dot, and the latest reply excerpt read through the mini-only
 * Desktop command, which never hands the window more than that excerpt.
 * ADR0495: no buttons on the row; right-click opens the session list's actions, which main runs.
 */
export function MiniSessionRow({ row, stale, unread, details, busy, onOpen, onAction }: {
  row: MiniSession; stale: boolean; unread: boolean; details: string; busy: boolean; onOpen: () => void; onAction: (kind: MiniActionKind) => void;
}) {
  const key = stale ? "" : JSON.stringify(["mini", row.id, row.updatedLabel, row.status]);
  const text = useExcerptText(key, stale ? undefined : () => invoke<ReplyPreviewExcerpt>("mini_reply_preview", { sessionId: row.id }));
  const disabled = busy || stale;
  const guardLabel = row.guardEnabled ? t("关闭守护") : t("开启守护");
  const closeLabel = row.embedded ? t("结束终端") : t("关闭会话");
  return <article className="compact-session-row session-card mini-session-row" data-session-id={row.id}>
    {unread ? <span className="compact-completion-dot completion-dot" role="img" aria-label={t("未查看")} title={t("未查看")} /> : null}
    <button type="button" className="compact-session-open session-open mini-session" title={details} aria-description={details} disabled={disabled} aria-label={t("查看 {name}", { name: row.name })} onClick={onOpen}>
      <span className="compact-session-title"><ToolMark tool={row.tool} /><strong>{row.name}</strong><span className={`source-badge ${row.embedded ? "embedded" : "native"}`} title={row.embedded ? t("内置终端") : t("外部终端")} aria-label={row.embedded ? t("内置终端") : t("外部终端")}>{row.embedded ? t("内") : t("外")}</span>
        {stale ? <small className="mini-stale">{t("数据已过期")}</small> : <ReplyStatus status={catalogReplyStatus(row.status, stale)} />}
        {row.unintegrated ? <span className="source-badge unintegrated">{t("未接入")}</span> : null}</span>
      <span className="compact-session-preview">{text}</span>
    </button>
    <CatalogMenu label={t("会话操作")} contextScope=".compact-session-row"><div className="catalog-action-list" role="group" aria-label={t("会话快捷操作")}>
      <button type="button" className={`button guard-toggle ${row.guardEnabled ? "danger" : "subtle"}`} aria-label={guardLabel} aria-pressed={!!row.guardEnabled} disabled={disabled} onClick={() => onAction("guard")}><Icon name="shield" /><span className="catalog-action-label">{guardLabel}</span></button>
      <button type="button" className="text-button" aria-label={t("进程设置")} disabled={disabled} onClick={() => onAction("settings")}><Icon name="gear" /><span className="catalog-action-label">{t("进程设置")}</span></button>
      {row.project || row.embedded ? <button type="button" className="icon-button" aria-label={t("新建同目录会话")} disabled={disabled} onClick={() => onAction("same_directory")}><Icon name="plus" /><span className="catalog-action-label">{t("新建同目录会话")}</span></button> : null}
      <button type="button" className="text-button danger" aria-label={closeLabel} disabled={disabled} onClick={() => onAction("close")}><span className="end-terminal-icon" aria-hidden="true"><Icon name="close" /></span><span className="catalog-action-label">{closeLabel}</span></button>
    </div></CatalogMenu>
  </article>;
}
