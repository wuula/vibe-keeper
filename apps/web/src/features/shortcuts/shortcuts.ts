import { useSyncExternalStore } from "react";
import { translate as t } from "../../i18n";
import type { Platform } from "../../lib/model";

/**
 * ADR0459: single source of truth for configurable keyboard shortcuts across the workbench,
 * editors, diff views and built-in terminals. Stored locally in localStorage; never affects
 * Service authorization or RPC contracts.
 */
export type ShortcutId =
  | "openSettings"
  | "commandPalette"
  | "quickOpen"
  | "goToLine"
  | "goToSymbol"
  | "searchFiles"
  | "showFiles"
  | "showGit"
  | "revealActiveFile"
  | "newSession"
  | "toggleLeftPane"
  | "toggleBottomPane"
  | "toggleRightPane"
  | "toggleFocusEditorTerminal"
  | "closeTab"
  | "reopenTab"
  | "newScratch"
  | "splitEditor"
  | "prevTab"
  | "nextTab"
  | "focusGroup1"
  | "focusGroup2"
  | "focusGroup3"
  | "saveFile"
  | "saveAs"
  | "editorFind"
  | "editorReplace"
  | "toggleWordWrap"
  | "formatDocument"
  | "increaseFontSize"
  | "decreaseFontSize"
  | "resetFontSize"
  | "diffNextChange"
  | "diffPrevChange"
  | "terminalFind";

export type ShortcutGroup = "workbench" | "tabs" | "editor" | "terminal";
export type ShortcutScope = "global" | "workbench" | "editor" | "diff" | "terminal";

export type ShortcutDefinition = {
  id: ShortcutId;
  group: ShortcutGroup;
  scope: ShortcutScope;
  label: () => string;
  description?: () => string;
  defaults: { mac: string; win: string };
};

export type ShortcutOverrides = Partial<Record<ShortcutId, string>>;
export type ShortcutStorage = Pick<Storage, "getItem" | "setItem">;

export const SHORTCUTS_STORAGE_KEY = "vibe.shortcuts.v1";

export const SHORTCUT_GROUPS: readonly { id: ShortcutGroup; label: () => string }[] = [
  { id: "workbench", label: () => t("通用与工作台") },
  { id: "tabs", label: () => t("标签与编辑组") },
  { id: "editor", label: () => t("编辑器") },
  { id: "terminal", label: () => t("终端") },
];

