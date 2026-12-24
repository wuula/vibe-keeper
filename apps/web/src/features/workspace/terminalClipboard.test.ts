import { describe, expect, it } from "vitest";
import { MAX_CLIPBOARD_BYTES, clipboardTextAllowed, terminalClipboardShortcut } from "./terminalClipboard";

const key = { key: "c", ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, isComposing: false };

describe("terminal clipboard shortcuts", () => {
  it("uses native macOS shortcuts without taking shell control keys", () => {
    expect(terminalClipboardShortcut({ ...key, metaKey: true }, "macos", true)).toBe("copy");
    expect(terminalClipboardShortcut({ ...key, key: "v", metaKey: true }, "macos", false)).toBe("paste");
    expect(terminalClipboardShortcut({ ...key, ctrlKey: true }, "macos", true)).toBeNull();
    expect(terminalClipboardShortcut({ ...key, key: "a", ctrlKey: true }, "macos", true)).toBeNull();
  });

  it("copies Windows selections but preserves Ctrl+C as interrupt without selection", () => {
    expect(terminalClipboardShortcut({ ...key, ctrlKey: true }, "windows", true)).toBe("copy");
    expect(terminalClipboardShortcut({ ...key, ctrlKey: true }, "windows", false)).toBeNull();
    expect(terminalClipboardShortcut({ ...key, key: "C", ctrlKey: true, shiftKey: true }, "windows", false)).toBe("copy");
    expect(terminalClipboardShortcut({ ...key, key: "v", ctrlKey: true }, "windows", false)).toBe("paste");
    expect(terminalClipboardShortcut({ ...key, key: "V", ctrlKey: true, shiftKey: true }, "windows", false)).toBe("paste");
    expect(terminalClipboardShortcut({ ...key, key: "Insert", shiftKey: true }, "windows", false)).toBe("paste");
  });

  it("supports the keyboard menu and excludes alternate or composing chords", () => {
    for (const platform of ["macos", "windows"] as const) {
      expect(terminalClipboardShortcut({ ...key, key: "F10", shiftKey: true }, platform, true)).toBe("menu");
      expect(terminalClipboardShortcut({ ...key, key: "ContextMenu" }, platform, false)).toBe("menu");
      expect(terminalClipboardShortcut({ ...key, ctrlKey: true, metaKey: true, altKey: true }, platform, true)).toBeNull();
      expect(terminalClipboardShortcut({ ...key, metaKey: true, ctrlKey: true, isComposing: true }, platform, true)).toBeNull();
    }
  });
});

describe("clipboard text bounds", () => {
  it("preserves plain text and counts UTF-8 bytes", () => {
    expect(clipboardTextAllowed("中\r\n文\t🙂")).toBe(true);
    expect(clipboardTextAllowed("")).toBe(true);
    expect(clipboardTextAllowed("x".repeat(MAX_CLIPBOARD_BYTES))).toBe(true);
    expect(clipboardTextAllowed("x".repeat(MAX_CLIPBOARD_BYTES + 1))).toBe(false);
    expect(clipboardTextAllowed("中".repeat(MAX_CLIPBOARD_BYTES / 3 + 1))).toBe(false);
    expect(clipboardTextAllowed("private\0text")).toBe(false);
  });
});
