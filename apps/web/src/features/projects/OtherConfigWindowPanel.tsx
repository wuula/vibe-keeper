import { useEffect, useRef, useState } from "react";
import { Notice, toolLabel, type Announce } from "../../components/ui";
import { translate as t } from "../../i18n";
import { isContinuationTool, LAUNCH_TOOLS, type ToolKind } from "../../lib/model";
import type { ModelConfigSummary } from "../model-configs/modelConfigs";
import { launchEmbedded, listEmbedded, type EmbeddedTerminal, type WorkspaceOperation } from "../workspace/api";
import { CodexTitleSetup } from "./CodexTitleSetup";
import { ContinuationPanel } from "./ContinuationPanel";
import type { ContinuationOperation } from "./continuation";
import type { NewSessionPreset } from "./newSessionState";
import { listProjects, launchMessage, type ProjectList } from "./projects";

export function OtherConfigWindowPanel({ source, continuationAvailable, onClose, onCreated, onEmbedded, onContinued, announce, onBusyChange, identifySource }: {
  source: NewSessionPreset; continuationAvailable: boolean; onClose: () => void;
  /** ADR0361: re-reads terminal/session lists so a fresh terminal-title source can appear. */
  identifySource?: () => Promise<unknown>;
  onCreated: () => void | Promise<unknown>; onEmbedded: (terminal: EmbeddedTerminal) => void; announce: Announce; onBusyChange: (busy: boolean) => void;
  /** ADR0358/ADR0559: lets the caller offer closing the window or external session this request started from. */
  onContinued?: (result: ContinuationOperation, source: NewSessionPreset) => void;
}) {
  const [catalog, setCatalog] = useState<ProjectList | null>(null);
  const [tool, setTool] = useState<ToolKind>(source.tool ?? "codex");
  const [config, setConfig] = useState<ModelConfigSummary | null>(null);
  const [inherit, setInherit] = useState(!!source.configSource);
  const [reading, setReading] = useState(true);
  const [catalogInvalid, setCatalogInvalid] = useState(false);
  const catalogRead = useRef(0);
  const readingRef = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [locked, setLocked] = useState(false);
  useEffect(() => { onBusyChange(reading || busy || locked); }, [reading, busy, locked, onBusyChange]);
  const [actionsContainer, setActionsContainer] = useState<HTMLDivElement | null>(null);
  const flight = useRef(false);
  const mounted = useRef(true);
  const reload = async () => {
    if (readingRef.current) return;
    readingRef.current = true;
    const generation = ++catalogRead.current;
    setReading(true); setError(null);
    try {
      const next = await listProjects(false);
      if (mounted.current && generation === catalogRead.current) { setCatalog(next); setCatalogInvalid(false); }
    } catch {
      if (mounted.current && generation === catalogRead.current) { setCatalogInvalid(true); setError(t("配置读取失败，请重新读取配置。")); }
    } finally {
      if (mounted.current && generation === catalogRead.current) { readingRef.current = false; setReading(false); }
    }
  };
  useEffect(() => {
    mounted.current = true;
    void reload();
    return () => { mounted.current = false; ++catalogRead.current; readingRef.current = false; };
  }, []);
  const invalidateConfig = (reason: unknown) => {
    if (typeof reason === "string" && ["config_changed", "config_unavailable", "model_config_changed", "model_config_unavailable"].includes(reason)) {
      setCatalogInvalid(true);
    }
  };
  const configs = catalog?.model_configs?.filter(c => c.tool === tool) ?? [];
  const currentConfig = !config || configs.some(c => c.config_id === config.config_id && c.revision === config.revision);
  const valid = !!catalog && currentConfig && !!source.directory && catalog.tools.some(row => row.tool === tool && row.available);
  const disabled = reading || busy || locked;
  // ADR0391/ADR0403: context handoff exists between all four tools (agy as text handoff only).
  const hasContext = continuationAvailable && !!source.continuationSource && isContinuationTool(tool);
  const opened = async (result: ContinuationOperation) => {
    onClose();
    announce(result.session_confirmation.state === "verified" ? tool !== source.tool ? t("上下文导入已确认。") : t("原生分支已确认。") : t("终端已打开；新会话尚未确认。"), result.session_confirmation.state === "verified" ? "success" : "info");
    void Promise.resolve().then(onCreated).catch(() => undefined);
    if (result.terminal) onContinued?.(result, source);
    if (result.terminal) {
      const entries = await listEmbedded().catch(() => []);
      const entry = entries.find(e => e.terminal.terminal_id === result.terminal!.terminal_id && e.terminal.host_generation === result.terminal!.host_generation);
      if (entry) onEmbedded(entry);
    }
  };
  const acceptBlank = (result: WorkspaceOperation, id: string) => {
    if (result.operation_id !== id) throw new Error("outcome_unknown");
    if (result.state === "opened" && result.terminal) {
      onClose(); onEmbedded(result.terminal);
      announce(t("内置终端已创建。")); void Promise.resolve().then(onCreated).catch(() => undefined);
    } else if (result.state === "failed") {
      setError(launchMessage({ operation_id: result.operation_id, state: "failed", error: result.error ?? null }));
      if (["model_config_changed", "model_config_unavailable"].includes(result.error ?? "")) setCatalogInvalid(true);
    } else setError(t("未能确认窗口是否打开，请先检查终端列表，再决定是否重新打开。"));
  };
  const blank = async () => {
    if (flight.current || locked || readingRef.current || catalogInvalid || !valid) return;
    flight.current = true; setBusy(true); setError(null);
    const operation = { id: crypto.randomUUID(), directory: source.directory, tool };
    try {
      const result = await launchEmbedded({ operation_id: operation.id, directory: source.directory, tool,
        ...(inherit && source.configSource && tool === source.tool ? { config_source: source.configSource } : config ? { model_config: { config_id: config.config_id, revision: config.revision } } : {}) });
      if (mounted.current) acceptBlank(result, operation.id);
    } catch { if (mounted.current) setError(t("未能确认窗口是否打开，请先检查终端列表，再决定是否重新打开。")); }
    finally { flight.current = false; if (mounted.current) setBusy(false); }
  };
  return <>
    <div className="other-config-body form-stack">
      {source.externalSession ? <p className="field-hint">{t("在内置终端中新开窗口接着对话；外部终端里的原会话不会自动关闭。")}</p> : null}
      {error && !busy ? <Notice tone="warning">{error}</Notice> : null}
      {catalogInvalid && !busy ? <button type="button" className="button subtle" disabled={disabled} onClick={() => void reload()}>{t("重新读取配置")}</button> : null}
      {!currentConfig && !reading ? <Notice tone="warning">{t("所选配置已失效，请重新选择。")}</Notice> : null}
      {reading || busy ? <p className="continuation-progress" role="status" aria-live="polite"><span className="loader" aria-hidden="true" />{reading ? t("正在读取配置…") : t("正在打开窗口…")}</p> : null}
      <div className="other-config-target">
        <label>{t("AI 工具")}<select aria-label={t("AI 工具")} value={tool} disabled={disabled} onChange={event => { setTool(event.target.value as ToolKind); setConfig(null); setInherit(false); }}>
          {LAUNCH_TOOLS.map(value => <option key={value} value={value} disabled={!catalog?.tools.some(row => row.tool === value && row.available)}>{value === "claude" ? "Claude" : toolLabel(value)}</option>)}
        </select></label>
        <label>{t("目标配置")}<select value={inherit && tool === source.tool ? "source" : config ? `${config.config_id}:${config.revision}` : ""} disabled={disabled} onChange={event => { setInherit(event.target.value === "source"); setConfig(configs.find(c => `${c.config_id}:${c.revision}` === event.target.value) ?? null); }}>
          {config && !currentConfig ? <option value={`${config.config_id}:${config.revision}`} disabled>{config.name}{t("（已失效，请重新选择）")}</option> : null}
          <option value="">{t("本机默认配置")}</option>
          {source.configSource && tool === source.tool ? <option value="source">{t("沿用来源会话配置")}</option> : null}
          {configs.map(c => <option key={c.config_id} value={`${c.config_id}:${c.revision}`}>{c.name}{c.model ? ` · ${c.model}` : ""}</option>)}
        </select></label>
      </div>
      {hasContext && source.sourceOrigin === "title" && source.sourceName ? <p className="continuation-source-line">{t("来源：{name}（根据终端标题识别）", { name: source.sourceName })}</p> : null}
      {hasContext ? <ContinuationPanel compact defaultMode={source.externalSession ? "native_fork" : "blank"} onConfigInvalidated={invalidateConfig} disabled={busy || reading || catalogInvalid} actionsContainer={actionsContainer} request={valid && !reading && source.continuationSource ? { source: source.continuationSource, failure_operation_id: null, tool, directory: source.directory, model_config: config ? { config_id: config.config_id, revision: config.revision } : null, config_source: inherit && tool === source.tool ? source.configSource ?? null : null } : null} onBlank={() => void blank()} onLock={setLocked} onOpened={result => { void opened(result); }} /> : <>
        <label>{t("上下文")}<select disabled value="blank"><option value="blank">{t("不携带上下文")}</option></select></label>
        {!busy ? !continuationAvailable ? <Notice>{t("当前客户端不支持上下文交接，请更新客户端。")}</Notice>
          : source.originTerminal && source.tool === "codex" ? <CodexTitleSetup identify={identifySource} />
          : <Notice>{t("当前会话尚未确认，暂时只能新建空白窗口。")}</Notice> : null}
      </>}
    </div>
    <div className="modal-actions">
      <button type="button" className="button subtle" onClick={onClose}>{t("取消")}</button>
      <div className="other-config-context-actions" ref={setActionsContainer} />
      {!hasContext ? <button type="button" className="button primary" disabled={disabled || catalogInvalid || !valid} onClick={() => void blank()}>{t("打开")}</button> : null}
    </div>
  </>;
}