export const SHORTCUT_DEFS: readonly ShortcutDefinition[] = [
  { id: "openSettings", group: "workbench", scope: "global", label: () => t("打开全局设置"), defaults: { mac: "Meta+,", win: "Ctrl+," } },
  { id: "commandPalette", group: "workbench", scope: "workbench", label: () => t("打开命令面板"), defaults: { mac: "Shift+Meta+P", win: "Ctrl+Shift+P" } },
  { id: "quickOpen", group: "workbench", scope: "workbench", label: () => t("快速打开文件"), defaults: { mac: "Meta+P", win: "Ctrl+P" } },
  { id: "goToLine", group: "workbench", scope: "workbench", label: () => t("跳转到指定行"), defaults: { mac: "Ctrl+G", win: "Ctrl+G" } },
  { id: "goToSymbol", group: "workbench", scope: "workbench", label: () => t("跳转到文件中的符号"), defaults: { mac: "Shift+Meta+O", win: "Ctrl+Shift+O" } },
  { id: "searchFiles", group: "workbench", scope: "workbench", label: () => t("在文件中搜索"), defaults: { mac: "Shift+Meta+F", win: "Ctrl+Shift+F" } },
  { id: "showFiles", group: "workbench", scope: "workbench", label: () => t("切换到文件树"), defaults: { mac: "Shift+Meta+E", win: "Ctrl+Shift+E" } },
  { id: "showGit", group: "workbench", scope: "workbench", label: () => t("打开 Git 视图"), defaults: { mac: "Ctrl+Shift+G", win: "Ctrl+Shift+G" } },
  { id: "revealActiveFile", group: "workbench", scope: "workbench", label: () => t("在文件树中定位当前文件"), defaults: { mac: "Shift+Meta+R", win: "Ctrl+Shift+R" } },
  { id: "newSession", group: "workbench", scope: "workbench", label: () => t("新建会话"), defaults: { mac: "Shift+Meta+N", win: "Ctrl+Shift+N" } },
  { id: "toggleLeftPane", group: "workbench", scope: "workbench", label: () => t("切换左侧边栏"), defaults: { mac: "Meta+B", win: "Ctrl+B" } },
  { id: "toggleBottomPane", group: "workbench", scope: "workbench", label: () => t("切换底部终端区"), defaults: { mac: "Ctrl+`", win: "Ctrl+`" } },
  { id: "toggleRightPane", group: "workbench", scope: "workbench", label: () => t("切换右侧会话列表"), defaults: { mac: "Alt+Meta+B", win: "Ctrl+Alt+B" } },
  { id: "toggleFocusEditorTerminal", group: "workbench", scope: "workbench", label: () => t("切换编辑器与终端焦点"), defaults: { mac: "Ctrl+Shift+`", win: "Ctrl+Shift+`" } },

  { id: "closeTab", group: "tabs", scope: "workbench", label: () => t("关闭当前标签"), defaults: { mac: "Meta+W", win: "Ctrl+W" } },
  { id: "reopenTab", group: "tabs", scope: "workbench", label: () => t("重新打开关闭的标签"), defaults: { mac: "Shift+Meta+T", win: "Ctrl+Shift+T" } },
  { id: "newScratch", group: "tabs", scope: "workbench", label: () => t("新建临时文本"), defaults: { mac: "Meta+N", win: "Ctrl+N" } },
  { id: "splitEditor", group: "tabs", scope: "workbench", label: () => t("向右拆分编辑器"), defaults: { mac: "Meta+\\", win: "Ctrl+\\" } },
  { id: "prevTab", group: "tabs", scope: "workbench", label: () => t("切换到上一个标签"), defaults: { mac: "Alt+Meta+ArrowLeft", win: "Ctrl+PageUp" } },
  { id: "nextTab", group: "tabs", scope: "workbench", label: () => t("切换到下一个标签"), defaults: { mac: "Alt+Meta+ArrowRight", win: "Ctrl+PageDown" } },
  { id: "focusGroup1", group: "tabs", scope: "workbench", label: () => t("切换到第 1 编辑组"), defaults: { mac: "Meta+1", win: "Ctrl+1" } },
  { id: "focusGroup2", group: "tabs", scope: "workbench", label: () => t("切换到第 2 编辑组"), defaults: { mac: "Meta+2", win: "Ctrl+2" } },
  { id: "focusGroup3", group: "tabs", scope: "workbench", label: () => t("切换到第 3 编辑组"), defaults: { mac: "Meta+3", win: "Ctrl+3" } },

  { id: "saveFile", group: "editor", scope: "editor", label: () => t("保存文件"), defaults: { mac: "Meta+S", win: "Ctrl+S" } },
  { id: "saveAs", group: "editor", scope: "editor", label: () => t("另存为"), defaults: { mac: "Shift+Meta+S", win: "Ctrl+Shift+S" } },
  { id: "editorFind", group: "editor", scope: "editor", label: () => t("编辑器查找"), defaults: { mac: "Meta+F", win: "Ctrl+F" } },
  { id: "editorReplace", group: "editor", scope: "editor", label: () => t("编辑器替换"), defaults: { mac: "Alt+Meta+F", win: "Ctrl+H" } },
  { id: "toggleWordWrap", group: "editor", scope: "editor", label: () => t("切换自动换行"), defaults: { mac: "Alt+Z", win: "Alt+Z" } },
  { id: "formatDocument", group: "editor", scope: "editor", label: () => t("格式化文档"), defaults: { mac: "Alt+Shift+F", win: "Alt+Shift+F" } },
  { id: "increaseFontSize", group: "editor", scope: "editor", label: () => t("增大字号"), defaults: { mac: "Meta+=", win: "Ctrl+=" } },
  { id: "decreaseFontSize", group: "editor", scope: "editor", label: () => t("减小字号"), defaults: { mac: "Meta+-", win: "Ctrl+-" } },
  { id: "resetFontSize", group: "editor", scope: "editor", label: () => t("恢复默认字号"), defaults: { mac: "Meta+0", win: "Ctrl+0" } },
  { id: "diffNextChange", group: "editor", scope: "diff", label: () => t("下一处 Git 改动"), defaults: { mac: "F7", win: "F7" } },
  { id: "diffPrevChange", group: "editor", scope: "diff", label: () => t("上一处 Git 改动"), defaults: { mac: "Shift+F7", win: "Shift+F7" } },

  { id: "terminalFind", group: "terminal", scope: "terminal", label: () => t("在终端输出中查找"), defaults: { mac: "Meta+F", win: "Ctrl+F" } },
];

