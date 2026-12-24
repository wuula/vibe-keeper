import { describe, expect, it } from "vitest";
import type { ILink, Terminal } from "@xterm/xterm";
import { recordLinkTarget, resolveRecordLink, terminalRecordLinkProvider } from "./terminalRecordLinks";

describe("conversation record links", () => {
  it("accepts web and local destinations and rejects unsafe ones", () => {
    expect(recordLinkTarget("projects/a/final.mp4")).toEqual({ kind: "file", value: "projects/a/final.mp4" });
    expect(recordLinkTarget("./中文 目录/a%20b.md#L12")).toEqual({ kind: "file", value: "中文 目录/a b.md", line: 12 });
    expect(recordLinkTarget("/Users/dev/a.rs:4:2")).toEqual({ kind: "file", value: "/Users/dev/a.rs", line: 4, column: 2 });
    expect(recordLinkTarget("README.md:7")).toEqual({ kind: "file", value: "README.md", line: 7 });
    expect(recordLinkTarget("C:\\work\\a.rs")).toEqual({ kind: "file", value: "C:\\work\\a.rs" });
    expect(recordLinkTarget("~/Desktop/")).toEqual({ kind: "file", value: "~/Desktop" });
    expect(recordLinkTarget("https://example.com/a")).toEqual({ kind: "url", value: "https://example.com/a" });
    for (const bad of ["javascript:alert(1)", "vscode://file/x", "mailto:a@b.c", "../secret", "a/%2e%2e/b", "//host/share", "#section", "file://evil.test/x", "a\\b", "a%00b", "/", "https://u:p@evil.test"]) expect(recordLinkTarget(bad), bad).toBeNull();
  });

  it("uses surrounding rows to pick the right reply, then the newest, and never guesses", () => {
    const linked = (...messages: string[]) => ({ linked: true, messages });
    const messages = linked("第一版已完成。\n- [成片](v1/final.mp4)", "修订版已生成。\n- [**成片**](<v2/fi nal.mp4>)\n- [`a.ts`](src/a(1).ts \"t\")");
    expect(resolveRecordLink("成片", ["修订版已生成。", "• 成片"], messages)?.value).toBe("v2/fi nal.mp4");
    expect(resolveRecordLink("成片", ["• 第一版已完成。", "• 成片"], messages)?.value).toBe("v1/final.mp4");
    expect(resolveRecordLink("成片", [], messages)?.value).toBe("v2/fi nal.mp4");
    expect(resolveRecordLink("a.ts", [], messages)?.value).toBe("src/a(1).ts");
    expect(resolveRecordLink("成", [], messages)).toBeNull();
    expect(resolveRecordLink("x", [], linked("[x](a.md) [x](b.md)"))).toBeNull();
    expect(resolveRecordLink("x", [], linked("![x](a.png)"))).toBeNull();
  });

  it("requires on-screen proof when the conversation is only a candidate", () => {
    const record = { linked: false, messages: ["修订版已生成：38 秒。\n- [成片](a/final.mp4)"] };
    expect(resolveRecordLink("成片", ["修订版已生成：38 秒。"], record)?.value).toBe("a/final.mp4");
    expect(resolveRecordLink("成片", ["修订版"], record)).toBeNull();
    expect(resolveRecordLink("成片", ["完全不同的另一段回复"], record)).toBeNull();
    expect(resolveRecordLink("成片", [], record)).toBeNull();
  });

  it("maps wide underlined labels to cells and drops replies for rows no longer hovered", async () => {
    const cells = [..."• "].map(chars => ({ chars, width: 1, underline: 0 }));
    for (const chars of "成片") cells.push({ chars, width: 2, underline: 1 }, { chars: "", width: 0, underline: 1 });
    cells.push({ chars: "", width: 1, underline: 0 });
    const line = { length: cells.length, translateToString: () => "• 成片", getCell: (column: number) => ({ getChars: () => cells[column].chars, getWidth: () => cells[column].width, isUnderline: () => cells[column].underline }) };
    const terminal = { cols: 40, buffer: { active: { getLine: (row: number) => row < 2 ? line : undefined } } } as unknown as Terminal;
    const opened: unknown[] = [];
    const provider = terminalRecordLinkProvider(terminal, { record: () => Promise.resolve({ linked: true, messages: ["[成片](final.mp4)"] }), activate: (_event, target) => opened.push(target), hover: () => undefined });
    const replies: [number, ILink[] | undefined][] = [];
    provider.provideLinks(1, links => replies.push([1, links]));
    provider.provideLinks(2, links => replies.push([2, links]));
    await new Promise(resolve => setTimeout(resolve));
    expect(replies).toHaveLength(1);
    expect(replies[0][0]).toBe(2);
    expect(replies[0][1]![0].range).toEqual({ start: { x: 3, y: 2 }, end: { x: 6, y: 2 } });
    replies[0][1]![0].activate({} as MouseEvent, "x");
    expect(opened).toEqual([{ kind: "file", value: "final.mp4" }]);
  });
});
