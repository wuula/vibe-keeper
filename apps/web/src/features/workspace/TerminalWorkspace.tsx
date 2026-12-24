import { SessionStatusButton, sessionStatusItems } from "./SessionStatus";
import { sessionModelConfigLabel } from "../model-configs/SessionModelConfig";
import { SessionWorkspaceHeading } from "./SessionWorkspaceHeading";
import { lazy, Suspense, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Icon, Modal, toolLabel } from "../../components/ui";
import { translate as t } from "../../i18n";
import type { Platform, SessionSummary } from "../../lib/model";
import { ProjectFiles } from "./ProjectFiles";
import { displayTerminalName, displayTerminalTool, observedTerminalSessionId, terminalUuidTarget, embeddedDisplayNames } from "./terminalRuntime";
import { terminalKey, type EmbeddedTerminal, type WorkspaceTarget, type UuidTarget } from "./api";
import { TERMINAL_FONT_SIZE, TERMINAL_LINE_HEIGHT, adjustTerminalPreferences, loadTerminalPreferences, resetTerminalDisplayPreferences, saveTerminalPreferences, type TerminalPreferences } from "./terminalPreferences";
import { terminalShortcut, type TerminalFileLinkHandler, type TerminalRecordReader } from "./terminalActions";
import { shortcutLabel, shortcutPlatform, useShortcutOverrides } from "../shortcuts/shortcuts";
import { TerminalNotepad, type NotepadPosition } from "./TerminalNotepad";
import { CLOSED_TRANSLATION, useNotepadTranslations } from "./notepadTranslation";
import { subscribeTerminalInsert } from "./terminalInject";
import { clampTerminalSplitRatio, initialTerminalSplit, pickSecondaryTerminal, reconcileTerminalSplit } from "./terminalSplit";
import { Splitter } from "../workbench/Splitter";
import { BlankAreaPopup, useBlankAreaMenu } from "../workbench/blankAreaMenu";
import type { PopupMenuItem } from "./PopupMenu";

const TerminalView = lazy(() => import("./TerminalView"));
const MAX_MOUNTED_TABS = 4;
/** ADR0427: read-only records open as tabs in the workbench tab area; they never bind the terminal. */
export type TerminalRecordRequest = { terminalKey: string; session: SessionSummary; target?: UuidTarget };
/** ADR0480: a "−" at the right end of the bottom area's bar hides the area. It is absent (not merely
 *  disabled) while nothing is shown above, since the centre is never left empty. */
export function HidePanelButton({ onHide }: { onHide?: () => void }) {
  useShortcutOverrides();
  if (!onHide) return null;
  const key = shortcutLabel("toggleBottomPane", shortcutPlatform());
  return <button type="button" className="icon-button workbench-hide-bottom" aria-label={t("隐藏终端区")} title={key ? `${t("隐藏终端区")}（${key}）` : t("隐藏终端区")} onClick={onHide}><Icon name="minus" /></button>;
}

