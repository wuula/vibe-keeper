import { Notice } from "../../components/ui";
import { translate as t } from "../../i18n";

export function TerminalNotices({ connectionLost, hostError, error, inputRejection, historyGap, toolExitNotice, toolExiting = false, ended,
  unconfirmed, inputPending, reconnect, discard }: {
  connectionLost: boolean; hostError: boolean; error: string | null; inputRejection: string | null;
  historyGap: boolean; toolExitNotice: boolean; toolExiting?: boolean; ended: boolean; unconfirmed: string; inputPending: boolean;
  reconnect: () => void; discard: () => void;
}) {
  const primary = connectionLost
    ? t("终端连接已中断。若终端已退出，请返回列表结束该终端后重新创建；仅重连读取，不会重发输入。")
    : hostError ? t("Host 状态不可用，输入已暂停。可重连读取；若终端已退出，请返回列表结束该终端。") : error;
  if (!primary && !inputRejection && !historyGap && !toolExitNotice && !toolExiting && !ended && !unconfirmed) return null;
  return <div className="terminal-notices" aria-label={t("终端提示")}>
    {primary ? <Notice tone="warning"><span>{primary}</span><button className="text-button notice-action" onClick={reconnect}>{t("重连读取")}</button></Notice> : null}
    {inputRejection ? <Notice tone="warning">{inputRejection}</Notice> : null}
    {unconfirmed ? <div className="terminal-unconfirmed"><label>{t("未确认输入（可能已送达，请勿直接重发）")}<textarea readOnly value={unconfirmed} rows={2} /></label><button className="text-button" disabled={inputPending} onClick={discard}>{t("已核对终端，丢弃待发内容并继续输入")}</button></div> : null}
    {ended ? <Notice>{t("终端进程已退出。历史输出保留在当前视图中。")}</Notice> : toolExitNotice ? <Notice>{t("AI 工具已退出，可继续输入命令。")}</Notice> : toolExiting ? <Notice>{t("AI 工具正在退出…")}</Notice> : null}
    {historyGap ? <details className="terminal-history-notice"><summary>{t("终端早期输出已超出缓冲区，当前画面可能不完整。")}</summary><p>{t("重连只能继续读取保留的输出；需要完整记录时，请查看原生会话历史。")}</p></details> : null}
  </div>;
}
