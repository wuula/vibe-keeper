/**
 * ADR0454: Git's `merge-file --diff3` output (labels ours/base/theirs) as segments. Clean text
 * is already merged; each conflict keeps the three versions. Line endings are preserved.
 */
export type MergeSegment = { kind: "clean"; text: string } | { kind: "conflict"; ours: string; base: string; theirs: string };
export type MergeChoice = "ours" | "theirs" | "ours_then_theirs" | "theirs_then_ours" | "base";

const MARKERS = { start: "<<<<<<< ours", base: "||||||| base", split: "=======", end: ">>>>>>> theirs" };
const bare = (line: string) => line.replace(/\r?\n$/, "");

export function parseMerged(text: string): MergeSegment[] {
  const lines = text.match(/[^\n]*\n|[^\n]+$/g) ?? [];
  const segments: MergeSegment[] = [];
  let clean = "";
  let part: "ours" | "base" | "theirs" | null = null;
  let current = { ours: "", base: "", theirs: "" };
  for (const line of lines) {
    const marker = bare(line);
    if (part === null && marker === MARKERS.start) {
      if (clean) segments.push({ kind: "clean", text: clean });
      clean = ""; part = "ours"; current = { ours: "", base: "", theirs: "" };
    } else if (part === "ours" && marker === MARKERS.base) part = "base";
    else if ((part === "ours" || part === "base") && marker === MARKERS.split) part = "theirs";
    else if (part === "theirs" && marker === MARKERS.end) { segments.push({ kind: "conflict", ...current }); part = null; }
    else if (part) current[part] += line;
    else clean += line;
  }
  if (part) clean += `${MARKERS.start}\n${current.ours}`; // unterminated marker: keep as text
  if (clean) segments.push({ kind: "clean", text: clean });
  return segments;
}

const withNewline = (text: string) => text && !text.endsWith("\n") ? `${text}\n` : text;

export function choose(segment: Extract<MergeSegment, { kind: "conflict" }>, choice: MergeChoice): string {
  switch (choice) {
    case "ours": return segment.ours;
    case "theirs": return segment.theirs;
    case "base": return segment.base;
    case "ours_then_theirs": return segment.theirs ? withNewline(segment.ours) + segment.theirs : segment.ours;
    case "theirs_then_ours": return segment.ours ? withNewline(segment.theirs) + segment.ours : segment.theirs;
  }
}

/** The file text: clean segments as they are, conflict `index` replaced by `results[index]`. */
export function joinResult(segments: readonly MergeSegment[], results: readonly string[]): string {
  let conflict = 0;
  return segments.map(segment => segment.kind === "clean" ? segment.text : results[conflict++] ?? segment.base).join("");
}

export const conflictsOf = (segments: readonly MergeSegment[]) => segments.filter((segment): segment is Extract<MergeSegment, { kind: "conflict" }> => segment.kind === "conflict");

/** ADR0454 §4: why a conflict was resolved automatically. */
export type AutoReason = "identical" | "whitespace" | "one_side" | "imports";

const squash = (text: string) => text.replace(/\s+/g, " ").trim();
const lines = (text: string) => text.split(/\r?\n/).filter((line, index, all) => index < all.length - 1 || line !== "");
const IMPORT = /^\s*(import\b|export\s+\*?\s*\{?[^}]*\}?\s*from\b|from\s+\S+\s+import\b|use\s+[\w:{}, *]+;|#include\b|(const|let|var)\s+.+=\s*require\(|require\(|@import\b)/;

/**
 * Only certain cases (ADR0454 §4): both sides identical or equal ignoring whitespace; one side
 * equal to the base ignoring whitespace (take the other); both sides only add import-like lines
 * to the base (take ours plus theirs' new lines). Anything else stays for the user.
 */
export function autoResolve(conflict: Extract<MergeSegment, { kind: "conflict" }>): { text: string; reason: AutoReason } | null {
  const { ours, base, theirs } = conflict;
  if (ours === theirs) return { text: ours, reason: "identical" };
  if (squash(ours) === squash(theirs)) return { text: ours, reason: "whitespace" };
  if (squash(ours) === squash(base)) return { text: theirs, reason: "one_side" };
  if (squash(theirs) === squash(base)) return { text: ours, reason: "one_side" };
  const baseLines = lines(base), ourLines = lines(ours), theirLines = lines(theirs);
  const added = (side: string[]) => side.filter(line => !baseLines.includes(line));
  const keepsBase = (side: string[]) => baseLines.every(line => side.includes(line));
  const ourAdded = added(ourLines), theirAdded = added(theirLines);
  if (keepsBase(ourLines) && keepsBase(theirLines) && [...ourAdded, ...theirAdded].every(line => !line.trim() || IMPORT.test(line))) {
    const eol = ours.includes("\r\n") ? "\r\n" : "\n";
    const extra = theirAdded.filter(line => !ourLines.includes(line));
    const union = [...ourLines, ...extra].join(eol);
    return { text: union + (ours.endsWith("\n") || theirs.endsWith("\n") ? eol : ""), reason: "imports" };
  }
  return null;
}
