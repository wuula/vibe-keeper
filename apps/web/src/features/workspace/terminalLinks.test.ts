import { describe, expect, it } from "vitest";
import type { ILink, Terminal } from "@xterm/xterm";
import { terminalLinkProvider } from "./terminalLinks";

function terminalBuffer(text: string[], columns: number, wrapped: boolean[] = []): Terminal {
  const lines = text.map((value, row) => {
    const cells: { getChars: () => string; getWidth: () => number }[] = [];
    for (const character of value) {
      const width = /[\u4e00-\u9fff]/u.test(character) ? 2 : 1;
      cells.push({ getChars: () => character, getWidth: () => width });
      if (width === 2) cells.push({ getChars: () => "", getWidth: () => 0 });
    }
    while (cells.length < columns) cells.push({ getChars: () => "", getWidth: () => 1 });
    return { isWrapped: wrapped[row] ?? false, length: cells.length, getCell: (column: number) => cells[column] };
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
});
