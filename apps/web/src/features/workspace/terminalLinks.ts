import type { ILinkProvider, Terminal } from "@xterm/xterm";
import { terminalTextLinks, type TerminalLinkTarget } from "./terminalActions";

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
        return [{ text: link.text, range: { start: { x: first.x, y: first.y }, end: { x: last.x + last.width - 1, y: last.y } }, activate: (event: MouseEvent) => activate(event, link.target) }];
      }));
    },
  };
}