export type BuiltinShortcut = {
  id: string;
  label: () => string;
  keys: (platform: Platform) => string;
};

/** ADR0459: read-only reference list of built-in editor/tree/terminal shortcuts shown in Settings. */
export const BUILTIN_SHORTCUTS: readonly BuiltinShortcut[] = [
  { id: "mru-tabs", label: () => t("按最近使用切换标签"), keys: () => "Ctrl+Tab / Ctrl+Shift+Tab" },
  { id: "tree-rename", label: () => t("文件树重命名"), keys: () => "F2" },
  { id: "tree-delete", label: () => t("文件树移到废纸篓 / 回收站"), keys: p => p === "macos" ? "⌘⌫" : "Delete" },
  { id: "editor-undo-redo", label: () => t("编辑器撤销 / 重做"), keys: p => p === "macos" ? "⌘Z / ⇧⌘Z" : "Ctrl+Z / Ctrl+Y / Ctrl+Shift+Z" },
  { id: "editor-comment", label: () => t("切换行注释"), keys: p => p === "macos" ? "⌘/" : "Ctrl+/" },
  { id: "editor-next-match", label: () => t("选中下一个 / 全部相同词"), keys: p => p === "macos" ? "⌘D / ⇧⌘L" : "Ctrl+D / Ctrl+Shift+L" },
  { id: "editor-move-line", label: () => t("上下移动 / 复制当前行"), keys: p => p === "macos" ? "⌥↑↓ / ⇧⌥↑↓" : "Alt+↑↓ / Shift+Alt+↑↓" },
  { id: "editor-fold", label: () => t("折叠 / 展开代码块"), keys: p => p === "macos" ? "⌥⌘[ / ⌥⌘]" : "Ctrl+Shift+[ / Ctrl+Shift+]" },
  { id: "terminal-clipboard", label: () => t("终端复制 / 粘贴"), keys: p => p === "macos" ? "⌘C / ⌘V" : "Ctrl+Shift+C / Ctrl+V" },
];

const DEFS_BY_ID = new Map<ShortcutId, ShortcutDefinition>(SHORTCUT_DEFS.map(def => [def.id, def]));

export function shortcutDef(id: ShortcutId): ShortcutDefinition {
  return DEFS_BY_ID.get(id)!;
}

export type ParsedChord = {
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
  key: string;
};

const CODE_TO_KEY: Record<string, string> = {
  Comma: ",",
  Period: ".",
  Slash: "/",
  Semicolon: ";",
  Quote: "'",
  BracketLeft: "[",
  BracketRight: "]",
  Backslash: "\\",
  Minus: "-",
  Equal: "=",
  Backquote: "`",
  Space: "Space",
  Tab: "Tab",
  Enter: "Enter",
  Backspace: "Backspace",
  Delete: "Delete",
  Escape: "Escape",
  ArrowUp: "ArrowUp",
  ArrowDown: "ArrowDown",
  ArrowLeft: "ArrowLeft",
  ArrowRight: "ArrowRight",
  Home: "Home",
  End: "End",
  PageUp: "PageUp",
  PageDown: "PageDown",
};

const SHIFTED_PUNCTUATION: Record<string, string> = {
  "~": "`",
  "<": ",",
  ">": ".",
  "?": "/",
  ":": ";",
  "\"": "'",
  "{": "[",
  "}": "]",
  "|": "\\",
  "_": "-",
  "+": "=",
};

