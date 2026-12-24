import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { ViewHeader } from "./ViewHeader";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";
import { listWorkspaceRoots, replaceText, rootTarget, searchText, undoReplace, workspaceErrorCode, type TextMatch, type TextSearchOptions, type WorkspaceRoot } from "../workspace/api";
import { rootName } from "./QuickOpen";
import { createSearchStore, searchFileKey, searchMatchKey, searchSummary, type SearchOutcome, type SearchRequest } from "./searchStore";

/** ADR0451/ADR0461: searches available roots (or one scoped root) in parallel. */
async function searchRoots(request: SearchRequest): Promise<SearchOutcome> {
  const all = (await listWorkspaceRoots()).roots.filter(root => root.available && !root.scratch);
  const roots = request.rootId ? all.filter(root => root.id === request.rootId) : all;
  const results = await Promise.allSettled(roots.map(root => searchText(rootTarget(root), request.query, request.options)));
  const outcome: SearchOutcome = { roots: [], rootCount: roots.length, failed: false, invalid: false };
  results.forEach((result, index) => {
    if (result.status === "fulfilled") outcome.roots.push({ root: roots[index], ...result.value });
    else if (workspaceErrorCode(result.reason) === "invalid_request") outcome.invalid = true;
    else outcome.failed = true;
  });
  return outcome;
}
const store = createSearchStore(searchRoots);

/** ADR0461 (M12-T07): pre-scopes the search view to a specific folder from the file tree. */
export function scopeWorkspaceSearchFolder(rootId: string, relativeDir: string) {
  store.scopeFolder(rootId, relativeDir);
}

export type SearchPosition = { line: number; column: number; length: number };

function Preview({ match }: { match: TextMatch }) {
  const { preview, preview_start: start, preview_end: end } = match;
  return <span className="workspace-search-preview">{preview.slice(0, start)}<mark>{preview.slice(start, end)}</mark>{preview.slice(end)}</span>;
}

const OPTIONS: { key: "match_case" | "whole_word" | "regex"; label: () => string; text: string }[] = [
  { key: "match_case", label: () => t("区分大小写"), text: "Aa" },
  { key: "whole_word", label: () => t("全字匹配"), text: "ab" },
  { key: "regex", label: () => t("使用正则表达式"), text: ".*" },
];

type UndoRecord = { root: WorkspaceRoot; token: string };

