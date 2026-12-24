import { Compartment, EditorState, type Extension } from "@codemirror/state";
import { EditorView, highlightActiveLine, highlightSpecialChars, keymap, lineNumbers, drawSelection, rectangularSelection, type KeyBinding } from "@codemirror/view";
import { HighlightStyle, LanguageDescription, syntaxHighlighting, foldGutter, foldKeymap, codeFolding, bracketMatching, indentOnInput, indentUnit } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { highlightSelectionMatches } from "@codemirror/search";
import { findKeymapExtension, findPanelExtension } from "./findPanel";
import { copyLineDown, copyLineUp, defaultKeymap, deleteLine, history, historyKeymap, indentWithTab, insertBlankLine, moveLineDown, moveLineUp, redo, toggleComment } from "@codemirror/commands";
import { autocompletion, closeBrackets, closeBracketsKeymap, completeAnyWord, completionKeymap } from "@codemirror/autocomplete";
import { tags } from "@lezer/highlight";
import { getShortcut, shortcutPlatform, subscribeShortcuts, toCodeMirrorKey } from "../shortcuts/shortcuts";
import { detectIndent, editorPreferences, subscribeEditorPreferences, toggleEditorWrap } from "./editorPreferences";

/**
 * ADR0429: read-only CodeMirror view. Colours reuse the terminal ANSI palette tokens so the
 * viewer follows the interface tokens (light only, ADR0497); language packs load on demand by file name.
 */
const ansi = (name: string) => `var(--terminal-ansi-${name})`;
const highlight = HighlightStyle.define([
  { tag: [tags.keyword, tags.controlKeyword, tags.operatorKeyword, tags.modifier], color: ansi("magenta") },
  { tag: [tags.string, tags.special(tags.string), tags.regexp], color: ansi("green") },
  { tag: [tags.number, tags.bool, tags.null, tags.atom], color: ansi("yellow") },
  { tag: [tags.comment, tags.lineComment, tags.blockComment, tags.docComment], color: "var(--text-muted)", fontStyle: "italic" },
  { tag: [tags.function(tags.variableName), tags.function(tags.propertyName), tags.macroName], color: ansi("blue") },
  { tag: [tags.typeName, tags.className, tags.namespace, tags.tagName], color: ansi("cyan") },
  { tag: [tags.propertyName, tags.attributeName], color: ansi("bright-blue") },
  { tag: [tags.heading], color: ansi("blue"), fontWeight: "700" },
  { tag: [tags.link, tags.url], color: ansi("cyan"), textDecoration: "underline" },
  { tag: [tags.emphasis], fontStyle: "italic" },
  { tag: [tags.strong], fontWeight: "700" },
  { tag: [tags.invalid], color: "var(--danger-text)" },
]);

const theme = EditorView.theme({
  "&": { height: "100%", color: "var(--text)", backgroundColor: "transparent", fontSize: "var(--editor-font-size, 12.5px)" },
  ".cm-scroller": { fontFamily: "var(--mono, ui-monospace, SFMono-Regular, Menlo, monospace)", lineHeight: "1.55" },
  ".cm-gutters": { backgroundColor: "transparent", color: "var(--text-muted)", border: "none" },
  // The active line must stay translucent: it paints above CodeMirror's selection layer, and an
  // opaque colour hid the selection on the cursor line (M11-T38 "cannot select text").
  ".cm-activeLine, .cm-activeLineGutter": { backgroundColor: "color-mix(in srgb, var(--text) 4%, transparent)" },
  "&.cm-focused": { outline: "none" },
  ".cm-selectionBackground, &.cm-focused .cm-selectionBackground, ::selection": { backgroundColor: "color-mix(in srgb, var(--accent) 30%, transparent) !important" },
  ".cm-searchMatch": { backgroundColor: "color-mix(in srgb, var(--warning-text) 35%, transparent)" },
  ".cm-searchMatch-selected": { backgroundColor: "color-mix(in srgb, var(--warning-text) 70%, transparent)", outline: "1px solid var(--warning-text)" },
  ".cm-panels": { backgroundColor: "transparent", color: "var(--text)", borderColor: "transparent" },
  ".cm-tooltip": { backgroundColor: "var(--bg-surface)", color: "var(--text)", border: "1px solid var(--border)" },
  ".cm-tooltip-autocomplete > ul > li[aria-selected]": { backgroundColor: "var(--bg-active)", color: "var(--text)" },
  ".cm-tooltip-autocomplete > ul": { fontFamily: "var(--mono, ui-monospace, SFMono-Regular, Menlo, monospace)" },
});

