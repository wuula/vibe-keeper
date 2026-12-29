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
  result?: { source: string; language: TranslateLanguage; text: string };
  pending?: { id: number };
  failure?: string;
  /** The source that already looks Chinese, so nothing was sent. */
  alreadyChinese?: string;
};
export const NO_TRANSLATION: NotepadTranslation = {};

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

// ADR0591: the notepad and the selection popover each remember their own language and configuration.
const NOTEPAD_KEY = "vibe.notepad.translate";
const SELECTION_KEY = "vibe.selection.translate";
export type NotepadTranslateChoice = TranslateChoice & { open: boolean };

function readChoice(key: string): NotepadTranslateChoice | null {
  try {
    const value = JSON.parse(window.localStorage.getItem(key) ?? "null") as Partial<NotepadTranslateChoice> | null;
    return value && {
      language: TRANSLATE_LANGUAGES.find(language => language === value.language) ?? "zh-CN",
      configId: typeof value.configId === "string" ? value.configId : null,
      open: value.open === true,
    };
  } catch { return null; }
}
export const loadNotepadChoice = (): NotepadTranslateChoice => readChoice(NOTEPAD_KEY) ?? { language: "zh-CN", configId: null, open: false };
/** Until it has a choice of its own, the popover starts from the one both used to share. */
export function loadSelectionChoice(): TranslateChoice {
  const { language, configId } = readChoice(SELECTION_KEY) ?? loadNotepadChoice();
  return { language, configId };
}

function choiceStore<T extends TranslateChoice>(key: string, load: () => T) {
  let value: T | null = null;
  const listeners = new Set<() => void>();
  const current = () => value ??= load();
  const subscribe = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; };
  const set = (change: Partial<T>) => {
    value = { ...current(), ...change };
    try { window.localStorage.setItem(key, JSON.stringify(value)); } catch { /* the choice stays in memory */ }
    listeners.forEach(listener => listener());
  };
  return { current, set, use: (): T => useSyncExternalStore(subscribe, current) };
}
const notepadChoice = choiceStore(NOTEPAD_KEY, loadNotepadChoice);
const selectionChoice = choiceStore(SELECTION_KEY, loadSelectionChoice);
export const setSelectionChoice = selectionChoice.set;
export function setNotepadChoice(change: Partial<NotepadTranslateChoice>) {
  // Store the popover's own choice first, or it would still start from the notepad's new one.
  selectionChoice.set({});
  notepadChoice.set(change);
}
export const useSelectionChoice = selectionChoice.use;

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
  const choice = notepadChoice.use();
  const [translations, setTranslations] = useState<ReadonlyMap<string, NotepadTranslation>>(() => new Map());
  const update = useCallback((key: string, change: (current: NotepadTranslation) => NotepadTranslation) => setTranslations(current => {
    const before = current.get(key) ?? NO_TRANSLATION, after = change(before);
    return after === before ? current : new Map(current).set(key, after);
  }), []);
  const toggle = useCallback(() => setNotepadChoice({ open: !notepadChoice.current().open }), []);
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
  return { choice, setChoice: setNotepadChoice, translations, toggle, cancel, run };
}
