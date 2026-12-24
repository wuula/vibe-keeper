import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";
import { findFiles, listWorkspaceRoots, rootTarget, type WorkspaceRoot } from "../workspace/api";
import { rankFuzzy } from "./fuzzyMatch";
import { symbolKindBadge, type DocumentSymbol } from "./symbols";

/**
 * ADR0449/ADR0459/ADR0460: VS Code-like quick open & command palette.
 * - Default: fuzzy file search across all workspace roots (supports `file:line[:col]`).
 * - `:` prefix: Go to Line in the active file.
 * - `>` prefix: Command Palette (fuzzy search and run workbench commands).
 */
export type QuickOpenRecent = { rootId: string; relative: string };
export type QuickOpenPosition = { line: number; column?: number };
export type CommandPaletteItem = {
  id: string;
  label: string;
  category?: string;
  shortcut?: string;
  disabled?: boolean;
  run: () => void;
};
export type ParsedQuickOpenQuery =
  | { kind: "command"; query: string }
  | { kind: "symbol"; query: string }
  | { kind: "line"; line: number | null; column?: number; invalid?: boolean }
  | { kind: "file"; query: string; position?: QuickOpenPosition };

/** ADR0459/ADR0460/ADR0461: parses `>cmd`, `@symbol`, `:line[:col]`, or `file:line[:col]`. */
export function parseQuickOpenQuery(raw: string): ParsedQuickOpenQuery {
  const trimmed = raw.trim();
  if (trimmed.startsWith(">")) {
    return { kind: "command", query: trimmed.slice(1).trim() };
  }
  if (trimmed.startsWith("@")) {
    return { kind: "symbol", query: trimmed.slice(1).trim() };
  }
  if (trimmed.startsWith(":")) {
    const rest = trimmed.slice(1).trim();
    if (!rest) return { kind: "line", line: null };
    const match = /^([1-9]\d{0,6})(?::([1-9]\d{0,6}))?$/.exec(rest);
    if (!match) return { kind: "line", line: null, invalid: true };
    return { kind: "line", line: Number(match[1]), ...(match[2] ? { column: Number(match[2]) } : {}) };
  }
  const withLine = /^(.*?):([1-9]\d{0,6})(?::([1-9]\d{0,6}))?$/.exec(trimmed);
  if (withLine && withLine[1].trim()) {
    return {
      kind: "file",
      query: withLine[1].trim(),
      position: { line: Number(withLine[2]), ...(withLine[3] ? { column: Number(withLine[3]) } : {}) },
    };
  }
  return { kind: "file", query: raw };
}

export function filterCommands(commands: readonly CommandPaletteItem[], query: string): { item: CommandPaletteItem; positions: number[]; text: string }[] {
  const enabled = commands.filter(item => !item.disabled);
  const labelOf = (item: CommandPaletteItem) => item.category ? `${item.category}: ${item.label}` : item.label;
  if (!query.trim()) return enabled.map(item => ({ item, positions: [], text: labelOf(item) }));
  return rankFuzzy(query, enabled, labelOf, RESULTS_MAX).map(row => ({ item: row.item, positions: row.match.positions, text: labelOf(row.item) }));
}

type Candidate = { root: WorkspaceRoot; relative: string; label: string };
type Listing = { files: string[]; truncated: boolean; at: number };

const RESULTS_MAX = 50;
const CACHE_MS = 15_000;
const listings = new Map<string, Listing>();
/** Test hook and root-change hook: forget cached file lists. */
export const forgetQuickOpenFiles = () => listings.clear();

export const rootName = (root: WorkspaceRoot) => root.path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || root.path;

async function readCandidates(): Promise<{ candidates: Candidate[]; truncated: string[]; failed: boolean; roots: number }> {
  const roots = (await listWorkspaceRoots()).roots.filter(root => root.available && !root.scratch);
  const now = Date.now();
  const results = await Promise.allSettled(roots.map(async root => {
    const cached = listings.get(root.id);
    if (cached && now - cached.at < CACHE_MS) return cached;
    const listing = { ...(await findFiles(rootTarget(root))), at: Date.now() };
    listings.set(root.id, listing);
    return listing;
  }));
  const candidates: Candidate[] = [];
  const truncated: string[] = [];
  let failed = false;
  results.forEach((result, index) => {
    const root = roots[index];
    if (result.status === "rejected") { failed = true; return; }
    if (result.value.truncated) truncated.push(rootName(root));
    for (const relative of result.value.files) candidates.push({ root, relative, label: roots.length > 1 ? `${rootName(root)}/${relative}` : relative });
  });
  return { candidates, truncated, failed, roots: roots.length };
}

function Highlighted({ text, positions, offset }: { text: string; positions: ReadonlySet<number>; offset: number }) {
  const parts: { text: string; hit: boolean }[] = [];
  for (let index = 0; index < text.length; index += 1) {
    const hit = positions.has(index + offset);
    const last = parts[parts.length - 1];
    if (last && last.hit === hit) last.text += text[index]; else parts.push({ text: text[index], hit });
  }
  return <>{parts.map((part, index) => part.hit ? <mark key={index}>{part.text}</mark> : <span key={index}>{part.text}</span>)}</>;
}

