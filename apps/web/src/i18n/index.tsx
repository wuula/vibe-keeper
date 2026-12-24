import { createContext, useContext, useEffect, useMemo, type ReactNode } from "react";
import { DEFAULT_LOCALE, resolveLocale, type Locale, type LocalePreference } from "./locale";
import type { Catalog } from "./messages/en-US";

export { DEFAULT_LOCALE, LOCALE_PREFERENCES, clientLanguageTag, localeFromCode, localeFromTag, resolveLocale } from "./locale";
export type { Locale, LocalePreference } from "./locale";

/**
 * Simplified Chinese is the source language: the message text itself is the lookup key, so an
 * untranslated string degrades to Chinese instead of breaking. English lives in a catalog keyed by
 * the Chinese source text; `apps/web/src/i18n/messages.test.ts` fails when a `t("…")` call site has
 * no English entry or when an entry is no longer referenced.
 */
export type MessageParams = Record<string, string | number>;

export type I18n = {
  locale: Locale;
  /** Translate one message and interpolate `{name}` placeholders. */
  t: (message: string, params?: MessageParams) => string;
  /** Translate a counted message; English may provide `one`/`other` variants. */
  tCount: (message: string, count: number, params?: MessageParams) => string;
  formatDateTime: (value: Date | number) => string;
  formatTime: (value: Date | number) => string;
};

const catalogs: Record<Locale, Catalog> = { "zh-CN": {}, "en-US": {} };

/** M11-T33: lazily loaded features add their messages when they load (Git workbench). */
export function registerMessages(locale: Locale, messages: Catalog): void {
  Object.assign(catalogs[locale], messages);
}

let englishMessages: Promise<void> | undefined;

/**
 * ADR0519: the English catalog loads on demand, so a Chinese page (notably the phone page) never
 * downloads it. Call before the first render in that locale; Chinese resolves immediately.
 */
export function ensureLocaleMessages(locale: Locale): Promise<void> {
  if (locale !== "en-US") return Promise.resolve();
  englishMessages ??= import("./messages/en-US").then(({ enUS }) => registerMessages("en-US", enUS));
  return englishMessages;
}

function interpolate(template: string, params?: MessageParams): string {
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) => (name in params ? String(params[name]) : match));
}

function selectTemplate(entry: Catalog[string] | undefined, message: string, count?: number): string {
  if (typeof entry === "string") return entry;
  if (!entry) return message;
  if (count === undefined) return entry.other;
  return count === 1 && entry.one ? entry.one : entry.other;
}

export function createI18n(locale: Locale): I18n {
  const catalog = catalogs[locale];
  const plural = new Intl.PluralRules(locale);
  return {
    locale,
    t: (message, params) => interpolate(selectTemplate(catalog[message], message), params),
    tCount: (message, count, params) => {
      const entry = catalog[message];
      const template = plural.select(count) === "one" ? (typeof entry === "object" ? entry.one ?? entry.other : entry) : selectTemplate(entry, message);
      return interpolate(template ?? message, { count, ...params });
    },
    formatDateTime: (value) => new Intl.DateTimeFormat(locale, { year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" }).format(value),
    formatTime: (value) => new Intl.DateTimeFormat(locale, { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" }).format(value),
  };
}

/**
 * Non-React modules (bridges, error mappers, formatters) translate through this module-level
 * locale, which the provider keeps in sync with the rendered locale.
 */
let activeLocale: Locale = DEFAULT_LOCALE;

export function setActiveLocale(locale: Locale): void {
  activeLocale = locale;
}

export function activeI18n(): I18n {
  return createI18n(activeLocale);
}

export function translate(message: string, params?: MessageParams): string {
  return activeI18n().t(message, params);
}

export function translateCount(message: string, count: number, params?: MessageParams): string {
  return activeI18n().tCount(message, count, params);
}

/**
 * Components render Simplified Chinese when no provider is mounted, which keeps unit tests
 * independent of the host language; the product always mounts a provider with the resolved locale.
 */
const I18nContext = createContext<I18n>(createI18n(DEFAULT_LOCALE));

export function I18nProvider({ locale, children }: { locale: Locale; children: ReactNode }) {
  const value = useMemo(() => createI18n(locale), [locale]);
  setActiveLocale(locale);
  useEffect(() => {
    document.documentElement.lang = locale;
  }, [locale]);
  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18n {
  return useContext(I18nContext);
}

/** Resolve one client's locale from the stored preference without mounting a provider. */
export function useLocaleFrom(preference: LocalePreference | undefined | null, clientLanguage?: string): Locale {
  return useMemo(() => resolveLocale(preference, clientLanguage), [preference, clientLanguage]);
}
