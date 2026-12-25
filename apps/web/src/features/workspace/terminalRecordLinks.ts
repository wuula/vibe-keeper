import type { IBufferCell, ILink, ILinkProvider, Terminal } from "@xterm/xterm";
import { parseTerminalFileUrl, safeTerminalUrl, type TerminalLinkTarget, type TerminalRecord } from "./terminalActions";

/**
 * ADR0562: Codex draws a Markdown link to a local file as underlined text without an OSC 8
 * target, so the destination only exists in the conversation record. These helpers map an
 * underlined label back to the link the assistant actually wrote.
 */
const MARKDOWN_LINK = /(?<!!)\[((?:[^[\]\n\\]|\\.){1,512})\]\(\s*(?:<([^<>\n]{1,4096})>|((?:[^\s()<>]|\([^\s()<>]*\)){1,4096}))(?:\s+(?:"[^"\n]*"|'[^'\n]*'))?\s*\)/gu;
const CONTEXT_ROWS = 8;
const MAX_LABEL_LENGTH = 512;
/** Shorter rows ("继续", "done") recur across conversations and prove nothing. */
const MIN_PROOF_LENGTH = 6;

const labelText = (value: string) => value.replace(/\\(.)/gu, "$1").replace(/[`*_~]/gu, "").replace(/\s+/gu, "");
const plainText = (value: string) => value.replace(/[^\p{L}\p{N}]+/gu, "");

/** Validates a Markdown destination: http(s), local `file://`, absolute, `~/` or directory-relative paths. */
export function recordLinkTarget(destination: string): TerminalLinkTarget | null {
  const url = safeTerminalUrl(destination);
  if (url) return { kind: "url", value: url };
  if (/^file:/i.test(destination)) return parseTerminalFileUrl(destination);
  const windows = /^[A-Za-z]:[\\/]/.test(destination);
  if (!windows && /^[A-Za-z][A-Za-z0-9+.-]*:(?!\d)/.test(destination)) return null;
  let path: string;
  try { path = decodeURIComponent(destination); } catch { path = destination; }
  const locator = /^(.+?)(?::([1-9]\d{0,6})(?::([1-9]\d{0,6}))?|#L([1-9]\d{0,6})(?:C([1-9]\d{0,6}))?(?:-L?\d{1,7}(?:C\d{1,7})?)?)$/u.exec(path);
  const line = Number(locator?.[2] ?? locator?.[4]) || undefined, column = Number(locator?.[3] ?? locator?.[5]) || undefined;
  path = (locator ? locator[1] : path).replace(/^(?:\.\/)+/, "").replace(/(?<=[^\\/:])[\\/]+$/, "");
  if (/\p{Cc}/u.test(path) || (!windows && path.includes("\\")) || new TextEncoder().encode(path).length > 4096) return null;
  const rest = windows ? path.slice(3) : path.replace(/^(?:~\/|\/)/, "");
  if (!rest || rest.startsWith("#") || rest.split(windows ? /[\\/]/ : "/").some(part => !part || part === "." || part === "..")) return null;
  return { kind: "file", value: path, ...(line ? { line } : {}), ...(column ? { column } : {}) };
}

/**
 * Finds the destination of the link labelled `label`. Replies often reuse labels, so the message
 * sharing the most text with the rows around the label wins, then the newest one. A label with
 * several destinations inside that message is ambiguous and stays unresolved. `rows` excludes the
 * label's own row; without a linked conversation one substantial row must appear in the message.
 */
export function resolveRecordLink(label: string, rows: readonly string[], { linked, messages }: TerminalRecord): TerminalLinkTarget | null {
  const wanted = labelText(label);
  if (!wanted) return null;
  const context = rows.map(plainText).filter(row => row.length > 1);
  let best: { score: number; destinations: Set<string> } | null = null;
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const destinations = new Set<string>();
    for (const match of messages[index].matchAll(MARKDOWN_LINK)) if (labelText(match[1]) === wanted) destinations.add(match[2] ?? match[3]);
    if (!destinations.size) continue;
    const body = plainText(messages[index].replace(MARKDOWN_LINK, "$1"));
    if (!linked && !context.some(row => row.length >= MIN_PROOF_LENGTH && body.includes(row))) continue;
    const score = context.filter(row => body.includes(row)).length;
    if (!best || score > best.score) best = { score, destinations };
  }
  return best?.destinations.size === 1 ? recordLinkTarget([...best.destinations][0]) : null;
}

/** Links for underlined text whose target the conversation record knows; nothing is guessed from the label. */
export function terminalRecordLinkProvider(terminal: Terminal, options: {
  record: () => Promise<TerminalRecord> | null;
  activate: (event: MouseEvent, target: TerminalLinkTarget) => void;
  hover: (hovering: boolean) => void;
}): ILinkProvider {
  let latest = 0;
  return {
    provideLinks(lineNumber, callback) {
      const request = ++latest;
      const buffer = terminal.buffer.active;
      const line = buffer.getLine(lineNumber - 1);
      const runs: { text: string; start: number; end: number }[] = [];
      let run: (typeof runs)[number] | null = null;
      let cell: IBufferCell | undefined;
      for (let column = 0; line && column < Math.min(line.length, terminal.cols); column += 1) {
        cell = line.getCell(column, cell);
        if (!cell || cell.getWidth() === 0) continue;
        if (!cell.isUnderline()) { run = null; continue; }
        if (!run) { run = { text: "", start: column + 1, end: column + 1 }; runs.push(run); }
        run.text += cell.getChars() || " ";
        run.end = column + cell.getWidth();
      }
      const labels = runs.filter(item => item.text.trim() && item.text.length <= MAX_LABEL_LENGTH);
      const pending = labels.length ? options.record() : null;
      if (!pending) { callback(undefined); return; }
      const rows: string[] = [];
      for (let row = Math.max(0, lineNumber - 1 - CONTEXT_ROWS); row < lineNumber + CONTEXT_ROWS; row += 1) if (row !== lineNumber - 1) rows.push(buffer.getLine(row)?.translateToString(true) ?? "");
      const reply = (record: TerminalRecord) => {
        // xterm stores a late reply under the line now hovered, so only the latest request may answer.
        if (request !== latest) return;
        const links = labels.flatMap((item): ILink[] => {
          const target = resolveRecordLink(item.text, rows, record);
          return target ? [{
            text: item.text,
            range: { start: { x: item.start, y: lineNumber }, end: { x: item.end, y: lineNumber } },
            activate: event => options.activate(event, target.kind === "url" ? { ...target, shown: item.text } : target),
            hover: () => options.hover(true),
            leave: () => options.hover(false),
          }] : [];
        });
        callback(links.length ? links : undefined);
      };
      pending.then(reply, () => reply({ linked: false, messages: [] }));
    },
  };
}
