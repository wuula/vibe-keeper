/**
 * ADR0491: find local file paths in AI replies so the phone can open them on demand.
 * Detection is text-only; nothing here reads a file or calls the Service.
 */

/** Link scheme the remark plugin and `urlTransform` use for detected local paths. */
export const LOCAL_PATH_PREFIX = "vk-local-path:";

const ABSOLUTE = /^(?:\/|~(?:[\\/]|$)|[A-Za-z]:[\\/]|\\\\)/;
const RELATIVE = /^\.{1,2}[\\/]/;
const EXTENSION = /\.[A-Za-z0-9_-]{1,12}$/;
const LOCATOR = /(?::\d+){1,2}$|#L\d+(?:-L?\d+)?$/;
/** Bare names (no directory) only count for file types people open to look at. */
const BARE_EXTENSIONS = new Set(["png", "jpg", "jpeg", "gif", "webp", "svg", "mp4", "m4v", "mov", "webm", "md", "markdown", "txt", "csv", "json", "yaml", "yml", "toml", "html", "htm", "pdf"]);
const PATH_CHARS = /^[^\s`'"<>|*?]+$/;
/**
 * Plain-text paths start with `/`, `~/`, `./`, `../` or a drive and end with an extension.
 * The look-behind keeps URLs (`https://x/a.png`) and words (`a/b.png`) out.
 */
const TEXT_PATH = /(?<![\w/\\.~:-])((?:~|\.{1,2})?\/[^\s`'"<>()[\]{}，。；：、！？“”‘’（）]*\.[A-Za-z0-9_-]{1,12}|[A-Za-z]:\\[^\s`'"<>()[\]{}，。；：、！？“”‘’（）]*\.[A-Za-z0-9_-]{1,12})(?::\d+(?::\d+)?)?/g;

function decode(value: string): string {
  try { return decodeURIComponent(value); } catch { return value; }
}

function stripLocator(path: string): string {
  return path.replace(LOCATOR, "");
}

/** A Markdown link or image target that names a local file (`file://`, absolute or relative). */
export function linkPath(url: string): string | null {
  let value = url.trim();
  if (/^file:\/\//i.test(value)) {
    value = decode(value.slice("file://".length).replace(/^localhost(?=\/)/i, ""));
    if (/^\/[A-Za-z]:\//.test(value)) value = value.slice(1);
  } else {
    if (!value || value.startsWith("#") || value.startsWith("?") || value.startsWith("//")) return null;
    if (/^[A-Za-z][A-Za-z0-9+.-]*:/.test(value) && !/^[A-Za-z]:[\\/]/.test(value)) return null;
    value = decode(value);
  }
  const path = stripLocator(value);
  return path && !/[\u0000-\u001f]/.test(path) ? path : null;
}

/** Inline code whose whole text is a path. */
export function codePath(code: string): string | null {
  const value = code.trim();
  if (!value || !PATH_CHARS.test(value) || value.includes("://")) return null;
  const path = stripLocator(value);
  const name = path.split(/[\\/]/).at(-1) ?? "";
  if (!EXTENSION.test(name)) return null;
  if (ABSOLUTE.test(path) || RELATIVE.test(path)) return path;
  if (/[\\/]/.test(path)) return path.includes("//") ? null : path;
  return BARE_EXTENSIONS.has(name.slice(name.lastIndexOf(".") + 1).toLowerCase()) ? path : null;
}

export type TextPathMatch = { start: number; end: number; path: string };

/** Paths written in plain text, with any `:line[:col]` suffix kept in the matched range. */
export function textPaths(text: string): TextPathMatch[] {
  const matches: TextPathMatch[] = [];
  for (const match of text.matchAll(TEXT_PATH)) {
    const raw = match[1];
    if (raw.length < 3) continue;
    matches.push({ start: match.index, end: match.index + match[0].length, path: raw });
  }
  return matches;
}

/**
 * The absolute (or `~`) path the Service should read. Relative paths resolve against the
 * session's working directory; without one they cannot be opened.
 */
export function resolveLocalPath(path: string, workingDirectory?: string | null): string | null {
  if (ABSOLUTE.test(path)) return path;
  if (!workingDirectory || !ABSOLUTE.test(workingDirectory)) return null;
  const separator = separatorOf(workingDirectory);
  const root = workingDirectory.match(ROOT)?.[0] ?? "";
  const parts = workingDirectory.slice(root.length).split(/[\\/]/).filter(Boolean);
  for (const part of path.split(/[\\/]/)) {
    if (!part || part === ".") continue;
    if (part === "..") parts.pop();
    else parts.push(part);
  }
  const base = root === "~" ? "~/" : root;
  return base + parts.join(separator);
}

const ROOT = /^(?:[A-Za-z]:[\\/]|\\\\|\/|~[\\/]?)/;
const FILE_URL = /file:\/\/[^\s<>()[\]"'`]+/gi;
/** ADR0504: at most this many places are tried for one relative path. */
export const MAX_PATH_CANDIDATES = 16;
/** Mentions outside the working directory add only their nearest folders. */
const OUTSIDE_PARENT_LEVELS = 3;

/** Absolute (or `~`) paths a reply names: `file://` URLs and plain-text paths. */
export function mentionedLocalPaths(text: string): string[] {
  const found: string[] = [];
  for (const match of text.matchAll(FILE_URL)) {
    const path = linkPath(match[0]);
    if (path && ABSOLUTE.test(path)) found.push(path);
  }
  for (const match of textPaths(text)) if (ABSOLUTE.test(match.path)) found.push(match.path);
  return found;
}

function separatorOf(path: string): string {
  return path.includes("\\") && !path.includes("/") ? "\\" : "/";
}

/** Folders containing `path`, nearest first, without the bare root. */
function parentDirectories(path: string): string[] {
  const root = path.match(ROOT)?.[0] ?? "";
  const parts = path.slice(root.length).split(/[\\/]/).filter(Boolean);
  const separator = separatorOf(path);
  const base = root === "~" ? "~/" : root;
  const directories: string[] = [];
  for (let count = parts.length - 1; count >= 1; count--) directories.push(base + parts.slice(0, count).join(separator));
  return directories;
}

function trimSeparators(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  return trimmed && !/^[A-Za-z]:$/.test(trimmed) && trimmed !== "~" ? trimmed : path;
}

/**
 * ADR0504: where a relative path (or bare name) may live, most likely first. AI replies often
 * write paths relative to a project folder they named earlier, not to the session directory, so
 * folders of absolute paths mentioned in the conversation (newest first) follow the working
 * directory. Mentions inside the working directory add every folder below it; others add their
 * nearest few. Absolute paths are returned as they are. Nothing here reads a file.
 */
export function localPathCandidates(path: string, workingDirectory: string | null | undefined, texts: readonly string[]): string[] {
  if (ABSOLUTE.test(path)) return [path];
  const directory = workingDirectory && ABSOLUTE.test(workingDirectory) ? trimSeparators(workingDirectory) : null;
  const below = (folder: string) => !!directory && folder.length > directory.length && folder.startsWith(directory) && /[\\/]/.test(folder[directory.length]);
  const candidates = new Set<string>();
  const add = (base: string) => {
    const candidate = resolveLocalPath(path, base);
    if (candidate && candidates.size < MAX_PATH_CANDIDATES) candidates.add(candidate);
  };
  if (directory) add(directory);
  for (let index = texts.length - 1; index >= 0 && candidates.size < MAX_PATH_CANDIDATES; index--) {
    for (const mentioned of mentionedLocalPaths(texts[index]).reverse()) {
      const folders = parentDirectories(mentioned);
      for (const folder of below(mentioned) ? folders.filter(below) : folders.slice(0, OUTSIDE_PARENT_LEVELS)) add(folder);
    }
  }
  return [...candidates];
}

type MdNode = { type: string; value?: string; url?: string; children?: MdNode[] };

function localLink(path: string, children: MdNode[]): MdNode {
  return { type: "link", url: LOCAL_PATH_PREFIX + encodeURIComponent(path), children };
}

function splitText(node: MdNode): MdNode[] {
  const text = node.value ?? "";
  const matches = textPaths(text);
  if (!matches.length) return [node];
  const nodes: MdNode[] = [];
  let at = 0;
  for (const match of matches) {
    if (match.start > at) nodes.push({ type: "text", value: text.slice(at, match.start) });
    nodes.push(localLink(match.path, [{ type: "text", value: text.slice(match.start, match.end) }]));
    at = match.end;
  }
  if (at < text.length) nodes.push({ type: "text", value: text.slice(at) });
  return nodes;
}

function walk(node: MdNode): void {
  if (!node.children) return;
  const next: MdNode[] = [];
  for (const child of node.children) {
    if (child.type === "text") next.push(...splitText(child));
    else if (child.type === "inlineCode") {
      const path = codePath(child.value ?? "");
      next.push(path ? localLink(path, [child]) : child);
    } else {
      // Existing links keep their own target; code blocks and raw HTML stay untouched.
      if (!["link", "linkReference", "code", "html"].includes(child.type)) walk(child);
      next.push(child);
    }
  }
  node.children = next;
}

/** remark plugin: wraps detected paths in links whose URL carries `LOCAL_PATH_PREFIX`. */
export function remarkLocalPaths() {
  return (tree: MdNode) => walk(tree);
}

/** The path a rendered `href`/`src` names, or null for ordinary links. */
export function localPathFromUrl(url: string | undefined): string | null {
  return url?.startsWith(LOCAL_PATH_PREFIX) ? decode(url.slice(LOCAL_PATH_PREFIX.length)) : null;
}
