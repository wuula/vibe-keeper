import type { EditorView } from "@codemirror/view";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";
import { shortcutLabel, shortcutPlatform, useShortcutOverrides } from "../shortcuts/shortcuts";
import { openFind } from "./findPanel";

/** ADR0458/ADR0459: visible entry to the editor's find/replace box. */
export function FindButton({ view }: { view: () => EditorView | null }) {
  useShortcutOverrides();
  const platform = shortcutPlatform();
  const findKey = shortcutLabel("editorFind", platform);
  const replaceKey = shortcutLabel("editorReplace", platform);
  const detail = [findKey, replaceKey ? `${t("替换")} ${replaceKey}` : ""].filter(Boolean).join("；");
  return <button type="button" className="icon-button toolbar-icon file-viewer-find" aria-label={t("查找和替换")} title={detail ? `${t("查找和替换")}（${detail}）` : t("查找和替换")}
    onMouseDown={event => event.preventDefault()} onClick={() => { const editor = view(); if (editor) openFind(editor); }}><Icon name="search" /></button>;
}
