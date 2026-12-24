import { useEffect, useRef, useState, type MutableRefObject } from "react";
import { createPortal } from "react-dom";
import { translate as t } from "../../i18n";
import { workspaceErrorCode } from "../workspace/api";
import { gitRemoteCancel, gitRemoteStart, gitRemoteStatus, type GitRemoteAction, type GitRemoteFinished, type GitRemoteRunning, type GitRepoTarget, type GitStatus } from "./api";
import { beginGitNetwork } from "./gitPrompt";
import { defaultPush, latestProgress, parseProgress, type ProgressPhase, type PushPlan } from "./remotePlan";

const PHASE_LABEL: Record<ProgressPhase, () => string> = {
  "Enumerating objects": () => t("正在枚举对象"),
  "Counting objects": () => t("正在统计对象"),
  "Compressing objects": () => t("正在压缩对象"),
  "Writing objects": () => t("正在上传对象"),
  "Receiving objects": () => t("正在接收对象"),
  "Resolving deltas": () => t("正在处理差异"),
  "Updating files": () => t("正在更新文件"),
  "Checking out files": () => t("正在检出文件"),
};
import { gitWriteError } from "./writeErrors";

const POLL_MS = 500;

type Panel = "pull" | "push" | null;

/** ADR0470 §3: lets "commit and push" start the same push the push form would by default.
 *  ADR0476: `fetchAll` is the Git view's refresh fetching every remote (skipped while one runs). */
export type RemoteControl = { pushDefault: () => Promise<void>; fetchAll: () => Promise<void> };

/** M11-T23 / ADR0457: fetch, pull and push for the selected repository, with live progress,
 *  cancellation and Git's questions (T22). Nothing runs unless the user asks (ADR0467: no
 *  auto-fetch). ADR0470/ADR0476: labelled pull and push buttons sit on the branch row (this
 *  component's box is `display: contents` there); fetching is the view's refresh; the forms
 *  open below the row. Shown only when the repository has a remote (read by the Git view). */
