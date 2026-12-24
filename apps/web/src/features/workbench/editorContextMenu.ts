import { selectAll } from "@codemirror/commands";
import type { EditorView } from "@codemirror/view";
import { readClipboardText as readClipboard, writeClipboardText as writeClipboard } from "../../lib/clipboard";

/**
 * ADR0466 (M11-T40): clipboard actions for the editor's own context menu, which replaces the
 * system (English, WebKit) menu. Desktop goes through the native clipboard bridge.
 */
export const selectedText = (view: EditorView) => view.state.selection.ranges
  .filter(range => !range.empty).map(range => view.state.sliceDoc(range.from, range.to)).join("\n");

export async function copySelection(view: EditorView): Promise<boolean> {
  const text = selectedText(view);
  if (!text) return false;
  await writeClipboard(text);
  return true;
}

export async function cutSelection(view: EditorView): Promise<boolean> {
  if (!await copySelection(view)) return false;
  view.dispatch(view.state.replaceSelection(""), { userEvent: "delete.cut" });
  return true;
}

export async function pasteClipboard(view: EditorView): Promise<boolean> {
  const text = await readClipboard();
  if (!text) return false;
  view.dispatch(view.state.replaceSelection(text), { userEvent: "input.paste", scrollIntoView: true });
  return true;
}

export function selectAllText(view: EditorView) {
  selectAll(view);
}
