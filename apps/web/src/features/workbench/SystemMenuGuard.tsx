import { useEffect, useRef, useState } from "react";
import type { Announce } from "../../components/ui";
import { translate as t } from "../../i18n";
import { readClipboardText, writeClipboardText } from "../../lib/clipboard";
import { PopupMenu, type PopupMenuItem } from "../workspace/ProjectFiles";

/**
 * ADR0487 (M11-T68): like VS Code, the workbench never shows the system (WebKit/Chromium) context
 * menu. Areas with their own menu consume the event first; anywhere else a right-click shows our
 * own text menu where it is useful (text fields, code editors, selected text, links) and nothing
 * otherwise. Touch long-presses keep the platform's selection callout.
 */
type Anchor = { left: number; top: number; trigger: HTMLElement };
type Menu = { anchor: Anchor; items: PopupMenuItem[]; restore: HTMLElement | null };

const TEXT_INPUTS = new Set(["text", "search", "url", "email", "password", "tel", "number", ""]);

/** Text controls the menu can edit; other inputs (checkbox, range, buttons) get no menu. */
function textControl(element: Element | null): HTMLInputElement | HTMLTextAreaElement | null {
  const control = element?.closest("input, textarea");
  if (control instanceof HTMLTextAreaElement) return control;
  if (control instanceof HTMLInputElement && TEXT_INPUTS.has(control.getAttribute("type")?.toLowerCase() ?? "")) return control;
  return null;
}

/** Replaces the range like typing would, so the field's undo history and React's onChange follow. */
function replaceRange(control: HTMLInputElement | HTMLTextAreaElement, start: number, end: number, text: string) {
  control.focus({ preventScroll: true });
  // Number and email inputs have no selection API; typing still inserts at their caret.
  try { control.setSelectionRange(start, end); } catch { /* keeps the caret */ }
  const done = text ? document.execCommand("insertText", false, text) : document.execCommand("delete");
  if (done) return;
  try { control.setRangeText(text, start, end, "end"); } catch { return; }
  control.dispatchEvent(new Event("input", { bubbles: true }));
}

const separated = (...groups: PopupMenuItem[][]) => groups.filter(group => group.length)
  .flatMap((group, index) => index ? ["separator" as const, ...group] : group);

