import { useEffect, useRef, useState } from "react";
import { EmptyState, Icon, Modal, Notice, ToolMark, toolLabel } from "../../components/ui";
import { ModelConfigEditor } from "../model-configs/ModelConfigEditor";
import { type ConfigTool, type ConnectionDiagnostic, type ModelConfigDetail, type ModelConfigSummary } from "../model-configs/modelConfigs";
import { remoteOperationId } from "./remote";
import { diagnoseRemoteConfig, listRemoteConfigs, remoteConfigApi, remoteConfigError, removeRemoteConfig } from "./remoteConfigApi";
import { translate as t } from "../../i18n";

/** Runs one request at a time and drops results that arrive after the dialog closed. */
function useRequest() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const working = useRef(false);
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const run = async <T,>(work: () => Promise<T>, done: (value: T) => void) => {
    if (working.current) return;
    working.current = true; setBusy(true); setError(null);
    try { const value = await work(); if (mounted.current) done(value); }
    catch (reason) { if (mounted.current) setError(remoteConfigError(reason)); }
    finally { working.current = false; if (mounted.current) setBusy(false); }
  };
  return { busy, error, setError, run };
}

export function RemoteModelConfigEditor({ configId, initial = null, tool, onClose, onSaved }: { configId?: string; initial?: ModelConfigDetail | null; tool?: ConfigTool; onClose: () => void; onSaved: (config: ModelConfigSummary) => void }) {
  // One ID for the whole form: repeating an unconfirmed save can never create a second copy.
  const id = useRef(configId ?? remoteOperationId());
  return <ModelConfigEditor phone api={remoteConfigApi} configId={id.current} initial={initial} tool={tool} onClose={onClose} onSaved={(detail) => onSaved(detail.summary)} />;
}

function diagnosisText(result: ConnectionDiagnostic): string {
  return result.state === "reachable" ? t("端点可达")
    : result.state === "timeout" ? t("连接检查超时")
    : result.state === "tls_failed" ? t("TLS 或证书验证失败")
    : result.state === "connection_failed" ? t("连接失败，请检查域名、网络和代理") : t("连接检查失败");
}

