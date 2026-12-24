import { useEffect, useMemo, useRef, useState } from "react";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";
import type { WorkspaceRoot } from "../workspace/api";
import { gitBranch, gitCommitDetail, gitHistoryAction, gitLog, type GitBranchAction, type GitHistoryAction, type GitWriteResult, type GitCommitDetail, type GitLogCommit, type GitLogFilter, type GitRepoTarget, type GitRepository } from "./api";
import type { DiffTabModel } from "./DiffView";
import { visibleRange } from "./changeList";
import { createLogLayout } from "./logLayout";
import { LOG_ROW_HEIGHT, edgePath, laneX, refBadges } from "./logRows";
import type { GraphRow } from "./logGraph";
import { recallLogTab, rememberLogTab } from "./logMemory";
import { gitWriteError } from "./writeErrors";
import { notifyWorkspaceChanged } from "../workspace/changeEvents";
import { PopupMenu, type PopupMenuItem } from "../workspace/ProjectFiles";
import { refBadges as badgesOf } from "./logRows";
import "./git.css";
import "./messages";

/** ADR0453 §5.10: a Log tab (optionally preset to a path for file history). */
export type LogTabModel = {
  key: string;
  root: WorkspaceRoot;
  target: GitRepoTarget;
  repository: GitRepository;
  filter?: GitLogFilter;
};

