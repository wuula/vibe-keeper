import { useEffect, useRef, useState } from "react";
import { EmptyState, Icon, Modal, Notice, ToolMark, toolLabel } from "../../components/ui";
import { isTauri } from "../../lib/bridge";
import { remoteOperationId } from "../remote/remote";
import { ModelConfigEditor } from "./ModelConfigEditor";
import { ConnectionDiagnosticDialog } from "./ConnectionDiagnosticDialog";
import { configError, configFilename, listModelConfigs, readModelConfig, removeModelConfig, type ModelConfigDetail, type ModelConfigList, type ModelConfigSummary } from "./modelConfigs";
import { translate as t } from "../../i18n";

export function ModelConfigsPage() {
  const [configs, setConfigs] = useState<ModelConfigSummary[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [editor, setEditor] = useState<{ id: string; initial: ModelConfigDetail | null } | null>(null);
  const [removing, setRemoving] = useState<ModelConfigSummary | null>(null);
  const [diagnosing, setDiagnosing] = useState<ModelConfigSummary | null>(null);
  const working = useRef(false);
  const mounted = useRef(true);
  const run = async (action: () => Promise<void>) => {
    if (working.current) return;
    working.current = true; setBusy(true); setError(null);
    try { await action(); }
    catch (error) { if (mounted.current) setError(configError(error)); }
    finally { working.current = false; if (mounted.current) setBusy(false); }
  };
  const applyList = (result: ModelConfigList) => setConfigs(result.configs);
  const reload = () => run(async () => { const result = await listModelConfigs(); if (mounted.current) applyList(result); });
  useEffect(() => { mounted.current = true; if (isTauri) void reload(); return () => { mounted.current = false; }; }, []);
  const edit = (config: ModelConfigSummary) => void run(async () => {
    const result = await readModelConfig(config.config_id);
    if (mounted.current) setEditor({ id: config.config_id, initial: result });
  });
  const remove = () => { if (removing) void run(async () => {
    const result = await removeModelConfig(removing);
    if (mounted.current) { applyList(result); setRemoving(null); setMessage(t("配置已删除；已打开的会话继续使用原配置。")); }
  }); };
  return <section className="model-configs-page" aria-label={t("模型配置")}>
    <div className="config-page-toolbar"><div><h2>{t("已保存的配置 ")}<span className="count-badge">{configs?.length ?? 0}</span></h2><p className="field-hint">{t("按工具保存不同的模型和服务地址，新建会话时按需选择使用。")}</p></div><div className="project-actions"><button className="button subtle" disabled={!isTauri || busy} onClick={() => void reload()}><Icon name="refresh" />{t("刷新")}</button><button className="button primary" disabled={!isTauri || busy || !configs || configs.length >= 128} onClick={() => { setMessage(null); setEditor({ id: remoteOperationId(), initial: null }); }}><Icon name="plus" />{t("新建配置")}</button></div></div>
    {error && !removing ? <Notice tone="warning">{error}</Notice> : null}{message ? <Notice>{message}</Notice> : null}
    {busy && !configs ? <p role="status">{t("正在读取模型配置…")}</p> : null}
    {configs?.length ? <ul className="model-config-list" aria-label={t("已保存的模型配置")}>{configs.map((config) => <li key={config.config_id} className="model-config-row"><ToolMark tool={config.tool} /><div className="model-config-info"><strong>{config.name}</strong><div className="model-config-meta"><p>{toolLabel(config.tool)}<span>·</span>{config.model ?? (config.mode === "simple" ? t("工具默认模型") : t("按原生配置文件"))}</p><small>{config.mode === "simple" ? t("简单配置") : t("高级配置")} · {configFilename(config.tool)}</small></div></div><div className="model-config-actions"><button className="button subtle" disabled={busy} aria-label={t("诊断配置 {name}", { name: config.name })} onClick={() => setDiagnosing(config)}>{t("连接诊断")}</button><button className="button subtle" disabled={busy} aria-label={t("编辑配置 {name}", { name: config.name })} onClick={() => edit(config)}><Icon name="edit" />{t("编辑")}</button><button className="button danger" disabled={busy} aria-label={t("删除配置 {name}", { name: config.name })} onClick={() => { setError(null); setRemoving(config); }}>{t("删除")}</button></div></li>)}</ul> : configs || !isTauri ? <EmptyState title={t("还没有模型配置")} detail={t("点击“新建配置”添加。也可以直接新建会话，使用本机默认配置。")} /> : null}
    <div className="config-note"><Icon name="terminal" /><div><p>{t("这些配置只保存在 Vibe Keeper 内部，不会修改 Codex/Claude 全局配置，也不会影响其他软件。")}</p></div></div>
    {diagnosing ? <ConnectionDiagnosticDialog key={`${diagnosing.config_id}:${diagnosing.revision}`} config={diagnosing} onClose={() => setDiagnosing(null)} /> : null}
    {editor ? <ModelConfigEditor key={editor.id} configId={editor.id} initial={editor.initial} onClose={() => setEditor(null)} onSaved={(saved) => { setConfigs((old) => [...(old ?? []).filter((row) => row.config_id !== saved.summary.config_id), saved.summary].sort((a, b) => a.name.localeCompare(b.name))); setEditor(null); setMessage(t("配置已保存。")); }} /> : null}
    {removing ? <Modal title={t("删除模型配置")} onClose={() => { if (!working.current) setRemoving(null); }}><p>{t("删除“{name}”？删除后不能再用它新建终端，已打开的会话继续运行。", { name: removing.name })}</p>{error ? <Notice tone="warning">{error}</Notice> : null}<div className="modal-actions"><button className="button subtle" disabled={busy} onClick={() => setRemoving(null)}>{t("取消")}</button><button className="button primary" disabled={busy} onClick={remove}>{busy ? t("正在删除…") : t("确认删除")}</button></div></Modal> : null}
  </section>;
}
