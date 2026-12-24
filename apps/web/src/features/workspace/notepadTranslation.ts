import { useCallback, useState, useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { translate as t } from "../../i18n";

/** ADR0572/ADR0573: notepad and terminal-selection translation. Text and answers stay in memory; only the choices are stored. */
export const TRANSLATE_MAX_CHARS = 8_000;
export const TRANSLATE_LANGUAGES = ["zh-CN", "en", "zh-TW", "ja", "ko", "fr", "de", "es", "pt", "ru"] as const;
export type TranslateLanguage = typeof TRANSLATE_LANGUAGES[number];
export type TranslateFailure = "config_missing" | "config_unsupported" | "busy" | "timeout" | "unreachable" | "rejected" | "truncated" | "unreadable";
type TranslateResult = { state: "translated"; text: string } | { state: "failed"; reason: TranslateFailure; http_status: number | null };
export type TranslateChoice = { language: TranslateLanguage; configId: string | null };
export type NotepadTranslation = {
  open: boolean;
  result?: { source: string; language: TranslateLanguage; text: string };
  pending?: { id: number };
  failure?: string;
  /** The source that already looks Chinese, so nothing was sent. */
  alreadyChinese?: string;
};
export const CLOSED_TRANSLATION: NotepadTranslation = { open: false };

export function languageLabel(language: TranslateLanguage): string {
  switch (language) {
    case "zh-CN": return t("简体中文");
    case "zh-TW": return t("繁体中文");
    case "en": return t("英语");
    case "ja": return t("日语");
    case "ko": return t("韩语");
    case "fr": return t("法语");
    case "de": return t("德语");
    case "es": return t("西班牙语");
    case "pt": return t("葡萄牙语");
    case "ru": return t("俄语");
  }
}

/** Mostly Chinese prose, ignoring code and a few embedded terms. */
export function looksChinese(text: string): boolean {
  const prose = text.replace(/```[\s\S]*?```|`[^`\n]*`/g, " ");
  if (/[\u3040-\u30ff\uac00-\ud7af]/.test(prose)) return false;
  const han = prose.match(/\p{Script=Han}/gu)?.length ?? 0;
  const words = prose.match(/[\p{Script=Latin}\p{Script=Cyrillic}][\p{L}\p{N}_./-]*/gu)?.length ?? 0;
  return han > words * 2;
}

function failureText(reason: TranslateFailure, status: number | null): string {
  switch (reason) {
    case "config_missing": return t("所选模型配置已被移除，请重新选择。");
    case "config_unsupported": return t("此配置无法直接用于翻译，需要包含 API 地址、密钥和模型。");
    case "busy": return t("正在进行的翻译过多，请稍后重试。");
    case "timeout": return t("翻译超时，请重试或缩短原文。");
    case "unreachable": return t("无法连接模型服务，请检查网络或配置。");
    case "rejected": return t("模型服务返回错误（HTTP {status}）。", { status: status ?? "?" });
    case "truncated": return t("译文过长被截断，请分段翻译。");
    default: return t("未能读取模型服务返回的译文。");
  }
}

const STORAGE_KEY = "vibe.notepad.translate";
export function loadTranslateChoice(): TranslateChoice {
  try {
    const value = JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? "null") as Partial<TranslateChoice> | null;
    return {
      language: TRANSLATE_LANGUAGES.find(language => language === value?.language) ?? "zh-CN",
      configId: typeof value?.configId === "string" ? value.configId : null,
    };
  } catch { return { language: "zh-CN", configId: null }; }
}
// One choice shared by the notepad and the terminal selection popover.
let sharedChoice: TranslateChoice | null = null;
const choiceListeners = new Set<() => void>();
const currentChoice = () => sharedChoice ??= loadTranslateChoice();
const subscribeChoice = (listener: () => void) => { choiceListeners.add(listener); return () => { choiceListeners.delete(listener); }; };
export function setTranslateChoice(choice: TranslateChoice) {
  sharedChoice = choice;
  try { window.localStorage.setItem(STORAGE_KEY, JSON.stringify(choice)); } catch { /* the choice stays in memory */ }
  choiceListeners.forEach(listener => listener());
}
export const useTranslateChoice = (): TranslateChoice => useSyncExternalStore(subscribeChoice, currentChoice);

export const overTranslateLimit = (source: string) => Array.from(source).length > TRANSLATE_MAX_CHARS;
/** One request, never retried; every failure comes back as a localized sentence. */
export async function requestTranslation(source: string, { language, configId }: TranslateChoice, wrapped = false): Promise<{ text: string } | { failure: string }> {
  if (overTranslateLimit(source)) return { failure: t("一次最多翻译 {count} 字，请分段翻译。", { count: TRANSLATE_MAX_CHARS }) };
  try {
    const answer = await invoke<TranslateResult>("text_translate", { request: { config_id: configId, language, text: source, ...(wrapped ? { wrapped } : {}) } });
    return answer.state === "translated" ? { text: answer.text } : { failure: failureText(answer.reason, answer.http_status) };
  } catch (error) { return { failure: typeof error === "string" ? error : t("翻译失败，请检查本地服务与客户端版本。") }; }
}

let nextRequest = 0;

/** Per-terminal translations; they survive terminal switches and closing the notepad, like drafts. */
export function useNotepadTranslations() {
  const choice = useTranslateChoice();
  const [translations, setTranslations] = useState<ReadonlyMap<string, NotepadTranslation>>(() => new Map());
  const update = useCallback((key: string, change: (current: NotepadTranslation) => NotepadTranslation) => setTranslations(current => {
    const before = current.get(key) ?? CLOSED_TRANSLATION, after = change(before);
    return after === before ? current : new Map(current).set(key, after);
  }), []);
  const toggle = useCallback((key: string) => update(key, current => ({ ...current, open: !current.open })), [update]);
  // The request itself cannot be recalled; a cancelled or replaced one is ignored when it returns.
  const cancel = useCallback((key: string) => update(key, current => ({ ...current, pending: undefined })), [update]);
  const run = useCallback(async (key: string, source: string, { language, configId }: TranslateChoice, force = false) => {
    if (!source.trim() || !configId) return;
    const settle = (change: Partial<NotepadTranslation>) => update(key, current => ({ ...current, pending: undefined, failure: undefined, alreadyChinese: undefined, ...change }));
    if (!force && language === "zh-CN" && looksChinese(source)) { settle({ alreadyChinese: source }); return; }
    const id = ++nextRequest;
    settle({ pending: { id } });
    const answer = await requestTranslation(source, { language, configId });
    const change: Partial<NotepadTranslation> = "text" in answer ? { result: { source, language, text: answer.text } } : answer;
    update(key, current => current.pending?.id === id ? { ...current, pending: undefined, ...change } : current);
  }, [update]);
  return { choice, setChoice: setTranslateChoice, translations, toggle, cancel, run };
}
