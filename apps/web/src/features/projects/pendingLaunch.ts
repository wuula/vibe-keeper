import { LAUNCH_TOOLS, type ToolKind } from "../../lib/model";
type LaunchProgram = "shell" | ToolKind;
export type PendingLaunch = { id: string; directory?: string; tool?: LaunchProgram };
let pendingLaunch: PendingLaunch | null = null;
export function readPending(remote: boolean): PendingLaunch | null {
  if (remote) return null;
  try {
    const value = JSON.parse(sessionStorage.getItem("vibe.session.pendingLaunch") ?? "null");
    if (value && typeof value.id === "string" && /^[\da-f-]{36}$/i.test(value.id)) pendingLaunch = { id: value.id, ...(typeof value.directory === "string" && value.directory.length <= 32768 ? { directory: value.directory } : {}), ...(value.tool === "shell" || LAUNCH_TOOLS.includes(value.tool) ? { tool: value.tool } : {}) };
  } catch { /* Session storage is optional; retain the in-memory operation. */ }
  return pendingLaunch;
}
export function savePending(value: PendingLaunch | null, remote: boolean) {
  if (remote) return;
  pendingLaunch = value;
  try { if (value) sessionStorage.setItem("vibe.session.pendingLaunch", JSON.stringify(value)); else sessionStorage.removeItem("vibe.session.pendingLaunch"); } catch { /* No terminal content is stored. */ }
}
