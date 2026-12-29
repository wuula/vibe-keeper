// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import { loadNotepadChoice, loadSelectionChoice, looksChinese, setNotepadChoice, setSelectionChoice } from "./notepadTranslation";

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
    expect(loadNotepadChoice()).toEqual({ language: "zh-CN", configId: null, open: false });
    window.localStorage.setItem("vibe.notepad.translate", JSON.stringify({ language: "xx", configId: 3, open: "yes" }));
    expect(loadNotepadChoice()).toEqual({ language: "zh-CN", configId: null, open: false });
    window.localStorage.setItem("vibe.notepad.translate", JSON.stringify({ language: "ja", configId: "c1", open: true }));
    expect(loadNotepadChoice()).toEqual({ language: "ja", configId: "c1", open: true });
    window.localStorage.setItem("vibe.notepad.translate", "{");
    expect(loadNotepadChoice().language).toBe("zh-CN");
  });

  it("starts the selection popover from the formerly shared choice, then keeps the two apart (ADR0591)", () => {
    window.localStorage.setItem("vibe.notepad.translate", JSON.stringify({ language: "ja", configId: "c1" }));
    expect(loadSelectionChoice()).toEqual({ language: "ja", configId: "c1" });
    setNotepadChoice({ language: "ko" });
    expect(loadSelectionChoice()).toEqual({ language: "ja", configId: "c1" });
    setSelectionChoice({ language: "fr", configId: "c2" });
    expect(loadSelectionChoice()).toEqual({ language: "fr", configId: "c2" });
    expect(loadNotepadChoice()).toEqual({ language: "ko", configId: "c1", open: false });
  });
});
