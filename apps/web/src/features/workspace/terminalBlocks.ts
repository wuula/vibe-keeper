/**
 * ADR0462 (M12-T15): parses terminal scrollback lines (plus optional OSC 133 prompt markers)
 * into collapsible command blocks for quick inspection, copying or sending to AI.
 */
export type TerminalCommandBlock = {
  id: string;
  command: string;
  startLine: number;
  endLine: number;
  lineCount: number;
  output: string;
  preview: string;
};

const MAX_BLOCKS = 30;
const MAX_OUTPUT_CHARS = 8000;

/** Common interactive shell prompt prefixes (zsh/bash/starship/PowerShell). */
const PROMPT_LINE = /^(?:(?:[^\n]{0,120}?)\s)?(?:[$%❯➜#]|PS\s+[^>]+>)\s+(.+)$/;

export function extractTerminalBlocks(lines: readonly string[], oscMarkers: ReadonlySet<number> = new Set(), baseLine = 0): TerminalCommandBlock[] {
  const starts: { index: number; command: string }[] = [];
  for (let i = 0; i < lines.length; i += 1) {
    const raw = lines[i].trimEnd();
    if (!raw.trim()) continue;
    const matched = PROMPT_LINE.exec(raw);
    if (matched) {
      const cmd = matched[1].trim();
      if (cmd) starts.push({ index: i, command: cmd });
    } else if (oscMarkers.has(baseLine + i)) {
      starts.push({ index: i, command: raw.trim().slice(0, 120) });
    }
  }
  const blocks: TerminalCommandBlock[] = [];
  for (let s = 0; s < starts.length; s += 1) {
    const start = starts[s].index;
    const end = s + 1 < starts.length ? starts[s + 1].index - 1 : lines.length - 1;
    const bodyLines = lines.slice(start + 1, end + 1);
    while (bodyLines.length && !bodyLines[bodyLines.length - 1].trim()) bodyLines.pop();
    const rawOutput = bodyLines.join("\n");
    const output = rawOutput.length > MAX_OUTPUT_CHARS ? `${rawOutput.slice(0, MAX_OUTPUT_CHARS)}\n…` : rawOutput;
    const firstNonEmpty = bodyLines.find(line => line.trim())?.trim() ?? "";
    blocks.push({
      id: `${baseLine + start}`,
      command: starts[s].command,
      startLine: baseLine + start,
      endLine: baseLine + Math.max(start, end),
      lineCount: bodyLines.length,
      output,
      preview: firstNonEmpty.slice(0, 120),
    });
  }
  return blocks.slice(-MAX_BLOCKS).reverse();
}