export function QuickOpen({ recent, initialQuery = "", currentFileName = null, commands = [], symbols = [], onOpen, onJumpLine, onClose }: {
  recent: readonly QuickOpenRecent[];
  initialQuery?: string;
  currentFileName?: string | null;
  commands?: readonly CommandPaletteItem[];
  symbols?: readonly DocumentSymbol[];
  onOpen: (root: WorkspaceRoot, relative: string, position?: QuickOpenPosition) => void;
  onJumpLine?: (line: number, column?: number) => void;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const listId = useId();
  const [query, setQuery] = useState(initialQuery);
  const [active, setActive] = useState(0);
  const [data, setData] = useState<Awaited<ReturnType<typeof readCandidates>> | null>(null);
  const [error, setError] = useState(false);
  const previous = useRef<HTMLElement | null>(null);

  useLayoutEffect(() => {
    const node = dialog.current;
    previous.current = document.activeElement as HTMLElement | null;
    node?.showModal();
    input.current?.focus();
    if (initialQuery && input.current) input.current.setSelectionRange(initialQuery.length, initialQuery.length);
    return () => { node?.close(); };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useEffect(() => {
    let alive = true;
    void readCandidates().then(result => { if (alive) setData(result); }, () => { if (alive) setError(true); });
    return () => { alive = false; };
  }, []);

  const parsed = useMemo(() => parseQuickOpenQuery(query), [query]);
  const lineMode = parsed.kind === "line";
  const commandMode = parsed.kind === "command";
  const symbolMode = parsed.kind === "symbol";

  const commandResults = useMemo(() => (parsed.kind === "command" ? filterCommands(commands, parsed.query) : []), [commands, parsed]);
  const symbolResults = useMemo(() => {
    if (parsed.kind !== "symbol") return [];
    if (!parsed.query.trim()) return symbols.slice(0, RESULTS_MAX).map(item => ({ item, positions: [] as number[] }));
    return rankFuzzy(parsed.query, symbols, item => item.name, RESULTS_MAX).map(row => ({ item: row.item, positions: row.match.positions }));
  }, [symbols, parsed]);

  const fileResults = useMemo(() => {
    if (parsed.kind !== "file" || !data) return [];
    if (!parsed.query.trim()) {
      const byKey = new Map(data.candidates.map(candidate => [`${candidate.root.id}\n${candidate.relative}`, candidate]));
      return recent.map(row => byKey.get(`${row.rootId}\n${row.relative}`)).filter((row): row is Candidate => !!row).slice(0, RESULTS_MAX).map(item => ({ item, positions: [] as number[] }));
    }
    return rankFuzzy(parsed.query, data.candidates, candidate => candidate.label, RESULTS_MAX).map(row => ({ item: row.item, positions: row.match.positions }));
  }, [data, parsed, recent]);

  const listLength = commandMode ? commandResults.length : symbolMode ? symbolResults.length : fileResults.length;
  useEffect(() => { setActive(0); }, [query, data]);
  useLayoutEffect(() => {
    dialog.current?.querySelector(`[data-index="${active}"]`)?.scrollIntoView({ block: "nearest" });
  }, [active]);

  const cancel = () => { onClose(); previous.current?.focus({ preventScroll: true }); };
  const chooseLine = () => {
    if (parsed.kind !== "line" || parsed.line === null || !currentFileName || !onJumpLine) return;
    onClose();
    onJumpLine(parsed.line, parsed.column);
  };
  const choose = (index: number) => {
    if (lineMode) { chooseLine(); return; }
    if (commandMode) {
      const row = commandResults[index];
      if (!row) return;
      onClose();
      row.item.run();
      return;
    }
    if (symbolMode) {
      const row = symbolResults[index];
      if (!row || !onJumpLine) return;
      onClose();
      onJumpLine(row.item.line, row.item.column);
      return;
    }
    const row = fileResults[index];
    if (!row) return;
    onClose();
    onOpen(row.item.root, row.item.relative, parsed.position);
  };
  const keydown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (!lineMode && listLength) setActive(current => (current + (event.key === "ArrowDown" ? 1 : -1) + listLength) % listLength);
    } else if (event.key === "Enter") { event.preventDefault(); choose(active); }
  };

  const canJumpLine = lineMode && parsed.line !== null && !!currentFileName && !!onJumpLine;
  const lineJumpLabel = canJumpLine
    ? (parsed.column
      ? t("跳转到「{name}」第 {line} 行，第 {column} 列", { name: currentFileName!, line: parsed.line!, column: parsed.column })
      : t("跳转到「{name}」第 {line} 行", { name: currentFileName!, line: parsed.line! }))
    : null;
  const status = commandMode
    ? (!commandResults.length ? t("没有匹配的命令。") : null)
    : symbolMode
    ? (!currentFileName ? t("请先打开一个文本文件，再跳转到符号。")
      : !symbols.length ? t("当前文件中没有识别到符号。")
      : !symbolResults.length ? t("没有匹配的符号。")
      : null)
    : lineMode
    ? (!currentFileName ? t("请先打开一个文本文件，再跳转到指定行。")
      : parsed.invalid ? t("请输入有效的正整数行号（如 :42 或 :42:10）。")
      : parsed.line === null ? t("输入行号（如 :42 或 :42:10）跳转到当前文件。")
      : null)
    : error || data?.failed ? t("文件列表读取失败，请重试。")
    : !data ? t("正在读取文件列表…")
    : !data.roots ? t("工作空间还没有文件夹，请先在左侧添加文件夹。")
    : parsed.query.trim() && !fileResults.length ? t("没有匹配的文件。")
    : !parsed.query.trim() && !fileResults.length ? t("输入文件名开始搜索。")
    : null;
  const positionSuffix = parsed.kind === "file" && parsed.position ? `:${parsed.position.line}${parsed.position.column ? `:${parsed.position.column}` : ""}` : "";
  return <dialog ref={dialog} className="quick-open" aria-label={commandMode ? t("命令面板") : t("快速打开")} onCancel={event => { event.preventDefault(); cancel(); }}
    onClick={event => { if (event.target === dialog.current) cancel(); }}>
    <div className="quick-open-surface">
      <input ref={input} className="quick-open-input" role="combobox" aria-expanded={canJumpLine || listLength > 0} aria-controls={listId} aria-autocomplete="list"
        aria-activedescendant={canJumpLine ? `${listId}-line` : listLength ? `${listId}-${active}` : undefined} aria-label={t("按文件名搜索工作空间中的文件")} placeholder={t("输入文件名搜索，输入 > 执行命令，或输入 :行号 跳转")}
        maxLength={256} value={query} onChange={event => setQuery(event.target.value)} onKeyDown={keydown} />
      {commandMode ? <p className="quick-open-caption">{t("命令面板")}</p>
        : symbolMode ? <p className="quick-open-caption">{t("文件符号")}</p>
        : !lineMode && !parsed.query.trim() && fileResults.length ? <p className="quick-open-caption">{t("最近打开")}</p> : null}
      <ul id={listId} role="listbox" aria-label={commandMode ? t("命令列表") : symbolMode ? t("符号列表") : t("匹配的文件")} className="quick-open-list">
        {lineJumpLabel ? (
          <li id={`${listId}-line`} data-index={0} role="option" aria-selected="true" className="quick-open-item"
            onMouseDown={event => event.preventDefault()} onClick={chooseLine}>
            <Icon name="arrow" />
            <span className="quick-open-name">{lineJumpLabel}</span>
          </li>
        ) : commandMode ? commandResults.map((row, index) => {
          const positions = new Set(row.positions);
          return <li key={row.item.id} id={`${listId}-${index}`} data-index={index} role="option" aria-selected={index === active}
            className="quick-open-item" onMouseMove={() => { if (active !== index) setActive(index); }} onMouseDown={event => event.preventDefault()} onClick={() => choose(index)}>
            <span className="quick-open-name"><Highlighted text={row.text} positions={positions} offset={0} /></span>
            {row.item.shortcut ? <kbd className="quick-open-shortcut">{row.item.shortcut}</kbd> : null}
          </li>;
        }) : symbolMode ? symbolResults.map((row, index) => {
          const positions = new Set(row.positions);
          return <li key={`${row.item.line}:${row.item.name}`} id={`${listId}-${index}`} data-index={index} role="option" aria-selected={index === active}
            className="quick-open-item" onMouseMove={() => { if (active !== index) setActive(index); }} onMouseDown={event => event.preventDefault()} onClick={() => choose(index)}>
            <span className="symbol-kind-badge">{symbolKindBadge(row.item.kind)}</span>
            <span className="quick-open-name"><Highlighted text={row.item.name} positions={positions} offset={0} /></span>
            <span className="quick-open-shortcut">:{row.item.line}</span>
          </li>;
        }) : fileResults.map((row, index) => {
          const { label } = row.item;
          const slash = label.lastIndexOf("/");
          const positions = new Set(row.positions);
          return <li key={`${row.item.root.id}\n${row.item.relative}`} id={`${listId}-${index}`} data-index={index} role="option" aria-selected={index === active}
            className="quick-open-item" onMouseMove={() => { if (active !== index) setActive(index); }} onMouseDown={event => event.preventDefault()} onClick={() => choose(index)}>
            <Icon name="file" />
            <span className="quick-open-name"><Highlighted text={label.slice(slash + 1)} positions={positions} offset={slash + 1} />{positionSuffix}</span>
            {slash > 0 ? <span className="quick-open-folder"><Highlighted text={label.slice(0, slash)} positions={positions} offset={0} /></span> : null}
          </li>;
        })}
      </ul>
      {status ? <p className="quick-open-status" role="status">{status}</p> : null}
      {!lineMode && !commandMode && !symbolMode && data?.truncated.length ? <p className="quick-open-status">{t("部分文件夹文件过多，只搜索了其中一部分：{names}", { names: data.truncated.join("、") })}</p> : null}
    </div>
  </dialog>;
}
