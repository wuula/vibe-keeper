import { describe, expect, it } from "vitest";
import type { ILink, Terminal } from "@xterm/xterm";
import { disguisesUrl } from "./terminalActions";
import { nearbyDirectories, terminalLinkProvider } from "./terminalLinks";

function terminalBuffer(text: string[], columns: number, wrapped: boolean[] = []): Terminal {
  const lines = text.map((value, row) => {
    const cells: { getChars: () => string; getWidth: () => number }[] = [];
    for (const character of value) {
      const width = /[\u4e00-\u9fff]/u.test(character) ? 2 : 1;
      cells.push({ getChars: () => character, getWidth: () => width });
      if (width === 2) cells.push({ getChars: () => "", getWidth: () => 0 });
    }
    while (cells.length < columns) cells.push({ getChars: () => "", getWidth: () => 1 });
    return { isWrapped: wrapped[row] ?? false, length: cells.length, getCell: (column: number) => cells[column], translateToString: () => value };
  });
  return { cols: columns, buffer: { active: { getLine: (row: number) => lines[row] } } } as unknown as Terminal;
}

describe("terminal display link provider", () => {
  it("maps wrapped links after wide characters to actual terminal cell coordinates", () => {
    const terminal = terminalBuffer(["中文 https://", "example.com/a"], 13, [false, true]);
    const activations: unknown[] = [];
    const provider = terminalLinkProvider(terminal, (event, target) => activations.push({ event, target }));
    let links: ILink[] | undefined;
    provider.provideLinks(2, value => { links = value; });
    expect(links).toHaveLength(1);
    expect(links![0].range).toEqual({ start: { x: 6, y: 1 }, end: { x: 13, y: 2 } });
    expect(links![0].text).toBe("https://example.com/a");
    const event = { isTrusted: false } as MouseEvent;
    links![0].activate(event, "https://substituted.example");
    expect(activations).toEqual([{ event, target: { kind: "url", value: "https://example.com/a" } }]);
  });

  it("does not invent links from incomplete or over-budget wrapped lines", () => {
    for (const terminal of [terminalBuffer(["https://x.test"], 20, [true]), terminalBuffer(["a".repeat(9000)], 9000), terminalBuffer(Array(18).fill("https://x.test"), 14, [false, ...Array(17).fill(true)])]) {
      let links: ILink[] | undefined = [];
      terminalLinkProvider(terminal, () => undefined).provideLinks(1, value => { links = value; });
      expect(links).toBeUndefined();
    }
  });

  it("hands a bare file name the directories written around it, nearest first", () => {
    const terminal = terminalBuffer(["src/old/a.ts", "位置是 projects/demo/fi", "nal/。", "", "final.mp4", "docs/notes/"], 24, [false, false, true]);
    expect(nearbyDirectories(terminal, 4)).toEqual(["docs/notes", "projects/demo/final", "src/old/a.ts", "src/old"]);
    const activations: unknown[] = [];
    let links: ILink[] | undefined;
    terminalLinkProvider(terminal, (_event, target) => activations.push(target)).provideLinks(5, value => { links = value; });
    links![0].activate({} as MouseEvent, "");
    expect(activations).toEqual([{ kind: "file", value: "final.mp4", nearby: ["docs/notes", "projects/demo/final", "src/old/a.ts", "src/old"] }]);
  });
});

describe("ADR0584 disguised web addresses", () => {
  it("refuses text naming another site and accepts labels, the same site and cut-off addresses", () => {
    const target = "https://example.com/docs/page";
    for (const shown of ["文档", "README.md", "https://example.com/other", "见 www.example.com。", "https://exam…", "https://example.com/do..."]) expect(disguisesUrl(shown, target)).toBe(false);
    for (const shown of ["https://bank.test", "www.bank.test/a", "点 https://example.com.bank.test 登录", "https://exam"]) expect(disguisesUrl(shown, target)).toBe(true);
    expect(disguisesUrl("https://exam", target, true)).toBe(false);
    expect(disguisesUrl("https://bank", target, true)).toBe(true);
    expect(disguisesUrl("https://example.com", "https://example.com.bank.test/")).toBe(true);
  });
});
