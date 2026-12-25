import { useEffect, useRef, useState } from "react";
import { Modal, Notice, toolLabel, utf8Length } from "../../components/ui";
import { SelectDropdown } from "../../components/SelectDropdown";
import { configFilename, desktopConfigApi, simpleConfigHints, type ConfigApi, type ConfigMode, type ConfigTool, type ModelConfigContent, type ModelConfigDetail, type SimpleModelConfig } from "./modelConfigs";
import { translate as t } from "../../i18n";


const CONFIG_TOOLS: ConfigTool[] = ["codex", "claude", "pi", "antigravity"];
const emptySimple = (): SimpleModelConfig => ({ url: "", api_key: "", model: "" });
type Draft = ModelConfigContent & { name: string; tool: ConfigTool; mode: ConfigMode; revision: number | null };
const fromDetail = (detail: ModelConfigDetail): Draft => ({ ...detail.content, name: detail.summary.name, tool: detail.summary.tool, mode: detail.content.simple ? detail.summary.mode : "advanced", revision: detail.summary.revision });

/** ADR0579: the computer and the phone share this editor; `phone` adds the confirmations only a phone needs. */
export function ModelConfigEditor({ configId, initial, api = desktopConfigApi, phone = false, tool: fixedTool, onClose, onSaved }: { configId: string; initial: ModelConfigDetail | null; api?: ConfigApi; phone?: boolean; tool?: ConfigTool; onClose: () => void; onSaved: (detail: ModelConfigDetail) => void }) {
  const [draft, setDraft] = useState<Draft>(() => initial ? fromDetail(initial) : { name: "", tool: fixedTool ?? "codex", mode: "simple", revision: null, config: "", simple: emptySimple() });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [showKey, setShowKey] = useState(false);
  const [saveAttempted, setSaveAttempted] = useState(false);
  const [stored, setStored] = useState<ModelConfigDetail | null>(null);
  const hints = simpleConfigHints(draft.tool);
  const working = useRef(false);
  const mounted = useRef(true);
  const files = useRef<Partial<Record<ConfigTool, Pick<Draft, "config" | "simple" | "mode">>>>({});
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const update = (patch: Partial<Draft>) => setDraft((old) => ({ ...old, ...patch }));
  const run = async (action: () => Promise<void>) => {
    if (working.current) return;
    working.current = true; setBusy(true); setError(null);
    try { await action(); }
    catch (error) { if (mounted.current) setError(api.error(error)); }
    finally { working.current = false; if (mounted.current) setBusy(false); }
  };
  const changeMode = (mode: ConfigMode) => {
    if (mode === draft.mode || busy) return;
    if (mode === "advanced" && !draft.config && draft.simple && Object.values(draft.simple).every((value) => !value)) {
      update({ mode, config: draft.tool === "codex" ? "" : "{}\n" }); setError(null); return;
    }
    void run(async () => {
      const content = await api.preview({ tool: draft.tool, config: draft.config, simple: draft.mode === "simple" ? draft.simple : null });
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
  const save = (confirmed = false) => {
    if (!draft.name.trim()) { setError(t("请填写配置名称。")); return; }
    if (utf8Length(draft.name) > 160 || utf8Length(draft.config) > 256 * 1024) { setError(t("名称最多 160 字节，配置文件最多 256 KiB。")); return; }
    if (draft.mode === "simple" && !draft.simple?.url.trim()) { setError(t("请填写 URL；无需认证时可以留空 API Key。")); return; }
    if (phone && draft.mode === "advanced" && !confirmed) { setError(null); setConfirming(true); return; }
    setConfirming(false);
    void run(async () => {
      setSaveAttempted(true); setStored(null);
      const saved = await api.save({ config_id: configId, expected_revision: draft.revision, name: draft.name, mode: draft.mode, content: { tool: draft.tool, config: draft.config, simple: draft.mode === "simple" ? draft.simple : null } });
      if (mounted.current) onSaved(saved);
    });
  };
  const check = () => void run(async () => {
    const saved = await api.read(configId);
    if (mounted.current) setStored(saved);
  });
  return <Modal title={initial ? t("编辑模型配置") : t("新建模型配置")} className="model-config-modal" wide onClose={() => { if (!working.current) onClose(); }}>
    <form className="form-stack model-config-form" onSubmit={(event) => { event.preventDefault(); save(); }}>
      <div className="form-grid"><label>{t("配置名称")}<input value={draft.name} maxLength={160} disabled={busy} autoFocus={!phone} onChange={(event) => update({ name: event.target.value })} placeholder={t("例如：日常开发")} autoComplete="off" /></label>
        {phone
          ? <div className="new-session-field"><span className="new-session-label">{t("AI 工具")}</span><SelectDropdown label={t("AI 工具")} value={draft.tool} options={CONFIG_TOOLS.map((value) => ({ value, label: toolLabel(value) }))} disabled={busy || !!initial || !!fixedTool || saveAttempted} onChange={(value) => changeTool(value as ConfigTool)} /></div>
          : <label>{t("AI 工具")}<select aria-label={t("AI 工具")} value={draft.tool} disabled={busy || !!initial || saveAttempted} onChange={(event) => changeTool(event.target.value as ConfigTool)}><option value="codex">Codex</option><option value="claude">Claude</option><option value="pi">pi</option><option value="antigravity">Antigravity CLI</option></select></label>}</div>
      <div className="config-mode-tabs" role="group" aria-label={t("配置方式")}><button type="button" aria-pressed={draft.mode === "simple"} disabled={busy} onClick={() => changeMode("simple")}>{t("简单配置")}</button><button type="button" aria-pressed={draft.mode === "advanced"} disabled={busy} onClick={() => changeMode("advanced")}>{t("高级配置")}</button></div>
      {error ? <Notice tone="danger">{error}</Notice> : null}
      {draft.mode === "simple" ? <div className="form-stack config-simple-fields">
        <label>URL<input type="url" value={draft.simple?.url ?? ""} disabled={busy} autoComplete="off" spellCheck={false} placeholder={hints.urlPlaceholder} onChange={(event) => update({ simple: { ...(draft.simple ?? emptySimple()), url: event.target.value } })} /></label>
        <p className="field-hint">{hints.url}</p>
        <label>API Key<span className="config-key-input"><input aria-label="API Key" type={showKey ? "text" : "password"} value={draft.simple?.api_key ?? ""} disabled={busy} autoComplete="new-password" spellCheck={false} placeholder={t("无需认证时可留空")} onChange={(event) => update({ simple: { ...(draft.simple ?? emptySimple()), api_key: event.target.value } })} /><button type="button" className="text-button" aria-label={showKey ? t("隐藏 API Key") : t("显示 API Key")} aria-pressed={showKey} disabled={busy} onClick={() => setShowKey((old) => !old)}>{showKey ? t("隐藏") : t("显示")}</button></span></label>
        <label>model<input value={draft.simple?.model ?? ""} disabled={busy} autoComplete="off" spellCheck={false} placeholder={hints.modelPlaceholder} onChange={(event) => update({ simple: { ...(draft.simple ?? emptySimple()), model: event.target.value } })} /></label>
        <p className="field-hint">{hints.model}</p>
      </div> : <div className="form-stack config-advanced-fields"><div className="config-file-caption"><code>{configFilename(draft.tool)}</code><span>{draft.tool === "codex" ? "TOML" : "JSON"}</span></div>
        <label>{t("配置文件内容")}<textarea aria-label={t("配置文件内容")} value={draft.config} disabled={busy} spellCheck={false} autoCapitalize="off" autoComplete="off" wrap="off" onChange={(event) => update({ config: event.target.value })} placeholder={draft.tool === "codex" ? t('# 粘贴或编辑 Codex 原生配置\nmodel = "模型名称"') : draft.tool === "antigravity" ? t('{\n  "settings": { "modelProvider": "gemini", "model": "模型名称" },\n  "env": { "GEMINI_API_KEY": "…", "GOOGLE_GEMINI_BASE_URL": "https://…" }\n}') : draft.tool === "pi" ? t('{\n  "api": "openai-completions",\n  "baseUrl": "https://api.example.com/v1",\n  "apiKey": "…",\n  "model": "模型名称",\n  "models": [{ "id": "模型名称" }]\n}') : t('{\n  "model": "模型名称"\n}')} /></label>
        <p className="field-hint">{phone ? t("这是电脑上的原生配置文件，可能包含 API Key，也可能包含会在电脑上执行的命令。") : draft.tool === "antigravity" ? t("agy 配置包含两部分：settings 是启动时以 --settings 传入的 settings.json 键（需要 modelProvider: gemini），env 只能包含 GEMINI_API_KEY 与 GOOGLE_GEMINI_BASE_URL。可能包含 API Key，请仅在这台电脑上查看。") : draft.tool === "pi" ? t("pi 配置是一个模型提供方对象（与 pi 的 models.json 中一个 provider 相同：api、baseUrl、apiKey、models、headers），启动时临时注册，不写入你的 pi 目录。可能包含 API Key，请仅在这台电脑上查看。") : t("直接编辑这份配置的原生文件。文件可能包含 API Key，请仅在这台电脑上查看。")}</p>
      </div>}
      {phone && window.location.protocol === "http:" ? <Notice tone="warning">{t("当前是 HTTP 地址，API Key 会以明文经过网络。请只在信任的网络中填写，或改用 HTTPS 地址。")}</Notice> : null}
      <p className="field-hint">{phone ? t("配置保存在电脑上，电脑和手机新建会话时都能选用。") : t("配置保存在这台电脑。保存后可在新建会话时选择；不选择时使用本机默认配置文件。")}</p>
      {saveAttempted && error ? <button type="button" className="text-button config-check" disabled={busy} onClick={check}>{t("核对已保存内容")}</button> : null}
      {stored ? <Notice>{t("已读取“{name}”的已保存版本，当前草稿仍保留。", { name: stored.summary.name })}<button type="button" className="text-button" disabled={busy} onClick={() => { setDraft(fromDetail(stored)); setStored(null); setError(null); }}>{t("载入此版本")}</button></Notice> : null}
      <div className="modal-actions"><button type="button" className="button subtle" disabled={busy} onClick={onClose}>{t("取消")}</button><button className="button primary" disabled={busy}>{busy ? t("正在处理…") : t("保存配置")}</button></div>
    </form>
    {confirming ? <Modal title={t("保存高级配置？")} onClose={() => setConfirming(false)}>
      <p>{t("高级配置可能包含会在电脑上执行的命令，之后每次用它新建会话都会生效。请只保存你看得懂、来源可信的内容。")}</p>
      <div className="modal-actions"><button type="button" className="button subtle" onClick={() => setConfirming(false)}>{t("返回检查")}</button><button type="button" className="button primary" onClick={() => save(true)}>{t("确认保存")}</button></div>
    </Modal> : null}
  </Modal>;
}