export function RemoteBar({ target, repoKey, status, remotes, disabled, controlRef, formsSlot, onFinished, onError }: {
  target: GitRepoTarget;
  repoKey: string;
  status: GitStatus;
  /** Configured remote names; never empty (the Git view shows "no remote" instead). */
  remotes: string[];
  disabled: boolean;
  controlRef?: MutableRefObject<RemoteControl | null>;
  /** ADR0476: where the pull/push forms open (below the branch row); inline when absent. */
  formsSlot?: HTMLElement | null;
  onFinished: (finished: GitRemoteFinished) => void;
  onError: (message: string) => void;
}) {
  const [opId, setOpId] = useState<string | null>(null);
  const [running, setRunning] = useState<GitRemoteRunning | null>(null);
  const [panel, setPanel] = useState<Panel>(null);
  const [pullMode, setPullMode] = useState<"config" | "rebase" | "merge">("config");
  const [autostash, setAutostash] = useState(false);
  const [push, setPush] = useState<PushPlan | null>(null);
  const [force, setForce] = useState(false);
  const [confirmForce, setConfirmForce] = useState(false);
  const finishedRef = useRef(onFinished);
  finishedRef.current = onFinished;

  // Re-attach to an operation still running in the Service (one status read per repository).
  useEffect(() => {
    setOpId(null); setRunning(null); setPanel(null);
    let alive = true;
    gitRemoteStatus(target).then(result => { if (alive && result.running) { setRunning(result.running); setOpId(result.running.op_id); } }, () => {});
    return () => { alive = false; };
  }, [repoKey]); // eslint-disable-line react-hooks/exhaustive-deps

  // While an operation runs: poll its progress and let Git's questions through (T22).
  useEffect(() => {
    if (!opId) return;
    const end = beginGitNetwork(repoKey);
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        const result = await gitRemoteStatus(target);
        if (!alive) return;
        if (result.running?.op_id === opId) setRunning(result.running);
        else {
          setRunning(null); setOpId(null);
          if (result.finished?.op_id === opId) finishedRef.current(result.finished);
          return;
        }
      } catch { /* the next poll retries */ }
      if (alive) timer = setTimeout(() => void poll(), POLL_MS);
    };
    timer = setTimeout(() => void poll(), POLL_MS);
    return () => { alive = false; clearTimeout(timer); end(); };
  }, [opId, repoKey]); // eslint-disable-line react-hooks/exhaustive-deps

  const start = async (action: GitRemoteAction) => {
    setPanel(null); setConfirmForce(false);
    try {
      const started = await gitRemoteStart(target, action);
      setRunning({ op_id: started.op_id, command: "", progress: [] });
      setOpId(started.op_id);
    } catch (failure) {
      onError(workspaceErrorCode(failure) === "conflict" ? t("另一个网络操作正在进行。") : gitWriteError(failure));
    }
  };


  const open = (next: Panel) => {
    setConfirmForce(false);
    setPanel(current => current === next ? null : next);
    if (next !== "push" || panel === "push") return;
    setForce(false);
    setPush(defaultPush(status, remotes));
  };

  const busy = disabled || opId !== null;
  // Never forced; a running network operation makes the Service refuse and the user is told.
  if (controlRef) controlRef.current = {
    pushDefault: async () => {
      const plan = defaultPush(status, remotes);
      if (!plan) return;
      await start({ kind: "push", remote: plan.remote, branch: plan.branch, remote_branch: plan.remoteBranch, set_upstream: plan.setUpstream, force_with_lease: false });
    },
    fetchAll: async () => {
      if (opId !== null || disabled) return;
      await start({ kind: "fetch", remote: null, prune: true });
    },
  };
  const upstream = status.upstream;
  const branch = status.head.kind === "branch";
  if (running) {
    const line = latestProgress(running.progress);
    const { phase, percent } = parseProgress(line);
    const label = phase ? `${PHASE_LABEL[phase]()}${percent !== null ? ` ${percent}%` : "…"}` : line || t("正在连接远端…");
    return <div className="git-remote-bar git-remote-running" role="status" aria-live="polite">
      <span className="git-remote-progress-box" title={line ? `${line}\n${running.command}` : running.command}>
        <span className="git-remote-progress">{label}</span>
        {percent !== null ? <progress className="git-remote-meter" max={100} value={percent} aria-hidden="true" /> : null}
      </span>
      <button type="button" className="button subtle" onClick={() => { void gitRemoteCancel(target, running.op_id).catch(() => {}); }}>{t("取消")}</button>
    </div>;
  }
  // ADR0476: on the branch row the words carry the meaning; the arrows no longer fit.
  const button = (kind: Exclude<Panel, null>, label: string, count: number, disabledReason: string | null) =>
    <button type="button" className="git-remote-button" aria-expanded={panel === kind} aria-label={count ? `${label} ${kind === "push" ? "↑" : "↓"}${count}` : label}
      title={disabledReason ?? (count ? `${label}（${kind === "push" ? t("领先 {count}", { count }) : t("落后 {count}", { count })}）` : label)}
      disabled={busy || disabledReason !== null} onClick={() => open(kind)}>
      <span>{label}</span>{count ? <span className="git-remote-count">{count}</span> : null}
    </button>;
  const bar = <div className="git-remote-bar" role="toolbar" aria-label={t("远端操作")}>
    {button("pull", t("拉取"), upstream?.behind ?? 0, !upstream || !branch ? t("当前分支没有上游") : null)}
    {button("push", t("推送"), upstream?.ahead ?? 0, !branch ? t("分离的 HEAD 不能推送") : null)}
  </div>;
  const forms = <>
    {panel === "pull" && upstream ? <form className="git-branch-form" onSubmit={event => { event.preventDefault(); void start({ kind: "pull", mode: pullMode, autostash }); }}>
      <label>{t("从 {upstream} 拉取", { upstream: upstream.name })}
        <select value={pullMode} onChange={event => setPullMode(event.target.value as typeof pullMode)}>
          <option value="config">{t("按仓库配置")}</option>
          <option value="merge">{t("合并（merge）")}</option>
          <option value="rebase">{t("变基（rebase）")}</option>
        </select>
      </label>
      <label className="git-diff-check"><input type="checkbox" checked={autostash} onChange={event => setAutostash(event.target.checked)} />{t("先自动储藏本地改动")}</label>
      <div className="git-confirm-actions"><button type="submit" className="button primary">{t("拉取")}</button><button type="button" className="button subtle" onClick={() => setPanel(null)}>{t("取消")}</button></div>
    </form> : null}
    {panel === "push" ? !push ? <p className="field-hint git-hint">{t("这个仓库没有配置远端。")}</p>
      : <form className="git-branch-form" onSubmit={event => {
        event.preventDefault();
        if (!push.remoteBranch.trim()) return;
        if (force && !confirmForce) { setConfirmForce(true); return; }
        void start({ kind: "push", remote: push.remote, branch: push.branch, remote_branch: push.remoteBranch.trim(), set_upstream: push.setUpstream, force_with_lease: force });
      }}>
        <label>{t("远端")}<select value={push.remote} onChange={event => setPush({ ...push, remote: event.target.value })}>{remotes.map(name => <option key={name} value={name}>{name}</option>)}</select></label>
        <label>{t("推送 {branch} 到远端分支", { branch: push.branch })}<input value={push.remoteBranch} maxLength={255} onChange={event => setPush({ ...push, remoteBranch: event.target.value })} /></label>
        <label className="git-diff-check"><input type="checkbox" checked={push.setUpstream} onChange={event => setPush({ ...push, setUpstream: event.target.checked })} />{t("设为上游")}</label>
        <label className="git-diff-check"><input type="checkbox" checked={force} onChange={event => { setForce(event.target.checked); setConfirmForce(false); }} />{t("强制推送（仅在远端没有你未见过的提交时）")}</label>
        {confirmForce ? <p className="field-hint git-warning" role="alert">{t("强制推送会改写远端分支 {branch} 的历史，且无法在这里撤销。确定继续？", { branch: `${push.remote}/${push.remoteBranch}` })}</p> : null}
        <div className="git-confirm-actions">
          <button type="submit" className={`button primary ${confirmForce ? "danger" : ""}`} disabled={!push.remoteBranch.trim()}>{confirmForce ? t("仍要强制推送") : t("推送")}</button>
          <button type="button" className="button subtle" onClick={() => setPanel(null)}>{t("取消")}</button>
        </div>
        <p className="field-hint">{t("推送不可撤销。")}</p>
      </form> : null}
  </>;
  return <>{bar}{formsSlot ? createPortal(forms, formsSlot) : forms}</>;
}