export function WorkspaceSearch({ online, focusToken, onOpenMatch }: {
  online: boolean;
  /** Bumped by ⌘⇧F / Ctrl+Shift+F to focus and select the query. */
  focusToken: number;
  onOpenMatch: (root: WorkspaceRoot, relative: string, position: SearchPosition) => void;
}) {
  const state = useSyncExternalStore(store.subscribe, store.get, store.get);
  const input = useRef<HTMLInputElement>(null);
  const [replacing, setReplacing] = useState(false);
  const [confirmAll, setConfirmAll] = useState(false);
  const [replaceNotice, setReplaceNotice] = useState<{ text: string; undos: UndoRecord[] } | null>(null);

  useLayoutEffect(() => { input.current?.focus(); input.current?.select(); }, [focusToken]);
  useEffect(() => {
    if (!online) return;
    const timer = setTimeout(() => store.search(), 300);
    return () => clearTimeout(timer);
  }, [online, state.query, state.options, state.rootId]);

  const { outcome } = state;
  const summary = outcome ? searchSummary(outcome, state.dismissedFiles, state.dismissedMatches) : null;
  const multiple = (outcome?.roots.length ?? 0) > 1;
  const activeScope = state.options.relative_dir?.trim() || (state.rootId ? t("指定根目录") : "");

  const visibleByRoot = () => {
    if (!outcome) return [] as { root: WorkspaceRoot; paths: string[] }[];
    return outcome.roots.map(({ root, files }) => ({
      root,
      paths: files.filter(file => {
        const fk = searchFileKey(root.id, file.relative_path);
        if (state.dismissedFiles.has(fk)) return false;
        return file.matches.some(m => !state.dismissedMatches.has(searchMatchKey(fk, m.line, m.column)));
      }).map(file => file.relative_path),
    })).filter(entry => entry.paths.length > 0);
  };

  const runReplace = async (targets: { root: WorkspaceRoot; paths: string[] }[]) => {
    if (!online || replacing || !state.query || !targets.length) return;
    setReplacing(true);
    setConfirmAll(false);
    setReplaceNotice(null);
    const opts: Pick<TextSearchOptions, "match_case" | "whole_word" | "regex"> = {
      match_case: state.options.match_case,
      whole_word: state.options.whole_word,
      regex: state.options.regex,
    };
    let changedFiles = 0;
    let totalCount = 0;
    let skippedCount = 0;
    const undos: UndoRecord[] = [];
    for (const batch of targets) {
      try {
        const result = await replaceText(rootTarget(batch.root), state.query, state.replacement, opts, batch.paths);
        changedFiles += result.files_changed;
        totalCount += result.total_replacements;
        skippedCount += result.skipped?.length ?? 0;
        if (result.undo_token) undos.push({ root: batch.root, token: result.undo_token });
      } catch {
        skippedCount += batch.paths.length;
      }
    }
    setReplacing(false);
    const text = skippedCount
      ? t("已替换 {files} 个文件中的 {count} 处（跳过 {skipped} 个文件）。", { files: changedFiles, count: totalCount, skipped: skippedCount })
      : t("已替换 {files} 个文件中的 {count} 处。", { files: changedFiles, count: totalCount });
    setReplaceNotice({ text, undos });
    store.search(true);
  };

  const runUndo = async () => {
    if (!online || replacing || !replaceNotice?.undos.length) return;
    setReplacing(true);
    let restored = 0;
    let skipped = 0;
    for (const item of replaceNotice.undos) {
      try {
        const result = await undoReplace(rootTarget(item.root), item.token);
        restored += result.restored_files;
        skipped += result.skipped?.length ?? 0;
      } catch {
        skipped += 1;
      }
    }
    setReplacing(false);
    setReplaceNotice({
      text: skipped
        ? t("已恢复 {files} 个文件（{skipped} 个文件因外部改动跳过）。", { files: restored, skipped })
        : t("已撤销替换并恢复 {files} 个文件。", { files: restored }),
      undos: [],
    });
    store.search(true);
  };

  const status = !online ? t("连接本机服务后可搜索。")
    : !state.query ? t("输入文字，在工作空间的全部文件夹中搜索。")
    : !outcome ? (state.busy ? t("正在搜索…") : null)
    : outcome.invalid ? t("搜索条件无效，请检查正则表达式或文件过滤。")
    : !outcome.rootCount ? t("工作空间还没有文件夹，请先添加文件夹。")
    : summary && !summary.files ? (outcome.failed ? null : t("没有找到结果。"))
    : summary ? t("{files} 个文件中有 {matches} 个结果", { files: summary.files, matches: summary.matches })
    : null;
  return <>
    <ViewHeader title={t("搜索")}>
      <button type="button" className="icon-button" aria-label={t("切换替换栏")} title={t("切换替换栏")} aria-pressed={state.replaceOpen} onClick={() => store.edit({ replaceOpen: !state.replaceOpen })}><Icon name="switch" /></button>
      <button type="button" className="icon-button" aria-label={t("切换文件过滤")} title={t("切换文件过滤")} aria-pressed={state.filtersOpen} onClick={() => store.edit({ filtersOpen: !state.filtersOpen })}><Icon name="filter" /></button>
    </ViewHeader>
    <div className="workspace-search-form" role="search">
      <input ref={input} className="workspace-search-input" type="search" maxLength={256} aria-label={t("在文件中搜索")} placeholder={t("在文件中搜索")} value={state.query}
        onChange={event => { setConfirmAll(false); store.edit({ query: event.target.value }); }}
        onKeyDown={event => { if (event.key === "Enter" && !event.nativeEvent.isComposing) { event.preventDefault(); if (online) store.search(true); } }} />
      <div className="workspace-search-options" role="group" aria-label={t("搜索选项")}>
        {OPTIONS.map(option => <button key={option.key} type="button" className={`workspace-search-option option-${option.key}`} aria-label={option.label()} title={option.label()} aria-pressed={state.options[option.key]}
          onClick={() => store.edit({ options: { ...state.options, [option.key]: !state.options[option.key] } })}>{option.text}</button>)}
      </div>
      {state.replaceOpen ? <div className="workspace-search-replace">
        <input className="workspace-search-input" type="text" maxLength={4096} aria-label={t("替换为")} placeholder={t("替换为")} value={state.replacement}
          onChange={event => store.edit({ replacement: event.target.value })} />
        <button type="button" className="button subtle" disabled={!online || replacing || !summary?.files} onClick={() => setConfirmAll(true)}>{t("全部替换")}</button>
      </div> : null}
      {state.filtersOpen ? <div className="workspace-search-filters">
        <input className="workspace-search-input" type="text" maxLength={512} aria-label={t("包含的文件")} placeholder={t("包含的文件（如 *.ts, src/**）")} value={state.options.include_glob ?? ""}
          onChange={event => store.edit({ options: { ...state.options, include_glob: event.target.value } })} />
        <input className="workspace-search-input" type="text" maxLength={512} aria-label={t("排除的文件")} placeholder={t("排除的文件（如 *.test.ts, dist/**）")} value={state.options.exclude_glob ?? ""}
          onChange={event => store.edit({ options: { ...state.options, exclude_glob: event.target.value } })} />
      </div> : null}
      {activeScope ? <div className="workspace-search-scope">
        <span title={activeScope}>{t("目录范围：{dir}", { dir: activeScope })}</span>
        <button type="button" className="icon-button" aria-label={t("清除目录范围")} title={t("清除目录范围")} onClick={() => store.clearFolderScope()}><Icon name="close" /></button>
      </div> : null}
    </div>
    {confirmAll && summary?.files ? <div className="workspace-search-confirm" role="alertdialog" aria-label={t("确认全部替换")}>
      <span>{t("将替换 {files} 个文件中的 {matches} 处匹配？", { files: summary.files, matches: summary.matches })}</span>
      <div className="workspace-search-confirm-actions">
        <button type="button" className="button subtle" onClick={() => setConfirmAll(false)}>{t("取消")}</button>
        <button type="button" className="button primary" disabled={replacing} onClick={() => void runReplace(visibleByRoot())}>{t("确认替换")}</button>
      </div>
    </div> : null}
    {replaceNotice ? <div className="workspace-search-notice" role="status">
      <span>{replaceNotice.text}</span>
      {replaceNotice.undos.length ? <button type="button" className="text-button" disabled={replacing} onClick={() => void runUndo()}>{t("撤销替换")}</button> : null}
    </div> : null}
    <div className="workbench-side-content workspace-search-results" aria-busy={state.busy || replacing}>
      {status ? <p className="field-hint workspace-search-status" role="status">{status}{state.busy && outcome ? ` · ${t("正在搜索…")}` : ""}</p> : null}
      {outcome?.failed ? <p className="field-hint workspace-search-status">{t("部分文件夹搜索失败，请重试。")}</p> : null}
      {summary?.truncated ? <p className="field-hint workspace-search-status">{t("结果过多，只显示了一部分。请缩小搜索范围。")}</p> : null}
      {outcome && !outcome.invalid && summary?.files ? <ul className="workspace-search-files" aria-label={t("搜索结果")}>
        {outcome.roots.flatMap(({ root, files }) => files.flatMap(file => {
          const key = searchFileKey(root.id, file.relative_path);
          if (state.dismissedFiles.has(key)) return [];
          const visibleMatches = file.matches.filter(m => !state.dismissedMatches.has(searchMatchKey(key, m.line, m.column)));
          if (!visibleMatches.length) return [];
          const open = !state.collapsed.has(key);
          const label = multiple ? `${rootName(root)}/${file.relative_path}` : file.relative_path;
          const slash = label.lastIndexOf("/");
          return [<li key={key}>
            <div className="workspace-search-file-row">
              <button type="button" className="workspace-search-file" aria-expanded={open} title={label} onClick={() => store.toggleFile(key)}>
                <span className="project-file-disclosure" aria-hidden="true"><Icon name="chevron" /></span>
                <Icon name="file" />
                <span className="workspace-search-name">{label.slice(slash + 1)}</span>
                {slash > 0 ? <span className="workspace-search-folder">{label.slice(0, slash)}</span> : null}
                <span className="workspace-search-count">{visibleMatches.length}</span>
              </button>
              {state.replaceOpen ? <button type="button" className="icon-button workspace-search-action" aria-label={t("替换此文件")} title={t("替换此文件")} disabled={!online || replacing} onClick={() => void runReplace([{ root, paths: [file.relative_path] }])}>↻</button> : null}
              <button type="button" className="icon-button workspace-search-action" aria-label={t("隐藏此文件结果")} title={t("隐藏此文件结果")} onClick={() => store.dismissFile(key)}><Icon name="close" /></button>
            </div>
            {open ? <ul className="workspace-search-matches">
              {visibleMatches.map(match => <li key={`${match.line}:${match.column}`} className="workspace-search-match-row">
                <button type="button" className="workspace-search-match" title={t("{path} 第 {line} 行", { path: file.relative_path, line: match.line })}
                  onClick={() => onOpenMatch(root, file.relative_path, { line: match.line, column: match.column, length: match.length })}><Preview match={match} /></button>
                <button type="button" className="icon-button workspace-search-action" aria-label={t("隐藏此条结果")} title={t("隐藏此条结果")} onClick={() => store.dismissMatch(key, match.line, match.column)}><Icon name="close" /></button>
              </li>)}
            </ul> : null}
          </li>];
        }))}
      </ul> : null}
    </div>
  </>;
}
