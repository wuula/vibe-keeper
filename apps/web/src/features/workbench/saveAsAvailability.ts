import { invoke } from "@tauri-apps/api/core";

/**
 * ADR0443: the system menu offers "Save As…" only while a file or scratch-text editor in this
 * window has focus. Focus changes are reported to the Desktop, which adds or removes the item.
 */
export const textEditorFocused = () =>
  document.hasFocus() && !!(document.activeElement as HTMLElement | null)?.closest(".file-viewer .cm-editor");

export function trackSaveAsAvailability(report: (available: boolean) => Promise<unknown> = available => invoke("menu_save_as_available", { available })) {
  let last: boolean | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  // Focus moves in two steps (out, then in); decide once the new element has focus.
  const check = () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      const next = textEditorFocused();
      if (next === last) return;
      last = next;
      void report(next).catch(() => { last = null; });
    }, 0);
  };
  document.addEventListener("focusin", check);
  document.addEventListener("focusout", check);
  window.addEventListener("focus", check);
  window.addEventListener("blur", check);
  check();
  return () => {
    clearTimeout(timer);
    document.removeEventListener("focusin", check);
    document.removeEventListener("focusout", check);
    window.removeEventListener("focus", check);
    window.removeEventListener("blur", check);
    if (last) void report(false).catch(() => undefined);
  };
}
