import type { Platform } from "../../lib/model";
import { isRecordingShortcut, matchesShortcut } from "../shortcuts/shortcuts";
import type { TerminalSummary } from "./api";

export type TerminalShortcut = "search";
type ShortcutEvent = Pick<KeyboardEvent, "key" | "code" | "ctrlKey" | "metaKey" | "shiftKey" | "altKey" | "isComposing">;

export function terminalShortcut(event: ShortcutEvent, platform: Platform): TerminalShortcut | null {
  if (event.isComposing || isRecordingShortcut()) return null;
  return matchesShortcut(event, "terminalFind", platform) ? "search" : null;
}

export function safeTerminalUrl(value: string): string | null {
  if (new TextEncoder().encode(value).length > 4096 || !/^https?:\/\//i.test(value) || /[\s\p{Cc}\\]/u.test(value)) return null;
  try {
    const url = new URL(value);
    const authority = value.slice(value.indexOf("://") + 3).split(/[/?#]/, 1)[0];
    if (!url.hostname || url.username || url.password || authority.includes("@") || new TextEncoder().encode(url.href).length > 4096) return null;
    return url.href;
  } catch { return null; }
}

export type TerminalLinkTarget = { kind: "url"; value: string; /** ADR0584: the text shown for a link whose target is not that text. */ shown?: string; shownWraps?: boolean } | { kind: "file"; value: string; line?: number; column?: number; /** ADR0583: directories mentioned around a relative link, nearest first. */ nearby?: readonly string[] };
/** ADR0584: opens any link of a terminal; reports its own failures and never asks first. */
export type TerminalLinkHandler = (terminal: TerminalSummary, link: TerminalLinkTarget) => Promise<void>;
/**
 * ADR0562: assistant messages that may be on screen. `linked` is false when the Service could not tie
 * the terminal to one conversation and these are only candidates from the same directory.
 */
export type TerminalRecord = { linked: boolean; messages: readonly string[] };
export type TerminalRecordReader = (terminal: TerminalSummary) => Promise<TerminalRecord> | null;
export type TerminalTextLink = { start: number; end: number; text: string; target: TerminalLinkTarget };

function splitLineColumn(raw: string): { path: string; line?: number; column?: number } {
  const match = /^(.*?):([1-9]\d{0,6})(?::([1-9]\d{0,6}))?$/.exec(raw);
  if (!match || !match[1] || /^[A-Za-z]$/.test(match[1])) return { path: raw };
  return {
    path: match[1],
    line: Number(match[2]),
    ...(match[3] ? { column: Number(match[3]) } : {}),
  };
}

function hashLineColumn(hash: string): { line?: number; column?: number } {
  const match = /^#L?([1-9]\d{0,6})(?:(?:C|:)([1-9]\d{0,6}))?(?:-L?[1-9]\d{0,6}(?:(?:C|:)[1-9]\d{0,6})?)?$/i.exec(hash);
  if (!match) return {};
  return {
    line: Number(match[1]),
    ...(match[2] ? { column: Number(match[2]) } : {}),
  };
}

function validLocalPathSegments(segments: string[]): boolean {
  return segments.length > 0 && segments.every(part => !!part && part !== "." && part !== "..");
}

/** Parses a local `file://` URI (empty host or localhost only) into a local path target. */
export function parseTerminalFileUrl(value: string): Extract<TerminalLinkTarget, { kind: "file" }> | null {
  if (new TextEncoder().encode(value).length > 4096 || !/^file:\/\//i.test(value) || /[\s\p{Cc}]/u.test(value)) return null;
  // Reject literal or percent-encoded dot-segments before URL normalization collapses them.
  const rawAfterScheme = value.slice(value.indexOf("://") + 3).split(/[?#]/, 1)[0];
  const rawSlash = rawAfterScheme.indexOf("/");
  if (rawSlash < 0) return null;
  const rawSegments = rawAfterScheme.slice(rawSlash + 1).split("/");
  for (const segment of rawSegments) {
    let decodedSegment: string;
    try { decodedSegment = decodeURIComponent(segment); } catch { return null; }
    if (decodedSegment === "." || decodedSegment === "..") return null;
  }
  let url: URL;
  try { url = new URL(value); } catch { return null; }
  if (url.protocol !== "file:" || url.username || url.password) return null;
  if (url.hostname && url.hostname.toLowerCase() !== "localhost") return null;
  let decoded: string;
  try { decoded = decodeURIComponent(url.pathname); } catch { return null; }
  if (!decoded || /[\0\p{Cc}\\]/u.test(decoded)) return null;
  if (/^\/[A-Za-z]:\//.test(decoded)) decoded = decoded.slice(1);
  const split = splitLineColumn(decoded);
  const fromHash = hashLineColumn(url.hash);
  let path = split.path;
  if (path.length > 1) path = path.replace(/\/+$/, "");
  if (new TextEncoder().encode(path).length > 4096) return null;
  if (/^[A-Za-z]:\//.test(path)) {
    const rest = path.slice(3);
    if (!rest || !validLocalPathSegments(rest.split("/"))) return null;
  } else if (path.startsWith("/") && !path.startsWith("//")) {
    const rest = path.slice(1);
    if (!rest || !validLocalPathSegments(rest.split("/"))) return null;
  } else {
    return null;
  }
  const line = split.line ?? fromHash.line;
  const column = split.line ? split.column : fromHash.column;
  return { kind: "file", value: path, ...(line ? { line } : {}), ...(column ? { column } : {}) };
}

/** ADR0547: validates an OSC 8 hyperlink URI, admitting only safe HTTP(S) URLs and local `file://` URIs. */
export function parseTerminalOscUri(uri: string): TerminalLinkTarget | null {
  const url = safeTerminalUrl(uri);
  if (url) return { kind: "url", value: url };
  return parseTerminalFileUrl(uri);
}

const siteOf = (host: string) => host.toLowerCase().replace(/^www\./, "");

/**
 * ADR0584: whether the text shown for a link names a web address on another site than its target.
 * An address cut off by "…", or by the end of the row (`rowEnd`), counts as the same when the target
 * continues it.
 */
export function disguisesUrl(shown: string, target: string, rowEnd = false): boolean {
  const actual = new URL(target);
  for (const match of shown.matchAll(/(?:https?:\/\/|\bwww\.)[^\s<>"'`，。；！？：（）【】《》「」、]+/giu)) {
    const [text] = match[0].split(/…|\.{3}/, 1);
    const cut = text !== match[0] || (rowEnd && match.index + match[0].length === shown.trimEnd().length);
    let host: string;
    try { host = new URL(/^https?:/i.test(text) ? text : `https://${text}`).hostname; } catch { host = ""; }
    if (siteOf(host) === siteOf(actual.hostname)) continue;
    const bare = (value: string) => value.toLowerCase().replace(/^https?:\/\//, "").replace(/^www\./, "");
    if (cut && bare(actual.href).startsWith(bare(text))) continue;
    return true;
  }
  return false;
}

const LOCAL_PATH_CHARS = /^[\p{L}\p{N}_@+./-]+$/u;
const WINDOWS_PATH_CHARS = /^[\p{L}\p{N}_@+./\\-]+$/u;

function parseLocalTerminalPath(raw: string): Extract<TerminalLinkTarget, { kind: "file" }> | null {
  const { path: rawPath, line, column } = splitLineColumn(raw);
  if (!rawPath) return null;
  // Windows absolute path: C:\foo\bar or C:/foo/bar
  if (/^[A-Za-z]:[\\/]/.test(rawPath)) {
    const trimmed = rawPath.length > 3 ? rawPath.replace(/[\\/]+$/, "") : rawPath;
    const rest = trimmed.slice(3);
    if (!rest || !WINDOWS_PATH_CHARS.test(rest) || !validLocalPathSegments(rest.split(/[\\/]/))) return null;
    return { kind: "file", value: trimmed, ...(line ? { line } : {}), ...(column ? { column } : {}) };
  }
  // Home-relative path: ~/Desktop/foo.mp4 or ~\Desktop\foo.mp4
  if (rawPath.startsWith("~/") || rawPath.startsWith("~\\")) {
    const separator = rawPath[1];
    const rest = rawPath.slice(2).replace(/[\\/]+$/, "");
    const chars = separator === "\\" ? WINDOWS_PATH_CHARS : LOCAL_PATH_CHARS;
    if (!rest || !chars.test(rest) || !validLocalPathSegments(rest.split(/[\\/]/))) return null;
    return { kind: "file", value: `~${separator}${rest}`, ...(line ? { line } : {}), ...(column ? { column } : {}) };
  }
  // POSIX absolute path: /Users/... (require >= 2 segments so CLI slash-commands like /new or /help are ignored)
  if (rawPath.startsWith("/")) {
    if (rawPath.startsWith("//") || rawPath.includes("\\")) return null;
    const trimmed = rawPath.length > 1 ? rawPath.replace(/\/+$/, "") : rawPath;
    if (!LOCAL_PATH_CHARS.test(trimmed)) return null;
    const segments = trimmed.slice(1).split("/");
    if (segments.length < 2 || !validLocalPathSegments(segments)) return null;
    return { kind: "file", value: trimmed, ...(line ? { line } : {}), ...(column ? { column } : {}) };
  }
  // Relative file or directory path
  if (rawPath.includes("\\") || rawPath.includes(":")) return null;
  const relative = rawPath.replace(/^\.\//, "").replace(/\/+$/, "");
  if (!relative || !LOCAL_PATH_CHARS.test(relative)) return null;
  const segments = relative.split("/");
  if (!validLocalPathSegments(segments)) return null;
  const last = segments[segments.length - 1];
  const hasExtension = /\.[a-z\d]+$/i.test(last) && !last.startsWith(".");
  const isMultiSegmentPath = segments.length >= 2 && segments.some(segment => !/^\d+$/.test(segment));
  if (!hasExtension && !isMultiSegmentPath) return null;
  return { kind: "file", value: relative, ...(line ? { line } : {}), ...(column ? { column } : {}) };
}

export function terminalTextLinks(text: string): TerminalTextLink[] {
  const links: TerminalTextLink[] = [];
  for (const match of text.matchAll(/[^\s<>"'`，。；！？：（）【】《》「」『』“”‘’、]+/gu)) {
    const leading = match[0].match(/^[([{]+/)?.[0].length ?? 0;
    let token = match[0].slice(leading).replace(/[,;.!?]+$/, "");
    if (!token || new TextEncoder().encode(token).length > 4096) continue;
    const brackets: Record<string, string> = { ")": "(", "]": "[", "}": "{" };
    const counts: Record<string, number> = {};
    for (const character of token) if ("()[]{}".includes(character)) counts[character] = (counts[character] ?? 0) + 1;
    let end = token.length;
    while (brackets[token[end - 1]]) {
      const closing = token[end - 1], opening = brackets[closing];
      if (counts[closing] <= (counts[opening] ?? 0)) break;
      counts[closing] -= 1; end -= 1;
    }
    token = token.slice(0, end);
    const url = safeTerminalUrl(token);
    let target: TerminalLinkTarget | null;
    if (url) target = { kind: "url", value: url };
    else {
      const fileUrl = parseTerminalFileUrl(token);
      if (fileUrl) target = fileUrl;
      else {
        const cleaned = token.replace(/:+$/, "");
        if (!cleaned) continue;
        token = cleaned;
        target = parseLocalTerminalPath(token);
      }
    }
    if (!target) continue;
    const start = match.index + leading;
    links.push({ start, end: start + token.length, text: token, target });
    if (links.length === 64) break;
  }
  return links;
}

export function terminalPaste(text: string, bracketed: boolean): string | null {
  if (!text || text.includes("\0")) return null;
  const normalized = text.replace(/\r?\n/g, "\r");
  const value = bracketed ? `\x1b[200~${normalized}\x1b[201~` : normalized;
  return new TextEncoder().encode(value).length <= 16 * 1024 ? value : null;
}
