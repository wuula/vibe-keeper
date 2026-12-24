import { useEffect, useRef, useState } from "react";
import { CopyButton, Icon, IconButton, Notice, writeClipboard } from "../../components/ui";
import { translate as t } from "../../i18n";
import { enableCodexTitleConfig, isTauri, loadCodexTitleConfig, type CodexTitleConfigStatus } from "../../lib/bridge";

export const CODEX_TITLE_SNIPPET = '[tui]\nterminal_title = ["thread-id", "activity", "project-name"]';
/** ADR0361: bounded active re-read while a fresh title hint is still on its way. */
export const TITLE_IDENTIFY_WINDOW_MS = 10_000;
export const TITLE_IDENTIFY_INTERVAL_MS = 1_000;

/** ADR0358: explains and, only on request, enables Codex's thread id in the terminal title.
 * ADR0361: `identify` re-reads the terminal/session lists so a just-written title is picked up. */
export function CodexTitleSetup({ identify }: { identify?: () => Promise<unknown> } = {}) {
  const [status, setStatus] = useState<CodexTitleConfigStatus | null>(null);
  const [state, setState] = useState<"reading" | "ready" | "failed" | "enabling">("reading");
  const [error, setError] = useState<string | null>(null);
  const [enabled, setEnabled] = useState(false);
  const [identifyRound, setIdentifyRound] = useState(0);
  const [identifyDone, setIdentifyDone] = useState(false);
  const identifyRef = useRef(identify);
  identifyRef.current = identify;
  const mounted = useRef(true);
  const read = async () => {
    setState("reading"); setError(null);
    try {
      const next = await loadCodexTitleConfig();
      if (!mounted.current) return;
      setStatus(next); setState("ready");
    } catch { if (mounted.current) setState("failed"); }
  };
  useEffect(() => {
    mounted.current = true;
    if (isTauri) void read(); else setState("failed");
    return () => { mounted.current = false; };
  }, []);
  const enable = async () => {
    if (!status || state !== "ready") return;
    setState("enabling"); setError(null);
    try {
      const next = await enableCodexTitleConfig(status.revision);
      if (!mounted.current) return;
      setStatus(next); setEnabled(next.state === "configured"); setState("ready");
    } catch (reason) {
      if (!mounted.current) return;
      setState("ready");
      setError(reason === "codex_title_config_changed" ? t("配置文件刚被修改，请重新读取后再试。")
        : reason === "codex_title_config_unavailable" ? t("无法安全修改该配置文件，请按下方说明手动配置。")
        : t("未能确认是否已开启，请重新读取后再试。"));
    }
  };
  const configured = status?.state === "configured";
  // ADR0361: the hint needs one Service association pass plus fresh list reads, so a request
  // made right after a prompt re-reads for a bounded time before suggesting a restart. Once a
  // source is found the parent replaces this component, which stops the loop.
  const canIdentify = configured && !enabled && !!identify;
  useEffect(() => {
    if (!canIdentify) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const deadline = Date.now() + TITLE_IDENTIFY_WINDOW_MS;
    setIdentifyDone(false);
    const step = async () => {
      try { await identifyRef.current?.(); } catch { /* the next round or the fallback covers it */ }
      if (stopped) return;
      if (Date.now() >= deadline) { setIdentifyDone(true); return; }
      timer = setTimeout(() => void step(), TITLE_IDENTIFY_INTERVAL_MS);
    };
    void step();
    return () => { stopped = true; clearTimeout(timer); };
  }, [canIdentify, identifyRound]);
  const identifying = canIdentify && !identifyDone;
  return <div className="codex-title-setup form-stack" aria-live="polite">
    {state === "reading" ? <p role="status">{t("正在读取 Codex 会话识别配置…")}</p>
      : state === "failed" ? <Notice tone="warning">{t("未能读取 Codex 配置状态。")} <button type="button" className="text-button retry-link" onClick={() => void read()}><Icon name="refresh" />{t("重新读取")}</button></Notice>
      : identifying ? <p className="continuation-progress" role="status"><span className="loader" aria-hidden="true" />{t("正在识别此终端中的 Codex 会话…")}</p>
      : configured ? <Notice>{enabled ? t("已开启 Codex 会话识别。请在此终端退出 Codex（/quit）后运行 codex resume 继续该会话，再打开此窗口。")
        : t("尚未从此终端识别到 Codex 会话。如果 Codex 是在开启识别前启动的，请在此终端退出（/quit）后运行 codex resume，再打开此窗口。")}
        {canIdentify ? <> <button type="button" className="text-button" onClick={() => setIdentifyRound(round => round + 1)}>{t("重新识别")}</button></> : null}</Notice>
      : <Notice>{t("需要开启 Codex 会话识别，才能从此终端携带上下文。开启后 Codex 会在终端标题中显示会话 ID。")}</Notice>}
    {error ? <Notice tone="warning">{error}</Notice> : null}
    {status?.state === "missing" ? <div className="settings-inline-actions">
      <button type="button" className="button primary" disabled={state !== "ready"} onClick={() => void enable()}>{state === "enabling" ? t("正在开启…") : t("一键开启")}</button>
      {error ? <IconButton icon="refresh" label={t("重新读取")} onClick={() => void read()} /> : null}
    </div> : null}
    {!configured ? <details className="codex-title-manual" open={status?.state === "unavailable"}>
      <summary>{t("手动配置说明")}</summary>
      <p>{status?.path ? t("在 {path} 中加入以下内容（已有 terminal_title 时，只需在开头加入 \"thread-id\"）：", { path: status.path }) : t("在 Codex 配置文件 config.toml 中加入以下内容（已有 terminal_title 时，只需在开头加入 \"thread-id\"）：")}</p>
      <div className="code-with-copy"><pre><code>{CODEX_TITLE_SNIPPET}</code></pre><CopyButton label={t("复制配置")} copy={() => writeClipboard(CODEX_TITLE_SNIPPET)} /></div>
    </details> : null}
    <small>{t("在 tmux、screen 或 SSH 中运行的 Codex 无法识别；也可以从对话列表选择会话继续。")}</small>
  </div>;
}
