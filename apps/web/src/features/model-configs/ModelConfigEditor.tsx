import { useEffect, useRef, useState } from "react";
import { Modal, Notice, utf8Length } from "../../components/ui";
import { configError, configFilename, previewModelConfig, readModelConfig, saveModelConfig, type ConfigMode, type ConfigTool, type ModelConfigContent, type ModelConfigDetail, type SimpleModelConfig } from "./modelConfigs";
import { translate as t } from "../../i18n";


const emptySimple = (): SimpleModelConfig => ({ url: "", api_key: "", model: "" });
type Draft = ModelConfigContent & { name: string; tool: ConfigTool; mode: ConfigMode; revision: number | null };
const fromDetail = (detail: ModelConfigDetail): Draft => ({ ...detail.content, name: detail.summary.name, tool: detail.summary.tool, mode: detail.content.simple ? detail.summary.mode : "advanced", revision: detail.summary.revision });

export function ModelConfigEditor({ configId, initial, onClose, onSaved }: { configId: string; initial: ModelConfigDetail | null; onClose: () => void; onSaved: (detail: ModelConfigDetail) => void }) {
  const [draft, setDraft] = useState<Draft>(() => initial ? fromDetail(initial) : { name: "", tool: "codex", mode: "simple", revision: null, config: "", simple: emptySimple() });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showKey, setShowKey] = useState(false);
  const [saveAttempted, setSaveAttempted] = useState(false);
  const [stored, setStored] = useState<ModelConfigDetail | null>(null);
  const working = useRef(false);
  const mounted = useRef(true);
  const files = useRef<Partial<Record<ConfigTool, Pick<Draft, "config" | "simple" | "mode">>>>({});
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const update = (patch: Partial<Draft>) => setDraft((old) => ({ ...old, ...patch }));
  const run = async (action: () => Promise<void>) => {
    if (working.current) return;
    working.current = true; setBusy(true); setError(null);
    try { await action(); }
    catch (error) { if (mounted.current) setError(configError(error)); }
    finally { working.current = false; if (mounted.current) setBusy(false); }
  };
  const changeMode = (mode: ConfigMode) => {
    if (mode === draft.mode || busy) return;
    if (mode === "advanced" && !draft.config && draft.simple && Object.values(draft.simple).every((value) => !value)) {
      update({ mode, config: draft.tool === "codex" ? "" : "{}\n" }); setError(null); return;
    }
    void run(async () => {
      const content = await previewModelConfig({ tool: draft.tool, config: draft.config, simple: draft.mode === "simple" ? draft.simple : null });
      if (!mounted.current) return;
      if (mode === "simple" && !content.simple) { setError(t("此文件包含自定义模型或认证方式，请继续使用高级配置编辑。")); return; }
      update({ ...content, mode });
    });
  };
  const changeTool = (tool: ConfigTool) => {
    files.current[draft.tool] = { config: draft.config, simple: draft.simple, mode: draft.mode };
    update({ tool, ...(files.current[tool] ?? { config: "", simple: draft.simple ? { ...draft.simple } : emptySimple(), mode: "simple" }) });
    setError(null); setShowKey(false);
  };
  const save = () => {
    if (!draft.name.trim()) { setError(t("请填写配置名称。")); return; }
    if (utf8Length(draft.name) > 160 || utf8Length(draft.config) > 256 * 1024) { setError(t("名称最多 160 字节，配置文件最多 256 KiB。")); return; }
    if (draft.mode === "simple" && !draft.simple?.url.trim()) { setError(t("请填写 URL；无需认证时可以留空 API Key。")); return; }
    void run(async () => {
      setSaveAttempted(true); setStored(null);
      const saved = await saveModelConfig({ config_id: configId, expected_revision: draft.revision, name: draft.name, mode: draft.mode, content: { tool: draft.tool, config: draft.config, simple: draft.mode === "simple" ? draft.simple : null } });
      if (mounted.current) onSaved(saved);
    });
  };
  const check = () => void run(async () => {
    const saved = await readModelConfig(configId);
    if (mounted.current) setStored(saved);
  });
  return <Modal title={initial ? t("编辑模型配置") : t("新建模型配置")} className="model-config-modal" wide onClose={() => { if (!working.current) onClose(); }}>
    <form className="form-stack model-config-form" onSubmit={(event) => { event.preventDefault(); save(); }}>
      <div className="form-grid"><label>{t("配置名称")}<input value={draft.name} maxLength={160} disabled={busy} autoFocus onChange={(event) => update({ name: event.target.value })} placeholder={t("例如：日常开发")} autoComplete="off" /></label>
        <label>{t("AI 工具")}<select aria-label={t("AI 工具")} value={draft.tool} disabled={busy || !!initial || saveAttempted} onChange={(event) => changeTool(event.target.value as ConfigTool)}><option value="codex">Codex</option><option value="claude">Claude</option><option value="pi">pi</option><option value="antigravity">Antigravity CLI</option></select></label></div>
      <div className="config-mode-tabs" role="group" aria-label={t("配置方式")}><button type="button" aria-pressed={draft.mode === "simple"} disabled={busy} onClick={() => changeMode("simple")}>{t("简单配置")}</button><button type="button" aria-pressed={draft.mode === "advanced"} disabled={busy} onClick={() => changeMode("advanced")}>{t("高级配置")}</button></div>
      {error ? <Notice tone="danger">{error}</Notice> : null}
      {draft.mode === "simple" ? <div className="form-stack config-simple-fields">
        <label>URL<input type="url" value={draft.simple?.url ?? ""} disabled={busy} autoComplete="off" spellCheck={false} placeholder={draft.tool === "claude" ? "https://api.example.com" : "https://api.example.com/v1"} onChange={(event) => update({ simple: { ...(draft.simple ?? emptySimple()), url: event.target.value } })} /></label>
        <p className="field-hint">{draft.tool === "codex" ? t("填写支持 Responses API 的服务地址。") : draft.tool === "pi" ? t("填写兼容 OpenAI Chat Completions 的服务地址；其他接口类型请在高级配置中修改 api。") : draft.tool === "antigravity" ? t("填写兼容 Gemini API 的服务地址（官方为 https://generativelanguage.googleapis.com）；需要填写 API Key。") : t("填写兼容 Claude Messages API 的服务地址。")}</p>
        <label>API Key<span className="config-key-input"><input aria-label="API Key" type={showKey ? "text" : "password"} value={draft.simple?.api_key ?? ""} disabled={busy} autoComplete="new-password" spellCheck={false} placeholder={t("无需认证时可留空")} onChange={(event) => update({ simple: { ...(draft.simple ?? emptySimple()), api_key: event.target.value } })} /><button type="button" className="text-button" aria-label={showKey ? t("隐藏 API Key") : t("显示 API Key")} aria-pressed={showKey} disabled={busy} onClick={() => setShowKey((old) => !old)}>{showKey ? t("隐藏") : t("显示")}</button></span></label>
        <label>model<input value={draft.simple?.model ?? ""} disabled={busy} autoComplete="off" spellCheck={false} placeholder={draft.tool === "pi" ? t("必填，服务支持的模型名称") : draft.tool === "antigravity" ? "Gemini 4 Carbon (High)" : t("可留空，使用工具默认模型")} onChange={(event) => update({ simple: { ...(draft.simple ?? emptySimple()), model: event.target.value } })} /></label>
        <p className="field-hint">{draft.tool === "pi" ? t("pi 启动时会临时加载这个模型，不修改你的 pi 配置、登录和会话。") : draft.tool === "antigravity" ? t("填写 agy 模型列表（/model）中的名称，例如 Gemini 4 Carbon (High)；agy 不认识的名称会被忽略并使用默认模型，留空同样使用默认模型。启动时 Vibe Keeper 用私有启动脚本临时传入密钥与设置，不修改你的 agy 配置和登录。") : t("留空时不写入 model，由 {tool} 使用默认模型；服务不支持该默认模型时请填写服务支持的模型名称。", { tool: draft.tool === "codex" ? "Codex" : "Claude Code" })}</p>
      </div> : <div className="form-stack config-advanced-fields"><div className="config-file-caption"><code>{configFilename(draft.tool)}</code><span>{draft.tool === "codex" ? "TOML" : "JSON"}</span></div>
        <label>{t("配置文件内容")}<textarea aria-label={t("配置文件内容")} value={draft.config} disabled={busy} spellCheck={false} autoCapitalize="off" autoComplete="off" wrap="off" onChange={(event) => update({ config: event.target.value })} placeholder={draft.tool === "codex" ? t('# 粘贴或编辑 Codex 原生配置\nmodel = "模型名称"') : draft.tool === "antigravity" ? t('{\n  "settings": { "modelProvider": "gemini", "model": "模型名称" },\n  "env": { "GEMINI_API_KEY": "…", "GOOGLE_GEMINI_BASE_URL": "https://…" }\n}') : draft.tool === "pi" ? t('{\n  "api": "openai-completions",\n  "baseUrl": "https://api.example.com/v1",\n  "apiKey": "…",\n  "model": "模型名称",\n  "models": [{ "id": "模型名称" }]\n}') : t('{\n  "model": "模型名称"\n}')} /></label>
        <p className="field-hint">{draft.tool === "antigravity" ? t("agy 配置包含两部分：settings 是启动时以 --settings 传入的 settings.json 键（需要 modelProvider: gemini），env 只能包含 GEMINI_API_KEY 与 GOOGLE_GEMINI_BASE_URL。可能包含 API Key，请仅在这台电脑上查看。") : draft.tool === "pi" ? t("pi 配置是一个模型提供方对象（与 pi 的 models.json 中一个 provider 相同：api、baseUrl、apiKey、models、headers），启动时临时注册，不写入你的 pi 目录。可能包含 API Key，请仅在这台电脑上查看。") : t("直接编辑这份配置的原生文件。文件可能包含 API Key，请仅在这台电脑上查看。")}</p>
      </div>}
      <p className="field-hint">{t("配置保存在这台电脑。保存后可在新建会话时选择；不选择时使用本机默认配置文件。")}</p>
      {saveAttempted && error ? <button type="button" className="text-button config-check" disabled={busy} onClick={check}>{t("核对已保存内容")}</button> : null}
      {stored ? <Notice>{t("已读取“{name}”的已保存版本，当前草稿仍保留。", { name: stored.summary.name })}<button type="button" className="text-button" disabled={busy} onClick={() => { setDraft(fromDetail(stored)); setStored(null); setError(null); }}>{t("载入此版本")}</button></Notice> : null}
      <div className="modal-actions"><button type="button" className="button subtle" disabled={busy} onClick={onClose}>{t("取消")}</button><button className="button primary" disabled={busy}>{busy ? t("正在处理…") : t("保存配置")}</button></div>
    </form>
  </Modal>;
}
