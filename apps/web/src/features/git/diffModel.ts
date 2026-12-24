import { Change, diff } from "@codemirror/merge";
export { DIFF_MODES, MODE_LAYERS, defaultDiffMode, type DiffLayer, type DiffMode } from "./diffModes";
export { decodeBase64Text } from "./blobText";

/** Git stores CRLF files as-is; the editors show `\n` like the file viewer does. */
export const normalizeNewlines = (text: string) => text.replace(/\r\n/g, "\n");

/** Line starts of `text`, plus one past the end, so lines [i, j) span `starts[i]..starts[j]`. */
function lineStarts(lines: string[]) {
  const starts = [0];
  for (const line of lines) starts.push(starts[starts.length - 1] + line.length + 1);
  return starts;
}

const MAX_SYMBOLS = 0xD800 - 0x100 + (0xFFFF - 0xE000);
/** Maps distinct (normalized) lines to single UTF-16 code units, skipping surrogates. */
function symbol(index: number) {
  const code = 0x100 + index;
  return String.fromCharCode(code < 0xD800 ? code : code - 0xD800 + 0xE000);
}

/**
 * Line-level diff that ignores whitespace differences: each line is normalized and encoded as
 * one character, the strings are diffed, and the result is mapped back to character offsets of
 * the original texts. Returns `null` when there are too many distinct lines to encode.
 */
export function lineChanges(a: string, b: string, normalize: (line: string) => string = line => line.trim().replace(/\s+/g, " ")): Change[] | null {
  const linesA = a.split("\n"), linesB = b.split("\n");
  const codes = new Map<string, string>();
  const encode = (lines: string[]) => {
    let out = "";
    for (const line of lines) {
      const key = normalize(line);
      let code = codes.get(key);
      if (code === undefined) {
        if (codes.size >= MAX_SYMBOLS) return null;
        code = symbol(codes.size);
        codes.set(key, code);
      }
      out += code;
    }
    return out;
  };
  const encodedA = encode(linesA), encodedB = encode(linesB);
  if (encodedA === null || encodedB === null) return null;
  const startsA = lineStarts(linesA), startsB = lineStarts(linesB);
  const clip = (value: number, length: number) => Math.min(value, length);
  return diff(encodedA, encodedB, { scanLimit: 5000 }).map(change => new Change(
    clip(startsA[change.fromA], a.length), clip(startsA[change.toA], a.length),
    clip(startsB[change.fromB], b.length), clip(startsB[change.toB], b.length),
  ));
}
