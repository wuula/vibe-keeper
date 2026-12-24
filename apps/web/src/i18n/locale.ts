export type Locale = "zh-CN" | "en-US";
/**
 * Persisted interface-language preference, exactly as it travels in `WorkspacePreferences.locale`.
 * The protocol serializes `LocalePreference` with `snake_case`, so the wire values are
 * `auto`/`zh_cn`/`en_us`; {@link Locale} stays a BCP-47 tag for `Intl` and `document.lang`.
 */
export type LocalePreference = "auto" | "zh_cn" | "en_us";

export const DEFAULT_LOCALE: Locale = "zh-CN";
export const LOCALE_PREFERENCES: readonly LocalePreference[] = ["auto", "zh_cn", "en_us"];

/** Resolve a stored preference for one client; `auto` follows that client's language. */
export function resolveLocale(preference: LocalePreference | undefined | null, clientLanguage?: string): Locale {
  if (preference === "zh_cn") return "zh-CN";
  if (preference === "en_us") return "en-US";
  return localeFromTag(clientLanguage ?? clientLanguageTag());
}

/** Map any BCP-47 tag to a supported locale; unknown languages fall back to Simplified Chinese. */
export function localeFromTag(tag: string | undefined | null): Locale {
  return typeof tag === "string" && tag.trim().toLowerCase().startsWith("en") ? "en-US" : DEFAULT_LOCALE;
}

/** Accept an exact BCP-47 code the product emits; anything else means "no explicit locale". */
export function localeFromCode(code: string | undefined | null): Locale | null {
  return code === "zh-CN" ? "zh-CN" : code === "en-US" ? "en-US" : null;
}

export function clientLanguageTag(): string | undefined {
  if (typeof navigator === "undefined") return undefined;
  return navigator.languages?.[0] ?? navigator.language;
}
