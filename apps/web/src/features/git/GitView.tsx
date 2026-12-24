import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ViewHeader } from "../workbench/ViewHeader";
import { Icon } from "../../components/ui";
import { Splitter } from "../workbench/Splitter";
import { translate as t } from "../../i18n";
import { listWorkspaceRoots, workspaceErrorCode, WORKSPACE_POLL_MS, type WorkspaceRoot } from "../workspace/api";
import { onWorkspaceChanged } from "../workspace/changeEvents";
import { rootName } from "../workbench/QuickOpen";
import { gitBranch, gitIntegrate, gitCommit, gitDiscard, gitLog, gitMetaStamp, gitRemotes, gitRepos, gitStagePaths, gitStatus, gitUnstagePaths, repoKey, shortOid, type GitRepoTarget, type GitRepository, type GitStatus, type GitStatusEntry, type GitWriteResult, type GitRemoteFinished } from "./api";
import { gitWriteError } from "./writeErrors";
import { CommitBox } from "./CommitBox";
import { BranchPopup } from "./BranchPopup";
import { StashPanel } from "./StashPanel";
import { GitPromptDialog } from "./PromptDialog";
import { RemoteBar, type RemoteControl } from "./RemoteBar";
import { notifyWorkspaceChanged } from "../workspace/changeEvents";
import { changeRows, rootRelative, visibleRange, type ChangeRow, type ChangeSection } from "./changeList";
import { createRefreshScheduler } from "./refreshScheduler";
import { defaultDiffMode } from "./diffModes";
import type { DiffTabModel } from "./DiffView";
import type { LogTabModel } from "./LogView";
import type { MergeTabModel } from "./MergeEditor";
import "./git.css";
import "./messages";

/** One repository of one workspace root. */
type RepoChoice = { root: WorkspaceRoot; repository: GitRepository; target: GitRepoTarget };
type Discovery = { choices: RepoChoice[]; version: string | null; supported: boolean; failed: boolean };

const SELECTED_KEY = "vibe.git.selectedRepo.v1";
const ROW_HEIGHT = 24;
/** M11-T35 / ADR0471: the changed files keep at least this many rows visible however the commit area grows. */
const CHANGES_MIN_ROWS = 3;
/** ADR0471: height of the commit area below the splitter (px), shared by every repository. */
const LOWER_KEY = "vibe.git.lowerHeight.v1";
const LOWER_MIN = 120;
const LOWER_STEP = 16;

const storage = () => { try { return window.localStorage; } catch { return null; } };

async function discover(): Promise<Discovery> {
  const roots = (await listWorkspaceRoots()).roots.filter(root => root.available && !root.scratch);
  const results = await Promise.allSettled(roots.map(root => gitRepos(root.id)));
  const discovery: Discovery = { choices: [], version: null, supported: true, failed: false };
  results.forEach((result, index) => {
    if (result.status === "rejected") { discovery.failed = true; return; }
    discovery.version = result.value.git_version;
    discovery.supported = result.value.supported;
    for (const repository of result.value.repositories) discovery.choices.push({ root: roots[index], repository, target: { root_id: roots[index].id, repo: repository.repo } });
  });
  return discovery;
}

function choiceLabel(choice: RepoChoice, multipleRoots: boolean) {
  const name = choice.repository.repo ? choice.repository.name : rootName(choice.root);
  return multipleRoots && choice.repository.repo ? `${rootName(choice.root)} / ${choice.repository.repo}` : name;
}

function sectionTitle(section: ChangeSection) {
  return section === "conflicts" ? t("冲突") : section === "untracked" ? t("未跟踪的文件") : t("改动");
}

function WriteMessage({ message }: { message: { text: string; output?: string } }) {
  return <div className="field-hint git-hint git-error" role="alert">
    <p>{message.text}</p>
    {message.output ? <pre className="git-output">{message.output}</pre> : null}
  </div>;
}

