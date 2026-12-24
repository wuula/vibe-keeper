import { type DragEventHandler, type ReactNode } from "react";
import { Icon, ReplyStatus, ToolMark } from "../../components/ui";
import { translate as t } from "../../i18n";
import type { CatalogReplyStatus, SessionSummary, ToolKind } from "../../lib/model";
import type { UuidTarget } from "../workspace/api";
import { isExternalUnintegrated } from "../settings/ExternalClaudeIntegration";
import { CatalogMenu } from "./CatalogMenu";
import { useReplyPreview } from "./useReplyPreview";

export function CompactSessionRow({ name, tool, kind, current, session, target, available, replyStatus, configLabel, actions, completion, onOpen, onDragStart, onDragEnd, terminalKey, sessionId, refreshKey }: {
  name: string; configLabel?: string; tool?: ToolKind | null; kind: "embedded" | "native"; current?: boolean; session?: SessionSummary; target?: UuidTarget;
  available: boolean; replyStatus?: CatalogReplyStatus | null; actions: ReactNode; completion: boolean; onOpen: () => void; onDragStart: DragEventHandler; onDragEnd: DragEventHandler;
  terminalKey?: string; sessionId?: string; refreshKey: number;
}) {
  const text = useReplyPreview(session, target, available, refreshKey, terminalKey ?? sessionId);
  // ADR0384: the compact row has no room for the outer list's config column, so hovering shows the same label.
  const configLine = configLabel ? `${t("配置：")}${configLabel}` : "";
  const hint = (...lines: string[]) => lines.filter(Boolean).join("\n");
  return <article className={`compact-session-row ${kind === "embedded" ? "embedded-terminal-row" : "session-card"}${current ? " active" : ""}`} data-terminal-key={terminalKey} data-session-id={sessionId} aria-current={current ? "true" : undefined}
    draggable onDragStart={onDragStart} onDragEnd={onDragEnd}>
    {completion ? <span className="compact-completion-dot completion-dot" role="img" aria-label={t("未查看")} title={t("未查看")} /> : null}
    <span className="compact-session-drag-handle" aria-hidden="true" />
    <button type="button" className="compact-session-open session-open" aria-label={kind === "embedded" ? t("打开 {name}", { name }) : t("查看 {name}", { name })} title={hint(name, configLine)} onClick={event => { event.currentTarget.focus({ preventScroll: true }); onOpen(); }}>
      <span className="compact-session-title">{tool ? <ToolMark tool={tool} /> : <span className="tool-mark terminal"><Icon name="terminal" /></span>}<strong>{name}</strong><span className={`source-badge ${kind}`} title={kind === "embedded" ? t("内置终端") : t("外部终端")} aria-label={kind === "embedded" ? t("内置终端") : t("外部终端")}>{kind === "embedded" ? t("内") : t("外")}</span><ReplyStatus status={replyStatus} />{isExternalUnintegrated(session) ? <span className="source-badge unintegrated" title={t("外部终端中的 Claude 尚未接入 Vibe Keeper，只能查看记录。打开进程设置可一键开启。")}>{t("未接入")}</span> : null}</span>
      <span className="compact-session-preview" title={hint(text, configLine)}>{text}</span>
    </button>
    <CatalogMenu label={t("会话操作")} contextScope=".compact-session-row">{actions}</CatalogMenu>
  </article>;
}
