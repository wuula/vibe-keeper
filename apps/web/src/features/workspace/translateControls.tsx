import { useCallback, useEffect, useState } from "react";
import { translate as t } from "../../i18n";
import { listModelConfigs, type ModelConfigSummary } from "../model-configs/modelConfigs";
import { languageLabel, TRANSLATE_LANGUAGES, type TranslateLanguage } from "./notepadTranslation";

/** Saved configurations that may translate: Claude/Codex with a model (ADR0572). */
export function useTranslateConfigs(enabled: boolean) {
  const [configs, setConfigs] = useState<ModelConfigSummary[] | null>(null);
  const [failed, setFailed] = useState(false);
  const load = useCallback(() => {
    setFailed(false);
    listModelConfigs().then(list => setConfigs(list.configs.filter(row => (row.tool === "claude" || row.tool === "codex") && row.model)), () => setFailed(true));
  }, []);
  useEffect(() => { if (enabled) load(); }, [enabled, load]);
  return { configs, failed, load };
}

export function LanguageSelect({ value, onChange }: { value: TranslateLanguage; onChange: (language: TranslateLanguage) => void }) {
  return <label>{t("译成")}<select aria-label={t("目标语言")} value={value} onChange={event => onChange(event.target.value as TranslateLanguage)}>
    {TRANSLATE_LANGUAGES.map(language => <option key={language} value={language}>{languageLabel(language)}</option>)}
  </select></label>;
}

export function ConfigSelect({ configs, value, className, onChange }: { configs: ModelConfigSummary[]; value: string | undefined; className?: string; onChange: (configId: string | null) => void }) {
  return <select className={className} aria-label={t("翻译使用的模型配置")} value={value ?? ""} onChange={event => onChange(event.target.value || null)}>
    {value ? null : <option value="">{t("选择模型配置…")}</option>}
    {configs.map(row => <option key={row.config_id} value={row.config_id}>{row.name} · {row.model}</option>)}
  </select>;
}

/** Shown instead of a translation until a usable configuration is chosen. */
export function ConfigSetup({ configs, failed, onChoose, onReload }: { configs: ModelConfigSummary[] | null; failed: boolean; onChoose: (configId: string | null) => void; onReload: () => void }) {
  const reload = <button type="button" className="button subtle" onClick={onReload}>{t("重新读取")}</button>;
  return <div className="terminal-notepad-setup">
    {failed || !configs ? <><p>{t("无法读取模型配置。")}</p>{reload}</>
      : configs.length ? <><p>{t("选择用于翻译的模型配置。点击“翻译”后，原文会发送给该配置的服务商。")}</p><ConfigSelect configs={configs} value={undefined} onChange={onChoose} /></>
      : <><p>{t("还没有可用于翻译的模型配置。请在“模型配置”中添加一个填写了 API 地址、密钥和模型的 Claude 或 Codex 配置。")}</p>{reload}</>}
  </div>;
}