export function languageFor(fileName: string) {
  return LanguageDescription.matchFilename(languages, fileName);
}

/** ADR0431: editing options; without them the view stays read-only. */
export type CodeEditing = { lineSeparator: string; onChange: (view: EditorView) => void; onSave: () => void };

/** ADR0445: cursor position for the editor bar (1-based line and column, number of selections). */
export type CodeCursor = { line: number; column: number; selections: number };
export type CodeIndent = ReturnType<typeof detectIndent>["label"];
export type CodeView = { view: EditorView; language: string | null; indent: CodeIndent; destroy: () => void };

export function cursorOf(state: EditorState): CodeCursor {
  const head = state.selection.main.head;
  const line = state.doc.lineAt(head);
  return { line: line.number, column: head - line.from + 1, selections: state.selection.ranges.length };
}

/** Plain text and Markdown get no word suggestions (as in VS Code); code files do. */
const prose = (fileName: string) => /\.(md|markdown|mdx|txt|text|log)$/i.test(fileName) || !/\.[^./\\]+$/.test(fileName);

/** ADR0459: dynamic editor shortcuts (save, word wrap, find/replace) reconfigured live when customized. */
export function editorShortcutExtensions(onSave?: () => void, onFormat?: () => void): Extension {
  const platform = shortcutPlatform();
  const bindings: KeyBinding[] = [];
  if (onSave) {
    const saveKey = toCodeMirrorKey(getShortcut("saveFile", platform));
    if (saveKey) bindings.push({ key: saveKey, scope: "editor search-panel", preventDefault: true, run: () => { onSave(); return true; } });
  }
  if (onFormat) {
    const formatKey = toCodeMirrorKey(getShortcut("formatDocument", platform));
    if (formatKey) bindings.push({ key: formatKey, preventDefault: true, run: () => { onFormat(); return true; } });
  }
  const wrapKey = toCodeMirrorKey(getShortcut("toggleWordWrap", platform));
  if (wrapKey) bindings.push({ key: wrapKey, preventDefault: true, run: () => { toggleEditorWrap(); return true; } });
  return [keymap.of(bindings), findKeymapExtension(platform)];
}

/**
 * ADR0445/ADR0459: VS Code-like editing. Tab indents (Esc then Tab, or ⇧⌥M / Ctrl+M, leaves the
 * editor), brackets and quotes close, Enter and typing re-indent, ⌥-click adds a cursor and
 * ⇧⌥-drag selects a column, ⌘D / Ctrl+D selects the next match, foldKeymap folds code, Windows
 * accepts Ctrl+Shift+Z for redo, and ⌥Z toggles word wrap for every editor.
 */
/** ADR0460 (M12-T05): explicit VS Code line-editing bindings on both macOS and Windows. */
export const vscodeLineKeymap: readonly KeyBinding[] = [
  { key: "Mod-/", run: toggleComment, preventDefault: true },
  { key: "Alt-ArrowUp", run: moveLineUp, preventDefault: true },
  { key: "Alt-ArrowDown", run: moveLineDown, preventDefault: true },
  { key: "Shift-Alt-ArrowUp", run: copyLineUp, preventDefault: true },
  { key: "Shift-Alt-ArrowDown", run: copyLineDown, preventDefault: true },
  { key: "Mod-Shift-k", run: deleteLine, preventDefault: true },
  { key: "Mod-Enter", run: insertBlankLine, preventDefault: true },
];

function editingExtensions(editing: CodeEditing, fileName: string, unit: string): Extension[] {
  return [
    keymap.of([
      { win: "Ctrl-Shift-z", run: redo, preventDefault: true },
      ...vscodeLineKeymap,
      ...closeBracketsKeymap, ...completionKeymap, ...defaultKeymap, ...historyKeymap, indentWithTab,
    ]),
    history(), EditorState.lineSeparator.of(editing.lineSeparator),
    EditorView.updateListener.of(update => { if (update.docChanged) editing.onChange(update.view); }),
    closeBrackets(), indentOnInput(), indentUnit.of(unit),
    EditorState.allowMultipleSelections.of(true),
    EditorView.clickAddsSelectionRange.of(event => event.altKey && !event.shiftKey),
    rectangularSelection({ eventFilter: event => event.altKey && event.shiftKey && event.button === 0 }),
    ...(prose(fileName) ? [] : [autocompletion({ icons: false }), EditorState.languageData.of(() => [{ autocomplete: completeAnyWord }])]),
  ];
}

