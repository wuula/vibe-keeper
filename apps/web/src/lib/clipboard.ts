import { invoke } from "@tauri-apps/api/core";
import { isTauri } from "./bridge";

/**
 * Plain-text clipboard for the app's own menus (ADR0466/ADR0487). Desktop goes through the native
 * clipboard bridge, so reading never shows WebKit's paste permission bubble.
 */
export async function writeClipboardText(text: string) {
  if (isTauri) await invoke("workspace_clipboard_write", { text });
  else await navigator.clipboard.writeText(text);
}

export async function readClipboardText(): Promise<string> {
  const text = isTauri ? await invoke<string>("workspace_clipboard_read") : await navigator.clipboard.readText();
  return typeof text === "string" ? text : "";
}
