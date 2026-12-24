// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import { loadTranslateChoice, looksChinese } from "./notepadTranslation";

describe("notepad translation (ADR0572)", () => {
  beforeEach(() => window.localStorage.clear());

  it("recognizes Chinese prose with embedded terms and leaves other text alone", () => {
    expect(looksChinese("修复会话重连时的竞态条件，运行 `cargo test -p vibe-service`")).toBe(true);
    expect(looksChinese("修复会话重连 race condition")).toBe(true);
    expect(looksChinese("Fix the 会话 list in the sidebar")).toBe(false);
    expect(looksChinese("会議の議事録を確認してください")).toBe(false);
    expect(looksChinese("`修复`")).toBe(false);
  });

  it("defaults to Simplified Chinese and ignores unknown stored choices", () => {
    expect(loadTranslateChoice()).toEqual({ language: "zh-CN", configId: null });
    window.localStorage.setItem("vibe.notepad.translate", JSON.stringify({ language: "xx", configId: 3 }));
    expect(loadTranslateChoice()).toEqual({ language: "zh-CN", configId: null });
    window.localStorage.setItem("vibe.notepad.translate", JSON.stringify({ language: "ja", configId: "c1" }));
    expect(loadTranslateChoice()).toEqual({ language: "ja", configId: "c1" });
    window.localStorage.setItem("vibe.notepad.translate", "{");
    expect(loadTranslateChoice().language).toBe("zh-CN");
  });
});
