import { useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Notice } from "../../components/ui";
import { translate as t } from "../../i18n";
import { boundedHandoff, continuationReason, textFallbackAvailable, discardContinuation, launchContinuation, prepareContinuation, queryContinuation, type ContinuationMode, type ContinuationOperation, type ContinuationPlan, type ContinuationPrepare } from "./continuation";
let memoryOperation: string | null = null;
const PENDING = "vibe.continuation.operation";
export function pendingContinuation(): string | null {
  try { const id = sessionStorage.getItem(PENDING); return id && /^[a-f\d-]{36}$/i.test(id) ? id : memoryOperation; } catch { return memoryOperation; }
}
export function ContinuationPanel({ request, onOpened, onLock, onBlank, actionsContainer, onConfigInvalidated, compact = false, disabled = false, defaultMode = "blank" }: { request: ContinuationPrepare | null; onOpened: (result: ContinuationOperation) => void; onLock: (locked: boolean) => void; onBlank?: () => void; actionsContainer?: HTMLElement | null; onConfigInvalidated?: (reason: unknown) => void; compact?: boolean; disabled?: boolean;
  /** ADR0559: the context choice a compact panel starts from and returns to when the target changes. */
  defaultMode?: "blank" | "native_fork" }) {
  // ADR0312/0316/0400/0413: carrying context across tools imports it into the stock target tool.
  const sourceTool = request?.source.session_id.split(":")[0];
  const importsContext = !!request && ["codex", "claude", "pi", "antigravity"].includes(sourceTool ?? "") && sourceTool !== request.tool && request.tool !== "antigravity";
  const importsCodexContext = importsContext && request?.tool === "claude";
  const exportsClaudeContext = importsContext && request?.tool === "codex";
  const importsIntoPi = importsContext && request?.tool === "pi";
  const nativeLabel = t("携带上下文");
  const explainFailure = (reason: unknown) => exportsClaudeContext && reason === "native_continuation_unavailable"
    ? compact ? t("当前来源无法完整导入 Codex，可改用文字交接或不携带上下文。") : t("当前来源无法完整导入 Codex，请选择“携带交接说明”或“不携带上下文”。")
    : continuationReason(reason);
  const [plan, setPlan] = useState<ContinuationPlan | null>(null);
  const [mode, setMode] = useState<ContinuationMode>(defaultMode);
  const modeUnavailable = !!plan && !plan.modes.find(c => c.mode === mode)?.available;
  const [text, setText] = useState(""); const [textClipped, setTextClipped] = useState(false); const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false); const [progress, setProgress] = useState(""); const [manualCopy, setManualCopy] = useState(false);
  const [copied, setCopied] = useState(false); const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const [fallbackAllowed, setFallbackAllowed] = useState(false);
  const [result, setResult] = useState<ContinuationOperation | null>(null);
  const operation = useRef<string | null>(compact ? null : pendingContinuation());
  const announced = useRef<string | null>(null);
  const flight = useRef(false); const version = useRef(0); const currentPlan = useRef<ContinuationPlan | null>(null);
  const requestKey = JSON.stringify(request);
  const opened = useRef(onOpened); opened.current = onOpened;
  const lock = useRef(onLock); lock.current = onLock;
  useLayoutEffect(() => {
    const generation = ++version.current;
    const interrupted = compact && !!operation.current;
    if (compact) operation.current = null;
    flight.current = false; setBusy(false); setResult(null);
    setFallbackAllowed(false); setPlan(null); setText(""); setTextClipped(false); setConfirmed(compact && defaultMode !== "blank"); setCopied(false); setManualCopy(false); setError(null);
    if (compact) { setMode(defaultMode); if (interrupted) setError(t("未能确认窗口是否打开，请先检查终端列表，再决定是否重新打开。")); }
    if (operation.current) { lock.current(true); return () => { ++version.current; }; }
    lock.current(false);
    if (request && !compact) {
      setBusy(true); setProgress(t("正在准备上下文…"));
      void prepareContinuation(request).then(next => {
        if (version.current !== generation) { void discardContinuation(next).catch(() => undefined); return; }
        currentPlan.current = next; setPlan(next); setText(next.preview.text);
      }).catch(error => { if (version.current === generation) setError(explainFailure(error)); })
        .finally(() => { if (version.current === generation) setBusy(false); });
    }
    return () => {
      ++version.current;
      const previous = currentPlan.current; currentPlan.current = null;
      if (previous && !operation.current) void discardContinuation(previous).catch(() => undefined);
    };
  }, [requestKey, retry, compact]);
  const releaseOperation = () => {
    operation.current = null;
    if (!compact) { memoryOperation = null; try { sessionStorage.removeItem(PENDING); } catch {} }
  };
  const unconfirmed = () => {
    setFallbackAllowed(false);
    releaseOperation(); setPlan(null); setResult(null); setConfirmed(true); lock.current(false);
    setError(t("未能确认窗口是否打开，请先检查终端列表，再决定是否重新打开。"));
  };
  const apply = (next: ContinuationOperation, id: string) => {
    if (next.operation_id !== id) throw new Error("outcome_unknown");
    setResult(compact ? null : next);
    if (next.state === "opened" || next.state === "failed") {
      releaseOperation();
      if (next.state === "opened") { setText(""); setPlan(null); lock.current(false); if (announced.current !== id) { announced.current = id; opened.current(next); } }
      else { setFallbackAllowed(mode === "native_fork" && textFallbackAvailable(next.error)); setPlan(null); setConfirmed(compact); setError(explainFailure(next.error)); lock.current(false); onConfigInvalidated?.(next.error); }
    } else if (compact) unconfirmed();
  };
  const launch = async (manuallyCopied = false, checkOnly = false, selectedMode = mode) => {
    if (flight.current || operation.current || disabled || (modeUnavailable && !checkOnly)) return;
    if (compact && selectedMode === "blank") { if (request) onBlank?.(); return; }
    if (compact ? !request : !plan || plan.expires_at_ms <= Date.now()) return;
    if (selectedMode !== "blank" && !confirmed) return;
    const generation = version.current;
    setFallbackAllowed(false);
    flight.current = true; lock.current(true); setBusy(true); setError(null); setResult(null);
    try {
      let activePlan = plan;
      if (compact && (checkOnly || !activePlan || activePlan.expires_at_ms <= Date.now())) {
        setProgress(t("正在准备上下文…"));
        const previous = currentPlan.current; currentPlan.current = null;
        setPlan(null); setText(""); setTextClipped(false); setCopied(false); setManualCopy(false);
        if (previous) await discardContinuation(previous).catch(() => undefined);
        if (generation !== version.current) return;
        activePlan = await prepareContinuation(request!);
        if (generation !== version.current) { void discardContinuation(activePlan).catch(() => undefined); return; }
        currentPlan.current = activePlan; setPlan(activePlan); setText(activePlan.preview.text);
        const capability = activePlan.modes.find(c => c.mode === selectedMode);
        if (!capability?.available) { setFallbackAllowed(selectedMode === "native_fork" && textFallbackAvailable(capability?.reason)); setError(explainFailure(capability?.reason)); onConfigInvalidated?.(capability?.reason); return; }
        // A freshly prepared text preview must be reviewed before it can be copied.
        if (checkOnly || selectedMode === "text_handoff") return;
      }
      if (!activePlan) return;
      const capability = activePlan.modes.find(c => c.mode === selectedMode);
      if (!capability?.available) { setFallbackAllowed(selectedMode === "native_fork" && textFallbackAvailable(capability?.reason)); setError(explainFailure(capability?.reason)); onConfigInvalidated?.(capability?.reason); return; }
      setProgress(t("正在打开窗口…"));
      if (selectedMode === "text_handoff" && manuallyCopied) setCopied(true);
      if (selectedMode === "text_handoff" && !manuallyCopied) {
        try { await navigator.clipboard.writeText(text); if (generation !== version.current) return; setCopied(true); }
        catch { if (generation !== version.current) return; setManualCopy(true); setError(t("剪贴板不可用。请选中文本手动复制，再点击“已复制，打开窗口”。")); return; }
      }
      if (generation !== version.current) return;
      const id = crypto.randomUUID(); operation.current = id; lock.current(true);
      if (!compact) { memoryOperation = id; try { sessionStorage.setItem(PENDING, id); } catch { /* No text is persisted. */ } }
      const next = await launchContinuation(id, activePlan, selectedMode); if (generation === version.current) apply(next, id);
    } catch (error) {
      if (generation !== version.current) return;
      // A lost response can follow an accepted launch; never replay that plan or operation.
      const definite = typeof error === "string" && ["source_changed", "source_unverified", "source_busy", "config_changed", "config_unavailable", "native_continuation_unavailable", "native_version_unavailable", "history_attachments_unsupported", "history_compacted", "history_incomplete", "history_too_large", "target_config_unsupported", "native_import_unavailable", "launch_preflight_failed", "Conflict", "Forbidden", "InvalidRequest", "CapacityExceeded"].includes(error);
      if (compact && operation.current) {
        unconfirmed();
        if (definite) setError(explainFailure(error));
      } else {
        if (definite && operation.current) { releaseOperation(); setPlan(null); setConfirmed(false); }
        setError(operation.current ? t("操作结果未知，只能查询原操作，不会重新启动或发送。") : explainFailure(error));
      }
      if (definite) setFallbackAllowed(selectedMode === "native_fork" && textFallbackAvailable(error));
      if (definite || !operation.current) onConfigInvalidated?.(error);
    } finally {
      if (generation === version.current) { flight.current = false; setBusy(false); if (!operation.current) lock.current(false); }
    }
  };
  const openTextFallback = () => {
    if (!compact || !fallbackAllowed || disabled || busy || flight.current || operation.current || !request) return;
    setMode("text_handoff"); setConfirmed(true); setManualCopy(false); setCopied(false);
    // A fallback is a fresh reviewed plan, never a retry of the failed launch.
    void launch(false, true, "text_handoff");
  };
  const query = async () => {
    const id = operation.current; if (!id || flight.current) return;
    const generation = version.current;
    flight.current = true; setBusy(true); setProgress(t("正在查询启动结果…"));
    try { const next = await queryContinuation(id); if (generation === version.current) apply(next, id); } catch { if (generation === version.current) setError(t("操作结果未知，只能查询原操作，不会重新启动或发送。")); }
    finally { if (generation === version.current) { flight.current = false; setBusy(false); } }
  };
  const actions = <>
    {compact ? <button type="button" className="button primary" disabled={disabled || busy || !request || modeUnavailable || (mode !== "blank" && !confirmed)} onClick={() => void launch(manualCopy)}>{plan && mode === "text_handoff" ? manualCopy ? t("已复制，打开窗口") : t("复制并打开") : t("打开")}</button> : null}
    {compact && modeUnavailable && !operation.current ? <button type="button" className="button subtle" disabled={disabled || busy || !request} onClick={() => void launch(false, true)}>{t("重新检查")}</button> : null}
    {!compact && plan && !operation.current ? <button type="button" className="button primary" disabled={busy || modeUnavailable || (mode !== "blank" && !confirmed)} onClick={() => void launch(manualCopy)}>{mode === "text_handoff" ? manualCopy ? t("已复制，打开窗口") : t("复制交接说明并新开窗口") : mode === "native_fork" ? t("携带上下文新开窗口") : t("不携带上下文新开窗口")}</button> : null}
    {!compact && !plan && !busy && !operation.current && request ? <button type="button" className="button subtle" onClick={() => { lock.current(false); setRetry(n => n + 1); }}>{t("重新准备交接")}</button> : null}
    {!compact && !plan && !busy && !operation.current && request && onBlank ? <button type="button" className="button primary" onClick={onBlank}>{t("不携带上下文新开窗口")}</button> : null}
    {!compact && operation.current ? <button type="button" className="button primary" disabled={busy} onClick={() => void query()}>{t("查询启动结果")}</button> : null}
  </>;
  return <section className="form-stack" aria-label={t("上下文与兼容选择")}>
    {!compact ? <Notice>{t("同目录窗口共享工作区文件；独立配置不自动继承登录、MCP、插件和历史。原窗口、任务与审批保留。")}</Notice> : null}
    {busy ? <p className="continuation-progress" role="status" aria-live="polite"><span className="loader" aria-hidden="true" />{progress}</p> : null}
    {error && !busy ? <Notice tone="warning">{copied ? t("交接说明已复制。") : null}{error}</Notice> : null}
    {compact && fallbackAllowed && mode === "native_fork" && !busy && !operation.current ? <div className="form-stack"><button type="button" className="button subtle" disabled={disabled || !request} onClick={openTextFallback}>{t("改用文字交接")}</button><p className="field-hint">{t("先检查文字，复制后在新窗口手动粘贴并发送。")}</p></div> : null}
    {result && !busy ? <Notice>{result.state === "opened" ? result.session_confirmation.state === "verified" ? importsContext ? t("上下文导入已确认。") : t("原生分支已确认。") : t("终端已打开；新会话尚未确认。") : result.state === "failed" ? t("窗口启动失败，请重新准备。") : t("操作尚未确认，只能查询原操作。")}</Notice> : null}
    {!plan && copied && text ? <label>{t("可编辑交接说明")}<textarea rows={compact ? 5 : 12} value={text} readOnly /></label> : null}
    {plan || compact ? <>
      {compact && mode === "text_handoff" ? <div><span>{t("文字交接")}</span> <button type="button" className="button subtle" disabled={disabled || busy || !!operation.current} onClick={() => { setMode("native_fork"); setConfirmed(true); setText(""); setCopied(false); setManualCopy(false); setError(null); setFallbackAllowed(!!plan && textFallbackAvailable(plan.modes.find(c => c.mode === "native_fork" && !c.available)?.reason)); }}>{t("返回上下文选择")}</button></div> : <label>{t("上下文")}<select value={mode} disabled={disabled || busy || !!operation.current || !request} onChange={e => { setFallbackAllowed(false); setError(null); setMode(e.target.value as ContinuationMode); setConfirmed(compact && e.target.value !== "blank"); setManualCopy(false); setCopied(false); }}>
        <option value="blank">{t("不携带上下文")}</option><option value="native_fork" disabled={!!plan && !plan.modes.find(c => c.mode === "native_fork")?.available}>{nativeLabel}{compact && plan && !plan.modes.find(c => c.mode === "native_fork")?.available ? t("（不可用）") : ""}</option>{!compact ? <option value="text_handoff">{t("携带交接说明")}</option> : null}
      </select></label>}
      {plan && !compact ? plan.modes.filter(c => !c.available).map(c => <p className="field-hint" key={c.mode}>{explainFailure(c.reason)}</p>) : null}
      {!compact && mode === "native_fork" ? <p>{importsCodexContext ? t("导入可见对话和历史工具记录，进入后使用原版 Claude Code。") : exportsClaudeContext ? t("导入可见对话和历史工具记录，进入后使用原版 Codex。") : importsIntoPi ? t("导入可见对话和历史工具记录，进入后使用原版 pi。") : t("保留工具原生可恢复的历史；不转移进行中的任务和审批，目标仍可能拒绝。")}</p> : null}
      {plan && mode === "text_handoff" ? <>
        <p>{compact ? t("请补充缺失的目标、约束和下一步；复制后在新窗口粘贴并发送。") : t("传递可见任务信息，不是完整历史恢复。请检查并删除不应分享的内容；复制后需在原版终端粘贴、检查并发送。")}</p>
        {!compact ? <><p>{t("预览时间：{time}；可见消息：{count}；原预览：{bytes} 字节。", { time: new Date(plan.prepared_at_ms).toLocaleString(), count: plan.preview.message_count, bytes: plan.preview.bytes })}</p>
        <p className="field-hint">{plan.preview.first_message_id ?? "—"} → {plan.preview.last_message_id ?? "—"}</p></> : null}
        {plan.preview.truncated ? <Notice>{t("预览已裁剪或来源存在缺失，仅包含上述范围。")}</Notice> : null}
        <label>{t("可编辑交接说明")}<textarea rows={compact ? 5 : 12} value={text} disabled={disabled || busy || !!operation.current} onChange={e => { const bounded = boundedHandoff(e.target.value); setTextClipped(bounded !== e.target.value); setText(bounded); setManualCopy(false); setCopied(false); }} /></label>
        <p className="field-hint">{new TextEncoder().encode(text).length} / 32768 {t("字节")}</p>
        {textClipped ? <Notice tone="warning">{t("超出 32 KiB 的部分已裁剪，请检查交接说明。")}</Notice> : null}
      </> : null}
      {!compact && mode !== "blank" ? <label><input type="checkbox" checked={confirmed} disabled={disabled || busy || !!operation.current} onChange={e => setConfirmed(e.target.checked)} />{t("我已核对来源与目标配置，允许所选历史用于这个新窗口。")}</label> : null}
    </> : null}
    {actionsContainer ? createPortal(actions, actionsContainer) : actions}
  </section>;
}
