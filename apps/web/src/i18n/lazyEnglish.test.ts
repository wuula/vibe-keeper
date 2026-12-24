import { describe, expect, it } from "vitest";
import { createI18n, ensureLocaleMessages } from "./index";

describe("English catalog (ADR0519)", () => {
  it("is not bundled into the first paint and loads once on demand", async () => {
    expect(createI18n("en-US").t("跟随系统")).toBe("跟随系统");
    await ensureLocaleMessages("zh-CN");
    expect(createI18n("en-US").t("跟随系统")).toBe("跟随系统");
    const first = ensureLocaleMessages("en-US");
    expect(ensureLocaleMessages("en-US")).toBe(first);
    await first;
    expect(createI18n("en-US").t("跟随系统")).toBe("Follow system");
  });
});