export function SystemMenuGuard({ announce }: { announce?: Announce }) {
  const [menu, setMenu] = useState<Menu | null>(null);
  const announceRef = useRef(announce);
  announceRef.current = announce;
  useEffect(() => {
    const announce: Announce = (message, tone) => announceRef.current?.(message, tone);
    let touch = false;
    let sequence = 0;
    const pointer = (event: PointerEvent) => { touch = event.pointerType === "touch"; };
    const failed = () => announce(t("无法访问剪贴板，请检查系统权限。"), "warning");
    const copy = (text: string) => () => { void writeClipboardText(text).catch(failed); };

    const fieldItems = (control: HTMLInputElement | HTMLTextAreaElement): PopupMenuItem[] => {
      const start = control.selectionStart ?? 0;
      const end = control.selectionEnd ?? start;
      const selected = control.value.slice(start, end);
      const secret = control instanceof HTMLInputElement && control.type === "password";
      const writable = !control.readOnly && !control.disabled;
      return separated([
        ...(writable ? [{ label: t("剪切"), disabled: !selected || secret, onSelect: () => { void writeClipboardText(selected).then(() => replaceRange(control, start, end, "")).catch(failed); } }] : []),
        { label: t("复制"), disabled: !selected || secret, onSelect: copy(selected) },
        ...(writable ? [{ label: t("粘贴"), onSelect: () => { void readClipboardText().then(text => { if (text) replaceRange(control, start, end, text); else announce(t("剪贴板没有可粘贴的文本。"), "warning"); }).catch(failed); } }] : []),
      ], [{ label: t("全选"), disabled: !control.value, onSelect: () => { control.focus({ preventScroll: true }); control.select(); } }]);
    };

    /** CodeMirror views that have no menu of their own (diff, compare, merge, scratch text). */
    const editorItems = async (host: HTMLElement, event: MouseEvent): Promise<PopupMenuItem[] | null> => {
      const [{ EditorView }, actions] = await Promise.all([import("@codemirror/view"), import("./editorContextMenu")]);
      const view = EditorView.findFromDOM(host);
      if (!view) return null;
      // Like the file editor: a right-click outside the selection moves the cursor there first.
      const pos = view.posAtCoords({ x: event.clientX, y: event.clientY });
      if (pos !== null && !view.state.selection.ranges.some(range => !range.empty && pos >= range.from && pos <= range.to)) view.dispatch({ selection: { anchor: pos } });
      const writable = view.state.facet(EditorView.editable) && !view.state.readOnly;
      const selected = actions.selectedText(view).length > 0;
      const run = (action: () => Promise<boolean>) => () => { view.focus(); void action().catch(failed); };
      return separated([
        ...(writable ? [{ label: t("剪切"), disabled: !selected, onSelect: run(() => actions.cutSelection(view)) }] : []),
        { label: t("复制"), disabled: !selected, onSelect: run(() => actions.copySelection(view)) },
        ...(writable ? [{ label: t("粘贴"), onSelect: run(() => actions.pasteClipboard(view)) }] : []),
      ], [{ label: t("全选"), onSelect: () => { view.focus(); actions.selectAllText(view); } }]);
    };

    /** Read-only page text: copy the selection under the pointer and a link's address. */
    const pageItems = (element: Element): PopupMenuItem[] => {
      const selection = window.getSelection();
      const text = selection && !selection.isCollapsed && selection.containsNode(element, true) ? selection.toString() : "";
      const link = element.closest("a[href]");
      const href = link instanceof HTMLAnchorElement && /^(https?|mailto):/i.test(link.href) ? link.href : "";
      return separated(text ? [{ label: t("复制"), onSelect: copy(text) }] : [], href ? [{ label: t("复制链接地址"), onSelect: copy(href) }] : []);
    };

    const contextMenu = (event: MouseEvent) => {
      if (event.defaultPrevented || touch) return;
      // Development builds keep the inspector one modifier away.
      if (import.meta.env.DEV && event.shiftKey) return;
      event.preventDefault();
      const element = event.target instanceof Element ? event.target : null;
      // The terminal decides for itself (ADR0198); when it has nothing to offer, show nothing.
      if (!element || element.closest(".xterm")) { setMenu(null); return; }
      const trigger = element instanceof HTMLElement ? element : (element.parentElement ?? document.body);
      const box = trigger.getBoundingClientRect();
      // A keyboard-opened menu (menu key) may report no pointer position.
      const anchor = { left: event.clientX || box.left, top: event.clientY || box.bottom, trigger };
      const show = (items: PopupMenuItem[] | null, restore: HTMLElement | null) => setMenu(items?.length ? { anchor, items, restore } : null);
      const current = ++sequence;
      const control = textControl(element);
      if (control) { show(fieldItems(control), control); return; }
      const editor = element.closest<HTMLElement>(".cm-editor");
      if (editor) { void editorItems(editor, event).then(items => { if (current === sequence) show(items, null); }).catch(() => undefined); return; }
      show(pageItems(element), null);
    };
    window.addEventListener("pointerdown", pointer, true);
    window.addEventListener("contextmenu", contextMenu);
    return () => { window.removeEventListener("pointerdown", pointer, true); window.removeEventListener("contextmenu", contextMenu); };
  }, []);
  if (!menu) return null;
  return <PopupMenu pointerOnly label={t("文本菜单")} anchor={menu.anchor} items={menu.items.map(item => item === "separator" ? item : { ...item, onSelect: () => {
      setMenu(null);
      // Copy/select-all leave the caret where it was; the field gets its focus back.
      menu.restore?.focus({ preventScroll: true });
      item.onSelect();
    } })}
    onClose={restore => { const target = menu.restore; setMenu(null); if (restore) target?.focus({ preventScroll: true }); }} />;
}
