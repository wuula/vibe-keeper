import type { EditorState, Extension } from "@codemirror/state";
import { EditorView, keymap, runScopeHandlers, type KeyBinding, type Panel, type ViewUpdate } from "@codemirror/view";
import { SearchQuery, closeSearchPanel, findNext, findPrevious, getSearchQuery, openSearchPanel, replaceAll, replaceNext, search, selectNextOccurrence, selectSelectionMatches, setSearchQuery } from "@codemirror/search";
import { translate as t } from "../../i18n";
import type { Platform } from "../../lib/model";
import { getShortcut, isRecordingShortcut, matchesShortcut, shortcutLabel, shortcutPlatform, subscribeShortcuts, toCodeMirrorKey } from "../shortcuts/shortcuts";

/**
 * ADR0458: VS Code-like find/replace box for the workbench editors. CodeMirror keeps the search
 * state, match highlighting and the find/replace commands (so replacing is one undoable edit);
 * only the panel is ours: themed, translated, with a match count and a collapsible replace row.
 */
export const FIND_COUNT_LIMIT = 1000;

/** Matches of `query` up to `limit`, and the 1-based number of the match the selection covers. */
export function countMatches(state: EditorState, query: SearchQuery, limit = FIND_COUNT_LIMIT) {
  const result = { total: 0, current: 0, more: false };
  if (!query.search || !query.valid) return result;
  const main = state.selection.main;
  const cursor = query.getCursor(state);
  for (let next = cursor.next(); !next.done; next = cursor.next()) {
    result.total += 1;
    if (next.value.from === main.from && next.value.to === main.to) result.current = result.total;
    if (result.total === limit) { result.more = !cursor.next().done; break; }
  }
  return result;
}

/** First match at or after `from`, wrapping to the start of the document. */
export function matchFrom(state: EditorState, query: SearchQuery, from: number) {
  if (!query.search || !query.valid) return null;
  const after = query.getCursor(state, from).next();
  if (!after.done) return after.value;
  const first = query.getCursor(state).next();
  return first.done ? null : first.value;
}

const panels = new WeakMap<EditorView, FindPanel>();

function element<K extends keyof HTMLElementTagNameMap>(tag: K, props: Record<string, string> = {}, text?: string) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(props)) node.setAttribute(name, value);
  if (text) node.textContent = text;
  return node;
}

class FindPanel implements Panel {
  readonly dom: HTMLElement;
  readonly top = true;
  private query: SearchQuery;
  /** Where typing starts looking: the cursor when the box opened or the query was cleared. */
  private anchor: number;
  private readonly searchField: HTMLInputElement;
  private readonly replaceField: HTMLInputElement;
  private readonly toggles: Record<"caseSensitive" | "wholeWord" | "regexp", HTMLButtonElement>;
  private readonly count: HTMLElement;
  private readonly replaceRow: HTMLElement;
  private readonly expand: HTMLButtonElement;
  private readonly unsubscribeShortcuts: () => void;

