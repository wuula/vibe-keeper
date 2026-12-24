import { readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createI18n, DEFAULT_LOCALE, ensureLocaleMessages, LOCALE_PREFERENCES, localeFromTag, resolveLocale } from "./index";
import { enUS as enUSBase } from "./messages/en-US";
import { enUSGit } from "./messages/en-US-git";

// M11-T33: the Git workbench catalog loads lazily; together they cover every message once.
const enUS = { ...enUSBase, ...enUSGit };
// ADR0519: the base English catalog loads on demand; the product awaits it before rendering.
await ensureLocaleMessages("en-US");

const sourceRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const CJK = /[\u3400-\u9fff\u3000-\u303f\uff00-\uffef]/;

function sourceFiles(dir: string): string[] {
  const files: string[] = [];
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) {
      if (path !== join(sourceRoot, "i18n")) files.push(...sourceFiles(path));
    } else if (/\.tsx?$/.test(name) && !/\.test\.tsx?$/.test(name)) {
      files.push(path);
    }
  }
  return files;
}

/** Every `t("…")`/`tCount('…')` literal argument across the product source, deduplicated. */
function messageKeys(): Set<string> {
  const keys = new Set<string>();
  const call = /(?:^|[^\w$])(?:t|tCount|translate|translateCount)\(\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')/g;
  for (const file of sourceFiles(sourceRoot)) {
    const source = readFileSync(file, "utf8");
    for (const match of source.matchAll(call)) {
      keys.add(unescape(match[1] !== undefined ? match[1] : match[2]));
    }
  }
  return keys;
}

function unescape(value: string): string {
  return value.replace(/\\(x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|.)/g, (_match, escape: string) => {
    if (escape.startsWith("x") || escape.startsWith("u")) return String.fromCharCode(parseInt(escape.slice(1), 16));
    return { n: "\n", t: "\t", r: "\r" }[escape] ?? escape;
  });
}

describe("message catalog", () => {
  it("has exactly one English entry per referenced message", () => {
    const referenced = messageKeys();
    const catalog = new Set(Object.keys(enUS));
    expect([...referenced].filter((key) => !catalog.has(key)).sort()).toEqual([]);
    expect([...catalog].filter((key) => !referenced.has(key)).sort()).toEqual([]);
    expect(catalog.size).toBeGreaterThan(800);
  });

  it("keeps every English value free of untranslated Chinese", () => {
    const offenders = Object.entries(enUS).flatMap(([key, value]) => {
      const values = typeof value === "string" ? [value] : [value.one, value.other].filter((part): part is string => part !== undefined);
      return values.some((part) => CJK.test(part)) ? [key] : [];
    });
    expect(offenders).toEqual([]);
  });

  it("keeps placeholders identical between the source and the translation", () => {
    const placeholders = (value: string) => new Set([...value.matchAll(/\{(\w+)\}/g)].map((match) => match[1]));
    const offenders = Object.entries(enUS).flatMap(([key, value]) => {
      const values = typeof value === "string" ? [value] : [value.one, value.other].filter((part): part is string => part !== undefined);
      const expected = placeholders(key);
      const actual = new Set(values.flatMap((part) => [...placeholders(part)]));
      const invented = [...actual].filter((name) => !expected.has(name));
      const dropped = [...expected].filter((name) => !actual.has(name));
      return invented.length || dropped.length ? [key] : [];
    });
    expect(offenders).toEqual([]);
  });
});

describe("lazy Git catalog", () => {
  it("does not repeat first-screen messages and translates once the Git views load", async () => {
    expect(Object.keys(enUSGit).filter((key) => key in enUSBase)).toEqual([]);
    const key = Object.keys(enUSGit)[0];
    await import("../features/git/messages");
    expect(createI18n("en-US").t(key)).toBe(enUSGit[key]);
  });
});

describe("locale resolution", () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it("uses the protocol's snake_case preference values on the wire", () => {
    // `WorkspacePreferences.locale` serializes as `auto`/`zh_cn`/`en_us`; sending a BCP-47 tag
    // makes the Desktop command fail to deserialize and the settings save look unconfirmed.
    expect(LOCALE_PREFERENCES).toEqual(["auto", "zh_cn", "en_us"]);
  });

  it("honours an explicit preference and follows the client language for auto", () => {
    expect(resolveLocale("zh_cn", "en-US")).toBe("zh-CN");
    expect(resolveLocale("en_us", "zh-CN")).toBe("en-US");
    expect(resolveLocale("auto", "en-GB")).toBe("en-US");
    expect(resolveLocale("auto", "zh-Hant-TW")).toBe("zh-CN");
    expect(resolveLocale("auto", "fr-FR")).toBe("zh-CN");
  });

  it("falls back to the host language, then to the default when there is none", () => {
    vi.stubGlobal("navigator", { language: "en-US", languages: ["en-US"] });
    expect(resolveLocale(undefined, undefined)).toBe("en-US");
    vi.stubGlobal("navigator", undefined);
    expect(resolveLocale(undefined, undefined)).toBe(DEFAULT_LOCALE);
  });

  it("maps any tag starting with en to English and everything else to Chinese", () => {
    expect(localeFromTag("EN-us")).toBe("en-US");
    expect(localeFromTag("en")).toBe("en-US");
    expect(localeFromTag(null)).toBe("zh-CN");
  });
});

describe("translator", () => {
  it("translates through the catalog and falls back to the Chinese source", () => {
    expect(createI18n("en-US").t("跟随系统")).toBe("Follow system");
    expect(createI18n("zh-CN").t("跟随系统")).toBe("跟随系统");
    expect(createI18n("en-US").t("未收录的文案")).toBe("未收录的文案");
  });

  it("interpolates parameters and selects the counted variant", () => {
    expect(createI18n("en-US").t("查看 {name}", { name: "alpha" })).toBe("View alpha");
    expect(createI18n("en-US").tCount("{count} 个会话", 1)).toBe("1 session");
    expect(createI18n("en-US").tCount("{count} 个会话", 4)).toBe("4 sessions");
    expect(createI18n("zh-CN").tCount("{count} 个会话", 4)).toBe("4 个会话");
  });

  it("formats dates with the active locale", () => {
    const value = Date.UTC(2026, 0, 2, 3, 4, 5);
    expect(createI18n("en-US").formatTime(value)).toMatch(/^\d{2}:\d{2}:\d{2}$/);
    expect(createI18n("en-US").formatDateTime(value)).toContain("2026");
  });

  it("formats midnight as 00:00 instead of the h24 24:00 in every locale", () => {
    const midnight = new Date(2026, 0, 2, 0, 0, 0);
    expect(createI18n("en-US").formatTime(midnight)).toBe("00:00:00");
    expect(createI18n("zh-CN").formatTime(midnight)).toBe("00:00:00");
    expect(createI18n("en-US").formatDateTime(midnight)).toContain("00:00:00");
  });
});
