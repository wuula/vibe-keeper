import type { ILinkProvider, Terminal } from "@xterm/xterm";
import { terminalTextLinks, type TerminalLinkTarget } from "./terminalActions";

const NEARBY_ROWS_ABOVE = 40, NEARBY_ROWS_BELOW = 20, NEARBY_MAX = 24;

/** ADR0583: directories written around `row` (0-based), nearest first; a file path also contributes its folder. */
export function nearbyDirectories(terminal: Terminal, row: number): string[] {
  const buffer = terminal.buffer.active;
  const found = new Set<string>();
  const collect = (start: number) => {
    const first = buffer.getLine(start);
    if (!first || first.isWrapped) return;
    let text = first.translateToString(true);
    for (let next = start + 1; next - start < 16; next += 1) {
      const line = buffer.getLine(next);
      if (!line?.isWrapped) break;
      text += line.translateToString(true);
    }
    for (const { target } of terminalTextLinks(text.slice(0, 8192))) {
      if (target.kind !== "file") continue;
      const cut = Math.max(target.value.lastIndexOf("/"), target.value.lastIndexOf("\\"));
      if (cut <= 0) continue;
      found.add(target.value);
      if (/\.[a-z\d]+$/i.test(target.value.slice(cut + 1))) found.add(target.value.slice(0, cut));
    }
  };
  for (let distance = 0; distance <= NEARBY_ROWS_ABOVE && found.size < NEARBY_MAX; distance += 1) {
    if (row - distance >= 0) collect(row - distance);
    if (distance > 0 && distance <= NEARBY_ROWS_BELOW) collect(row + distance);
  }
  return [...found].slice(0, NEARBY_MAX);
}

const isRelative = (path: string) => !/^(?:[\\/~]|[A-Za-z]:)/.test(path);

export function terminalLinkProvider(terminal: Terminal, activate: (event: MouseEvent, target: TerminalLinkTarget) => void): ILinkProvider {
  return {
    provideLinks(lineNumber, callback) {
      const buffer = terminal.buffer.active;
      let start = lineNumber - 1;
      while (start > 0 && buffer.getLine(start)?.isWrapped && lineNumber - start < 16) start -= 1;
      if (buffer.getLine(start)?.isWrapped) { callback(undefined); return; }
      let end = start;
      while (end - start < 15 && buffer.getLine(end + 1)?.isWrapped) end += 1;
      if (buffer.getLine(end + 1)?.isWrapped) { callback(undefined); return; }
      let text = "";
      const positions: { x: number; y: number; width: number }[] = [];
      for (let row = start; row <= end; row += 1) {
        const line = buffer.getLine(row);
        if (!line) continue;
        for (let column = 0; column < Math.min(line.length, terminal.cols); column += 1) {
          const cell = line.getCell(column);
          if (!cell || cell.getWidth() === 0) continue;
          const characters = cell.getChars() || " ";
          for (let index = 0; index < characters.length; index += 1) positions.push({ x: column + 1, y: row + 1, width: cell.getWidth() });
          text += characters;
          if (text.length > 8192) { callback(undefined); return; }
        }
      }
      callback(terminalTextLinks(text).flatMap(link => {
        const first = positions[link.start], last = positions[link.end - 1];
        if (!first || !last) return [];
        return [{ text: link.text, range: { start: { x: first.x, y: first.y }, end: { x: last.x + last.width - 1, y: last.y } }, activate: (event: MouseEvent) => activate(event, link.target.kind === "file" && isRelative(link.target.value)
          ? { ...link.target, nearby: nearbyDirectories(terminal, first.y - 1) } : link.target) }];
      }));
    },
  };
}