export function TerminalWorkspace({ platform, entry, entries, associationAvailable = true, suspended = false, visible = true, selection, online, sessions, onConfigSwitch, onOpenRecord, onEndRequest, onFileLink, onReadRecord, onSendToAi, refresh, announce, handoffNotice, onHidePanel }: {
  /** ADR0358: optional notice offering to close the window a continuation started from. */
  handoffNotice?: ReactNode;
  platform: Platform; entry: EmbeddedTerminal; entries: EmbeddedTerminal[]; selection: number; sessions: SessionSummary[];
  online: boolean; visible?: boolean; onHidePanel?: () => void; suspended?: boolean; associationAvailable?: boolean; onConfigSwitch: (trigger: HTMLButtonElement) => void; onOpenRecord: (request: TerminalRecordRequest) => void; onEndRequest: (ended: EmbeddedTerminal, next: EmbeddedTerminal | null, exited: boolean) => void; onFileLink?: TerminalFileLinkHandler; onReadRecord?: TerminalRecordReader; onSendToAi?: (text: string) => void; refresh: () => void | Promise<unknown>; announce: (text: string) => void;
}) {
  const root = useRef<HTMLElement>(null);
  const controlsMenu = useRef<HTMLDetailsElement>(null);
  const controlsTrigger = useRef<HTMLElement>(null);
  const [preferencesOpen, setPreferencesOpen] = useState(false);
  const [historyChoice, setHistoryChoice] = useState<{ key: string; id: string } | null>(null);
  const [focusRequest, setFocusRequest] = useState(0);
  const [searchRequest, setSearchRequest] = useState({ key: "", value: 0 });
  // ADR0380: per-terminal floating notepad; open state and draft survive terminal switches (memory only).
  const [notepadKeys, setNotepadKeys] = useState<ReadonlySet<string>>(() => new Set());
  const [notepadDrafts, setNotepadDrafts] = useState<ReadonlyMap<string, string>>(() => new Map());
  const [notepadPosition, setNotepadPosition] = useState<NotepadPosition | null>(null);
  const notepadTranslations = useNotepadTranslations();
  const toggleNotepad = (key: string, open: boolean) => setNotepadKeys(current => {
    if (current.has(key) === open) return current;
    const next = new Set(current); if (open) next.add(key); else next.delete(key); return next;
  });
  const setNotepadDraft = (key: string, text: string) => setNotepadDrafts(current => {
    const next = new Map(current); if (text) next.set(key, text); else next.delete(key); return next;
  });
  const [endTarget, setEndTarget] = useState<EmbeddedTerminal | null>(null);
  const [endCause, setEndCause] = useState<"manual" | "exit">("manual");
  const promptedExits = useRef(new Set<string>());
  const terminal = entry.terminal;
  const activeKey = terminalKey(terminal);
  useEffect(() => subscribeTerminalInsert(request => {
    if (request.target !== "notepad") return false;
    const targetKey = request.terminalKey ?? activeKey;
    setNotepadDrafts(current => {
      const next = new Map(current);
      const prev = next.get(targetKey) ?? "";
      next.set(targetKey, prev ? `${prev}\n${request.text}` : request.text);
      return next;
    });
    toggleNotepad(targetKey, true);
    return true;
  }), [activeKey]);
  const orderedEntries = useMemo(() => [entry, ...entries.filter(row => terminalKey(row.terminal) !== activeKey)], [entry, entries, activeKey]);
  const entriesByKey = useMemo(() => new Map(orderedEntries.map(row => [terminalKey(row.terminal), row])), [orderedEntries]);
  const [mountedKeys, setMountedKeys] = useState<string[]>(() => [activeKey]);
  const [split, setSplit] = useState(initialTerminalSplit);
  const splitMainRef = useRef<HTMLDivElement>(null);
  const splitOriginRatio = useRef(0.5);
  const allTerminalKeys = useMemo(() => orderedEntries.map(row => terminalKey(row.terminal)), [orderedEntries]);
  const effectiveSplit = useMemo(() => reconcileTerminalSplit(split, activeKey, allTerminalKeys), [split, activeKey, allTerminalKeys]);
  const secondaryKey = effectiveSplit.secondaryKey;
  const secondaryEntry = secondaryKey ? entriesByKey.get(secondaryKey) ?? null : null;
  const focusedTerminalKey = secondaryKey && effectiveSplit.focused === "secondary" ? secondaryKey : activeKey;
  const [preferences, setPreferences] = useState(loadTerminalPreferences);
  useLayoutEffect(() => {
    setMountedKeys(current => {
      const next = [...current.filter(key => key !== activeKey && key !== secondaryKey), ...(secondaryKey ? [secondaryKey] : []), activeKey];
      return next.slice(-MAX_MOUNTED_TABS);
    });
  }, [activeKey, secondaryKey]);
  useLayoutEffect(() => {
    setMountedKeys(current => {
      const next = current.filter(key => key === activeKey || entriesByKey.has(key));
      return next.length === current.length ? current : next;
    });
  }, [activeKey, entriesByKey]);
  const mountedEntries = [...mountedKeys].sort().map(key => entriesByKey.get(key)).filter((row): row is EmbeddedTerminal => !!row);
  const adjustPreferences = (change: Partial<TerminalPreferences>) => {
    setPreferences(current => {
      const next = adjustTerminalPreferences(current, change);
      saveTerminalPreferences(window.localStorage, next);
      return next;
    });
  };
  const resetPreferences = () => {
    setPreferences(current => {
      const next = resetTerminalDisplayPreferences(current);
      saveTerminalPreferences(window.localStorage, next);
      return next;
    });
  };
  // ADR0365: display-only names/tool for a default Shell running Codex; actions keep the exact session.
  const tabNames = useMemo(() => embeddedDisplayNames(entries.some(row => terminalKey(row.terminal) === activeKey) ? entries : orderedEntries,
    row => associationAvailable && online ? displayTerminalName(row, displayTerminalTool(row, sessions)) : row.terminal.display_name), [entries, orderedEntries, activeKey, entriesByKey, associationAvailable, online, sessions]);
  // Auxiliary records do not bind the terminal or authorize mutations to it.
  const observedEntry = entries.find(row => terminalKey(row.terminal) === activeKey);
  const postPrompt = observedEntry?.integration?.route === "codex_post_prompt_v1" ? observedEntry.integration : undefined;
  const currentSessionId = associationAvailable ? (historyChoice?.key === activeKey ? historyChoice.id : observedTerminalSessionId(observedEntry)) : undefined;
  const session = online ? sessions.find(row => row.id === currentSessionId && !row.stale) : undefined;
  const headingSessionId = associationAvailable ? observedTerminalSessionId(observedEntry) : undefined;
  const headingSession = online ? sessions.find(row => row.id === headingSessionId && !row.stale) : undefined;
  const openRecord = () => {
    if (!session) return;
    // A post-prompt terminal pins the exact UUID target observed when the record was opened.
    onOpenRecord({ terminalKey: activeKey, session, target: postPrompt ? terminalUuidTarget(observedEntry, session.id) : undefined });
  };
  useLayoutEffect(() => {
    setEndTarget(null); setEndCause("manual");
    setPreferencesOpen(false);
    if (controlsMenu.current) controlsMenu.current.open = false;
    setFocusRequest(value => value + 1);
  }, [selection]);
  useLayoutEffect(() => {
    if (!visible) { setPreferencesOpen(false); setEndTarget(null); }
  }, [visible]);
  useEffect(() => {
    const close = (event: PointerEvent) => {
      if (controlsMenu.current && !controlsMenu.current.contains(event.target as Node)) controlsMenu.current.open = false;
    };
    document.addEventListener("pointerdown", close, true);
    return () => document.removeEventListener("pointerdown", close, true);
  }, []);
  const workspaceKey = (event: KeyboardEvent<HTMLElement>) => {
    if (preferencesOpen && event.key === "Escape") {
      event.preventDefault(); event.stopPropagation(); setPreferencesOpen(false); return;
    }
    if (preferencesOpen && event.key === "Tab") {
      const controls = [...(root.current?.querySelectorAll<HTMLElement>(".terminal-display-settings button:not(:disabled)") ?? [])];
      // WebKit on macOS may skip buttons during native Tab navigation. Cycle
      // every step so focus cannot leave this modal for the terminal or browser.
      const current = controls.indexOf(document.activeElement as HTMLElement);
      const next = current < 0 ? event.shiftKey ? controls.length - 1 : 0
        : (current + (event.shiftKey ? -1 : 1) + controls.length) % controls.length;
      event.preventDefault(); controls[next]?.focus();
      return;
    }
    if ((event.target as HTMLElement).closest(".project-file-menu, .terminal-clipboard-menu, .catalog-menu")) return;
    if (event.key === "Escape" && controlsMenu.current?.open && (event.target as HTMLElement).closest(".terminal-actions-menu")) {
      event.preventDefault(); event.stopPropagation(); controlsMenu.current.open = false;
      controlsMenu.current.querySelector("summary")?.focus(); return;
    }
    if (event.defaultPrevented || !event.nativeEvent.isTrusted || endTarget || document.querySelector("dialog[open]")) return;
    const element = event.target as HTMLElement;
    if (element.closest("input, textarea, select, [contenteditable='true']") && !element.classList.contains("xterm-helper-textarea")) return;
    const action = terminalShortcut(event.nativeEvent, platform);
    if (!action) return;
    event.preventDefault(); event.stopPropagation();
    if (event.repeat) return;
    if (controlsMenu.current) controlsMenu.current.open = false;
    setSearchRequest(current => ({ key: focusedTerminalKey, value: current.value + 1 }));
  };
  const end = () => {
    if (!endTarget) return;
    const index = orderedEntries.findIndex(row => terminalKey(row.terminal) === terminalKey(endTarget.terminal));
    const next = orderedEntries[index + 1] ?? orderedEntries[index - 1] ?? null;
    onEndRequest(endTarget, next, endCause === "exit");
    setEndTarget(null);
    setEndCause("manual");
  };
  const promptExit = () => {
    const key = terminalKey(entry.terminal);
    if (promptedExits.current.has(key) || endTarget) return;
    promptedExits.current.add(key);
    setPreferencesOpen(false);
    setEndCause("exit");
    setEndTarget(entry);
  };
  const headingTool = headingSession?.tool ?? (associationAvailable && online && observedEntry ? displayTerminalTool(observedEntry, sessions) : entry.tool);
  // ADR0484: the status list names the same config the session list shows for this terminal.
  const currentConfig = entry.current_model_config?.tool === headingTool ? entry.current_model_config : undefined;
  const headingConfig = headingTool ? sessionModelConfigLabel(currentConfig ? { source: "saved", ...currentConfig } : headingSession?.launchConfig, currentConfig ? { source: "launch" } : headingSession?.sessionConfig) : undefined;
  const notepadTool = preferences.notepadButton === false ? null : headingTool === "claude" ? "Claude" : headingTool ? toolLabel(headingTool) : null;
  const notepadOpen = !!notepadTool && notepadKeys.has(activeKey);
  const closeNotepad = () => { toggleNotepad(activeKey, false); setFocusRequest(value => value + 1); };
  return <section ref={root} hidden={!visible} className="terminal-workspace terminal-focus" aria-label={t("内置终端工作区")} onKeyDownCapture={workspaceKey}>
    {visible ? <header className="terminal-focus-toolbar terminal-bar">
      <SessionWorkspaceHeading name={headingSession?.name ?? tabNames.get(activeKey) ?? terminal.display_name} tool={headingTool} directory={headingSession?.project ?? terminal.working_directory} sessionId={headingSession?.id} terminalKey={activeKey} recent={!!postPrompt} status={<SessionStatusButton items={sessionStatusItems({ tool: headingTool, session: headingSession, configName: headingConfig, offline: !online })} />} announce={announce} />
      <span className="workspace-toolbar-spacer" aria-hidden="true" />
      {postPrompt ? <label className="terminal-recent-session" title={t("最近发言会话可能滞后；/new 后首次发言才会更新。")}><span>{t("会话历史")}</span><select aria-label={t("会话历史")} value={historyChoice?.key === activeKey ? historyChoice.id : ""} onChange={event => setHistoryChoice(event.target.value ? { key: activeKey, id: event.target.value } : null)}>
        <option value="">{t("最近发言会话")}{postPrompt.recent ? ` · ${postPrompt.recent.session_id.split(":").at(-1)?.slice(0, 8)}` : ` · ${t("尚未关联")}`}</option>
        {(postPrompt.origins ?? []).map(origin => <option key={origin.session_id} value={origin.session_id}>{origin.session_id.split(":").at(-1)?.slice(0, 8)}</option>)}
      </select></label> : null}
      <button type="button" className="icon-button" aria-label={secondaryKey ? t("关闭终端并排拆分") : t("并排拆分终端")} title={secondaryKey ? t("关闭终端并排拆分") : orderedEntries.length > 1 ? t("并排拆分终端") : t("至少打开两个内置终端后可并排拆分")} aria-pressed={!!secondaryKey} disabled={!secondaryKey && orderedEntries.length < 2} onClick={() => {
        if (secondaryKey) setSplit(current => ({ ...current, secondaryKey: null, focused: "primary" }));
        else {
          const picked = pickSecondaryTerminal(activeKey, allTerminalKeys);
          if (picked) setSplit(current => ({ ...current, secondaryKey: picked, focused: "secondary" }));
        }
      }}><Icon name="split" /></button>
      <button type="button" className="icon-button" aria-label={t("切换配置")} title={t("切换配置")} aria-haspopup="dialog" disabled={!online} onClick={event => { if (controlsMenu.current) controlsMenu.current.open = false; onConfigSwitch(event.currentTarget); }}><Icon name="switch" /></button>
      <details ref={controlsMenu} className="terminal-actions-menu"><summary ref={controlsTrigger} aria-label={t("终端操作")} title={t("终端操作")}><Icon name="more" /></summary><div>
      <button type="button" className="text-button" disabled={!session} title={session ? t("对话记录") : t("尚未关联原生会话")} onClick={() => { if (controlsMenu.current) controlsMenu.current.open = false; openRecord(); }}><Icon name="message" />{t("对话记录")}</button>
      <button type="button" className="text-button" onClick={() => { if (controlsMenu.current) controlsMenu.current.open = false; setPreferencesOpen(true); }}><Icon name="gear" />{t("终端显示设置")}</button>
      </div></details>
      <HidePanelButton onHide={onHidePanel} />
    </header> : null}
    {visible && handoffNotice ? <div className="terminal-handoff-notice">{handoffNotice}</div> : null}
    <div ref={splitMainRef} className={`terminal-main${secondaryEntry ? " is-split" : ""}`} inert={preferencesOpen}>
      <div className="terminal-split-panes">
        <Suspense fallback={<p className="field-hint">{t("正在加载终端…")}</p>}>
          {mountedEntries.map(row => {
            const rowKey = terminalKey(row.terminal);
            const isPrimary = visible && rowKey === activeKey;
            const isSecondary = visible && secondaryEntry !== null && rowKey === secondaryKey;
            const isShown = isPrimary || isSecondary;
            const isFocused = isShown && rowKey === focusedTerminalKey;
            const flexStyle = secondaryEntry && isShown
              ? { flex: `${isPrimary ? effectiveSplit.ratio : 1 - effectiveSplit.ratio} 1 0`, order: isPrimary ? 0 : 2 }
              : undefined;
            return <div key={rowKey} className={`terminal-tab-panel${isSecondary ? " is-secondary" : ""}${secondaryEntry && isFocused ? " is-focused" : ""}`} data-terminal-key={rowKey} hidden={!isShown} style={flexStyle}
              onPointerDownCapture={() => { if (secondaryEntry) setSplit(current => ({ ...current, focused: isSecondary ? "secondary" : "primary" })); }}>
              {isSecondary ? <div className="terminal-split-header">
                <select aria-label={t("选择右侧终端")} value={secondaryKey ?? ""} onChange={event => setSplit(current => ({ ...current, secondaryKey: event.target.value || null, focused: "secondary" }))}>
                  {orderedEntries.filter(candidate => terminalKey(candidate.terminal) !== activeKey).map(candidate => {
                    const candidateKey = terminalKey(candidate.terminal);
                    return <option key={candidateKey} value={candidateKey}>{tabNames.get(candidateKey) ?? candidate.terminal.display_name}</option>;
                  })}
                </select>
                <button type="button" className="icon-button" aria-label={t("关闭右侧终端栏")} title={t("关闭右侧终端栏")} onClick={() => setSplit(current => ({ ...current, secondaryKey: null, focused: "primary" }))}><Icon name="close" /></button>
              </div> : null}
              <TerminalView platform={platform} terminal={row.terminal} shellFirst={row.shell_first === true} aiTool={row.tool === "claude" || row.tool === "codex" || row.tool === "pi" || row.tool === "antigravity"} active={isShown} interactive={!suspended && !preferencesOpen && isFocused} focusRequest={isPrimary ? focusRequest : 0} searchRequest={searchRequest.key === rowKey ? searchRequest.value : 0} preferences={preferences} onEnded={isPrimary && !suspended ? promptExit : undefined} onForegroundChange={isShown ? refresh : undefined} onFileLink={onFileLink} onReadRecord={onReadRecord} onSendToAi={onSendToAi} />
            </div>;
          })}
        </Suspense>
        {secondaryEntry ? <Splitter orientation="vertical" className="terminal-split-divider" label={t("调整并排终端宽度")}
          value={Math.round(effectiveSplit.ratio * 100)} min={25} max={75}
          onDragStart={() => { splitOriginRatio.current = effectiveSplit.ratio; }}
          onChange={delta => setSplit(current => ({ ...current, ratio: clampTerminalSplitRatio(splitOriginRatio.current + delta / Math.max(1, splitMainRef.current?.clientWidth ?? 1)) }))}
          onStep={dir => setSplit(current => ({ ...current, ratio: clampTerminalSplitRatio(current.ratio + dir * 0.05) }))}
          onCommit={() => undefined} /> : null}
      </div>
      {visible && notepadTool ? <div className="terminal-input-bar">
        <button type="button" className="terminal-notepad-toggle" title={t("编辑框：多行编辑后复制到终端")} aria-pressed={notepadOpen} onClick={() => { if (controlsMenu.current) controlsMenu.current.open = false; if (notepadOpen) closeNotepad(); else toggleNotepad(activeKey, true); }}><Icon name="notepad" />{t("编辑框")}</button>
      </div> : null}
    </div>
    {visible && notepadOpen ? <TerminalNotepad key={activeKey} tool={notepadTool} text={notepadDrafts.get(activeKey) ?? ""} position={notepadPosition} inert={preferencesOpen}
      onChange={text => setNotepadDraft(activeKey, text)} onMove={setNotepadPosition} onClose={closeNotepad}
      translation={notepadTranslations.translations.get(activeKey) ?? CLOSED_TRANSLATION} choice={notepadTranslations.choice} onChoice={notepadTranslations.setChoice}
      onToggleTranslation={() => notepadTranslations.toggle(activeKey)} onCancelTranslation={() => notepadTranslations.cancel(activeKey)}
      onTranslate={(choice, force) => void notepadTranslations.run(activeKey, notepadDrafts.get(activeKey) ?? "", choice, force)} /> : null}
    {preferencesOpen ? <Modal title={t("终端显示设置")} className="terminal-display-settings" dismissOnEscape returnFocus={controlsTrigger} onClose={() => setPreferencesOpen(false)}>
      <div className="terminal-display-fields">
        <div className="terminal-preference-row"><span>{t("字号")}</span><button type="button" className="icon-button" aria-label={t("减小字号")} disabled={preferences.fontSize <= TERMINAL_FONT_SIZE.min} onClick={() => adjustPreferences({ fontSize: -TERMINAL_FONT_SIZE.step })}>−</button><output aria-label={t("当前字号")}>{preferences.fontSize}</output><button type="button" className="icon-button" aria-label={t("增大字号")} disabled={preferences.fontSize >= TERMINAL_FONT_SIZE.max} onClick={() => adjustPreferences({ fontSize: TERMINAL_FONT_SIZE.step })}>+</button></div>
        <div className="terminal-preference-row"><span>{t("行高")}</span><button type="button" className="icon-button" aria-label={t("减小行高")} disabled={preferences.lineHeight <= TERMINAL_LINE_HEIGHT.min} onClick={() => adjustPreferences({ lineHeight: -TERMINAL_LINE_HEIGHT.step })}>−</button><output aria-label={t("当前行高")}>{preferences.lineHeight.toFixed(1)}</output><button type="button" className="icon-button" aria-label={t("增大行高")} disabled={preferences.lineHeight >= TERMINAL_LINE_HEIGHT.max} onClick={() => adjustPreferences({ lineHeight: TERMINAL_LINE_HEIGHT.step })}>+</button></div>
        <div className="terminal-preference-switch"><span><strong>{t("显示编辑框按钮")}</strong><small>{t("在 Claude/Codex 终端下方显示“编辑框”按钮。关闭后已有草稿仍保留。")}</small></span>
          <button type="button" role="switch" aria-label={t("显示编辑框按钮")} aria-checked={preferences.notepadButton !== false} className={`switch ${preferences.notepadButton !== false ? "on" : ""}`} onClick={() => adjustPreferences({ notepadButton: preferences.notepadButton === false })} /></div>
        <div className="terminal-preference-switch"><span><strong>{t("划词翻译按钮")}</strong><small>{t("在终端中选中文字后，在旁边显示翻译按钮。")}</small></span>
          <button type="button" role="switch" aria-label={t("划词翻译按钮")} aria-checked={preferences.selectionTranslate !== false} className={`switch ${preferences.selectionTranslate !== false ? "on" : ""}`} onClick={() => adjustPreferences({ selectionTranslate: preferences.selectionTranslate === false })} /></div>
        <button type="button" className="text-button terminal-display-reset" onClick={resetPreferences}>{t("恢复默认显示")}</button>
      </div>
    </Modal> : null}
    {endTarget ? <Modal title={endCause === "exit" ? t("关闭终端") : t("结束终端")} onClose={() => { setEndTarget(null); setEndCause("manual"); }}><p>{endCause === "exit" ? t("终端进程已退出，是否关闭这个终端界面？") : t("结束「{name}」将停止其中的进程。仅返回列表或切换页面会保留进程。", { name: endTarget.terminal.display_name })}</p><div className="modal-actions"><button className="button subtle" onClick={() => { setEndTarget(null); setEndCause("manual"); }}>{endCause === "exit" ? t("保留查看") : t("取消")}</button><button className="button danger" onClick={() => void end()}>{endCause === "exit" ? t("关闭终端") : t("确认结束终端")}</button></div></Modal> : null}
  </section>;
}

