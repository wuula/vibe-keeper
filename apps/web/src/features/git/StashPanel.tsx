import { useEffect, useState } from "react";
import { Icon, IconButton } from "../../components/ui";
import { translate as t } from "../../i18n";
import { gitStashes, gitStash, type GitRepoTarget, type GitStashAction, type GitStashEntry, type GitWriteResult } from "./api";

/** ADR0453 §5.18 / ADR0467: collapsible stash section of the Git view (save, apply, pop, drop).
 *  ADR0469: the title shows the count; with no changes and no stashes the section is hidden. */
export function StashPanel({ target, busy, hasChanges, refreshToken, onWrite }: {
  target: GitRepoTarget;
  busy: boolean;
  /** Saving needs something to stash. */
  hasChanges: boolean;
  /** Changes whenever the repository may have changed. */
  refreshToken: unknown;
  onWrite: (work: () => Promise<GitWriteResult>) => Promise<boolean>;
}) {
  const [open, setOpen] = useState(false);
  const [entries, setEntries] = useState<GitStashEntry[] | null>(null);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState("");
  const [untracked, setUntracked] = useState(true);
  const [dropFor, setDropFor] = useState<GitStashEntry | null>(null);
  useEffect(() => { setEntries(null); }, [target.root_id, target.repo]);
  useEffect(() => {
    let alive = true;
    gitStashes(target).then(result => { if (alive) setEntries(result.entries); }, () => { if (alive) setEntries(current => current ?? []); });
    return () => { alive = false; };
  }, [target.root_id, target.repo, refreshToken]); // eslint-disable-line react-hooks/exhaustive-deps
  const run = async (action: GitStashAction) => {
    const done = await onWrite(() => gitStash(target, action));
    gitStashes(target).then(result => setEntries(result.entries), () => {});
    return done;
  };
  const save = async () => { if (await run({ kind: "save", message: message.trim() || null, include_untracked: untracked })) { setMessage(""); setSaving(false); } };
  if (!hasChanges && !saving && !dropFor && (entries === null || !entries.length)) return null;
  return <section className="git-oplog git-stash" aria-label={t("储藏")}>
    <button type="button" className="git-section git-oplog-toggle" aria-expanded={open} onClick={() => setOpen(value => !value)}>
      <span className="project-file-disclosure" aria-hidden="true"><Icon name="chevron" /></span><span>{t("储藏")}</span>
      {entries?.length ? <span className="git-count">{entries.length}</span> : null}
    </button>
    {open ? <div className="git-stash-body">
      {saving ? <form className="git-branch-form" onSubmit={event => { event.preventDefault(); void save(); }}>
        <label>{t("说明（可选）")}<input autoFocus value={message} maxLength={1024} onChange={event => setMessage(event.target.value)} /></label>
        <label className="git-diff-check"><input type="checkbox" checked={untracked} onChange={event => setUntracked(event.target.checked)} />{t("包含未跟踪的文件")}</label>
        <div className="git-confirm-actions">
          <button type="submit" className="button primary" disabled={busy}>{t("储藏")}</button>
          <button type="button" className="button subtle" onClick={() => setSaving(false)}>{t("取消")}</button>
        </div>
      </form> : hasChanges ? <button type="button" className="button subtle git-stash-new" disabled={busy} onClick={() => setSaving(true)}>{t("储藏当前改动…")}</button> : null}
      {dropFor ? <div className="git-confirm" role="alertdialog" aria-label={t("确认删除储藏")}>
        <p>{t("删除储藏「{name}」？删除后无法在这里恢复。", { name: dropFor.message })}</p>
        <div className="git-confirm-actions">
          <button type="button" className="button subtle danger" onClick={() => { const entry = dropFor; setDropFor(null); void run({ kind: "drop", index: entry.index, oid: entry.oid }); }}>{t("删除")}</button>
          <button type="button" className="button subtle" onClick={() => setDropFor(null)}>{t("取消")}</button>
        </div>
      </div> : null}
      {entries === null ? <p className="field-hint git-hint">{t("正在读取…")}</p> : !entries.length ? <p className="field-hint git-hint">{t("没有储藏。")}</p>
        : <ul className="git-stash-list" aria-label={t("储藏列表")}>{entries.map(entry => <li key={entry.oid} title={`stash@{${entry.index}} · ${entry.oid.slice(0, 7)}`}>
          <span className="git-oplog-command">{entry.message}</span>
          <span className="git-stash-actions">
            <IconButton icon="stash-apply" className="compact" label={t("应用")} title={t("应用储藏（保留在列表中）")} disabled={busy} onClick={() => void run({ kind: "apply", index: entry.index, oid: entry.oid })} />
            <IconButton icon="stash-pop" className="compact" label={t("弹出")} title={t("弹出储藏（应用后从列表删除）")} disabled={busy} onClick={() => void run({ kind: "pop", index: entry.index, oid: entry.oid })} />
            <IconButton icon="trash" className="compact" danger label={t("删除")} title={t("删除储藏")} disabled={busy} onClick={() => setDropFor(entry)} />
          </span>
        </li>)}</ul>}
    </div> : null}
  </section>;
}
