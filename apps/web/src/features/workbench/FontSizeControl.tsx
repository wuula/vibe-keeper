import { useSyncExternalStore, type KeyboardEvent } from "react";
import { translate as t } from "../../i18n";
import { matchesShortcut, shortcutLabel, shortcutPlatform, useShortcutOverrides, type ShortcutId } from "../shortcuts/shortcuts";
import { changeEditorFontSize, EDITOR_FONT_SIZE_RANGE, editorPreferences, subscribeEditorPreferences } from "./editorPreferences";

const fontSize = () => editorPreferences().fontSize;
export const useEditorFontSize = () => useSyncExternalStore(subscribeEditorPreferences, fontSize, fontSize);

/** ADR0587: A−/A+ shared by every view that shows opened text. `touch` leaves the shortcuts out. */
export function FontSizeControl({ touch = false }: { touch?: boolean }) {
  const size = useEditorFontSize();
  useShortcutOverrides();
  const title = (label: string, id: ShortcutId) => {
    const key = touch ? "" : shortcutLabel(id, shortcutPlatform());
    return `${key ? `${label}（${key}）` : label} · ${size}px`;
  };
  return <span className={`font-size-control${touch ? " touch" : ""}`} role="group" aria-label={t("字号")}>
    <button type="button" className="icon-button" aria-label={t("减小字号")} title={title(t("减小字号"), "decreaseFontSize")} disabled={size <= EDITOR_FONT_SIZE_RANGE.min} onClick={() => changeEditorFontSize(-1)}>A−</button>
    <button type="button" className="icon-button" aria-label={t("增大字号")} title={title(t("增大字号"), "increaseFontSize")} disabled={size >= EDITOR_FONT_SIZE_RANGE.max} onClick={() => changeEditorFontSize(1)}>A+</button>
  </span>;
}

/** Handles the font size shortcuts while the focus is anywhere inside an opened text. */
export function fontSizeKeyDown(event: KeyboardEvent) {
  if (event.defaultPrevented) return;
  const { key, code, ctrlKey, metaKey, altKey, shiftKey, isComposing } = event.nativeEvent;
  const chord = { key, code, ctrlKey, metaKey, altKey, shiftKey, isComposing };
  const platform = shortcutPlatform();
  // "+" is Shift+"=" on most keyboards; ⌘+ and ⌘= mean the same thing.
  const plus = key === "+" || code === "Equal";
  const change = matchesShortcut(chord, "increaseFontSize", platform) || (plus && matchesShortcut({ ...chord, shiftKey: false }, "increaseFontSize", platform)) ? 1
    : matchesShortcut(chord, "decreaseFontSize", platform) ? -1
    : matchesShortcut(chord, "resetFontSize", platform) ? 0 : null;
  if (change === null) return;
  event.preventDefault();
  event.stopPropagation();
  changeEditorFontSize(change);
}