export function NativeSessionFiles({ session, onClose }: { session: SessionSummary; onClose: () => void }) {
  const target = useMemo<WorkspaceTarget>(() => ({ kind: "session", session_id: session.id, expected_directory: session.project }), [session.id, session.project]);
  return <Modal title={t("项目目录")} wide onClose={onClose}><ProjectFiles target={target} directory={session.project} /></Modal>;
}


/** ADR0382/ADR0427: without an open built-in terminal the terminal area stays, blank, inside the workbench. */
/** ADR0438/ADR0459: active shortcuts listed on the blank centre, reflecting user customization. */
export function blankPaneShortcuts(platform: Platform): { label: string; keys: string }[] {
  const mac = platform === "macos";
  const single = (label: string, keys: string) => keys ? [{ label, keys }] : [];
  const editorFind = shortcutLabel("editorFind", platform);
  const editorReplace = shortcutLabel("editorReplace", platform);
  const editorSearchKeys = [editorFind, editorReplace].filter(Boolean).join(" / ");
  return [
    ...single(t("打开命令面板"), shortcutLabel("commandPalette", platform)),
    ...single(t("打开全局设置"), shortcutLabel("openSettings", platform)),
    ...single(t("快速打开文件"), shortcutLabel("quickOpen", platform)),
    ...single(t("在文件中搜索"), shortcutLabel("searchFiles", platform)),
    ...single(t("打开 Git 视图"), shortcutLabel("showGit", platform)),
    ...single(t("切换左侧边栏"), shortcutLabel("toggleLeftPane", platform)),
    ...single(t("切换底部终端区"), shortcutLabel("toggleBottomPane", platform)),
    ...single(t("关闭当前标签"), shortcutLabel("closeTab", platform)),
    ...single(t("重新打开关闭的标签"), shortcutLabel("reopenTab", platform)),
    { label: t("在标签间切换"), keys: "Ctrl+Tab" },
    ...single(t("在终端输出中查找"), shortcutLabel("terminalFind", platform)),
    ...single(t("编辑器查找 / 替换"), editorSearchKeys),
    { label: t("终端复制 / 粘贴"), keys: mac ? "⌘C / ⌘V" : "Ctrl+Shift+C / Ctrl+V" },
    ...single(t("保存文件"), shortcutLabel("saveFile", platform)),
  ];
}

