/**
 * ADR0446/ADR0547: maps a file link printed in a built-in terminal (relative to the terminal's
 * working directory, or a local absolute path) to a workspace root, so it can open in the built-in
 * editor. Only a lexical match; the Service still re-checks the root and the path on every read.
 */
export type RootCandidate = { id: string; path: string; available: boolean; scratch?: boolean };

const windowsLike = (path: string) => /^[A-Za-z]:[\\/]/.test(path) || path.startsWith("\\\\");
function normalize(path: string) {
  const slashed = path.replace(/\\/g, "/");
  return slashed.length > 1 ? slashed.replace(/\/+$/, "") : slashed;
}

/** The deepest available, user-added root containing `linkPath` (absolute or under `workingDirectory`), or null. */
export function rootFileForLink<T extends RootCandidate>(roots: readonly T[], workingDirectory: string, linkPath: string): { root: T; relative: string } | null {
  if (!linkPath || linkPath.startsWith("//") || linkPath.startsWith("\\\\") || linkPath.startsWith("~/") || linkPath.startsWith("~\\")) return null;
  let absolute: string;
  let insensitive: boolean;
  if (/^[A-Za-z]:[\\/]/.test(linkPath)) {
    const normalized = normalize(linkPath);
    const rest = normalized.slice(3);
    if (!rest || rest.split("/").some(part => !part || part === "." || part === "..")) return null;
    absolute = normalized;
    insensitive = true;
  } else if (linkPath.startsWith("/")) {
    const normalized = normalize(linkPath);
    const rest = normalized.slice(1);
    if (!rest || rest.split("/").some(part => !part || part === "." || part === "..")) return null;
    absolute = normalized;
    insensitive = false;
  } else {
    if (!workingDirectory || linkPath.split("/").some(part => !part || part === "." || part === "..")) return null;
    insensitive = windowsLike(workingDirectory);
    const base = normalize(workingDirectory);
    absolute = `${base.endsWith("/") ? base : `${base}/`}${linkPath}`;
  }
  const fold = (value: string) => insensitive ? value.toLowerCase() : value;
  let best: { root: T; relative: string; length: number } | null = null;
  for (const root of roots) {
    if (!root.available || root.scratch || windowsLike(root.path) !== insensitive) continue;
    const path = normalize(root.path);
    if (fold(absolute) === fold(path)) {
      if (!best || path.length > best.length) best = { root, relative: "", length: path.length };
      continue;
    }
    const prefix = path.endsWith("/") ? path : `${path}/`;
    if (!fold(absolute).startsWith(fold(prefix)) || absolute.length === prefix.length) continue;
    if (!best || prefix.length > best.length) best = { root, relative: absolute.slice(prefix.length), length: prefix.length };
  }
  return best && { root: best.root, relative: best.relative };
}
