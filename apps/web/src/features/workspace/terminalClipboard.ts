import { invoke } from "@tauri-apps/api/core";
import type { Terminal } from "@xterm/xterm";
import type { Platform } from "../../lib/model";
import type { TerminalPreferences } from "./terminalPreferences";

export const MAX_CLIPBOARD_BYTES = 1024 * 1024;
export type ClipboardAction = "copy" | "paste" | "menu";
export type ClipboardMenu = { left: number; top: number; selected: boolean };
type ClipboardKey = Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "shiftKey" | "altKey" | "isComposing">;

export function terminalClipboardShortcut(event: ClipboardKey, platform: Platform, selected: boolean): ClipboardAction | null {
  if (event.isComposing || event.altKey) return null;
  if (event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey && !event.ctrlKey && !event.metaKey)) return "menu";
  const key = event.key.toLowerCase();
  if (platform === "macos") {
    if (!event.metaKey || event.ctrlKey || event.shiftKey) return null;
    return key === "c" ? "copy" : key === "v" ? "paste" : null;
  }
  if (event.key === "Insert" && event.shiftKey && !event.ctrlKey && !event.metaKey) return "paste";
  if (!event.ctrlKey || event.metaKey) return null;
  if (key === "v") return "paste";
  if (key === "c" && (event.shiftKey || selected)) return "copy";
  return null;
}

export function clipboardTextAllowed(text: string): boolean {
  return !text.includes("\0") && new TextEncoder().encode(text).length <= MAX_CLIPBOARD_BYTES;
}