/** ADR0469: `showUpstream` is off when the remote buttons beside it already carry the counts. */
function HeadLine({ status, showUpstream, onOpen }: { status: GitStatus; showUpstream: boolean; onOpen?: () => void }) {
  const head = status.head;
  const name = head.kind === "branch" ? head.name : head.kind === "unborn" ? t("{name}（尚无提交）", { name: head.name || "HEAD" }) : t("分离的 HEAD {oid}", { oid: shortOid(head.oid) });
  // ADR0476: no branch icon — the Git tab already shows one and the row needs the room.
  return <div className="git-head" title={head.kind === "branch" ? `${head.name} ${head.oid}` : name}>
    {onOpen ? <button type="button" className="git-head-name git-head-button" aria-haspopup="dialog" aria-label={t("分支：{name}", { name })} onClick={onOpen}><span>{name}</span><Icon name="chevron" /></button> : <span className="git-head-name">{name}</span>}
    {showUpstream && status.upstream ? <span className="git-upstream" title={t("与 {upstream} 相比：领先 {ahead}，落后 {behind}", { upstream: status.upstream.name, ahead: status.upstream.ahead, behind: status.upstream.behind })}>
      {status.upstream.ahead ? <span>↑{status.upstream.ahead}</span> : null}{status.upstream.behind ? <span>↓{status.upstream.behind}</span> : null}
    </span> : null}
  </div>;
}

/** ADR0469: a clean repository shows its latest commit instead of an empty commit box. */
function CleanLine({ target, head }: { target: GitRepoTarget; head: GitStatus["head"] }) {
  const oid = head.kind === "unborn" ? null : head.oid;
  const [last, setLast] = useState<{ oid: string; subject: string } | null>(null);
  useEffect(() => {
    setLast(null);
    if (!oid) return;
    let alive = true;
    gitLog(target, {}, null, 0, 1).then(page => { const commit = page.commits[0]; if (alive && commit) setLast({ oid: commit.oid, subject: commit.subject }); }, () => {});
    return () => { alive = false; };
  }, [target.root_id, target.repo, oid]); // eslint-disable-line react-hooks/exhaustive-deps
  return <p className="git-clean" role="status">
    <Icon name="check" /><span>{t("没有改动")}</span>{last ? <span aria-hidden="true">·</span> : null}
    {last ? <span className="git-clean-last" title={`${last.oid}\n${last.subject}`}><code>{shortOid(last.oid)}</code> {last.subject}</span> : null}
  </p>;
}

function operationText(operation: NonNullable<GitStatus["operation"]>) {
  switch (operation) {
    case "merge": return t("正在合并，解决冲突后提交以完成合并。");
    case "rebase": return t("正在变基，解决冲突后继续变基。");
    case "cherry_pick": return t("正在拣选提交（cherry-pick）。");
    case "revert": return t("正在还原提交（revert）。");
    default: return t("正在二分查找（bisect）。");
  }
}