/** ADR0446: puts the cursor at a 1-based line/column (clamped), centres it and focuses the editor. */
/** ADR0446/ADR0451: moves the cursor to a 1-based line and UTF-16 column, selecting `length` units. */
export function revealPosition(view: EditorView, line: number, column = 1, length = 0) {
  const target = view.state.doc.line(Math.max(1, Math.min(line, view.state.doc.lines)));
  const position = Math.min(target.from + Math.max(0, column - 1), target.to);
  const head = Math.min(position + Math.max(0, length), target.to);
  view.dispatch({ selection: { anchor: position, head }, effects: EditorView.scrollIntoView(position, { y: "center" }) });
  view.focus();
}

export async function createCodeView(parent: HTMLElement, text: string, fileName: string, current: () => boolean, editing?: CodeEditing, onCursor?: (cursor: CodeCursor) => void, extra: Extension[] = [], onFormat?: () => void): Promise<CodeView | null> {
  const description = languageFor(fileName);
  let language: Extension = [];
  if (description) {
    try { language = await description.load(); } catch { language = []; }
  }
  if (!current()) return null;
  const indent = detectIndent(text);
  const wrap = new Compartment();
  const shortcuts = new Compartment();
  const wrapping = () => editorPreferences().wrap ? EditorView.lineWrapping : [];
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc: text,
      extensions: [
        shortcuts.of(editorShortcutExtensions(editing?.onSave, onFormat)),
        ...(editing ? editingExtensions(editing, fileName, indent.unit) : [EditorState.readOnly.of(true), EditorView.editable.of(false)]),
        keymap.of(foldKeymap),
        wrap.of(wrapping()),
        ...(onCursor ? [EditorView.updateListener.of(update => { if (update.selectionSet || update.docChanged) onCursor(cursorOf(update.state)); })] : []),
        EditorView.contentAttributes.of({ tabindex: "0", "aria-label": fileName }),
        lineNumbers(), foldGutter(), codeFolding(), highlightSpecialChars(), drawSelection(), highlightActiveLine(), bracketMatching(),
        highlightSelectionMatches(), findPanelExtension(),
        syntaxHighlighting(highlight), theme, language, ...extra,
      ],
    }),
  });
  const unsubscribeWrap = subscribeEditorPreferences(() => view.dispatch({ effects: wrap.reconfigure(wrapping()) }));
  const unsubscribeShortcuts = subscribeShortcuts(() => view.dispatch({ effects: shortcuts.reconfigure(editorShortcutExtensions(editing?.onSave, onFormat)) }));
  onCursor?.(cursorOf(view.state));
  return { view, language: description?.name ?? null, indent: indent.label, destroy: () => { unsubscribeWrap(); unsubscribeShortcuts(); view.destroy(); } };
}

/**
 * ADR0453/ADR0459: extensions for one side of a Git diff — same colours, language, find panel,
 * word wrap and (when `editing` is given) editing behaviour as the file editor; read-only otherwise.
 */
export async function diffSideExtensions(fileName: string, text: string, editing?: CodeEditing, compartments?: { wrap: Compartment; shortcuts: Compartment }): Promise<Extension[]> {
  const description = languageFor(fileName);
  let language: Extension = [];
  if (description) {
    try { language = await description.load(); } catch { language = []; }
  }
  const wrapExt = editorPreferences().wrap ? EditorView.lineWrapping : [];
  const shortcutExt = editorShortcutExtensions(editing?.onSave);
  return [
    compartments ? compartments.shortcuts.of(shortcutExt) : shortcutExt,
    ...(editing ? editingExtensions(editing, fileName, detectIndent(text).unit) : [EditorState.readOnly.of(true), EditorView.editable.of(false)]),
    compartments ? compartments.wrap.of(wrapExt) : wrapExt,
    EditorView.contentAttributes.of({ tabindex: "0", "aria-label": fileName }),
    lineNumbers(), highlightSpecialChars(), drawSelection(), highlightSelectionMatches(), findPanelExtension(),
    syntaxHighlighting(highlight), theme, language,
  ];
}