  constructor(private readonly view: EditorView) {
    this.query = getSearchQuery(view.state);
    this.anchor = view.state.selection.main.from;
    this.dom = element("div", { class: "find-widget", role: "search", "aria-label": t("查找和替换") });
    this.dom.addEventListener("keydown", event => this.keydown(event));
    const platform = shortcutPlatform();
    const mac = platform === "macos";
    this.expand = element("button", { type: "button", class: "find-expand", "aria-label": t("切换替换"), "aria-expanded": "false" }, "›");
    const syncExpandTitle = () => {
      const replaceHint = shortcutLabel("editorReplace", shortcutPlatform());
      this.expand.title = replaceHint ? `${t("切换替换")}（${replaceHint}）` : t("切换替换");
    };
    syncExpandTitle();
    this.unsubscribeShortcuts = subscribeShortcuts(syncExpandTitle);
    this.expand.addEventListener("click", () => this.showReplace(this.replaceRow.hidden, true));
    this.searchField = element("input", { type: "text", class: "find-input", "main-field": "true", "aria-label": t("查找"), placeholder: t("查找"), maxlength: "1000", spellcheck: "false" });
    this.searchField.addEventListener("input", () => { this.commit(); this.reveal(); });
    const option = (name: keyof FindPanel["toggles"], label: string, hint: string, text: string) => {
      const button = element("button", { type: "button", class: `find-option option-${name}`, "aria-label": label, title: `${label}（${hint}）`, "aria-pressed": "false" }, text);
      // WebKit blurs the field to document.body on button mousedown; keep focus in the find panel.
      button.addEventListener("mousedown", event => event.preventDefault());
      button.addEventListener("click", () => this.toggleOption(name));
      return button;
    };
    this.toggles = {
      caseSensitive: option("caseSensitive", t("区分大小写"), mac ? "⌥⌘C" : "Alt+C", "Aa"),
      wholeWord: option("wholeWord", t("全字匹配"), mac ? "⌥⌘W" : "Alt+W", "ab"),
      regexp: option("regexp", t("使用正则表达式"), mac ? "⌥⌘R" : "Alt+R", ".*"),
    };
    this.count = element("span", { class: "find-count", role: "status" });
    const action = (label: string, text: string, run: () => void, extra = "") => {
      const button = element("button", { type: "button", class: `find-action${extra}`, "aria-label": label, title: label }, text);
      if (!extra.includes("find-close")) button.addEventListener("mousedown", event => event.preventDefault());
      button.addEventListener("click", run);
      return button;
    };
    const searchBox = element("div", { class: "find-field" });
    searchBox.append(this.searchField, this.toggles.caseSensitive, this.toggles.wholeWord, this.toggles.regexp);
    const findRow = element("div", { class: "find-row" });
    findRow.append(searchBox, this.count,
      action(t("上一个匹配（⇧Enter）"), "↑", () => { findPrevious(this.view); }),
      action(t("下一个匹配（Enter）"), "↓", () => { findNext(this.view); }),
      action(t("关闭（Esc）"), "×", () => { closeSearchPanel(this.view); }, " find-close"));
    this.replaceField = element("input", { type: "text", class: "find-input", "aria-label": t("替换"), placeholder: t("替换"), maxlength: "1000", spellcheck: "false" });
    this.replaceField.addEventListener("input", () => this.commit());
    const replaceBox = element("div", { class: "find-field" });
    replaceBox.append(this.replaceField);
    this.replaceRow = element("div", { class: "find-row find-replace-row" });
    this.replaceRow.hidden = true;
    this.replaceRow.append(replaceBox,
      action(t("替换（Enter）"), t("替换"), () => { replaceNext(this.view); }, " find-text-action"),
      action(mac ? t("全部替换（⌥⌘↩）") : t("全部替换（Ctrl+Alt+Enter）"), t("全部替换"), () => { replaceAll(this.view); }, " find-text-action"));
    const rows = element("div", { class: "find-rows" });
    rows.append(findRow, this.replaceRow);
    this.dom.append(this.expand, rows);
    this.setQuery(this.query);
    this.refresh();
    panels.set(view, this);
  }

  mount() { this.searchField.focus(); this.searchField.select(); }
  destroy() { this.unsubscribeShortcuts(); panels.delete(this.view); }

  update(update: ViewUpdate) {
    let changed = false;
    for (const transaction of update.transactions) for (const effect of transaction.effects) {
      if (!effect.is(setSearchQuery)) continue;
      // Our own edits already set `query`; outside ones (⌘F with a selection) update the fields.
      if (!effect.value.eq(this.query)) this.setQuery(effect.value);
      changed = true;
    }
    if (changed || update.docChanged || update.selectionSet || update.startState.readOnly !== update.state.readOnly) this.refresh();
  }

  /** Shows or hides the replace row (never for read-only text); `focus` moves into it. */
  showReplace(show: boolean, focus: boolean) {
    const allowed = show && !this.view.state.readOnly;
    this.replaceRow.hidden = !allowed;
    this.expand.setAttribute("aria-expanded", String(allowed));
    if (focus) (allowed ? this.replaceField : this.searchField).focus();
  }

  private setQuery(query: SearchQuery) {
    this.query = query;
    this.searchField.value = query.search;
    this.replaceField.value = query.replace;
    this.toggles.caseSensitive.setAttribute("aria-pressed", String(query.caseSensitive));
    this.toggles.wholeWord.setAttribute("aria-pressed", String(query.wholeWord));
    this.toggles.regexp.setAttribute("aria-pressed", String(query.regexp));
  }

  private commit() {
    const pressed = (button: HTMLButtonElement) => button.getAttribute("aria-pressed") === "true";
    const query = new SearchQuery({
      search: this.searchField.value, replace: this.replaceField.value, literal: true,
      caseSensitive: pressed(this.toggles.caseSensitive), wholeWord: pressed(this.toggles.wholeWord), regexp: pressed(this.toggles.regexp),
    });
    if (!query.search) this.anchor = this.view.state.selection.main.from;
    if (query.eq(this.query)) return;
    this.query = query;
    this.view.dispatch({ effects: setSearchQuery.of(query) });
  }

  /** Like VS Code, typing selects the first match from where the search started. */
  private reveal() {
    const match = matchFrom(this.view.state, this.query, this.anchor);
    if (match) this.view.dispatch({ selection: { anchor: match.from, head: match.to }, effects: EditorView.scrollIntoView(match.from, { y: "center" }) });
  }