/** ADR0453 §7: the Git view of the left pane. Loaded on demand so it adds nothing to startup. */
export default function GitView({ online, onOpenFile, onOpenDiff, onOpenLog, onOpenMerge }: {
  online: boolean;
  onOpenFile: (root: WorkspaceRoot, relative: string) => void;
  /** ADR0453 §4: opens the diff of a changed file in the editor area. */
  onOpenDiff: (model: Omit<DiffTabModel, "key">) => void;
  /** ADR0453 §5.10: opens the commit history of a repository in the editor area. */
  onOpenLog?: (model: Omit<LogTabModel, "key">) => void;
  /** ADR0454: opens the three-way merge of a conflicted file. */
  onOpenMerge?: (model: Omit<MergeTabModel, "key">) => void;
}) {
  const [discovery, setDiscovery] = useState<Discovery | null>(null);
  const [selected, setSelected] = useState<string | null>(() => storage()?.getItem(SELECTED_KEY) ?? null);
  const [status, setStatus] = useState<GitStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(new Set());
  const [lowerHeight, setLowerHeight] = useState<number | null>(() => { const value = Number(storage()?.getItem(LOWER_KEY)); return Number.isFinite(value) && value >= LOWER_MIN ? value : null; });
  const lowerRef = useRef<HTMLDivElement>(null);
  const viewRef = useRef<HTMLDivElement>(null);
  const lowerAtDrag = useRef(0);
  const [scroll, setScroll] = useState({ top: 0, height: 0 });
  // ADR0453/ADR0455: one write at a time from this view; output is shown, never stored.
  const [writing, setWriting] = useState(false);
  const [writeMessage, setWriteMessage] = useState<{ text: string; output?: string; nearCommit?: boolean } | null>(null);
  /** M11-T35: a commit's result (hook output) is shown beside the commit box, not at the top. */
  const commitWrite = useRef(false);
  const [rollback, setRollback] = useState<GitStatusEntry | null>(null);
  const [branches, setBranches] = useState(false);
  const list = useRef<HTMLDivElement>(null);
  const schedulerRef = useRef<ReturnType<typeof createRefreshScheduler> | null>(null);

  const reload = useCallback(async () => {
    if (!online) return;
    try { setDiscovery(await discover()); } catch { setDiscovery({ choices: [], version: null, supported: true, failed: true }); }
  }, [online]);
  useEffect(() => { void reload(); }, [reload]);

  const choices = discovery?.choices ?? [];
  const choice = choices.find(row => repoKey(row.target) === selected) ?? choices[0] ?? null;
  const target = choice?.target ?? null;
  const key = target ? repoKey(target) : null;
  const multipleRoots = new Set(choices.map(row => row.root.id)).size > 1;

  // Refresh pipeline for the selected repository (ADR0453 §5).
  const latestTarget = useRef(target);
  latestTarget.current = target;
  useEffect(() => {
    if (!online || !target) { setStatus(null); return; }
    let alive = true;
    const current = target;
    setStatus(null); setError(null);
    const scheduler = createRefreshScheduler({
      run: async () => {
        setBusy(true);
        try {
          const next = await gitStatus(current);
          if (!alive) return;
          setStatus(next); setError(null);
        } catch (failure) {
          if (!alive) return;
          const code = workspaceErrorCode(failure);
          setError(code === "not_found" ? t("这个文件夹已不是 Git 仓库。") : code === "outcome_unknown" ? t("读取 Git 状态超时，请稍后重试。") : t("暂时无法读取 Git 状态。"));
          throw failure;
        } finally { if (alive) setBusy(false); }
      },
    });
    schedulerRef.current = scheduler;
    void scheduler.now();
    // Cheap metadata markers instead of polling `git status`.
    let stamp: string | null = null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = async () => {
      if (!document.hidden) {
        try {
          const next = (await gitMetaStamp(current)).stamp;
          if (alive && stamp !== null && next !== stamp) scheduler.trigger();
          stamp = next;
        } catch { /* the next check retries */ }
      }
      if (alive) timer = setTimeout(() => void tick(), WORKSPACE_POLL_MS);
    };
    void tick();
    const stopChanges = onWorkspaceChanged(() => scheduler.trigger());
    const focus = () => scheduler.trigger();
    const visibility = () => { if (!document.hidden) scheduler.trigger(); };
    window.addEventListener("focus", focus);
    document.addEventListener("visibilitychange", visibility);
    return () => {
      alive = false; scheduler.dispose(); clearTimeout(timer); stopChanges();
      if (schedulerRef.current === scheduler) schedulerRef.current = null;
      window.removeEventListener("focus", focus);
      document.removeEventListener("visibilitychange", visibility);
    };
    // `target` is identified by `key`.
  }, [online, key]); // eslint-disable-line react-hooks/exhaustive-deps


  const rows = useMemo<ChangeRow[]>(() => status ? changeRows(status.entries, collapsed) : [], [status, collapsed]);
  useEffect(() => {
    const node = list.current;
    if (!node) return;
    const measure = () => setScroll({ top: node.scrollTop, height: node.clientHeight });
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(node);
    return () => observer?.disconnect();
  }, [status !== null]); // eslint-disable-line react-hooks/exhaustive-deps
  const range = visibleRange(rows.length, ROW_HEIGHT, scroll.top, scroll.height || 600);

  const manualRefresh = async () => {
    await Promise.all([reload(), schedulerRef.current?.now(), writable && remotes?.length ? remoteControl.current?.fetchAll() : undefined]);
  };
  const select = (value: string) => { setSelected(value); storage()?.setItem(SELECTED_KEY, value); };
  const toggleCollapsed = (key: string) => setCollapsed(current => {
    const next = new Set(current);
    if (next.has(key)) next.delete(key); else next.add(key);
    return next;
  });
  useEffect(() => { setCollapsed(new Set()); }, [key]);
  // ADR0471: the splitter sets the commit area's height; CSS keeps room for the list.
  const lowerMax = () => Math.max(LOWER_MIN, (viewRef.current?.clientHeight ?? 600) - (list.current?.offsetTop ?? 120) - CHANGES_MIN_ROWS * ROW_HEIGHT);
  const clampLower = (value: number) => Math.round(Math.min(lowerMax(), Math.max(LOWER_MIN, value)));
  const saveLower = () => setLowerHeight(current => { if (current !== null) storage()?.setItem(LOWER_KEY, String(current)); return current; });
  const openRowFile = (row: Extract<ChangeRow, { kind: "file" }>) => {
    if (!choice || row.entry.worktree === "deleted" || row.entry.conflict === "both_deleted" || row.entry.conflict === "deleted_by_us") return;
    const relative = rootRelative(choice.repository.repo, choice.repository.scope, row.entry.path);
    if (relative !== null) onOpenFile(choice.root, relative);
  };
  /** A click shows the change; conflicts open the file itself (the merge editor comes later). */
  const openRow = (row: Extract<ChangeRow, { kind: "file" }>) => {
    if (!choice) return;
    if (row.entry.conflict && onOpenMerge && choice.repository.scope.kind === "inside") { onOpenMerge({ root: choice.root, target: choice.target, repository: choice.repository, path: row.entry.path }); return; }
    if (row.entry.conflict || row.entry.submodule) { openRowFile(row); return; }
    onOpenDiff({ root: choice.root, target: choice.target, repository: choice.repository, path: row.entry.path, ...(row.entry.original_path ? { originalPath: row.entry.original_path } : {}), mode: defaultDiffMode(row.entry) });
  };
  const writable = choice?.repository.scope.kind === "inside";
  // ADR0470: remote names, re-read with every status, decide the remote row and "commit and push".
  const [remotes, setRemotes] = useState<string[] | null>(null);
  const remoteControl = useRef<RemoteControl | null>(null);
  const [remoteForms, setRemoteForms] = useState<HTMLDivElement | null>(null);
  useEffect(() => { setRemotes(null); }, [key]);
  useEffect(() => {
    if (!target || !status || !writable) return;
    let alive = true;
    gitRemotes(target).then(result => { if (alive) setRemotes(result.names); }, () => { if (alive) setRemotes(current => current ?? []); });
    return () => { alive = false; };
  }, [key, status, writable]); // eslint-disable-line react-hooks/exhaustive-deps
  /** Runs one write, then refreshes status (and the log) whatever the outcome. True on success. */
  const write = async (work: () => Promise<GitWriteResult>): Promise<boolean> => {
    const nearCommit = commitWrite.current;
    commitWrite.current = false;
    if (writing) return false;
    setWriting(true); setWriteMessage(null);
    let succeeded = false;
    try {
      const result = await work();
      succeeded = result.outcome === "succeeded";
      if (result.outcome === "failed") setWriteMessage({ text: t("Git 操作失败。"), output: result.output, nearCommit });
      else if (result.output.trim()) setWriteMessage({ text: t("操作已完成，但有提示："), output: result.output, nearCommit });
      else if (result.outcome === "unknown") setWriteMessage({ text: t("操作结果未知，已重新读取状态；不会自动重试。"), nearCommit });
    } catch (failure) {
      setWriteMessage({ text: gitWriteError(failure), nearCommit });
    } finally {
      setWriting(false);
      notifyWorkspaceChanged();
      await schedulerRef.current?.now();
    }
    return succeeded;
  };
  /** M11-T23: a fetch, pull or push ended in the Service; refresh and show what Git said. */
  const remoteFinished = (finished: GitRemoteFinished) => {
    const result = finished.result;
    if (finished.error) setWriteMessage({ text: t("网络操作没有执行：{error}", { error: finished.error }) });
    else if (finished.cancelled) setWriteMessage({ text: t("已取消；远端和本地的结果未知，已重新读取状态。") });
    else if (result?.outcome === "failed") setWriteMessage({ text: t("Git 操作失败。"), output: result.output });
    else if (result?.outcome === "unknown") setWriteMessage({ text: t("操作结果未知，已重新读取状态；不会自动重试。") });
    else setWriteMessage(null);
    notifyWorkspaceChanged();
    void schedulerRef.current?.now();
  };
  /** ADR0471: the splitter shows while both the file list and the commit box do. */
  const split = Boolean(writable && status?.entries.length && rows.length);
  const stagedCount = (status?.entries ?? []).filter(entry => !entry.conflict && entry.index !== "unmodified").length;
  const entryPaths = (entry: GitStatusEntry) => entry.original_path ? [entry.path, entry.original_path] : [entry.path];
  const stageable = (entry: GitStatusEntry) => writable && !entry.conflict && !entry.submodule;
  const toggleStage = (row: Extract<ChangeRow, { kind: "file" }>) => {
    if (!target || !stageable(row.entry)) return;
    const paths = entryPaths(row.entry);
    void write(() => row.stage === "unstaged" ? gitStagePaths(target, paths) : gitUnstagePaths(target, paths));
  };
  /** Stageable entries of a section. */
  const groupEntries = (section: ChangeSection) => (status?.entries ?? []).filter(entry => (entry.conflict ? "conflicts" : entry.worktree === "untracked" ? "untracked" : "changes") === section && stageable(entry));
  const groupStage = (section: ChangeSection) => {
    const entries = groupEntries(section);
    const staged = entries.filter(entry => entry.index !== "unmodified" && entry.worktree === "unmodified").length;
    return { entries, all: entries.length > 0 && staged === entries.length, some: entries.some(entry => entry.index !== "unmodified") };
  };
  const toggleGroupStage = (section: ChangeSection) => {
    const { entries, all } = groupStage(section);
    if (!target || !entries.length) return;
    const paths = entries.flatMap(entryPaths);
    void write(() => all ? gitUnstagePaths(target, paths) : gitStagePaths(target, paths));
  };
  const confirmRollback = () => {
    const entry = rollback;
    setRollback(null);
    if (target && entry) void write(() => gitDiscard(target, entryPaths(entry)));
  };
  const message = !online ? t("连接本机服务后显示 Git 状态。")
    : !discovery ? t("正在查找 Git 仓库…")
    : discovery.version === null && !discovery.failed ? t("未找到 Git。请安装 Git 后重试。")
    : !choices.length ? (discovery.failed ? t("暂时无法读取工作空间中的 Git 仓库。") : t("工作空间中没有 Git 仓库。添加包含 Git 仓库的文件夹后显示。"))
    : null;

  // ADR0476: refresh also fetches every remote when there is one (it replaces the fetch button).
  const fetches = Boolean(writable && remotes?.length);
  const headTools = <>
    {onOpenLog && choice ? <button type="button" className="icon-button" aria-label={t("提交历史")} title={t("提交历史")} onClick={() => onOpenLog({ root: choice.root, target: choice.target, repository: choice.repository })}><Icon name="list" /></button> : null}
    <button type="button" className="icon-button" aria-label={t("刷新 Git 状态")} title={fetches ? t("刷新（同时获取远端）") : t("刷新 Git 状态")} disabled={!online} onClick={() => void manualRefresh()}><Icon name="refresh" /></button>
  </>;
  return <>
    {/* ADR0476: the view's own row is the branch row — repository/branch on the left; pull/push,
        history and refresh on the right, wrapping as a group; forms and popups open below it. */}
    {choice ? <div className="git-head-wrap">
      <div className="git-head-row">
        {/* ADR0470: the current name sizes the picker; the native select lies transparently on top. */}
        {choices.length > 1 ? <span className="git-repo-pick" title={choiceLabel(choice, multipleRoots)}>
          <span className="git-repo-name">{choiceLabel(choice, multipleRoots)}</span><Icon name="chevron" />
          <select aria-label={t("Git 仓库")} value={key ?? ""} onChange={event => select(event.target.value)}>
            {choices.map(row => <option key={repoKey(row.target)} value={repoKey(row.target)}>{choiceLabel(row, multipleRoots)}</option>)}
          </select>
        </span> : null}
        {status ? <HeadLine status={status} showUpstream={!writable} onOpen={writable ? () => setBranches(open => !open) : undefined} /> : null}
        {writable && status && remotes && !remotes.length ? <span className="git-remote-none" title={t("用 git remote add 添加远端后可拉取和推送。")}>{t("未配置远端")}</span> : null}
        {/* Pull/push, history and refresh stay together: on the names' line, or wrapped as one group. */}
        <span className="git-head-actions">
          {writable && target && key && status && remotes?.length ? <RemoteBar target={target} repoKey={key} status={status} remotes={remotes} disabled={writing} controlRef={remoteControl}
            formsSlot={remoteForms} onError={text => setWriteMessage({ text })} onFinished={remoteFinished} /> : null}
          <span className="git-head-tools workspace-roots-actions">{headTools}</span>
        </span>
      </div>
      <div ref={setRemoteForms} className="git-remote-forms" />
      {/* M11-T35: the branch popup floats over the list instead of pushing it down. */}
      {branches && target && writable && status ? <BranchPopup target={target} busy={writing} onClose={() => setBranches(false)}
        onAction={action => write(() => gitBranch(target, action))} /> : null}
    </div> : <ViewHeader title={t("Git")}>{headTools}</ViewHeader>}
    <div ref={viewRef} className="workbench-side-content git-view" aria-busy={busy}>
      {message ? <p className="field-hint git-hint" role="status">{message}</p> : null}
      {discovery && !discovery.supported && discovery.version ? <p className="field-hint git-hint git-warning">{t("Git 版本 {version} 过低，部分功能不可用；需要 2.38 或更高版本。", { version: discovery.version })}</p> : null}
      <div className="git-notices">
      {choice?.repository.scope.kind === "contains_root" ? <p className="field-hint git-hint">{t("这个工作空间文件夹只是仓库的一部分：只显示其中的改动，提交、切换分支等操作不可用。")}</p> : null}
      {status?.operation ? <div className="git-banner" role="status">
        <p>{operationText(status.operation)}</p>
        {writable && target && status.operation !== "bisect" ? <div className="git-confirm-actions">
          <button type="button" className="button subtle" disabled={writing || status.entries.some(entry => entry.conflict)} title={status.entries.some(entry => entry.conflict) ? t("先解决全部冲突") : undefined}
            onClick={() => void write(() => gitIntegrate(target, { kind: "continue" }))}>{t("继续")}</button>
          {status.operation === "rebase" || status.operation === "cherry_pick" ? <button type="button" className="button subtle" disabled={writing} onClick={() => void write(() => gitIntegrate(target, { kind: "skip" }))}>{t("跳过此提交")}</button> : null}
          <button type="button" className="button subtle danger" disabled={writing} onClick={() => void write(() => gitIntegrate(target, { kind: "abort" }))}>{t("中止")}</button>
        </div> : null}
      </div> : null}
      {status?.filter_uncertain ? <p className="field-hint git-hint">{t("这个仓库使用了 Git filter（如 LFS），自动刷新时列出的改动可能不准确。")}</p> : null}
      {error ? <p className="field-hint git-hint git-error" role="alert">{error}</p> : null}
      {rollback ? <div className="git-confirm" role="alertdialog" aria-label={t("确认回滚")}>
        <p>{rollback.worktree === "untracked" || rollback.index === "added"
          ? t("将「{path}」移到回收站？", { path: rollback.path })
          : t("将「{path}」恢复到 HEAD？已暂存和未暂存的修改都会丢弃，且无法撤销。", { path: rollback.path })}</p>
        <div className="git-confirm-actions">
          <button type="button" className="button subtle danger" onClick={confirmRollback}>{t("回滚")}</button>
          <button type="button" className="button subtle" onClick={() => setRollback(null)}>{t("取消")}</button>
        </div>
      </div> : null}
      {writeMessage && !writeMessage.nearCommit ? <WriteMessage message={writeMessage} /> : null}
      {target && status && !status.entries.length ? <CleanLine target={target} head={status.head} /> : null}
      {status?.truncated ? <p className="field-hint git-hint">{t("改动过多，只显示了一部分。")}</p> : null}
      </div>
      {choice && status && rows.length ? <div ref={list} className="git-changes" role="tree" aria-label={t("改动的文件")} style={{ minHeight: Math.min(rows.length, CHANGES_MIN_ROWS) * ROW_HEIGHT }}
        onScroll={event => setScroll({ top: event.currentTarget.scrollTop, height: event.currentTarget.clientHeight })}>
        <div className="git-changes-spacer" style={{ height: rows.length * ROW_HEIGHT }}>
          {rows.slice(range.start, range.end).map((row, offset) => {
            const top = (range.start + offset) * ROW_HEIGHT;
            if (row.kind === "section") {
              const stage = groupStage(row.section);
              return <div key={`#${row.section}`} role="treeitem" aria-level={1} aria-expanded={!row.collapsed} className="git-section git-section-row" style={{ top }}>
                {writable && row.section !== "conflicts" ? <input type="checkbox" className="git-stage" aria-label={stage.all ? t("全部取消暂存：{section}", { section: sectionTitle(row.section) }) : t("全部暂存：{section}", { section: sectionTitle(row.section) })}
                  checked={stage.all} disabled={writing || !stage.entries.length} onChange={() => toggleGroupStage(row.section)}
                  ref={node => { if (node) node.indeterminate = !stage.all && stage.some; }} /> : null}
                <button type="button" className="git-section-toggle" aria-label={sectionTitle(row.section)} onClick={() => toggleCollapsed(row.section)}>
                  <span className="project-file-disclosure" aria-hidden="true"><Icon name="chevron" /></span>
                  <span>{sectionTitle(row.section)}</span><span className="git-count">{row.count}</span>
                </button>
              </div>;
            }
            const label = row.entry.original_path ? `${row.entry.original_path} → ${row.entry.path}` : row.entry.path;
            return <div key={`${row.section}:${row.entry.path}`} role="treeitem" aria-level={2} className={`git-file git-letter-${row.letter === "!" ? "conflict" : row.letter}`} style={{ top }} title={label}>
              <input type="checkbox" className="git-stage" aria-label={t("暂存 {path}", { path: row.entry.path })} checked={row.stage === "staged"} disabled={writing || !stageable(row.entry)}
                ref={node => { if (node) node.indeterminate = row.stage === "partial"; }} onChange={() => toggleStage(row)} />
              <button type="button" className="git-file-open" onClick={() => openRow(row)}>
                <span className="git-file-name">{row.name}</span>
                {row.folder ? <span className="git-file-folder">{row.folder}</span> : null}
              </button>
              {row.entry.conflict && writable && target ? <span className="git-conflict-actions">
                <button type="button" className="button subtle" disabled={writing} aria-label={t("取当前")} title={t("用当前分支的版本解决")} onClick={() => void write(() => gitIntegrate(target, { kind: "take_ours", paths: [row.entry.path] }))}>{t("当前")}</button>
                <button type="button" className="button subtle" disabled={writing} aria-label={t("取传入")} title={t("用传入的版本解决")} onClick={() => void write(() => gitIntegrate(target, { kind: "take_theirs", paths: [row.entry.path] }))}>{t("传入")}</button>
                <button type="button" className="button subtle" disabled={writing} aria-label={t("已解决")} title={t("已在编辑器中解决：暂存当前内容")} onClick={() => void write(() => gitIntegrate(target, { kind: "mark_resolved", paths: [row.entry.path] }))}><Icon name="check" /></button>
              </span> : null}
              {stageable(row.entry) ? <button type="button" className="icon-button git-file-action" aria-label={t("回滚 {path}", { path: row.entry.path })} title={t("回滚改动")} disabled={writing} onClick={() => setRollback(row.entry)}><Icon name="broom" /></button> : null}
              {onOpenLog && choice && !row.entry.conflict && row.entry.worktree !== "untracked" && row.entry.index !== "added" ? <button type="button" className="icon-button git-file-action" aria-label={t("文件历史 {path}", { path: row.entry.path })} title={t("文件历史")}
                onClick={() => onOpenLog({ root: choice.root, target: choice.target, repository: choice.repository, filter: { path: row.entry.path, follow: true } })}><Icon name="list" /></button> : null}
              {/* M11-T35: a conflict row opens the merge tab itself; its room goes to the file name. */}
              {!row.entry.conflict ? <button type="button" className="icon-button git-file-action" aria-label={t("打开文件 {path}", { path: row.entry.path })} title={t("打开文件")} onClick={() => openRowFile(row)}><Icon name="file" /></button> : null}
              <span className="git-letter" aria-hidden="true">{row.letter}</span>
            </div>;
          })}
        </div>
      </div> : null}
      {/* ADR0471: a draggable splitter separates the files from the commit area. */}
      {split ? <Splitter orientation="horizontal" className="workbench-center-splitter git-split" label={t("调整提交区高度")}
        value={lowerHeight ?? lowerRef.current?.offsetHeight ?? LOWER_MIN} min={LOWER_MIN} max={lowerMax()}
        onDragStart={() => { lowerAtDrag.current = lowerRef.current?.offsetHeight ?? LOWER_MIN; }}
        onChange={delta => setLowerHeight(clampLower(lowerAtDrag.current - delta))}
        onStep={direction => setLowerHeight(current => clampLower((current ?? lowerRef.current?.offsetHeight ?? LOWER_MIN) - direction * LOWER_STEP))}
        onCommit={saveLower} /> : null}
      {/* M11-T35: everything below the list scrolls on its own, so expanding a section never
          squeezes the changed files. */}
      <div ref={lowerRef} className={`git-lower${split ? " git-lower-split" : ""}`} style={split && lowerHeight !== null ? { height: lowerHeight } : undefined}>
      {writeMessage?.nearCommit ? <WriteMessage message={writeMessage} /> : null}
      {writable && target && key && status && status.entries.length ? <CommitBox repoKey={key} staged={stagedCount} busy={writing}
        canPush={Boolean(remotes?.length) && status.head.kind === "branch"}
        onCommit={async (message, push) => {
          commitWrite.current = true;
          const committed = await write(() => gitCommit(target, message));
          if (committed && push) await remoteControl.current?.pushDefault();
          return committed;
        }} /> : null}
      {writable && target && status ? <StashPanel target={target} busy={writing} hasChanges={status.entries.length > 0} refreshToken={status} onWrite={write} /> : null}
      </div>
      {target && key ? <GitPromptDialog target={target} repoKey={key} /> : null}
    </div>
  </>;
}
