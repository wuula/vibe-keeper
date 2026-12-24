import { describe, expect, it } from "vitest";
import { parseTerminalFileUrl, parseTerminalOscUri, safeTerminalUrl, terminalPaste, terminalShortcut, terminalTextLinks } from "./terminalActions";

describe("terminal explicit actions", () => {
  it("only reserves the platform-standard terminal find shortcut", () => {
    for (const platform of ["macos", "windows"] as const) {
      const event = { key: "f", code: "KeyF", ctrlKey: platform === "windows", metaKey: platform === "macos", shiftKey: false, altKey: false, isComposing: false };
      expect(terminalShortcut(event, platform)).toBe("search");
      expect(terminalShortcut({ ...event, key: "F" }, platform)).toBe("search");
      expect(terminalShortcut({ ...event, ctrlKey: !event.ctrlKey, metaKey: !event.metaKey }, platform)).toBeNull();
      expect(terminalShortcut({ ...event, ctrlKey: true, metaKey: true }, platform)).toBeNull();
      expect(terminalShortcut({ ...event, ctrlKey: false, metaKey: false }, platform)).toBeNull();
      for (const modifier of ["shiftKey", "isComposing", "altKey"] as const) expect(terminalShortcut({ ...event, [modifier]: true }, platform)).toBeNull();
      for (const key of ["T", "ArrowLeft", "ArrowRight", "+", "_"]) {
        expect(terminalShortcut({ ...event, key, shiftKey: true }, platform)).toBeNull();
      }
    }
  });

  it("allows only bounded explicit http destinations without credentials", () => {
    expect(safeTerminalUrl("https://example.com/docs?q=ok")).toBe("https://example.com/docs?q=ok");
    expect(safeTerminalUrl("http://localhost:1420")).toBe("http://localhost:1420/");
    for (const value of ["javascript:alert(1)", "file:///etc/passwd", "vscode://file/x", "//example.com", "https://user:pass@example.com", "https://example.com\\@evil.test", "https://example.com\n", " https://example.com", "https://", `https://example.com/${"中".repeat(2000)}`]) {
      expect(safeTerminalUrl(value)).toBeNull();
    }
  });

  it("parses safe OSC 8 http(s) and local file:// URIs while rejecting unsafe schemes and remote hosts", () => {
    expect(parseTerminalOscUri("https://example.com/docs?q=1")).toEqual({ kind: "url", value: "https://example.com/docs?q=1" });
    expect(parseTerminalOscUri("file:///Users/dev/proj/backend/storage/pet_dance")).toEqual({ kind: "file", value: "/Users/dev/proj/backend/storage/pet_dance" });
    expect(parseTerminalOscUri("file://localhost/Users/dev/%E6%96%87%E6%A1%A3/a.py#L42C5")).toEqual({ kind: "file", value: "/Users/dev/文档/a.py", line: 42, column: 5 });
    expect(parseTerminalOscUri("file:///Users/dev/proj/a.py:12:3")).toEqual({ kind: "file", value: "/Users/dev/proj/a.py", line: 12, column: 3 });
    expect(parseTerminalOscUri("file:///C:/work/a.rs#L9")).toEqual({ kind: "file", value: "C:/work/a.rs", line: 9 });
    for (const bad of ["javascript:alert(1)", "data:text/html,hi", "vscode://file/x", "file://evil.test/etc/passwd", "file:///Users/dev/../etc/passwd", "file:///Users/dev/%ZZ", "file:///", "https://u:p@evil.test"]) {
      expect(parseTerminalOscUri(bad), bad).toBeNull();
      expect(parseTerminalFileUrl(bad), bad).toBeNull();
    }
  });

  it("recognizes displayed urls, relative/directory/home/absolute paths and strips surrounding punctuation", () => {
    const text = "中文 https://example.com/a?q=1 src/main.rs:42:8 (README.md). ./apps/web/index.html:2 backend/storage/promo/bg_pool/pet_dance: ~/Desktop/showcase_pet_dance_ep01.mp4 /Users/dev/miniforge3/bin/python C:\\work\\a.rs （https://example.com/cn），file:///tmp/x.md";
    const links = terminalTextLinks(text);
    expect(links.map(link => link.target)).toEqual([
      { kind: "url", value: "https://example.com/a?q=1" },
      { kind: "file", value: "src/main.rs", line: 42, column: 8 },
      { kind: "file", value: "README.md" },
      { kind: "file", value: "apps/web/index.html", line: 2 },
      { kind: "file", value: "backend/storage/promo/bg_pool/pet_dance" },
      { kind: "file", value: "~/Desktop/showcase_pet_dance_ep01.mp4" },
      { kind: "file", value: "/Users/dev/miniforge3/bin/python" },
      { kind: "file", value: "C:\\work\\a.rs" },
      { kind: "url", value: "https://example.com/cn" },
      { kind: "file", value: "/tmp/x.md" },
    ]);
    for (const link of links) expect(text.slice(link.start, link.end)).toBe(link.text);
    expect(terminalTextLinks("../secret.md javascript:https://evil.test https://u:p@evil.test a/../../x.md /new /help /exit 1/2 2026/12/20 //server/share/a.txt")).toEqual([]);
    expect(terminalTextLinks("a.rs ".repeat(200)).length).toBe(64);
    expect(terminalTextLinks("http://[::1]:1420 https://example.com/wiki/Name_(example)").map(link => link.target.value)).toEqual(["http://[::1]:1420/", "https://example.com/wiki/Name_(example)"]);
  });

  it("validates the final bracketed paste bytes without splitting or stripping text", () => {
    expect(terminalPaste("one\r\ntwo", true)).toBe("\x1b[200~one\rtwo\x1b[201~");
    expect(terminalPaste("one\ntwo", false)).toBe("one\rtwo");
    expect(terminalPaste("alpha\r\n", false)).toBe("alpha\r");
    expect(terminalPaste("a\r\nb\nc\rd", false)).toBe("a\rb\rc\rd");
    expect(terminalPaste("\r\n".repeat(8192), false)).toHaveLength(8192);
    expect(terminalPaste("", false)).toBeNull();
    expect(terminalPaste("a\0b", false)).toBeNull();
    expect(terminalPaste("中".repeat(6000), true)).toBeNull();
    expect(terminalPaste("a".repeat(16384), false)).toHaveLength(16384);
    expect(terminalPaste("a".repeat(16384), true)).toBeNull();
  });
});