  private refresh() {
    const readOnly = this.view.state.readOnly;
    this.expand.hidden = readOnly;
    if (readOnly && !this.replaceRow.hidden) this.showReplace(false, false);
    const invalid = !!this.query.search && !this.query.valid;
    this.dom.classList.toggle("find-invalid", invalid);
    const { total, current, more } = countMatches(this.view.state, this.query);
    const totalText = more ? `${total}+` : String(total);
    this.count.textContent = !this.query.search ? ""
      : invalid ? t("正则表达式无效")
      : !total ? t("无结果")
      : current ? `${current} / ${totalText}` : t("{count} 个结果", { count: totalText });
    this.dom.classList.toggle("find-empty", !!this.query.search && !invalid && !total);
  }

  private toggleOption(name: keyof FindPanel["toggles"]) {
    const button = this.toggles[name];
    button.setAttribute("aria-pressed", String(button.getAttribute("aria-pressed") !== "true"));
    this.commit();
    this.reveal();
    if (!this.dom.contains(document.activeElement)) this.searchField.focus();
  }

  private keydown(event: KeyboardEvent) {
    if (event.isComposing || isRecordingShortcut()) return;
    const target = event.target;
    const platform = shortcutPlatform();
    const mac = platform === "macos";
    if (matchesShortcut(event, "editorReplace", platform)) {
      event.preventDefault(); event.stopPropagation();
      openFind(this.view, true);
      return;
    }
    if (matchesShortcut(event, "editorFind", platform)) {
      event.preventDefault(); event.stopPropagation();
      openFind(this.view, false);
      return;
    }
    const toggleMod = mac ? event.altKey && event.metaKey && !event.ctrlKey && !event.shiftKey : event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey;
    if (toggleMod) {
      const code = event.code || `Key${event.key.toUpperCase()}`;
      const option: keyof FindPanel["toggles"] | null = code === "KeyC" ? "caseSensitive" : code === "KeyW" ? "wholeWord" : code === "KeyR" ? "regexp" : null;
      if (option) { event.preventDefault(); event.stopPropagation(); this.toggleOption(option); return; }
    }
    if (event.key === "Enter" && target === this.searchField) {
      event.preventDefault();
      (event.shiftKey ? findPrevious : findNext)(this.view);
    } else if (event.key === "Enter" && target === this.replaceField) {
      event.preventDefault();
      (event.metaKey || event.ctrlKey ? replaceAll : replaceNext)(this.view);
    } else if (event.key === "Escape") {
      event.preventDefault();
      closeSearchPanel(this.view);
      this.view.focus();
    } else if (runScopeHandlers(this.view, event, "search-panel")) {
      event.preventDefault();
    }
  }
}

/** Opens the find box (with the replace row when `replace` and the text is editable). */
export function openFind(view: EditorView, replace = false) {
  openSearchPanel(view);
  panels.get(view)?.showReplace(replace, replace);
  return true;
}

/** ADR0459: dynamic search/replace keymap; excludes raw English gotoLine and Windows Ctrl+G findNext. */
export function findKeymapExtension(platform: Platform = shortcutPlatform()): Extension {
  const bindings: KeyBinding[] = [];
  const findKey = toCodeMirrorKey(getShortcut("editorFind", platform));
  const replaceKey = toCodeMirrorKey(getShortcut("editorReplace", platform));
  if (replaceKey) bindings.push({ key: replaceKey, scope: "editor search-panel", preventDefault: true, run: view => openFind(view, true) });
  if (findKey) bindings.push({ key: findKey, scope: "editor search-panel", preventDefault: true, run: view => openFind(view, false) });
  bindings.push(
    { key: "F3", run: findNext, shift: findPrevious, scope: "editor search-panel", preventDefault: true },
    ...(platform === "macos" ? [{ key: "Cmd-g", run: findNext, shift: findPrevious, scope: "editor search-panel", preventDefault: true }] : []),
    { key: "Escape", run: closeSearchPanel, scope: "editor search-panel" },
    { key: "Mod-Shift-l", run: selectSelectionMatches },
    { key: "Mod-d", run: selectNextOccurrence, preventDefault: true },
  );
  return [
    keymap.of(bindings),
    // macOS Option alters event.key (e.g. ⌥⌘F -> "ƒ"); match physical key codes via shortcuts registry.
    EditorView.domEventHandlers({
      keydown(event, view) {
        if (event.isComposing || isRecordingShortcut() || !event.altKey) return false;
        if (matchesShortcut(event, "editorReplace", platform)) {
          event.preventDefault();
          return openFind(view, true);
        }
        return false;
      },
    }),
  ];
}

export const findExtensions = (platform: Platform = shortcutPlatform()): Extension => [
  search({ top: true, createPanel: view => new FindPanel(view) }),
  findKeymapExtension(platform),
];

export const findPanelExtension = (): Extension => search({ top: true, createPanel: view => new FindPanel(view) });