/** ADR0542: `menuItems` gives the pane's empty space (around the welcome text and shortcut list) a right-click menu. */
export function BlankTerminalPane({ onCreate, disabled, hidden = false, onHidePanel, shortcuts, menuItems }: { onCreate: () => void; disabled: boolean; hidden?: boolean; onHidePanel?: () => void; shortcuts?: Platform; menuItems?: () => PopupMenuItem[] }) {
  useShortcutOverrides();
  const blank = useBlankAreaMenu();
  return <section hidden={hidden} className="terminal-workspace terminal-workspace-blank" aria-label={t("内置终端工作区")} {...(menuItems ? { tabIndex: -1, ...blank.handlers } : {})}>
    {onHidePanel ? <div className="terminal-blank-bar"><HidePanelButton onHide={onHidePanel} /></div> : null}
    <div className="terminal-blank-state">
      <Icon name="terminal" />
      <p>{t("还没有打开的内置终端。可在右侧会话列表选择，或新建一个会话。")}</p>
      <button type="button" className="button primary" disabled={disabled} onClick={onCreate}><Icon name="plus" />{t("新建一个会话")}</button>
      {shortcuts ? <section className="terminal-blank-shortcuts" aria-label={t("常用快捷键")}>
        <h3>{t("常用快捷键")}</h3>
        <dl>{blankPaneShortcuts(shortcuts).map(row => <div key={row.label}><dt>{row.label}</dt><dd>{row.keys.split(" / ").map((key, index) => <span key={key}>{index ? " / " : null}<kbd>{key}</kbd></span>)}</dd></div>)}</dl>
      </section> : null}
    </div>
    {menuItems ? <BlankAreaPopup label={t("终端区菜单")} menu={blank} items={menuItems} /> : null}
  </section>;
}
