import { useEffect, useMemo, useRef, useState } from "react";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";
import { gitRefs, type GitBranch, type GitBranchAction, type GitRefs, type GitRepoTarget } from "./api";

type Form = { kind: "branch"; start: string | null } | { kind: "tag" } | { kind: "rename"; from: string } | null;

/** Filters by a case-insensitive substring of the name. */
export function filterBranches(list: readonly GitBranch[], query: string) {
  const needle = query.trim().toLowerCase();
  return needle ? list.filter(branch => branch.name.toLowerCase().includes(needle)) : [...list];
}

/** ADR0453 §7: branch popup — search, switch, create, rename, delete and tags. */
export function BranchPopup({ target, busy, onAction, onClose }: {
  target: GitRepoTarget;
  busy: boolean;
  /** Runs one branch action; resolves true when it succeeded. */
  onAction: (action: GitBranchAction) => Promise<boolean>;
  onClose: () => void;
}) {
  const [refs, setRefs] = useState<GitRefs | null>(null);
  const [failed, setFailed] = useState(false);
  const [query, setQuery] = useState("");
  const [form, setForm] = useState<Form>(null);
  const [name, setName] = useState("");
  const [message, setMessage] = useState("");
  const [forceDelete, setForceDelete] = useState<string | null>(null);
  const search = useRef<HTMLInputElement>(null);
  const popup = useRef<HTMLDivElement>(null);
  // M11-T35: a floating popup closes on a press outside it (the branch name toggles it itself).
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  useEffect(() => {
    const press = (event: PointerEvent) => {
      const node = event.target as Element | null;
      if (!popup.current || popup.current.contains(node) || node?.closest?.(".git-head-button, dialog, [role='dialog']:not(.git-branch-popup)")) return;
      closeRef.current();
    };
    document.addEventListener("pointerdown", press, true);
    return () => document.removeEventListener("pointerdown", press, true);
  }, []);
  useEffect(() => {
    let alive = true;
    gitRefs(target).then(value => { if (alive) setRefs(value); }, () => { if (alive) setFailed(true); });
    search.current?.focus();
    return () => { alive = false; };
  }, [target.root_id, target.repo]); // eslint-disable-line react-hooks/exhaustive-deps
  const local = useMemo(() => filterBranches(refs?.local ?? [], query), [refs, query]);
  const remote = useMemo(() => filterBranches(refs?.remote ?? [], query), [refs, query]);
  const tags = useMemo(() => filterBranches(refs?.tags ?? [], query), [refs, query]);
  const run = async (action: GitBranchAction) => { if (await onAction(action)) onClose(); };
  const remove = async (branch: GitBranch, force: boolean) => {
    if (await onAction({ kind: "delete", name: branch.name, force })) { onClose(); return; }
    if (!force) setForceDelete(branch.name);
  };
  const submit = () => {
    const value = name.trim();
    if (!value || !form) return;
    if (form.kind === "branch") void run({ kind: "create", name: value, start: form.start, checkout: true });
    else if (form.kind === "tag") void run({ kind: "create_tag", name: value, start: null, message: message.trim() || null });
    else void run({ kind: "rename", from: form.from, to: value });
  };
  const open = (next: Form, initial = "") => { setForm(next); setName(initial); setMessage(""); };
  const row = (branch: GitBranch, kind: "local" | "remote" | "tag") => <li key={`${kind}:${branch.name}`} className={`git-branch-row${branch.current ? " current" : ""}`}>
    <button type="button" className="git-branch-name" disabled={busy || branch.current || kind === "tag"} title={branch.subject}
      onClick={() => void run({ kind: "checkout", name: branch.name, remote: kind === "remote" })}>
      {branch.current ? <Icon name="check" /> : <span className="git-branch-spacer" />}
      <span>{branch.name}</span>
      {branch.upstream && (branch.upstream.ahead || branch.upstream.behind) ? <span className="git-upstream">{branch.upstream.ahead ? `↑${branch.upstream.ahead}` : ""}{branch.upstream.behind ? `↓${branch.upstream.behind}` : ""}</span> : null}
    </button>
    <span className="git-branch-actions">
      {kind !== "tag" ? <button type="button" className="icon-button" aria-label={t("从「{name}」新建分支", { name: branch.name })} title={t("从这里新建分支")} disabled={busy} onClick={() => open({ kind: "branch", start: branch.name })}><Icon name="plus" /></button> : null}
      {kind === "local" ? <button type="button" className="icon-button" aria-label={t("重命名分支「{name}」", { name: branch.name })} title={t("重命名")} disabled={busy} onClick={() => open({ kind: "rename", from: branch.name }, branch.name)}><Icon name="edit" /></button> : null}
      {kind === "local" && !branch.current ? <button type="button" className="icon-button" aria-label={t("删除分支「{name}」", { name: branch.name })} title={t("删除")} disabled={busy} onClick={() => void remove(branch, false)}><Icon name="broom" /></button> : null}
      {kind === "tag" ? <button type="button" className="icon-button" aria-label={t("删除标签「{name}」", { name: branch.name })} title={t("删除")} disabled={busy} onClick={() => void run({ kind: "delete_tag", name: branch.name })}><Icon name="broom" /></button> : null}
    </span>
  </li>;
  return <div ref={popup} className="git-branch-popup" role="dialog" aria-label={t("分支")} onKeyDown={event => { if (event.key === "Escape") { event.stopPropagation(); onClose(); } }}>
    <div className="git-branch-top">
      <input ref={search} type="search" aria-label={t("搜索分支")} placeholder={t("搜索分支和标签")} value={query} onChange={event => setQuery(event.target.value)} />
      <button type="button" className="button subtle" onClick={onClose}>{t("关闭")}</button>
    </div>
    <div className="git-branch-commands">
      <button type="button" className="button subtle" disabled={busy} onClick={() => open({ kind: "branch", start: null })}>{t("新建分支…")}</button>
      <button type="button" className="button subtle" disabled={busy} onClick={() => open({ kind: "tag" })}>{t("新建标签…")}</button>
    </div>
    {form ? <form className="git-branch-form" onSubmit={event => { event.preventDefault(); submit(); }}>
      <label>{form.kind === "tag" ? t("标签名") : form.kind === "rename" ? t("新名称") : form.start ? t("从「{start}」新建分支并切换", { start: form.start }) : t("从当前提交新建分支并切换")}
        <input autoFocus value={name} maxLength={255} onChange={event => setName(event.target.value)} />
      </label>
      {form.kind === "tag" ? <label>{t("说明（可选，填写后为附注标签）")}<input value={message} onChange={event => setMessage(event.target.value)} /></label> : null}
      <div className="git-confirm-actions">
        <button type="submit" className="button primary" disabled={busy || !name.trim()}>{t("确定")}</button>
        <button type="button" className="button subtle" onClick={() => setForm(null)}>{t("取消")}</button>
      </div>
    </form> : null}
    {forceDelete ? <div className="git-confirm" role="alertdialog" aria-label={t("强制删除分支")}>
      <p>{t("「{name}」还有未合并的提交。强制删除后这些提交只能通过 git reflog 找回。", { name: forceDelete })}</p>
      <div className="git-confirm-actions">
        <button type="button" className="button subtle danger" onClick={() => { const target = (refs?.local ?? []).find(branch => branch.name === forceDelete); setForceDelete(null); if (target) void remove(target, true); }}>{t("强制删除")}</button>
        <button type="button" className="button subtle" onClick={() => setForceDelete(null)}>{t("取消")}</button>
      </div>
    </div> : null}
    {failed ? <p className="field-hint git-hint git-error">{t("暂时无法读取分支。")}</p> : !refs ? <p className="field-hint git-hint">{t("正在读取…")}</p> : <div className="git-branch-lists">
      {local.length ? <><h3>{t("本地分支")}</h3><ul aria-label={t("本地分支")}>{local.map(branch => row(branch, "local"))}</ul></> : null}
      {remote.length ? <><h3>{t("远程分支")}</h3><ul aria-label={t("远程分支")}>{remote.map(branch => row(branch, "remote"))}</ul></> : null}
      {tags.length ? <><h3>{t("标签")}</h3><ul aria-label={t("标签")}>{tags.map(branch => row(branch, "tag"))}</ul></> : null}
      {!local.length && !remote.length && !tags.length ? <p className="field-hint git-hint">{t("没有匹配的分支或标签。")}</p> : null}
    </div>}
  </div>;
}
