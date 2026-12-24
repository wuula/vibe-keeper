import { useId, useState } from "react";
import { Icon } from "../../components/ui";
export { configFilename } from "./modelConfigs";
import { configFilename, type ConfigTool, type SessionConfigBinding, type SessionConfigFileState, type SessionLaunchConfig } from "./modelConfigs";
import { translate as t } from "../../i18n";


/** ADR0099/ADR0384: the one short label shared by the outer list and the compact workspace list hint. */
export function sessionModelConfigLabel(config?: SessionLaunchConfig | null, sessionConfig?: SessionConfigBinding | null) {
  if (sessionConfig?.source === "external") return t("外部配置");
  if (sessionConfig?.source === "unavailable") return t("配置读取异常");
  return config?.source === "saved" ? config.name : config?.source === "local_default" ? t("本机默认配置") : t("来源未知");
}

/** The full description behind the short label (hover text; ADR0483 status list detail). */
export function sessionModelConfigTitle(tool: ConfigTool, config?: SessionLaunchConfig | null, sessionConfig?: SessionConfigBinding | null) {
  return sessionConfig?.source === "external"
    ? t("会话配置：外部配置 · {file}", { file: configFilename(tool) })
    : sessionConfig?.source === "unavailable"
      ? t("创建此会话时无法可靠读取配置文件，请稍后刷新。")
      : t("启动配置：{config} · {file}{version}", { config: sessionModelConfigLabel(config, sessionConfig), file: configFilename(tool), version: config?.source === "saved" ? t(" · 启动时版本 {revision}", { revision: config.revision + 1 }) : "" });
}

export function SessionModelConfig({ tool, config, sessionConfig, fileState, stale = false, compact = false }: { tool: ConfigTool; config?: SessionLaunchConfig | null; sessionConfig?: SessionConfigBinding | null; fileState?: SessionConfigFileState | null; stale?: boolean; compact?: boolean }) {
  const label = sessionModelConfigLabel(config, sessionConfig);
  const title = sessionModelConfigTitle(tool, config, sessionConfig);
  const state = stale && fileState ? "unavailable" : fileState;
  return <span className="session-model-config-group">
    <span className="session-model-config" title={title}>{compact ? null : <Icon name="gear" />}<span><span className={compact ? "sr-only" : undefined}>{t("配置：")}</span>{label}</span></span>
    {sessionConfig?.source === "external" && sessionConfig.switched_after_creation ? <ExternalSwitchNotice tool={tool} compact={compact} /> : null}
    {!sessionConfig && (state === "changed" || state === "unavailable") ? <ConfigFileNotice key={`${state}:${stale}`} state={state} tool={tool} stale={stale} compact={compact} /> : null}
  </span>;
}

function ExternalSwitchNotice({ tool, compact }: { tool: ConfigTool; compact: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const descriptionId = useId();
  const explanation = t("创建此会话前检测到配置被外部工具切换。该配置不受 Vibe 配置列表管理。");
  return <span className="session-config-notice external" onClick={event => event.stopPropagation()}>
    <button type="button" className="session-config-badge" title={explanation} aria-expanded={expanded} aria-controls={descriptionId}
      onClick={() => setExpanded(value => !value)} onKeyDown={event => { if (event.key === "Escape") { event.stopPropagation(); setExpanded(false); } }}>
      {compact ? <><Icon name="info" /><span className="sr-only">{t("切换后创建")}</span></> : <><span className="config-status-dot" aria-hidden="true" />{t("切换后创建")}</>}
    </button>
    <span id={descriptionId} className="session-config-explanation" hidden={!expanded}>{t("{explanation} 检查文件：{file}。", { explanation, file: configFilename(tool) })}</span>
  </span>;
}

function ConfigFileNotice({ state, tool, stale, compact }: { state: "changed" | "unavailable"; tool: ConfigTool; stale: boolean; compact: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const descriptionId = useId();
  const label = state === "changed" ? t("配置文件已变更") : t("无法检测配置");
  const explanation = state === "changed"
    ? t("此会话关联的配置文件已修改，尚未确认当前会话是否已使用新配置。")
    : stale ? t("会话数据已过期，恢复连接后会重新检查配置文件。") : t("暂时无法可靠检查此会话的配置文件，请稍后刷新。");
  return <span className={`session-config-notice ${state}`} onClick={event => event.stopPropagation()}>
    <button type="button" className="session-config-badge" title={explanation} aria-expanded={expanded} aria-controls={descriptionId}
      onClick={() => setExpanded(value => !value)} onKeyDown={event => { if (event.key === "Escape") { event.stopPropagation(); setExpanded(false); } }}>
      {compact ? <><Icon name="info" /><span className="sr-only">{label}</span></> : <><span className="config-status-dot" aria-hidden="true" />{label}</>}
    </button>
    <span id={descriptionId} className="session-config-explanation" hidden={!expanded}>{t("{explanation} 检查文件：{file}。", { explanation, file: configFilename(tool) })}</span>
  </span>;
}