export function RemoteModelConfigsDialog({ onClose }: { onClose: () => void }) {
  const [configs, setConfigs] = useState<ModelConfigSummary[] | null>(null);
  const [message, setMessage] = useState<{ text: string; tone: "info" | "warning" } | null>(null);
  const [editor, setEditor] = useState<{ initial: ModelConfigDetail | null } | null>(null);
  const [exposing, setExposing] = useState<ModelConfigSummary | null>(null);
  const [removing, setRemoving] = useState<ModelConfigSummary | null>(null);
  const { busy, error, setError, run } = useRequest();
  const reload = () => void run(listRemoteConfigs, (list) => setConfigs(list.configs));
  useEffect(reload, []);
  const edit = (config: ModelConfigSummary, confirmed = false) => {
    setMessage(null);
    // Reading a configuration sends its saved key; on plain HTTP the user decides first.
    if (window.location.protocol === "http:" && !confirmed) { setError(null); setExposing(config); return; }
    setExposing(null);
    void run(() => remoteConfigApi.read(config.config_id), (detail) => setEditor({ initial: detail }));
  };
  const diagnose = (config: ModelConfigSummary) => {
    setMessage(null);
    void run(() => diagnoseRemoteConfig(config), (result) => setMessage({
      text: `${config.name}：${diagnosisText(result)}${result.http_status === null ? "" : ` · HTTP ${result.http_status}`} · ${t("由电脑直连检查，不验证 API Key 和模型。")}`,
      tone: result.state === "reachable" ? "info" : "warning",
    }));
  };
  const remove = (config: ModelConfigSummary) => void run(() => removeRemoteConfig(config), (list) => {
    setConfigs(list.configs); setRemoving(null);
    setMessage({ text: t("配置已删除；已打开的会话继续使用原配置。"), tone: "info" });
  });
  return <Modal title={t("模型配置")} className="model-config-modal" onClose={onClose}>
    <div className="form-stack remote-model-configs">
      <p className="field-hint">{t("与电脑端共用同一份列表，保存后新建会话时可选用。")}</p>
      {error && !removing ? <Notice tone="warning">{error}</Notice> : null}
      {message ? <Notice tone={message.tone}>{message.text}</Notice> : null}
      {busy && !configs ? <p role="status">{t("正在读取模型配置…")}</p> : null}
      {configs?.length ? <ul className="model-config-list" aria-label={t("已保存的模型配置")}>{configs.map((config) => <li key={config.config_id}>
        <ToolMark tool={config.tool} />
        <div className="model-config-info"><strong>{config.name}</strong><p>{toolLabel(config.tool)}<span>·</span>{config.model ?? (config.mode === "simple" ? t("工具默认模型") : t("高级配置"))}</p></div>
        <div className="model-config-actions">
          <button type="button" className="button subtle" disabled={busy} aria-label={t("诊断配置 {name}", { name: config.name })} onClick={() => diagnose(config)}>{t("诊断")}</button>
          <button type="button" className="button subtle" disabled={busy} aria-label={t("编辑配置 {name}", { name: config.name })} onClick={() => edit(config)}>{t("编辑")}</button>
          <button type="button" className="button danger" disabled={busy} aria-label={t("删除配置 {name}", { name: config.name })} onClick={() => { setError(null); setMessage(null); setRemoving(config); }}>{t("删除")}</button>
        </div>
      </li>)}</ul> : configs ? <EmptyState title={t("还没有模型配置")} detail={t("点击“新建配置”添加。也可以直接新建会话，使用本机默认配置。")} /> : null}
      <div className="modal-actions">
        <button type="button" className="button subtle" disabled={busy} onClick={() => { setMessage(null); reload(); }}><Icon name="refresh" />{t("刷新")}</button>
        <button type="button" className="button primary" disabled={busy || !configs || configs.length >= 128} onClick={() => { setMessage(null); setEditor({ initial: null }); }}><Icon name="plus" />{t("新建配置")}</button>
      </div>
    </div>
    {editor ? <RemoteModelConfigEditor configId={editor.initial?.summary.config_id} initial={editor.initial} onClose={() => setEditor(null)} onSaved={(config) => {
      setConfigs((old) => [...(old ?? []).filter((row) => row.config_id !== config.config_id), config].sort((a, b) => a.name.localeCompare(b.name)));
      setEditor(null); setMessage({ text: t("配置已保存。"), tone: "info" });
    }} /> : null}
    {exposing ? <Modal title={t("通过 HTTP 读取配置？")} onClose={() => setExposing(null)}>
      <p>{t("编辑“{name}”会把已保存的 API Key 以明文经过网络发到手机。请只在信任的网络中继续，或改用 HTTPS 地址。", { name: exposing.name })}</p>
      <div className="modal-actions"><button type="button" className="button subtle" onClick={() => setExposing(null)}>{t("取消")}</button><button type="button" className="button primary" onClick={() => edit(exposing, true)}>{t("继续编辑")}</button></div>
    </Modal> : null}
    {removing ? <Modal title={t("删除模型配置")} onClose={() => { if (!busy) setRemoving(null); }}>
      <p>{t("删除“{name}”？删除后不能再用它新建终端，已打开的会话继续运行。", { name: removing.name })}</p>
      {error ? <Notice tone="warning">{error}</Notice> : null}
      <div className="modal-actions"><button type="button" className="button subtle" disabled={busy} onClick={() => setRemoving(null)}>{t("取消")}</button><button type="button" className="button danger" disabled={busy} onClick={() => remove(removing)}>{busy ? t("正在删除…") : t("确认删除")}</button></div>
    </Modal> : null}
  </Modal>;
}