export function installTerminalClipboard(terminal: Terminal, node: HTMLElement, options: {
  platform: Platform;
  preferences: () => TerminalPreferences;
  canCopy: () => boolean;
  canPaste: () => boolean;
  acceptPaste: (text: string) => void;
  /** ADR0589: sends a line-editing key itself; false leaves the key to xterm. */
  editingKey?: (event: KeyboardEvent) => boolean;
  showMenu: (menu: ClipboardMenu | null) => void;
  /** ADR0573: a trusted mouse selection just ended here with this text; null when it no longer applies. */
  selected?: (selection: { left: number; top: number; text: string } | null) => void;
  notify: (message: "copied" | "failed" | "empty" | "blocked" | "oversized") => void;
}) {
  let disposed = false, busy = false, version = 0, selecting = false, previousSelection = "";
  let menuTimer: ReturnType<typeof setTimeout> | undefined;
  const canCopy = () => !disposed && options.canCopy();
  const canPaste = () => canCopy() && options.canPaste();
  const invalidate = () => { version += 1; selecting = false; clearTimeout(menuTimer); options.showMenu(null); options.selected?.(null); };
  const closeMenu = (restoreFocus = true) => { options.showMenu(null); if (restoreFocus && canCopy()) terminal.focus(); };
  const copy = async (text = terminal.getSelection(), clear = false) => {
    if (!text || !canCopy() || busy) return;
    if (!clipboardTextAllowed(text)) { options.notify("oversized"); return; }
    const started = version;
    busy = true;
    try {
      await invoke("workspace_clipboard_write", { text });
      if (started !== version || !canCopy()) return;
      if (clear && terminal.getSelection() === text) terminal.clearSelection();
      options.notify("copied");
    } catch { if (started === version && canCopy()) options.notify("failed"); }
    finally { busy = false; }
  };
  const paste = async () => {
    if (!canCopy() || busy) return;
    if (!canPaste()) { options.notify("blocked"); return; }
    const started = ++version;
    busy = true;
    try {
      const text = await invoke<string>("workspace_clipboard_read");
      if (started !== version || !canPaste()) return;
      if (typeof text !== "string") { options.notify("failed"); return; }
      if (!clipboardTextAllowed(text)) { options.notify("oversized"); return; }
      if (!text) { options.notify("empty"); return; }
      options.acceptPaste(text);
    } catch { if (started === version && canCopy()) options.notify("failed"); }
    finally { busy = false; }
  };
  const showMenu = (left: number, top: number) => {
    if (canCopy()) options.showMenu({ left, top, selected: terminal.hasSelection() });
  };
  terminal.attachCustomKeyEventHandler(event => {
    if (event.type !== "keydown" || !event.isTrusted || !canCopy()) return true;
    const action = terminalClipboardShortcut(event, options.platform, terminal.hasSelection());
    if (!action) {
      invalidate();
      if (!options.editingKey?.(event)) return true;
      event.preventDefault(); event.stopPropagation();
      return false;
    }
    event.preventDefault(); event.stopPropagation();
    if (!event.repeat) {
      if (action === "copy") void copy();
      else if (action === "paste") void paste();
      else { const rect = node.getBoundingClientRect(); showMenu(rect.left + 16, rect.top + 16); }
    }
    return false;
  });
  const contextMenu = (event: MouseEvent) => {
    if (!event.isTrusted || !canCopy()) return;
    event.preventDefault();
    invalidate();
    const behavior = options.preferences().rightClickBehavior ?? "default";
    if (behavior === "copyPaste" || (behavior === "default" && options.platform === "windows")) {
      event.stopImmediatePropagation();
      if (terminal.hasSelection()) void copy(terminal.getSelection(), true);
      else void paste();
    } else {
      terminal.options.rightClickSelectsWord = behavior === "default" && options.platform === "macos" && !terminal.hasSelection();
      const started = version;
      menuTimer = setTimeout(() => { if (started === version) showMenu(event.clientX, event.clientY); }, 0);
    }
  };
  const copyEvent = (event: ClipboardEvent) => {
    if (!event.isTrusted || !canCopy() || !terminal.hasSelection()) return;
    event.preventDefault(); event.stopImmediatePropagation();
    const text = terminal.getSelection();
    if (!clipboardTextAllowed(text)) { options.notify("oversized"); return; }
    if (!event.clipboardData) { options.notify("failed"); return; }
    event.clipboardData.setData("text/plain", text);
    options.notify("copied");
  };
  const selectionStart = (event: MouseEvent) => {
    if (!event.isTrusted || event.button !== 0 || !canCopy()) return;
    invalidate(); selecting = true; previousSelection = terminal.getSelection();
  };
  const selectionEnd = (event: MouseEvent) => {
    if (!event.isTrusted || event.button !== 0 || !selecting) return;
    selecting = false;
    const started = version;
    queueMicrotask(() => {
      if (started !== version || !canCopy()) return;
      const text = terminal.getSelection();
      if (!text || text === previousSelection) return;
      if (options.preferences().selectionTranslate !== false && /\p{L}/u.test(text)) options.selected?.({ left: event.clientX, top: event.clientY, text });
      if (options.preferences().copyOnSelection) void copy(text);
    });
  };
  const selectionChange = terminal.onSelectionChange(() => { if (!terminal.hasSelection()) options.selected?.(null); });
  const blur = () => invalidate();
  const focus = (event: FocusEvent) => {
    if (event.target instanceof HTMLElement && !node.contains(event.target) && !event.target.closest(".terminal-clipboard-menu, .terminal-translate")) invalidate();
  };
  const textInput = (event: Event) => { if (event.isTrusted) invalidate(); };
  node.addEventListener("contextmenu", contextMenu, true);
  node.addEventListener("copy", copyEvent, true);
  node.addEventListener("mousedown", selectionStart, true);
  document.addEventListener("mouseup", selectionEnd);
  document.addEventListener("focusin", focus);
  node.addEventListener("input", textInput, true);
  node.addEventListener("compositionstart", textInput, true);
  window.addEventListener("blur", blur);
  return {
    invalidate,
    closeMenu,
    action(action: "copy" | "paste" | "all") {
      closeMenu();
      if (!canCopy()) return;
      if (action === "copy") void copy();
      else if (action === "paste") void paste();
      else terminal.selectAll();
    },
    dispose() {
      disposed = true; invalidate(); selectionChange.dispose();
      node.removeEventListener("contextmenu", contextMenu, true);
      node.removeEventListener("copy", copyEvent, true);
      node.removeEventListener("mousedown", selectionStart, true);
      document.removeEventListener("mouseup", selectionEnd);
      document.removeEventListener("focusin", focus);
      node.removeEventListener("input", textInput, true);
      node.removeEventListener("compositionstart", textInput, true);
      window.removeEventListener("blur", blur);
      terminal.attachCustomKeyEventHandler(() => true);
    },
  };
}
