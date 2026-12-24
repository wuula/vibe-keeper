import { useEffect, useRef, useState } from "react";
import { Modal, Notice } from "../../components/ui";
import { translate as t } from "../../i18n";
import { configError, diagnoseModelConfig, type ConnectionDiagnostic, type ModelConfigSummary } from "./modelConfigs";

export function ConnectionDiagnosticDialog({ config, onClose }: { config: ModelConfigSummary; onClose: () => void }) {
  const [mode, setMode] = useState<"direct" | "proxy">("direct");
  const [proxy, setProxy] = useState("");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<ConnectionDiagnostic | null>(null);
  const [error, setError] = useState<string | null>(null);
  const working = useRef(false);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const run = async () => {
    if (working.current) return;
    working.current = true; setBusy(true); setError(null); setResult(null);
    try {
      const value = await diagnoseModelConfig(config, mode === "direct" ? { mode } : { mode, url: proxy.trim() });
      if (value.config_id !== config.config_id || value.revision !== config.revision || !Number.isFinite(value.elapsed_ms)
        || !["reachable", "timeout", "connection_failed", "tls_failed", "request_failed"].includes(value.state)) throw new Error("Invalid diagnostic result");
      if (alive.current) setResult(value);
    } catch (reason) { if (alive.current) setError(configError(reason)); }
    finally { working.current = false; if (alive.current) setBusy(false); }
  };
  const description = result?.state === "reachable" ? t("端点可达")
    : result?.state === "timeout" ? t("连接检查超时")
    : result?.state === "tls_failed" ? t("TLS 或证书验证失败")
    : result?.state === "connection_failed" ? t("连接失败，请检查域名、网络和代理") : t("连接检查失败");
  return <Modal title={t("连接诊断")} onClose={onClose}>
    <p><strong>{config.name}</strong> · {t("配置版本 {revision}", { revision: config.revision })}</p>
    <p className="field-hint">{t("检查保存配置的端点连接；不会发送模型请求或更改运行中的会话。")}</p>
    <label className="field">{t("本次检查方式")}<select value={mode} disabled={busy} onChange={event => { setMode(event.target.value as "direct" | "proxy"); setResult(null); setError(null); }}><option value="direct">{t("直连")}</option><option value="proxy">{t("指定代理")}</option></select></label>
    {mode === "proxy" ? <><label className="field">{t("代理地址")}<input type="url" autoComplete="off" spellCheck={false} maxLength={4096} value={proxy} disabled={busy} placeholder="http://127.0.0.1:8080" onChange={event => { setProxy(event.target.value); setResult(null); }} /></label><p className="field-hint">{t("仅用于本次检查；本机、局域网及已有代理例外保持直连。")}</p></> : null}
    {error ? <Notice tone="warning">{error}</Notice> : null}
    {result ? <div role="status" className="connection-diagnostic-result"><Notice tone={result.state === "reachable" ? undefined : "warning"}>{description}</Notice><p>{t("本次实际路径：{path}", { path: result.proxy_used ? t("指定代理") : t("直连") })} · {t("响应头耗时 {ms} ms", { ms: result.elapsed_ms })}{result.http_status !== null ? ` · HTTP ${result.http_status}` : ""}</p><p className="field-hint">{t("可达仅表示收到 HTTP 响应；API Key、模型与真实请求是否可用仍需在原生工具中确认。")}</p></div> : null}
    <div className="modal-actions"><button className="button subtle" onClick={onClose}>{t("关闭")}</button><button className="button primary" disabled={busy || (mode === "proxy" && !proxy.trim())} onClick={() => void run()}>{busy ? t("正在检查连接…") : t("检查连接")}</button></div>
  </Modal>;
}
