import { useState } from "react";
import { toolLabel, type Announce } from "../../components/ui";
import { writeClipboardText } from "../../lib/clipboard";
import type { ToolKind } from "../../lib/model";
import { translate as t } from "../../i18n";

export type InstallableTool = { tool: ToolKind; command: string };

/** ADR0567: vendor install commands for missing tools. The user pastes and runs them; Vibe never does. */
export function ToolInstallHelp({ tools, none, disabled, canOpenTerminal, onOpenTerminal, onRecheck, announce }: {
  tools: InstallableTool[]; none: boolean; disabled: boolean; canOpenTerminal: boolean;
  onOpenTerminal: () => void; onRecheck: () => void; announce: Announce;
}) {
  const [expanded, setExpanded] = useState(false);
  if (!tools.length) return null;
  const copy = async (command: string) => {
    try { await writeClipboardText(command); return true; }
    catch { announce(t("复制失败，请手动选择命令复制。"), "warning"); return false; }
  };
  const install = async (command: string) => {
    if (!await copy(command)) return;
    announce(t("安装命令已复制，请在终端中粘贴并回车。装好后重新打开“新建会话”即可选择。"));
    onOpenTerminal();
  };
  const open = none || expanded;
  return <section className="tool-install" aria-label={t("安装 AI 工具")}>
    {none ? <p className="tool-install-title">{t("这台电脑还没有检测到 AI 工具，选一个安装即可开始。")}</p>
      : <button type="button" className="text-button" aria-expanded={expanded} onClick={() => setExpanded(value => !value)}>{t("安装其他 AI 工具")}</button>}
    {open ? <>
      <ul>{tools.map(({ tool, command }) => <li key={tool}>
        <span className="tool-install-name">{toolLabel(tool)}</span>
        <code title={command}>{command}</code>
        <button type="button" className="text-button" disabled={disabled} aria-label={t("复制 {tool} 安装命令", { tool: toolLabel(tool) })} onClick={() => void copy(command).then(done => { if (done) announce(t("已复制到剪贴板。")); })}>{t("复制")}</button>
        <button type="button" className="button subtle" disabled={disabled || !canOpenTerminal} aria-label={t("在终端中安装 {tool}", { tool: toolLabel(tool) })} onClick={() => void install(command)}>{t("在终端中安装")}</button>
      </li>)}</ul>
      <p className="field-hint">{canOpenTerminal ? t("会复制官方安装命令并打开终端，由你粘贴执行。") : t("先选择项目目录，才能在终端中安装。")} <button type="button" className="text-button" disabled={disabled} onClick={onRecheck}>{t("重新检测")}</button></p>
    </> : null}
  </section>;
}
