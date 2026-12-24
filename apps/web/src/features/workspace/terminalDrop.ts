import type { Platform } from "../../lib/model";

/**
 * ADR0450: a workspace file or folder dragged onto a built-in terminal is typed there as its
 * absolute path (absolute because the shell may have changed directory), quoted for the
 * platform's default shell and followed by a space, through the normal paste path.
 */
export const WORKSPACE_PATH_DRAG = "application/x-vibe-workspace-path";
const PATH_MAX_BYTES = 4096;

/** The dragged absolute path, or null when the data is missing or unusable. */
export function draggedWorkspacePath(data: string): string | null {
  if (!data || new TextEncoder().encode(data).length > PATH_MAX_BYTES || /[\p{Cc}]/u.test(data)) return null;
  return /^(\/|[A-Za-z]:[\\/]|\\\\)/.test(data) ? data : null;
}

/** macOS: POSIX single quotes when needed. Windows: double quotes, or PowerShell single quotes when `$` or a backtick would expand. */
export function shellQuotedPath(path: string, platform: Platform): string {
  if (platform === "windows") {
    if (/^[\p{L}\p{N}_.:\\/-]+$/u.test(path)) return path;
    return /[$`]/.test(path) ? `'${path.replace(/'/g, "''")}'` : `"${path}"`;
  }
  if (/^[\p{L}\p{N}_@%+=:,./-]+$/u.test(path)) return path;
  return `'${path.replace(/'/g, "'\\''")}'`;
}

export const dropPathText = (path: string, platform: Platform) => `${shellQuotedPath(path, platform)} `;