const NAMED_KEYS = new Set([
  "Space", "Tab", "Enter", "Backspace", "Delete", "Escape",
  "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown",
  "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
]);

const MODIFIER_KEYS = new Set(["Control", "Shift", "Alt", "Meta", "OS", "AltGraph"]);

function normalizeKeyToken(raw: string): string | null {
  if (!raw) return null;
  if (raw === " " || raw === "Spacebar") return "Space";
  if (raw === "Esc") return "Escape";
  if (NAMED_KEYS.has(raw)) return raw;
  const fKey = /^f([1-9]|1[0-2])$/i.exec(raw);
  if (fKey) return `F${fKey[1]}`;
  if (/^[a-zA-Z]$/.test(raw)) return raw.toUpperCase();
  if (/^[0-9,./;'[\]\\\-=`]$/.test(raw)) return raw;
  if (raw in SHIFTED_PUNCTUATION) return SHIFTED_PUNCTUATION[raw];
  return null;
}

export function serializeChord(parsed: ParsedChord): string {
  const parts: string[] = [];
  if (parsed.ctrl) parts.push("Ctrl");
  if (parsed.alt) parts.push("Alt");
  if (parsed.shift) parts.push("Shift");
  if (parsed.meta) parts.push("Meta");
  parts.push(parsed.key);
  return parts.join("+");
}

export function parseChord(chord: string): ParsedChord | null {
  const trimmed = chord.trim();
  if (!trimmed) return null;
  const tokens = trimmed.split("+");
  let ctrl = false, alt = false, shift = false, meta = false;
  let key: string | null = null;
  for (let i = 0; i < tokens.length; i += 1) {
    const token = tokens[i];
    if (i < tokens.length - 1) {
      const lower = token.toLowerCase();
      if (lower === "ctrl" || lower === "control") ctrl = true;
      else if (lower === "alt" || lower === "option") alt = true;
      else if (lower === "shift") shift = true;
      else if (lower === "meta" || lower === "cmd" || lower === "command") meta = true;
      else return null;
    } else {
      key = normalizeKeyToken(token);
    }
  }
  return key ? { ctrl, alt, shift, meta, key } : null;
}

export function normalizeChord(chord: string): string | null {
  const parsed = parseChord(chord);
  return parsed ? serializeChord(parsed) : null;
}

export type ShortcutKeyEvent = Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "shiftKey" | "altKey" | "isComposing"> & { code?: string };

export function chordFromEvent(event: ShortcutKeyEvent): string | null {
  if (event.isComposing) return null;
  if (MODIFIER_KEYS.has(event.key)) return null;
  let key: string | null = null;
  if (event.code) {
    const letter = /^Key([A-Z])$/.exec(event.code);
    const digit = /^Digit([0-9])$/.exec(event.code);
    const fn = /^F([1-9]|1[0-2])$/.exec(event.code);
    if (letter) key = letter[1];
    else if (digit) key = digit[1];
    else if (fn) key = `F${fn[1]}`;
    else if (event.code in CODE_TO_KEY) key = CODE_TO_KEY[event.code];
  }
  if (!key) key = normalizeKeyToken(event.key);
  if (!key) return null;
  return serializeChord({
    ctrl: !!event.ctrlKey,
    alt: !!event.altKey,
    shift: !!event.shiftKey,
    meta: !!event.metaKey,
    key,
  });
}

export function defaultShortcut(id: ShortcutId, platform: Platform): string {
  const def = shortcutDef(id);
  return platform === "macos" ? def.defaults.mac : def.defaults.win;
}

const storage = (): ShortcutStorage | null => { try { return typeof window !== "undefined" ? window.localStorage : null; } catch { return null; } };

export function loadShortcutOverrides(source: ShortcutStorage | null = storage()): ShortcutOverrides {
  try {
    const raw = source?.getItem(SHORTCUTS_STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const result: ShortcutOverrides = {};
    for (const def of SHORTCUT_DEFS) {
      const value = parsed[def.id];
      if (value === "") { result[def.id] = ""; continue; }
      if (typeof value === "string") {
        const normalized = normalizeChord(value);
        if (normalized) result[def.id] = normalized;
      }
    }
    return result;
  } catch { return {}; }
}

let overridesCache: ShortcutOverrides | null = null;
const listeners = new Set<() => void>();
let recording = false;
let currentPlatform: Platform = "macos";

export function setShortcutPlatform(platform: Platform) {
  if (currentPlatform === platform) return;
  currentPlatform = platform;
  for (const listener of [...listeners]) listener();
}
export function shortcutPlatform(): Platform { return currentPlatform; }

export const shortcutOverrides = (): ShortcutOverrides => (overridesCache ??= loadShortcutOverrides());
export function subscribeShortcuts(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; }
export function useShortcutOverrides(): ShortcutOverrides {
  return useSyncExternalStore(subscribeShortcuts, shortcutOverrides, shortcutOverrides);
}

function persistOverrides(next: ShortcutOverrides, target: ShortcutStorage | null = storage()) {
  overridesCache = next;
  try { target?.setItem(SHORTCUTS_STORAGE_KEY, JSON.stringify(next)); } catch { /* in-memory only */ }
  for (const listener of [...listeners]) listener();
}

export function setShortcutOverride(id: ShortcutId, chord: string | null, platform: Platform, target: ShortcutStorage | null = storage()) {
  const current = { ...shortcutOverrides() };
  const fallback = defaultShortcut(id, platform);
  if (chord === null) {
    delete current[id];
  } else if (chord === "") {
    current[id] = "";
  } else {
    const normalized = normalizeChord(chord);
    if (!normalized) return;
    if (normalized === fallback) delete current[id];
    else current[id] = normalized;
  }
  persistOverrides(current, target);
}

export function replaceShortcutOverride(id: ShortcutId, chord: string, clearIds: readonly ShortcutId[], platform: Platform, target: ShortcutStorage | null = storage()) {
  const current = { ...shortcutOverrides() };
  const normalized = normalizeChord(chord);
  if (!normalized) return;
  for (const other of clearIds) current[other] = "";
  if (normalized === defaultShortcut(id, platform)) delete current[id];
  else current[id] = normalized;
  persistOverrides(current, target);
}

export function resetAllShortcuts(target: ShortcutStorage | null = storage()) {
  persistOverrides({}, target);
}

export function setRecordingShortcut(active: boolean) { recording = active; }
export function isRecordingShortcut(): boolean { return recording; }

export function resetShortcutsForTest() { overridesCache = null; recording = false; listeners.clear(); }

export function getShortcut(id: ShortcutId, platform: Platform, overrides: ShortcutOverrides = shortcutOverrides()): string {
  const override = overrides[id];
  return override !== undefined ? override : defaultShortcut(id, platform);
}

export function isShortcutCustomized(id: ShortcutId, platform: Platform, overrides: ShortcutOverrides = shortcutOverrides()): boolean {
  const override = overrides[id];
  return override !== undefined && override !== defaultShortcut(id, platform);
}

export function matchesShortcut(event: ShortcutKeyEvent, id: ShortcutId, platform: Platform, overrides: ShortcutOverrides = shortcutOverrides()): boolean {
  const expected = getShortcut(id, platform, overrides);
  if (!expected) return false;
  return chordFromEvent(event) === expected;
}

/**
 * ADR0459: Plain Ctrl+<key> (without Shift/Alt/Meta, excluding Ctrl+` and Ctrl+Tab) is yielded
 * to the shell when the built-in terminal has focus, while Ctrl+Shift+F/T/G/E and Ctrl+` work.
 */
export function shouldYieldToTerminal(chord: string): boolean {
  const parsed = parseChord(chord);
  if (!parsed) return false;
  if (!parsed.ctrl || parsed.meta || parsed.alt || parsed.shift) return false;
  if (parsed.key === "`" || parsed.key === "Tab" || /^F([1-9]|1[0-2])$/.test(parsed.key)) return false;
  return true;
}

export function formatShortcut(chord: string, platform: Platform): string {
  if (!chord) return "";
  const parsed = parseChord(chord);
  if (!parsed) return chord;
  const displayKey = (key: string, mac: boolean) => {
    if (key === "ArrowUp") return "↑";
    if (key === "ArrowDown") return "↓";
    if (key === "ArrowLeft") return "←";
    if (key === "ArrowRight") return "→";
    if (key === "Backspace") return mac ? "⌫" : "Backspace";
    if (key === "Delete") return mac ? "⌦" : "Del";
    if (key === "Enter") return mac ? "↩" : "Enter";
    if (key === "Escape") return "Esc";
    return key;
  };
  if (platform === "macos") {
    const mods = `${parsed.ctrl ? "⌃" : ""}${parsed.alt ? "⌥" : ""}${parsed.shift ? "⇧" : ""}${parsed.meta ? "⌘" : ""}`;
    return `${mods}${displayKey(parsed.key, true)}`;
  }
  const parts: string[] = [];
  if (parsed.ctrl) parts.push("Ctrl");
  if (parsed.alt) parts.push("Alt");
  if (parsed.shift) parts.push("Shift");
  if (parsed.meta) parts.push("Win");
  parts.push(displayKey(parsed.key, false));
  return parts.join("+");
}

export function shortcutLabel(id: ShortcutId, platform: Platform, overrides: ShortcutOverrides = shortcutOverrides()): string {
  return formatShortcut(getShortcut(id, platform, overrides), platform);
}

/** Converts a canonical chord to a CodeMirror keymap string (e.g. "Alt+Meta+F" -> "Alt-Cmd-f"). */
export function toCodeMirrorKey(chord: string): string | null {
  const parsed = parseChord(chord);
  if (!parsed) return null;
  const parts: string[] = [];
  if (parsed.ctrl) parts.push("Ctrl");
  if (parsed.alt) parts.push("Alt");
  if (parsed.shift) parts.push("Shift");
  if (parsed.meta) parts.push("Cmd");
  const cmKey = /^[A-Z]$/.test(parsed.key) ? parsed.key.toLowerCase() : parsed.key;
  parts.push(cmKey);
  return parts.join("-");
}

export type ValidationResult = { ok: true; chord: string } | { ok: false; reason: "modifier" | "reserved" };

const RESERVED_MAC = new Set(["Meta+Q", "Meta+H", "Meta+M", "Meta+Tab", "Ctrl+Tab", "Ctrl+Shift+Tab"]);
const RESERVED_WIN = new Set(["Alt+F4", "Ctrl+Tab", "Ctrl+Shift+Tab"]);

export function validateShortcutChord(chord: string, platform: Platform): ValidationResult {
  const parsed = parseChord(chord);
  if (!parsed) return { ok: false, reason: "modifier" };
  const isFn = /^F([1-9]|1[0-2])$/.test(parsed.key);
  if (!isFn && !parsed.ctrl && !parsed.alt && !parsed.meta) return { ok: false, reason: "modifier" };
  const canonical = serializeChord(parsed);
  if ((platform === "macos" ? RESERVED_MAC : RESERVED_WIN).has(canonical)) return { ok: false, reason: "reserved" };
  return { ok: true, chord: canonical };
}

function scopesOverlap(a: ShortcutScope, b: ShortcutScope, chord: string): boolean {
  if (a === "global" || b === "global") return true;
  if (a === b) return true;
  const pair = new Set<ShortcutScope>([a, b]);
  if (pair.has("terminal")) {
    if (pair.has("workbench")) return !shouldYieldToTerminal(chord);
    return false;
  }
  return true;
}

export function findShortcutConflicts(id: ShortcutId, chord: string, platform: Platform, overrides: ShortcutOverrides = shortcutOverrides()): ShortcutDefinition[] {
  const normalized = normalizeChord(chord);
  if (!normalized) return [];
  const target = shortcutDef(id);
  return SHORTCUT_DEFS.filter(other => {
    if (other.id === id) return false;
    if (!scopesOverlap(target.scope, other.scope, normalized)) return false;
    return getShortcut(other.id, platform, overrides) === normalized;
  });
}
