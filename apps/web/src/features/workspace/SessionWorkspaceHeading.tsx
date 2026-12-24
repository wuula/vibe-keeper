import type { ReactNode } from "react";
import { copyText, Icon, ToolMark } from "../../components/ui";
import { translate as t } from "../../i18n";
import type { ToolKind } from "../../lib/model";

export function SessionWorkspaceHeading({ name, tool, directory, sessionId, terminalKey, recent = false, status, announce }: {
  name: string; tool?: ToolKind | null; directory: string; sessionId?: string;
  terminalKey?: string; recent?: boolean; status?: ReactNode; announce: (message: string) => void;
}) {
  return <div className={`workspace-session-heading${terminalKey ? " workspace-current-terminal" : ""}`} data-terminal-key={terminalKey}>
    {tool ? <ToolMark tool={tool} /> : <span className="tool-mark terminal" aria-hidden="true"><Icon name="terminal" /></span>}
    <div className="workspace-session-heading-text">
      <div className="workspace-session-title"><button type="button" className="workspace-session-name" aria-label={t("复制会话信息")} title={`${name}\n${t("点击复制标题、路径和会话 ID")}`} onClick={() => void copyText([name, directory, ...(sessionId ? [sessionId] : [])].join("\n"), announce)}><strong>{name}</strong></button>{status}</div>
      <div className="workspace-session-identity">
        <span className="workspace-session-directory" title={directory}>{directory}</span>
        {sessionId && recent ? <span className="workspace-session-observation" title={t("最近发言会话可能滞后；/new 后首次发言才会更新。")}>{t("最近发言会话")}</span> : null}
      </div>
    </div>
  </div>;
}