const formatTime = (seconds: number) => new Date(seconds * 1000).toLocaleString(undefined, { year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" });

function Graph({ row }: { row: GraphRow }) {
  const width = laneX(Math.max(row.width, 1) - 1) + 8;
  return <svg className="git-log-graph" width={width} height={LOG_ROW_HEIGHT} aria-hidden="true">
    {row.edges.map((edge, index) => <path key={index} d={edgePath(edge)} className={`git-lane-${edge.color}`} />)}
    <circle cx={laneX(row.lane)} cy={LOG_ROW_HEIGHT / 2} r={3.5} className={`git-lane-${row.color} git-log-node`} />
  </svg>;
}

export default function LogView({ tab, onOpenDiff }: {
  tab: LogTabModel;
  onOpenDiff: (model: Omit<DiffTabModel, "key">) => void;
}) {
  const saved = recallLogTab(tab.key);
  const [draft, setDraft] = useState<GitLogFilter>(saved?.draft ?? tab.filter ?? {});
  const [filter, setFilter] = useState<GitLogFilter>(saved?.filter ?? tab.filter ?? {});
  const [commits, setCommits] = useState<GitLogCommit[]>([]);
  const [rows, setRows] = useState<GraphRow[]>([]);
  const [tips, setTips] = useState<string[] | null>(null);
  const [hasMore, setHasMore] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(saved?.selected ?? null);
  const keepSelection = useRef(saved?.selected ?? null);
  useEffect(() => { rememberLogTab(tab.key, { draft, filter, selected }); }, [draft, filter, selected, tab.key]);
  const [compare, setCompare] = useState<string | null>(null);
  const [detail, setDetail] = useState<GitCommitDetail | null>(null);
  const [scroll, setScroll] = useState({ top: 0, height: 0 });
  // ADR0453 §5.10: actions from a commit's context menu.
  const [menu, setMenu] = useState<{ commit: GitLogCommit; left: number; top: number; trigger: HTMLElement } | null>(null);
  const [prompt, setPrompt] = useState<{ kind: "branch" | "tag"; commit: GitLogCommit } | null>(null);
  const [promptName, setPromptName] = useState("");
  const [confirm, setConfirm] = useState<{ text: string; action: GitHistoryAction } | null>(null);
  const [writing, setWriting] = useState(false);
  const [outcome, setOutcome] = useState<{ text: string; output?: string; error: boolean } | null>(null);
  const list = useRef<HTMLDivElement>(null);
  const layout = useMemo(() => createLogLayout(), []);
  const generation = useRef(0);
  useEffect(() => () => layout.dispose(), [layout]);

  const load = async (more: boolean) => {
    if (loading && more) return;
    const current = more ? generation.current : ++generation.current;
    setLoading(true); setError(null);
    try {
      const page = await gitLog(tab.target, filter, more ? tips : null, more ? commits.length : 0);
      if (current !== generation.current) return;
      if (!more) layout.reset();
      const laid = await layout.append(page.commits);
      if (current !== generation.current) return;
      setCommits(existing => more ? [...existing, ...page.commits] : page.commits);
      setRows(existing => more ? [...existing, ...laid] : laid);
      setTips(page.tips); setHasMore(page.has_more);
      if (!more) {
        // Keep a remembered selection that is still listed; otherwise select the newest commit.
        const kept = keepSelection.current;
        keepSelection.current = null;
        setSelected(kept && page.commits.some(commit => commit.oid === kept) ? kept : page.commits[0]?.oid ?? null);
        setCompare(null);
      }
    } catch {
      if (current === generation.current) setError(t("暂时无法读取提交历史。请检查过滤条件后重试。"));
    } finally {
      if (current === generation.current) setLoading(false);
    }
  };
  useEffect(() => { void load(false); }, [filter]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!selected) { setDetail(null); return; }
    let alive = true;
    // Comparing: the newer commit (selected) against the other one.
    gitCommitDetail(tab.target, selected, compare ?? undefined).then(value => { if (alive) setDetail(value); }, () => { if (alive) setDetail(null); });
    return () => { alive = false; };
  }, [selected, compare]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    const node = list.current;
    if (!node) return;
    const measure = () => setScroll({ top: node.scrollTop, height: node.clientHeight });
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(node);
    return () => observer?.disconnect();
  }, []);
  const range = visibleRange(commits.length, LOG_ROW_HEIGHT, scroll.top, scroll.height || 600);
  useEffect(() => {
    if (hasMore && !loading && range.end >= commits.length - 20) void load(true);
  }, [range.end, hasMore, loading, commits.length]); // eslint-disable-line react-hooks/exhaustive-deps

  const writable = tab.repository.scope.kind === "inside";
  const run = async (work: () => Promise<GitWriteResult>) => {
    if (writing) return;
    setWriting(true); setOutcome(null);
    try {
      const result = await work();
      if (result.outcome === "failed") setOutcome({ text: t("Git 操作没有完成（可能有冲突），请在 Git 视图中查看。"), output: result.output, error: true });
      else if (result.outcome === "unknown") setOutcome({ text: t("操作结果未知，已重新读取状态；不会自动重试。"), error: true });
      else setOutcome({ text: t("已完成。"), ...(result.output.trim() ? { output: result.output } : {}), error: false });
    } catch (failure) {
      setOutcome({ text: gitWriteError(failure), error: true });
    } finally {
      setWriting(false);
      notifyWorkspaceChanged();
      void load(false);
    }
  };
  const history = (action: GitHistoryAction) => run(() => gitHistoryAction(tab.target, action));
  const branch = (action: GitBranchAction) => run(() => gitBranch(tab.target, action));
  /** A branch name on the commit is friendlier to merge or rebase onto than its hash. */
  const revisionOf = (commit: GitLogCommit) => badgesOf(commit.refs).find(badge => badge.kind === "branch" || badge.kind === "remote")?.label ?? commit.oid;
  const menuItems = (commit: GitLogCommit): PopupMenuItem[] => {
    const close = (work: () => void) => () => { setMenu(null); work(); };
    const short = commit.oid.slice(0, 7);
    return [
      { label: t("复制提交哈希"), onSelect: close(() => { void navigator.clipboard?.writeText(commit.oid); }) },
      ...(writable ? [
        "separator" as const,
        { label: t("检出此提交（分离 HEAD）"), disabled: writing, onSelect: close(() => void history({ kind: "checkout", oid: commit.oid })) },
        { label: t("从此提交新建分支…"), disabled: writing, onSelect: close(() => { setPrompt({ kind: "branch", commit }); setPromptName(""); }) },
        { label: t("在此提交新建标签…"), disabled: writing, onSelect: close(() => { setPrompt({ kind: "tag", commit }); setPromptName(""); }) },
        "separator" as const,
        { label: t("Cherry-pick 到当前分支"), disabled: writing, onSelect: close(() => void history({ kind: "cherry_pick", oid: commit.oid })) },
        { label: t("还原此提交（revert）"), disabled: writing, onSelect: close(() => void history({ kind: "revert", oid: commit.oid })) },
        { label: t("合并到当前分支"), disabled: writing, onSelect: close(() => void history({ kind: "merge", revision: revisionOf(commit) })) },
        { label: t("将当前分支变基到此"), disabled: writing, onSelect: close(() => setConfirm({ text: t("将当前分支变基到 {target}？会改写当前分支上尚未推送的提交。", { target: revisionOf(commit) }), action: { kind: "rebase", onto: revisionOf(commit) } })) },
        "separator" as const,
        { label: t("重置当前分支到此（保留改动并暂存）"), disabled: writing, onSelect: close(() => void history({ kind: "reset", oid: commit.oid, mode: "soft" })) },
        { label: t("重置当前分支到此（保留改动）"), disabled: writing, onSelect: close(() => void history({ kind: "reset", oid: commit.oid, mode: "mixed" })) },
        { label: t("重置当前分支到此（丢弃改动）"), danger: true, disabled: writing, onSelect: close(() => setConfirm({ text: t("将当前分支硬重置到 {oid}？未提交的改动会被丢弃，且无法撤销。", { oid: short }), action: { kind: "reset", oid: commit.oid, mode: "hard" } })) },
      ] : []),
    ];
  };
  const submitPrompt = () => {
    const name = promptName.trim();
    if (!prompt || !name) return;
    const commit = prompt.commit;
    setPrompt(null);
    void branch(prompt.kind === "branch" ? { kind: "create", name, start: commit.oid, checkout: true } : { kind: "create_tag", name, start: commit.oid, message: null });
  };
  const apply = () => setFilter(Object.fromEntries(Object.entries(draft).filter(([, value]) => typeof value === "boolean" ? value : typeof value === "string" && value.trim())) as GitLogFilter);
  const pick = (oid: string, event: { metaKey: boolean; ctrlKey: boolean }) => {
    if ((event.metaKey || event.ctrlKey) && selected && selected !== oid) setCompare(oid);
    else { setSelected(oid); setCompare(null); }
  };
  const openFile = (file: GitCommitDetail["files"][number]) => {
    if (!detail) return;
    onOpenDiff({ root: tab.root, target: tab.target, repository: tab.repository, path: file.path, ...(file.original_path ? { originalPath: file.original_path } : {}), mode: "head_worktree",
      commit: { oid: detail.oid, base: file.status === "A" ? null : detail.base } });
  };
  const field = (key: keyof GitLogFilter, label: string, placeholder: string) => <input aria-label={label} placeholder={placeholder} value={typeof draft[key] === "string" ? draft[key] as string : ""}
    onChange={event => setDraft(current => ({ ...current, [key]: event.target.value }))} onKeyDown={event => { if (event.key === "Enter") apply(); }} />;

  return <section className="git-log" aria-label={t("提交历史")}>
    <div className="git-log-toolbar" role="search">
      {field("revision", t("分支或提交"), t("全部分支"))}
      {field("text", t("提交信息包含"), t("提交信息"))}
      {field("author", t("作者"), t("作者"))}
      {field("path", t("路径"), t("路径"))}
      {field("since", t("起始日期"), "YYYY-MM-DD")}
      <button type="button" className="button subtle" onClick={apply}>{t("过滤")}</button>
      <button type="button" className="icon-button" aria-label={t("刷新")} title={t("刷新")} onClick={() => void load(false)}><Icon name="refresh" /></button>
    </div>
    {error ? <p className="field-hint git-hint git-error" role="alert">{error}</p> : null}
    {outcome ? <div className={`field-hint git-hint${outcome.error ? " git-error" : ""}`} role={outcome.error ? "alert" : "status"}>
      <p>{outcome.text}</p>{outcome.output ? <pre className="git-output">{outcome.output}</pre> : null}
    </div> : null}
    {prompt ? <form className="git-log-prompt" onSubmit={event => { event.preventDefault(); submitPrompt(); }}>
      <label>{prompt.kind === "branch" ? t("从 {oid} 新建分支并切换", { oid: prompt.commit.oid.slice(0, 7) }) : t("在 {oid} 新建标签", { oid: prompt.commit.oid.slice(0, 7) })}
        <input autoFocus value={promptName} maxLength={255} onChange={event => setPromptName(event.target.value)} /></label>
      <button type="submit" className="button primary" disabled={!promptName.trim() || writing}>{t("确定")}</button>
      <button type="button" className="button subtle" onClick={() => setPrompt(null)}>{t("取消")}</button>
    </form> : null}
    {confirm ? <div className="git-confirm" role="alertdialog" aria-label={t("确认操作")}>
      <p>{confirm.text}</p>
      <div className="git-confirm-actions">
        <button type="button" className="button subtle danger" onClick={() => { const action = confirm.action; setConfirm(null); void history(action); }}>{t("继续")}</button>
        <button type="button" className="button subtle" onClick={() => setConfirm(null)}>{t("取消")}</button>
      </div>
    </div> : null}
    {menu ? <PopupMenu label={t("提交操作")} anchor={menu} items={menuItems(menu.commit)} onClose={(restore = true) => { const trigger = menu.trigger; setMenu(null); if (restore) trigger.focus({ preventScroll: true }); }} /> : null}
    <div className="git-log-body">
      <div ref={list} className="git-log-list" role="listbox" aria-label={t("提交")} aria-busy={loading}
        onScroll={event => setScroll({ top: event.currentTarget.scrollTop, height: event.currentTarget.clientHeight })}>
        {!commits.length && !loading && !error ? <p className="field-hint git-hint">{t("没有符合条件的提交。")}</p> : null}
        <div className="git-log-spacer" style={{ height: commits.length * LOG_ROW_HEIGHT }}>
          {commits.slice(range.start, range.end).map((commit, offset) => {
            const index = range.start + offset;
            const row = rows[index];
            const chosen = commit.oid === selected || commit.oid === compare;
            return <div key={commit.oid} role="option" aria-selected={chosen} className={`git-log-row${chosen ? " selected" : ""}`} style={{ top: index * LOG_ROW_HEIGHT }}
              title={`${commit.oid}\n${commit.subject}`} onClick={event => pick(commit.oid, event)}
              onContextMenu={event => { event.preventDefault(); setSelected(commit.oid); setCompare(null); setMenu({ commit, left: event.clientX, top: event.clientY, trigger: event.currentTarget }); }}>
              {row ? <Graph row={row} /> : null}
              <span className="git-log-subject">
                {/* M11-T35: badges give way first, so a branch head never hides its message. */}
                {commit.refs.length ? <span className="git-log-refs" title={refBadges(commit.refs).map(badge => badge.label).join(", ")}>{refBadges(commit.refs).map(badge => <span key={badge.label} className={`git-ref git-ref-${badge.kind}`}>{badge.label}</span>)}</span> : null}
                <span className="git-log-text">{commit.subject}</span>
              </span>
              <span className="git-log-author">{commit.author}</span>
              <span className="git-log-time">{formatTime(commit.time)}</span>
              <span className="git-log-oid">{commit.oid.slice(0, 7)}</span>
            </div>;
          })}
        </div>
        {loading && commits.length ? <p className="field-hint git-hint">{t("正在读取…")}</p> : null}
      </div>
      <aside className="git-log-detail" aria-label={t("提交详情")}>
        {!detail ? <p className="field-hint git-hint">{t("选择一个提交查看详情；按住 ⌘/Ctrl 再选一个可比较两个提交。")}</p> : <>
          {compare ? <p className="git-banner">{t("比较 {from} → {to}", { from: compare.slice(0, 7), to: detail.oid.slice(0, 7) })}</p> : null}
          <pre className="git-log-message">{detail.message}</pre>
          <dl className="git-log-meta">
            <dt>{t("作者")}</dt><dd>{detail.author} &lt;{detail.email}&gt; · {formatTime(detail.author_time)}</dd>
            {detail.committer !== detail.author ? <><dt>{t("提交者")}</dt><dd>{detail.committer} · {formatTime(detail.committer_time)}</dd></> : null}
            <dt>{t("提交")}</dt><dd className="git-log-oid git-log-full-oid" title={detail.oid}>{detail.oid}</dd>
            {detail.parents.length ? <><dt>{t("父提交")}</dt><dd>{detail.parents.map(parent => <button key={parent} type="button" className="git-log-parent" onClick={() => { setSelected(parent); setCompare(null); }}>{parent.slice(0, 7)}</button>)}</dd></> : null}
          </dl>
          <h3>{t("{count} 个文件改动", { count: detail.files.length })}</h3>
          <ul className="git-log-files" aria-label={t("提交改动的文件")}>
            {detail.files.map(file => <li key={`${file.status}:${file.path}`}>
              <button type="button" className={`git-letter-${file.status}`} onClick={() => openFile(file)} title={file.original_path ? `${file.original_path} → ${file.path}` : file.path}>
                <span className="git-letter">{file.status}</span><span>{file.path}</span>
              </button>
            </li>)}
          </ul>
          {detail.truncated ? <p className="field-hint git-hint">{t("改动过多，只显示了一部分。")}</p> : null}
        </>}
      </aside>
    </div>
  </section>;
}
