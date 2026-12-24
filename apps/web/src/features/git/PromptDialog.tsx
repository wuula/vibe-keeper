import { useEffect, useState } from "react";
import { Modal } from "../../components/ui";
import { translate as t } from "../../i18n";
import { gitPromptAnswer, gitPromptPending, type GitPrompt, type GitRepoTarget } from "./api";
import { promptKind, useGitNetworkActive } from "./gitPrompt";

const POLL_MS = 400;

/** ADR0457 §1: shows questions Git or ssh asks during a network operation of this repository. */
export function GitPromptDialog({ target, repoKey }: { target: GitRepoTarget; repoKey: string }) {
  const active = useGitNetworkActive(repoKey);
  const [prompt, setPrompt] = useState<GitPrompt | null>(null);
  useEffect(() => {
    setPrompt(null);
    if (!active) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        const pending = (await gitPromptPending(target)).prompt ?? null;
        if (alive) setPrompt(current => current?.id === pending?.id ? current : pending);
      } catch { /* the next poll retries; the operation itself reports failures */ }
      if (alive) timer = setTimeout(() => void poll(), POLL_MS);
    };
    void poll();
    return () => { alive = false; clearTimeout(timer); };
  }, [active, target.root_id, target.repo]); // eslint-disable-line react-hooks/exhaustive-deps
  if (!prompt) return null;
  return <GitPromptForm key={prompt.id} prompt={prompt} onAnswer={answer => {
    setPrompt(null);
    gitPromptAnswer(target, prompt.id, answer).catch(() => {});
  }} />;
}

export function GitPromptForm({ prompt, onAnswer }: { prompt: GitPrompt; onAnswer: (answer: string | null) => void }) {
  const [value, setValue] = useState("");
  const kind = promptKind(prompt.text, prompt.secret);
  return <Modal title={kind === "confirm" ? t("确认服务器身份") : t("Git 需要你的输入")} onClose={() => onAnswer(null)} dismissOnEscape>
    <form className="git-prompt" onSubmit={event => { event.preventDefault(); const answer = value; setValue(""); onAnswer(answer); }}>
      <pre className="git-prompt-text">{prompt.text}</pre>
      {kind === "confirm"
        ? <p className="field-hint">{t("首次连接这台服务器。请核对上面的指纹与服务商公布的一致，再决定是否信任。")}</p>
        : <input autoFocus type={kind === "secret" ? "password" : "text"} autoComplete="off" spellCheck={false} aria-label={prompt.text}
          value={value} onChange={event => setValue(event.target.value)} />}
      <div className="git-confirm-actions">
        {kind === "confirm" ? <>
          <button type="button" className="button primary" onClick={() => onAnswer("yes")}>{t("信任并连接")}</button>
          <button type="button" className="button subtle" onClick={() => onAnswer("no")}>{t("不连接")}</button>
        </> : <>
          <button type="submit" className="button primary">{t("确定")}</button>
          <button type="button" className="button subtle" onClick={() => onAnswer(null)}>{t("取消")}</button>
        </>}
      </div>
      <p className="field-hint">{t("回答只交给这一次 Git 操作，不会保存或记录；2 分钟内未回答将取消。")}</p>
    </form>
  </Modal>;
}
