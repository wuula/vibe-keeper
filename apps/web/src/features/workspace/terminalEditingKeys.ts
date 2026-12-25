import type { Platform } from "../../lib/model";

type EditingKey = Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "shiftKey" | "altKey" | "isComposing">;

/**
 * ADR0589: macOS line-editing keys whose xterm encoding the shell does not know, so it beeps or
 * types the rest of the sequence. Returns what other macOS terminals send, or null to leave the
 * key to xterm. A full-screen program reads xterm's own encoding, except Home and End, which use
 * the form its terminal description lists.
 */
export function terminalEditingKey(event: EditingKey, platform: Platform, fullScreen: boolean): string | null {
  if (platform !== "macos" || event.isComposing || event.ctrlKey || event.shiftKey) return null;
  const { key, altKey, metaKey } = event;
  if (!altKey && !metaKey) return key === "Home" ? "\x1bOH" : key === "End" ? "\x1bOF" : null;
  if (fullScreen || (altKey && metaKey)) return null;
  if (altKey) return key === "ArrowLeft" ? "\x1bb" : key === "ArrowRight" ? "\x1bf" : key === "Delete" ? "\x1bd" : null;
  return key === "ArrowLeft" ? "\x01" : key === "ArrowRight" ? "\x05" : null;
}
