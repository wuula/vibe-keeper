import { useEffect, useState } from "react";
import { translate as t } from "../../i18n";
import { clearDraft, loadDraft, saveDraft } from "./commitDraft";

/** ADR0453 §7 / ADR0469: commit message box under the change list (⌘Enter / Ctrl+Enter commits); no amend or sign-off.
 *  ADR0509: no AI-generated message.
 *  ADR0470 §3: "commit and push" (⌘⇧Enter / Ctrl+Shift+Enter) when the branch can be pushed. */
export function CommitBox({ repoKey, staged, busy, canPush, onCommit }: {
  repoKey: string;
  /** Number of staged files; committing needs at least one. */
  staged: number;
  busy: boolean;
  /** A remote exists and HEAD is on a branch. */
  canPush: boolean;
  /** Resolves true when the commit succeeded; `push` pushes only after that. */
  onCommit: (message: string, push: boolean) => Promise<boolean>;
}) {
  const [message, setMessage] = useState(() => loadDraft(repoKey));
  useEffect(() => { setMessage(loadDraft(repoKey)); }, [repoKey]);
  const edit = (text: string) => { setMessage(text); saveDraft(repoKey, text); };
  const ready = !busy && message.trim().length > 0 && staged > 0;
  const submit = async (push: boolean) => {
    if (!ready) return;
    if (await onCommit(message, push && canPush)) { clearDraft(repoKey); setMessage(""); }
  };
  const hint = staged > 0 ? t("{count} 个文件已暂存", { count: staged }) : t("先勾选要提交的文件");
  return <section className="git-commit" aria-label={t("提交")}>
    <textarea className="git-commit-message" aria-label={t("提交信息")} placeholder={t("提交信息（⌘Enter 提交）")} value={message} rows={5} maxLength={64 * 1024}
      onChange={event => edit(event.target.value)}
      onKeyDown={event => { if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && !event.nativeEvent.isComposing) { event.preventDefault(); void submit(event.shiftKey); } }} />
    <div className="git-commit-actions">
      <span className="git-commit-hint">{hint}</span>
      {canPush ? <button type="button" className="button subtle" disabled={!ready} title={t("提交后推送到远端（⌘⇧Enter）")} onClick={() => void submit(true)}>{t("提交并推送")}</button> : null}
      <button type="button" className="button primary" disabled={!ready} onClick={() => void submit(false)}>{busy ? t("正在提交…") : t("提交")}</button>
    </div>
  </section>;
}
