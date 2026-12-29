import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { SerializeAddon } from "@xterm/addon-serialize";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import { WebglAddon } from "@xterm/addon-webgl";
import { SearchAddon } from "@xterm/addon-search";
import "@xterm/xterm/css/xterm.css";
import { TerminalNotices } from "./TerminalNotices";
import { copyText, Icon, Modal } from "../../components/ui";
import { InputCoalescer } from "./inputCoalescer";
import { translate as t } from "../../i18n";
import { DEFAULT_TERMINAL_PREFERENCES, TERMINAL_FONT_FAMILY, TERMINAL_SCROLLBACK, type TerminalPreferences } from "./terminalPreferences";
import { workspaceStatus, type TerminalOutput, type TerminalSummary } from "./api";
import { parseTerminalOscUri, terminalPaste, type TerminalLinkHandler, type TerminalLinkTarget, type TerminalRecord, type TerminalRecordReader } from "./terminalActions";
import { WORKSPACE_PATH_DRAG, draggedWorkspacePath, dropPathText } from "./terminalDrop";
import { terminalLinkProvider } from "./terminalLinks";
import { terminalRecordLinkProvider } from "./terminalRecordLinks";
import type { Platform } from "../../lib/model";
import { installTerminalClipboard, type ClipboardMenu } from "./terminalClipboard";
import { terminalEditingKey } from "./terminalEditingKeys";
import { TerminalClipboardMenu } from "./TerminalClipboardMenu";
import { TerminalTranslatePopover, TranslateSelectionButton, type SelectionTranslate, type TranslatePosition } from "./TerminalTranslate";
import { TerminalOutputFrames } from "./terminalOutputFrames";
import { TerminalSelectionOutput } from "./terminalSelectionOutput";
import { TerminalWheelNavigation } from "./terminalWheel";
import { installTerminalClick } from "./terminalClick";
import { installSelectionDragThreshold } from "./terminalSelectionDrag";
import { terminalRecovery } from "./terminalRecovery";
import { terminalAppearance, watchAppearance } from "./terminalTheme";
import { installInverseContrastFix } from "./terminalInverseContrast";
import { TOOL_EXIT_HINT_DELAY_MS, ToolExitWatch } from "./toolExitWatch";
import { subscribeTerminalInsert } from "./terminalInject";
import { extractTerminalBlocks, type TerminalCommandBlock } from "./terminalBlocks";
import { formatTerminalContext } from "../workbench/aiContext";
import { TerminalImeController } from "./terminalIme";

/** ADR0373: how long to keep the old frame after a PTY resize when the program does not redraw. */
const RESIZE_REDRAW_FALLBACK_MS = 120;
/** ADR0590: how long the one-row-taller size of a requested redraw lasts, so the program sees both changes. */
const REPAINT_HOLD_MS = 150;
const REPAINT_RETRY_MS = 200;
const REPAINT_ATTEMPTS = 25;
/** ADR0417: fast initial status retry while waiting for a fresh shell-first Host to settle input_ready. */
const INITIAL_STATUS_RETRY_MS = 50;
const INITIAL_STATUS_FAST_RETRIES = 20;
/** ADR0562: how long one conversation read answers hovers over underlined text. */
const RECORD_LINK_CACHE_MS = 3000;


export default function TerminalView({ terminal, platform, shellFirst = false, interactive = true, active = true, focusRequest = 0, searchRequest = 0, preferences = DEFAULT_TERMINAL_PREFERENCES, aiTool = false, onEnded, onForegroundChange, onLink, onReadRecord, onSendToAi }: { terminal: TerminalSummary; platform: Platform; shellFirst?: boolean; aiTool?: boolean; interactive?: boolean; active?: boolean; focusRequest?: number; searchRequest?: number; preferences?: TerminalPreferences; onEnded?: () => void; onForegroundChange?: () => void | Promise<unknown>;
  /** ADR0446: opens a file link inside a workspace root in the built-in editor; false falls back to the confirmation. */
  onLink?: TerminalLinkHandler;
  /** ADR0562: resolves underlined Markdown labels whose target the program did not send. */
  onReadRecord?: TerminalRecordReader;
  /** ADR0460: sends selected terminal output into the AI prompt/notepad. */
  onSendToAi?: (text: string) => void }) {
  const xtermRef = useRef<Terminal | null>(null);
  const wheelRef = useRef<TerminalWheelNavigation | null>(null);
  const clickRef = useRef<ReturnType<typeof installTerminalClick> | null>(null);
  const interactiveRef = useRef(interactive);
  const activeRef = useRef(active);
  const preferencesRef = useRef(preferences);
  const aiToolRef = useRef(aiTool);
  const foregroundRef = useRef<"unknown" | "tool" | "shell">("unknown");
  const fitRef = useRef<(() => void) | null>(null);
  const resumeRef = useRef<(() => void) | null>(null);
  const pauseRef = useRef<(() => void) | null>(null);
  const endedCallback = useRef(onEnded);
  const foregroundCallback = useRef(onForegroundChange);
  useLayoutEffect(() => { foregroundCallback.current = onForegroundChange; }, [onForegroundChange]);
  useLayoutEffect(() => { endedCallback.current = onEnded; }, [onEnded]);
  const linkCallback = useRef(onLink);
  useLayoutEffect(() => { linkCallback.current = onLink; }, [onLink]);
  const recordCallback = useRef(onReadRecord);
  useLayoutEffect(() => { recordCallback.current = onReadRecord; }, [onReadRecord]);
  const focusTerminal = () => {
    // A late mount must not steal focus from typing in a side pane, a menu, a record tab or an open dialog.
    if (!activeRef.current || !interactiveRef.current || document.hidden || document.querySelector("dialog[open]")
      || (document.activeElement instanceof HTMLElement && document.activeElement.closest(".workbench-side :is(input, textarea, select), .workbench-tabs, .catalog-menu, .project-file-menu, .terminal-notepad, .terminal-translate"))) return;
    xtermRef.current?.focus();
  };
  useLayoutEffect(() => {
    activeRef.current = active;
    interactiveRef.current = interactive;
    if (!active) pauseRef.current?.();
    if (!active || !interactive) xtermRef.current?.blur();
    else focusTerminal();
  }, [active, interactive, focusRequest]);
  useLayoutEffect(() => {
    if (active) { fitRef.current?.(); resumeRef.current?.(); }
  }, [active]);
  useLayoutEffect(() => { preferencesRef.current = preferences; }, [preferences]);
  useLayoutEffect(() => { aiToolRef.current = aiTool; }, [aiTool]);
  useLayoutEffect(() => {
    const xterm = xtermRef.current;
    if (!xterm) return;
    xterm.options.fontSize = preferences.fontSize;
    xterm.options.lineHeight = preferences.lineHeight;
    fitRef.current?.();
  }, [preferences.fontSize, preferences.lineHeight]);
  const element = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);
  const [connectionLost, setConnectionLost] = useState(false);
  const [historyGap, setHistoryGap] = useState(false);
  const [inputPending, setInputPending] = useState(false);
  const discardInput = useRef<(() => void) | null>(null);
  const [inputRejection, setInputRejection] = useState<string | null>(null);
  const [readRetry, setReadRetry] = useState(0);
  const [ended, setEnded] = useState(false);
  const [hostState, setHostState] = useState<"unknown" | "tool" | "shell">("unknown");
  const [hostError, setHostError] = useState(false);
  const [toolExitNotice, setToolExitNotice] = useState(false);
  const [toolExiting, setToolExiting] = useState(false);
  const key = `${terminal.terminal_id}:${terminal.host_generation}`;
  const [unconfirmed, setUnconfirmed] = useState(() => terminalRecovery.input(key));
  const inputBlocked = useRef(true);
  const connected = useRef(false);
  const hostReady = useRef(false);
  const searchAddonRef = useRef<SearchAddon | null>(null);
  const searchQuery = useRef("");
  const searchInput = useRef<HTMLInputElement>(null);
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchTerm, setSearchTerm] = useState("");
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [wholeWord, setWholeWord] = useState(false);
  const [regexSearch, setRegexSearch] = useState(false);
  const [searchResults, setSearchResults] = useState({ resultIndex: -1, resultCount: 0 });
  const oscMarkers = useRef<Set<number>>(new Set());
  const [blocksOpen, setBlocksOpen] = useState(false);
  const [blocks, setBlocks] = useState<TerminalCommandBlock[]>([]);
  const [expandedBlock, setExpandedBlock] = useState<string | null>(null);
  const [pastePreview, setPastePreview] = useState<string | null>(null);
  const pendingPaste = useRef<string | null>(null);
  const submitPaste = useRef<(() => void) | null>(null);
  const linkInFlight = useRef(false);
  const clipboardRef = useRef<ReturnType<typeof installTerminalClipboard> | null>(null);
  const [clipboardMenu, setClipboardMenu] = useState<ClipboardMenu | null>(null);
  // ADR0573: the button beside a fresh selection, then the popover opened from it.
  const [translateOffer, setTranslateOffer] = useState<SelectionTranslate | null>(null);
  const [translating, setTranslating] = useState<(SelectionTranslate & { id: number }) | null>(null);
  // ADR0591: where the open popover was dragged to; kept when a new selection replaces its text.
  const [translateMoved, setTranslateMoved] = useState<TranslatePosition | null>(null);
  const [clipboardFeedback, setClipboardFeedback] = useState<{ text: string; failed: boolean } | null>(null);
  useEffect(() => {
    if (!clipboardFeedback) return;
    const timer = setTimeout(() => setClipboardFeedback(null), 3000);
    return () => clearTimeout(timer);
  }, [clipboardFeedback]);
  useLayoutEffect(() => { if (searchOpen || pastePreview !== null || clipboardMenu) clickRef.current?.cancel(); if (searchOpen || pastePreview !== null) clipboardRef.current?.invalidate(); }, [searchOpen, pastePreview, clipboardMenu]);
  const clearActions = () => { clickRef.current?.cancel(); wheelRef.current?.reset(); clipboardRef.current?.invalidate(); pendingPaste.current = null; setPastePreview(null); };
  useLayoutEffect(() => {
    if (!active || !interactive) { clearActions(); setSearchOpen(false); searchAddonRef.current?.clearDecorations(); }
  }, [active, interactive]);
  useEffect(() => { if (searchRequest && activeRef.current) setSearchOpen(true); }, [searchRequest]);
  useLayoutEffect(() => { fitRef.current?.(); if (searchOpen) searchInput.current?.focus(); }, [searchOpen, searchRequest]);
  const find = (previous = false, incremental = false) => {
    const search = searchAddonRef.current;
    if (!search || !searchTerm) { search?.clearDecorations(); setSearchResults({ resultIndex: -1, resultCount: 0 }); return; }
    const query = JSON.stringify([searchTerm, caseSensitive, wholeWord, regexSearch]);
    if (incremental && searchQuery.current !== query) { search.clearDecorations(); xtermRef.current?.clearSelection(); }
    searchQuery.current = query;
    const options = { caseSensitive, wholeWord, regex: regexSearch, incremental, decorations: terminalAppearance(getComputedStyle(element.current ?? document.documentElement)).search };
    try {
      if (previous) search.findPrevious(searchTerm, options);
      else search.findNext(searchTerm, options);
    } catch { setSearchResults({ resultIndex: -1, resultCount: 0 }); }
  };
  const refreshBlocks = () => {
    const xterm = xtermRef.current;
    if (!xterm) return;
    const buf = xterm.buffer.active;
    const total = buf.length;
    const from = Math.max(0, total - 1500);
    const lines: string[] = [];
    for (let i = from; i < total; i += 1) lines.push(buf.getLine(i)?.translateToString(true) ?? "");
    setBlocks(extractTerminalBlocks(lines, oscMarkers.current, from));
  };
  const closeSearch = () => { setSearchOpen(false); searchAddonRef.current?.clearDecorations(); xtermRef.current?.clearSelection(); if (activeRef.current && interactiveRef.current) xtermRef.current?.focus(); };
  useEffect(() => {
    const node = element.current;
    if (!node) return;
    inputBlocked.current = true; connected.current = false; hostReady.current = false;
    const recoveryLease = terminalRecovery.acquire(key);
    let stopped = false, writing = false, queuedBytes = 0, inFlight = "", exitNotified = false;
    let coalescer: InputCoalescer | undefined;
    let sequence = 0, timer: ReturnType<typeof setTimeout> | undefined, resizeTimer: ReturnType<typeof setTimeout> | undefined, resizeRetryTimer: ReturnType<typeof setTimeout> | undefined;
    let statusTimer: ReturnType<typeof setInterval> | undefined, statusRetryTimer: ReturnType<typeof setTimeout> | undefined;
    let statusFastRetries = 0;
    let pendingSize: { rows: number; columns: number } | null = null, resizing = false, polling = false, statusPolling = false, endedLocally = false;
    let lastSize: { rows: number; columns: number } | null = null;
    let deferredSize: { rows: number; columns: number } | null = null, deferredSizeTimer: ReturnType<typeof setTimeout> | undefined;
    let inFlightSize: { rows: number; columns: number } | null = null, readDeferredByResize = false;
    // ADR0590: the size this view wants; replayed output may temporarily need the grid it was produced for.
    let viewSize: { rows: number; columns: number } | null = null;
    let repaintTimer: ReturnType<typeof setTimeout> | undefined, repaintAttempts = 0, repaintWhenShown = false, endRepaintHold: (() => void) | null = null;
    let firstOutput = true;
    let resizeFailures = 0, lastToolExitCount: number | null = null, lastForegroundSequence: number | null = null;
    const queue: string[] = [];
    // ADR0383: a foreground AI tool that released the terminal after an exit request is still shutting down.
    const exitWatch = new ToolExitWatch();
    let exitHintTimer: ReturnType<typeof setTimeout> | undefined;
    const updateExiting = () => {
      if (stopped) return;
      if (!shellFirst || endedLocally || !exitWatch.observe(foregroundRef.current, xterm.modes.bracketedPasteMode, Date.now())) {
        clearTimeout(exitHintTimer); exitHintTimer = undefined; setToolExiting(false); return;
      }
      exitHintTimer ??= setTimeout(() => { if (!stopped && exitWatch.exiting) setToolExiting(true); }, TOOL_EXIT_HINT_DELAY_MS);
    };
    let hoverInput: (() => string | null) | null = null;
    let readRequested = false;
    const saved = terminalRecovery.screen(key);
    let restoring = !!saved;
    const initial = preferencesRef.current;
    const look = terminalAppearance(getComputedStyle(node));
    const xterm = new Terminal({ scrollback: TERMINAL_SCROLLBACK, fontSize: initial.fontSize, lineHeight: initial.lineHeight, fontFamily: TERMINAL_FONT_FAMILY, cursorBlink: true, allowProposedApi: true, theme: look.theme, minimumContrastRatio: look.minimumContrastRatio });
    const selectionOutput = new TerminalSelectionOutput();
    let frames = new TerminalOutputFrames();
    let historyIncomplete = false;
    let writeFlight: Promise<void> = Promise.resolve();
    const fit = new FitAddon(); xterm.loadAddon(fit);
    // Unicode 11 rules are exposed through xterm's proposed API surface.
    const unicode = new Unicode11Addon(); xterm.loadAddon(unicode); xterm.unicode.activeVersion = "11";
    const serialize = new SerializeAddon(); xterm.loadAddon(serialize);
    let webgl: WebglAddon | undefined;
    xterm.parser.registerOscHandler(52, () => true);
    xterm.open(node); xtermRef.current = xterm;
    // ADR0370: keep SGR 7 inverse text intact under the contrast floor in the DOM renderer.
    installInverseContrastFix(xterm);
    // ADR0364: recolor in place when the interface appearance changes; content and scrollback stay.
    const unwatchAppearance = watchAppearance(() => {
      const next = terminalAppearance(getComputedStyle(node));
      xterm.options.theme = next.theme; xterm.options.minimumContrastRatio = next.minimumContrastRatio;
    });
    const search = new SearchAddon({ highlightLimit: 1000 }); xterm.loadAddon(search); searchAddonRef.current = search;
    const searchEvents = search.onDidChangeResults(result => { if (!stopped) setSearchResults(result); });
    const activateTerminalLink = (event: MouseEvent, link: TerminalLinkTarget) => {
      event.preventDefault();
      if (!event.isTrusted || stopped || !activeRef.current || !interactiveRef.current || document.hidden || document.querySelector("dialog[open]")) return;
      clickRef.current?.cancel();
      const open = linkCallback.current;
      if (!open || linkInFlight.current) return;
      linkInFlight.current = true;
      void open(terminal, link).catch(() => undefined).then(() => { linkInFlight.current = false; });
    };
    const links = xterm.registerLinkProvider(terminalLinkProvider(xterm, activateTerminalLink));
    let recordLinkHovered = false;
    let record: { at: number; value: Promise<TerminalRecord> } | null = null;
    const recordLinks = xterm.registerLinkProvider(terminalRecordLinkProvider(xterm, {
      record: () => {
        if (stopped || !activeRef.current || !interactiveRef.current) return null;
        // Redraws re-query the hovered row; one read serves them for a few seconds.
        if (record && performance.now() - record.at < RECORD_LINK_CACHE_MS) return record.value;
        const value = recordCallback.current?.(terminal);
        record = value ? { at: performance.now(), value } : null;
        return value ?? null;
      },
      activate: activateTerminalLink,
      hover: hovering => { recordLinkHovered = hovering; },
    }));
    // ADR0417: instantiate WebglAddon directly instead of probing with an extra throwaway WebGL2 canvas.
    try {
      webgl = new WebglAddon();
      webgl.onContextLoss(() => { try { webgl?.dispose(); } catch { /* Fall back to DOM. */ } webgl = undefined; });
      xterm.loadAddon(webgl);
    } catch { webgl = undefined; }
    focusTerminal();
    // ADR0547: admit validated OSC 8 http(s) and local file:// hyperlinks through the same safe handler.
    xterm.options.linkHandler = {
      allowNonHttpProtocols: true,
      activate: (event, uri, range) => {
        const target = parseTerminalOscUri(uri);
        if (!target) return;
        // ADR0584: the row's own text goes along so a disguised address is not opened.
        const shown = xterm.buffer.active.getLine(range.start.y - 1)?.translateToString(true, range.start.x - 1, range.end.y === range.start.y ? range.end.x : undefined) ?? "";
        const wraps = range.end.y > range.start.y || range.end.x >= xterm.cols;
        activateTerminalLink(event, target.kind === "url" ? { ...target, shown, ...(wraps ? { shownWraps: true } : {}) } : target);
      },
    };
    setError(recoveryLease ? null : t("未确认输入缓存已满，请先核对并关闭其他终端。")); setInputRejection(null); setEnded(false); setHostState("unknown"); foregroundRef.current = "unknown"; setHostError(false); setToolExitNotice(false); setToolExiting(false);
    setConnectionLost(false); setHistoryGap(false); setUnconfirmed(terminalRecovery.input(key));
    setInputPending(!!terminalRecovery.pending(key));
    void terminalRecovery.pending(key)?.then(() => { if (!stopped) setInputPending(false); }, () => { if (!stopped) setInputPending(false); });
    const target = { terminal_id: terminal.terminal_id, host_generation: terminal.host_generation };
    const remember = (extra = "") => {
      const text = (inFlight + queue.join("") + (coalescer?.pendingText() ?? "") + extra).slice(0, 65536);
      if (text) { terminalRecovery.rememberInput(key, text); if (!stopped) setUnconfirmed(text); }
    };
    const clearPending = () => {
      queue.length = 0; queuedBytes = 0; hoverInput = null;
      coalescer?.clear();
      ime.reset();
    };
    pauseRef.current = () => {
      // Retaining a hidden renderer must keep the old unmount safety boundary:
      // queued or unresolved keystrokes are held for explicit review, never replayed.
      remember(); inputBlocked.current = true; hostReady.current = false;
      clearPending(); clearTimeout(timer);
    };
    discardInput.current = () => {
      if (stopped || !recoveryLease?.valid() || !!terminalRecovery.pending(key) || !connected.current || (shellFirst && !hostReady.current) || endedLocally) return;
      clearActions(); clearPending(); inFlight = "";
      terminalRecovery.discardInput(key); setUnconfirmed(""); setError(null); inputBlocked.current = false;
    };
    const block = (extra = "") => {
      clearActions();
      inputBlocked.current = true;
      remember(extra);
      clearPending();
      if (!stopped) setError(t("终端 Host 不可用或输入结果未确认。输入已暂停，请返回列表结束该终端后重新创建；未自动重发。"));
    };
    const pauseForHost = () => {
      clearActions();
      hostReady.current = false;
      if (!inputBlocked.current) remember();
      inputBlocked.current = true;
      clearPending();
      if (!stopped) setHostError(true);
    };
    const send = async () => {
      if (writing || stopped || inputBlocked.current || !recoveryLease?.valid()) return;
      writing = true;
      while ((queue.length || hoverInput) && !stopped && !inputBlocked.current) {
        const hover = queue.length ? null : hoverInput;
        if (hover) hoverInput = null;
        const text = hover ? hover() : queue.shift()!;
        if (!text) continue;
        if (!hover) queuedBytes -= new TextEncoder().encode(text).length;
        inFlight = text;
        const operationId = crypto.randomUUID();
        try {
          const request = invoke<{ acknowledgement: { operation_id: string; disposition: string } }>("workspace_input", { request: { ...target, operation_id: operationId, input: { kind: "text", text } } });
          terminalRecovery.track(key, request); setInputPending(true);
          const settled = () => { if (!stopped) setInputPending(false); };
          void request.then(settled, settled);
          const result = await request;
          if (stopped) return;
          if (result?.acknowledgement?.operation_id !== operationId || result.acknowledgement.disposition !== "confirmed") throw new Error();
          inFlight = "";
          readRequested = true;
          if (!polling) { clearTimeout(timer); void poll(); }
        } catch { if (!stopped) block(); break; }
      }
      writing = false;
    };
    const enqueue = (text: string) => {
      if (!text || stopped || inputBlocked.current || pendingPaste.current || !interactiveRef.current || !activeRef.current || document.hidden) return;
      const bytes = new TextEncoder().encode(text).length;
      if (text.includes("\0") || bytes > 16 * 1024 || queuedBytes + bytes > 64 * 1024 || queue.length >= 256) {
        setInputRejection(t("输入未发送：内容包含空字符、超过 16KiB 或发送队列已满，请缩短后重试。"));
        return;
      }
      setInputRejection(null);
      exitWatch.input(text, Date.now());
      queuedBytes += bytes; queue.push(text); void send();
    };
    // Coalesce printable keystrokes for a short window so fast typing does not
    // create one RPC per character. Non-printable keys flush first to keep order.
    coalescer = new InputCoalescer(enqueue);
    submitPaste.current = () => {
      const text = pendingPaste.current;
      pendingPaste.current = null; setPastePreview(null);
      if (!text || stopped || inputBlocked.current || !connected.current || !activeRef.current || !interactiveRef.current || document.hidden) return;
      const value = terminalPaste(text, xterm.modes.bracketedPasteMode);
      if (value) enqueue(value);
      else setInputRejection(t("输入未发送：内容包含空字符、超过 16KiB 或发送队列已满，请缩短后重试。"));
    };
    const flushPending = () => coalescer?.flush();
    // ADR0366: between a PTY resize and the matching xterm resize, pointer reports would map to the old grid.
    const differs = (size: { rows: number; columns: number } | null) => !!size && (size.rows !== xterm.rows || size.columns !== xterm.cols);
    const gridChanging = () => !!deferredSize || differs(pendingSize) || differs(inFlightSize);
    const click = installTerminalClick(xterm, node, {
      mouse: () => selectionOutput.mouse,
      revision: () => selectionOutput.mouseRevision,
      canInteract: () => !stopped && !gridChanging() && connected.current && !inputBlocked.current && activeRef.current && interactiveRef.current && !pendingPaste.current && ime.state === "idle" && !node.closest("[inert]") && !node.parentElement?.querySelector(".terminal-search") && !document.querySelector("dialog[open], .terminal-clipboard-menu"),
      send: text => { hoverInput = null; flushPending(); enqueue(text); },
      hover: read => { flushPending(); hoverInput = read; void send(); },
      handledByLink: () => recordLinkHovered,
    });
    clickRef.current = click;
    // ADR0372: a click with hand jitter must not start a selection; dragging past 3px does.
    const selectionDrag = installSelectionDragThreshold(node);
    const wheel = new TerminalWheelNavigation(); wheelRef.current = wheel;
    const handleWheel = (event: WheelEvent) => {
      if (!event.isTrusted || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) { wheel.reset(); return false; }
      if (selectionOutput.mouse.tracking < 1000 && xterm.buffer.active.type !== "alternate") { wheel.reset(); return true; }
      event.preventDefault();
      if (stopped || !connected.current || inputBlocked.current || !activeRef.current || !interactiveRef.current || document.hidden || pendingPaste.current || ime.state !== "idle" || node.closest("[inert]") || document.querySelector("dialog[open]")) { wheel.reset(); return false; }
      const screen = node.querySelector(".xterm-screen")?.getBoundingClientRect();
      if (!screen) { wheel.reset(); return false; }
      const text = wheel.sequence(event, { left: screen.left, top: screen.top, width: screen.width, height: screen.height, rows: xterm.rows, columns: xterm.cols, alternate: xterm.buffer.active.type === "alternate", applicationCursor: xterm.modes.applicationCursorKeysMode }, selectionOutput.mouse);
      if (text) { flushPending(); enqueue(text); }
      return false;
    };
    // xterm 6 scrollable elements can stop bubbling; admit trusted app gestures before them.
    const wheelEvent = (event: WheelEvent) => {
      if (!handleWheel(event)) { event.preventDefault(); event.stopPropagation(); }
    };
    node.addEventListener("wheel", wheelEvent, { capture: true, passive: false });
    const queueText = (text: string) => {
      if (!text || stopped || inputBlocked.current || pendingPaste.current || !interactiveRef.current || !activeRef.current || document.hidden) return;
      coalescer?.push(text);
    };
    const ime = new TerminalImeController<HTMLTextAreaElement>({
      onBeforeCompose: flushPending,
      onCommit: queueText,
      canRefocus: () => !stopped && activeRef.current && interactiveRef.current && !document.hidden && !document.querySelector("dialog[open]"),
      isFocusedTarget: target => document.activeElement === target,
    });
    // onData mixes device replies with user input. Use onKey's trusted DOM event
    // and committed DOM text instead, so no output-generated response is forwarded.
    const input = xterm.onKey(({ key, domEvent }) => {
      if (!domEvent.isTrusted || domEvent.isComposing) return;
      domEvent.preventDefault();
      const printable = domEvent.key.length === 1 && !domEvent.ctrlKey && !domEvent.metaKey && !domEvent.altKey;
      if (printable) queueText(key);
      else { flushPending(); enqueue(key); }
    });
    const compositionStart = (event: CompositionEvent) => ime.compositionStart(event);
    const compositionUpdate = (event: CompositionEvent) => ime.compositionUpdate(event);
    const compositionEnd = (event: CompositionEvent) => ime.compositionEnd(event);
    const committedText = (event: Event) => ime.input(event as InputEvent);
    const imeKeyDown = (event: KeyboardEvent) => {
      const target = event.target instanceof HTMLTextAreaElement && event.target.classList.contains("xterm-helper-textarea")
        ? event.target
        : null;
      ime.keyDown(event, target);
    };
    const receivePaste = (text: string) => {
      if (!text || stopped || inputBlocked.current || !interactiveRef.current || !activeRef.current || document.hidden || pendingPaste.current) return;
      const value = terminalPaste(text, xterm.modes.bracketedPasteMode);
      if (!value) { setInputRejection(t("输入未发送：内容包含空字符、超过 16KiB 或发送队列已满，请缩短后重试。")); return; }
      flushPending();
      // ADR0380/ADR0390/ADR0406: Claude/Codex/pi/agy in the foreground receive a bracketed paste as an editable draft, so no preview is needed.
      const aiInput = aiToolRef.current && (!shellFirst || foregroundRef.current === "tool");
      if (!aiInput && preferencesRef.current.previewMultilinePaste !== false && /[\r\n]/.test(text)) {
        pendingPaste.current = text; setPastePreview(text);
      } else enqueue(value);
    };
    const clipboard = installTerminalClipboard(xterm, node, {
      platform,
      preferences: () => preferencesRef.current,
      canCopy: () => !stopped && activeRef.current && interactiveRef.current && !document.hidden && !document.querySelector("dialog[open]"),
      canPaste: () => connected.current && !inputBlocked.current && !pendingPaste.current,
      acceptPaste: receivePaste,
      editingKey: event => {
        const text = terminalEditingKey(event, platform, xterm.buffer.active.type === "alternate");
        if (!text) return false;
        flushPending(); enqueue(text);
        xterm.clearSelection(); xterm.scrollToBottom();
        return true;
      },
      showMenu: setClipboardMenu,
      selected: setTranslateOffer,
      notify: message => {
        const messages = { copied: t("已复制选中文本。"), failed: t("无法访问剪贴板，请检查系统权限后重试。"), empty: t("剪贴板没有可粘贴的文本。"), blocked: t("终端当前不可输入，未粘贴。"), oversized: t("剪贴板文本超过1MiB或包含空字符，未处理。") };
        setClipboardFeedback({ text: messages[message], failed: message !== "copied" });
      },
    });
    clipboardRef.current = clipboard;
    const paste = (event: ClipboardEvent) => {
      if (!event.isTrusted) return;
      event.preventDefault(); event.stopImmediatePropagation();
      clipboard.invalidate();
      receivePaste(event.clipboardData?.getData("text/plain") ?? "");
    };
    node.addEventListener("compositionstart", compositionStart as EventListener, true);
    node.addEventListener("compositionupdate", compositionUpdate as EventListener, true);
    node.addEventListener("compositionend", compositionEnd as EventListener, true);
    node.addEventListener("input", committedText, true);
    node.addEventListener("keydown", imeKeyDown, true);
    node.addEventListener("paste", paste, true);
    // ADR0450: a workspace entry dropped here is typed as its quoted absolute path through the paste path.
    const dragged = (event: DragEvent) => !!event.dataTransfer?.types.includes(WORKSPACE_PATH_DRAG);
    const dragOver = (event: DragEvent) => {
      if (!dragged(event)) return;
      event.preventDefault();
      event.dataTransfer!.dropEffect = connected.current && !inputBlocked.current && activeRef.current && interactiveRef.current ? "copy" : "none";
    };
    const drop = (event: DragEvent) => {
      if (!dragged(event)) return;
      event.preventDefault(); event.stopPropagation();
      if (!event.isTrusted || document.querySelector("dialog[open]")) return;
      const path = draggedWorkspacePath(event.dataTransfer!.getData(WORKSPACE_PATH_DRAG));
      if (!path) return;
      receivePaste(dropPathText(path, platform));
      focusTerminal();
    };
    node.addEventListener("dragover", dragOver, true);
    node.addEventListener("drop", drop, true);
    const stopInsert = subscribeTerminalInsert(request => {
      if (request.target !== "terminal") return false;
      if (request.terminalKey && request.terminalKey !== key) return false;
      if (stopped || inputBlocked.current || !interactiveRef.current || !activeRef.current || !connected.current || document.hidden || pendingPaste.current) return false;
      receivePaste(request.text);
      focusTerminal();
      return true;
    });
    const osc133 = xterm.parser.registerOscHandler(133, data => {
      if (data === "A" || data.startsWith("A;")) {
        oscMarkers.current.add(xterm.buffer.active.baseY + xterm.buffer.active.cursorY);
      }
      return false;
    });
    // ADR0366: a layout change (catalog opened, panel resized) resizes the PTY first and only then
    // xterm, right before the program's redraw is written. Resizing xterm first showed its local
    // reflow of the old screen until the redraw arrived, which looked like a broken layout.
    const applySize = (size: { rows: number; columns: number }) => {
      // A saved screen is written on its own grid first; its restore applies the view size afterwards.
      if (stopped || restoring) return;
      if (xterm.cols !== size.columns || xterm.rows !== size.rows) xterm.resize(size.columns, size.rows);
    };
    const applyDeferredSize = () => {
      clearTimeout(deferredSizeTimer);
      if (deferredSize) { applySize(deferredSize); deferredSize = null; }
    };
    const deferSize = (size: { rows: number; columns: number }) => {
      clearTimeout(deferredSizeTimer);
      deferredSize = size; deferredSizeTimer = setTimeout(applyDeferredSize, RESIZE_REDRAW_FALLBACK_MS);
    };
    // ADR0590: programs redraw everything only when the size really changes. One extra row and back
    // makes them replace a screen rebuilt from incomplete output; nothing is typed into the terminal.
    const requestRepaint = () => { repaintAttempts = REPAINT_ATTEMPTS; clearTimeout(repaintTimer); repaintTimer = setTimeout(() => void repaint(), REPAINT_RETRY_MS); };
    const repaint = async () => {
      if (stopped || endedLocally || !repaintAttempts) return;
      const tool = foregroundRef.current === "tool" || (!shellFirst && aiToolRef.current);
      if (!activeRef.current || document.hidden) { repaintWhenShown = true; return; }
      if (!tool || !lastSize || resizing || pendingSize || deferredSize) {
        // A plain shell needs no redraw; the foreground is only known after the first status reads.
        repaintAttempts -= 1;
        if (repaintAttempts) repaintTimer = setTimeout(() => void repaint(), REPAINT_RETRY_MS);
        return;
      }
      repaintAttempts = 0;
      const size = lastSize, taller = { rows: size.rows + 1, columns: size.columns };
      const send = (next: { rows: number; columns: number }) => invoke("terminal_resize", { terminalId: terminal.terminal_id, hostGeneration: terminal.host_generation, ...next });
      resizing = true; inFlightSize = taller; click.cancel();
      try {
        await send(taller);
        // Unmounting ends the wait at once, so the real size always comes back.
        if (!stopped) await new Promise<void>(resolve => { const hold = setTimeout(resolve, REPAINT_HOLD_MS); endRepaintHold = () => { clearTimeout(hold); resolve(); }; });
      } catch { /* The outcome is unknown; restore the size below either way. */ }
      endRepaintHold = null;
      try { await send(size); } catch { lastSize = null; pendingSize ??= size; }
      resizing = false; inFlightSize = null;
      if (stopped) return;
      if (pendingSize) { void resize(); return; }
      if (readDeferredByResize || connected.current) { readDeferredByResize = false; schedule(0); }
    };
    const resize = async () => {
      if (resizing || !pendingSize || stopped) return;
      if (endedLocally || !activeRef.current || document.hidden) { applySize(pendingSize); return; }
      if (lastSize?.rows === pendingSize.rows && lastSize?.columns === pendingSize.columns) { applyDeferredSize(); applySize(pendingSize); pendingSize = null; return; }
      // ADR0373: do not wait for a read in flight. An idle read is a long poll that can stay open for
      // up to 1s, which made opening/closing a side panel feel stuck. Output returned after the PTY
      // acknowledged the new size is applied on the new grid (normally it is the program's redraw).
      resizing = true;
      const size = pendingSize; pendingSize = null; inFlightSize = size;
      try {
        await invoke("terminal_resize", { terminalId: terminal.terminal_id, hostGeneration: terminal.host_generation, ...size });
        lastSize = size; resizeFailures = 0;
        // Keep the old frame until the next output (normally the redraw) or a short fallback (ADR0373).
        clearTimeout(deferredSizeTimer);
        if (xterm.rows !== size.rows || xterm.cols !== size.columns) deferSize(size);
      } catch {
        applySize(size);
        resizeFailures += 1;
        if (resizeFailures <= 3 && !stopped) {
          clearTimeout(resizeRetryTimer);
          resizeRetryTimer = setTimeout(fitSize, 100 * 2 ** (resizeFailures - 1));
        }
      }
      resizing = false; inFlightSize = null;
      if (stopped) return;
      if (pendingSize) { void resize(); return; }
      // Fetch the redraw at once, but a lost connection still waits for the explicit reconnect.
      if (readDeferredByResize || connected.current) { readDeferredByResize = false; schedule(0); }
    };
    const fitSize = () => {
      if (stopped || !activeRef.current || document.hidden) return;
      if (!node.clientWidth || !node.clientHeight) { clearTimeout(resizeTimer); resizeTimer = setTimeout(fitSize, 80); return; }
      const proposed = fit.proposeDimensions();
      if (!proposed || !Number.isFinite(proposed.cols) || !Number.isFinite(proposed.rows)) return;
      pendingSize = { rows: Math.max(2, proposed.rows), columns: Math.max(2, proposed.cols) };
      viewSize = pendingSize;
      // ADR0366: the grid is about to change; a click mapped on the old grid must not be sent.
      if (pendingSize.rows !== xterm.rows || pendingSize.columns !== xterm.cols) click.cancel();
      // The first fit has no visible content to protect; size xterm and PTY immediately (ADR0416).
      if (!lastSize && !resizing) {
        applySize(pendingSize);
        clearTimeout(resizeTimer);
        void resize();
        return;
      }
      clearTimeout(resizeTimer); resizeTimer = setTimeout(() => void resize(), 50);
    };
    const observer = new ResizeObserver(fitSize); observer.observe(node); fitRef.current = fitSize; fitSize();
    const schedule = (delay: number) => { clearTimeout(timer); timer = setTimeout(() => void poll(), delay); };
    const poll = async () => {
      // ADR0417: only defer output during subsequent layout resizes; initial mount has no old frame
      // to protect, and read/resize use separate Host connections.
      if (resizing && lastSize) { readDeferredByResize = true; return; }
      if (stopped || restoring || endedLocally || polling || !activeRef.current || document.hidden) return;
      polling = true;
      readRequested = false;
      try {
        const value = await invoke<TerminalOutput>("terminal_read_output", { terminalId: terminal.terminal_id, hostGeneration: terminal.host_generation, fromSequence: sequence });
        if (stopped) return;
        if (!value?.output || value.terminal.host_generation !== terminal.host_generation || value.terminal.terminal_id !== terminal.terminal_id) throw new Error();
        if (value.output.gap_before) { click.cancel(); wheel.reset(); selectionOutput.reset(); frames.reset(); xterm.reset(); historyIncomplete = true; setHistoryGap(true); }
        if (value.output.to_sequence < sequence) throw new Error();
        const grid = value.output.grid;
        if (value.output.text || value.output.gap_before) {
          // ADR0590: wrapping and relative cursor moves only come out right on the grid they were produced for.
          if (grid) { clearTimeout(deferredSizeTimer); deferredSize = null; applySize(grid); }
          else applyDeferredSize();
          // Lost output, or an older Host that cannot tell the grid of its history: ask for a full redraw.
          if (value.output.gap_before || (firstOutput && !grid)) requestRepaint();
          firstOutput = false;
        }
        // ADR0565: the lost output may have enabled the mouse, alternate screen or bracketed paste.
        const output = frames.feed((value.output.gap_before ? value.output.restore ?? "" : "") + value.output.text);
        if (frames.truncated) { historyIncomplete = true; setHistoryGap(true); }
        const rendered = selectionOutput.feed(output);
        const consumed = () => {
          sequence = value.output.to_sequence;
          endedLocally = value.output.ended;
        };
        if (rendered) writeFlight = new Promise<void>(resolve => xterm.write(rendered, () => { consumed(); resolve(); }));
        else { consumed(); writeFlight = Promise.resolve(); }
        await writeFlight;
        if (stopped) return;
        if (grid && value.output.text && !resizing && !pendingSize && viewSize && differs(viewSize)) deferSize(viewSize);
        updateExiting();
        setConnectionLost(false);
        if (value.output.ended) {
          clearActions();
          endedLocally = true;
          connected.current = false; hostReady.current = false; inputBlocked.current = true;
          setHostState("unknown"); foregroundRef.current = "unknown"; setHostError(false); setToolExitNotice(false); updateExiting(); setEnded(true);
          if (!exitNotified) { exitNotified = true; endedCallback.current?.(); }
          return;
        }
        connected.current = true;
        if (recoveryLease?.valid() && (!shellFirst || hostReady.current) && !terminalRecovery.input(key) && !terminalRecovery.pending(key)) inputBlocked.current = false;
        schedule(readRequested || value.output.text ? 0 : deferredSize ? 16 : 50);
      } catch { if (!stopped) { clearActions(); connected.current = false; inputBlocked.current = true; remember(); clearPending(); setConnectionLost(true); } }
      finally { polling = false; if (pendingSize && !resizing && !stopped) void resize(); }
    };
    const pollStatus = async () => {
      if (!shellFirst || stopped || restoring || statusPolling || !activeRef.current || document.hidden || endedLocally || writing) return;
      statusPolling = true;
      try {
        const value = await workspaceStatus(terminal);
        if (stopped) return;
        if (!value || value.terminal_id !== terminal.terminal_id || value.host_generation !== terminal.host_generation || !value.shell_first || !value.host) throw new Error();
        const status = value.host;
        if (lastForegroundSequence !== null && lastForegroundSequence !== status.foreground_sequence) { click.cancel(); clipboard.invalidate(); pendingPaste.current = null; setPastePreview(null); }
        const foregroundChanged = lastForegroundSequence === null ? status.foreground === "tool" : lastForegroundSequence !== status.foreground_sequence;
        lastForegroundSequence = status.foreground_sequence;
        // A catalog read failure must not pause an otherwise healthy Host.
        if (foregroundChanged) void Promise.resolve().then(() => foregroundCallback.current?.()).catch(() => undefined);
        setHostState(status.foreground); foregroundRef.current = status.foreground;
        updateExiting();
        setHostError(false);
        if (lastToolExitCount !== null && status.tool_exit_count > lastToolExitCount) setToolExitNotice(true);
        if (status.foreground === "tool") setToolExitNotice(false);
        lastToolExitCount = status.tool_exit_count;
        if (status.input_ready ?? (status.foreground === "tool" || status.foreground === "shell")) {
          clearTimeout(statusRetryTimer);
          hostReady.current = true;
          if (recoveryLease?.valid() && connected.current && !terminalRecovery.input(key) && !terminalRecovery.pending(key)) inputBlocked.current = false;
        } else {
          pauseForHost();
          if (statusFastRetries < INITIAL_STATUS_FAST_RETRIES && !stopped && activeRef.current && !document.hidden && !endedLocally) {
            statusFastRetries += 1;
            clearTimeout(statusRetryTimer);
            statusRetryTimer = setTimeout(() => void pollStatus(), INITIAL_STATUS_RETRY_MS);
          }
        }
      } catch {
        if (!stopped) { setHostState("unknown"); foregroundRef.current = "unknown"; updateExiting(); pauseForHost(); }
      } finally { statusPolling = false; }
    };
    const resumePoll = () => {
      if (repaintWhenShown && !stopped && activeRef.current && !document.hidden) { repaintWhenShown = false; requestRepaint(); }
      if (!stopped && activeRef.current && !polling) { clearTimeout(timer); void poll(); }
      if (shellFirst && !stopped && activeRef.current) void pollStatus();
    };
    resumeRef.current = resumePoll;
    const visibility = () => { if (!document.hidden) resumePoll(); else clearActions(); };
    document.addEventListener("visibilitychange", visibility);
    // Restore the serialized framebuffer before resuming reads, so a tab that was
    // evicted beyond the mount budget reappears without losing visible history.
    const restoreFlight = saved ? saved.then(async screen => {
      if (!screen || stopped) return;
      sequence = screen.sequence; endedLocally = screen.ended; historyIncomplete = screen.gap;
      frames = new TerminalOutputFrames(screen.frames); firstOutput = screen.sequence === 0;
      if (screen.repaint) requestRepaint();
      if (screen.columns !== xterm.cols || screen.rows !== xterm.rows) xterm.resize(screen.columns, screen.rows);
      await new Promise<void>(resolve => xterm.write(screen.data, resolve));
      selectionOutput.mouse = { ...screen.mouse };
      if (!stopped) { setEnded(screen.ended); setHistoryGap(screen.gap); }
    }).finally(() => { restoring = false; if (viewSize) applySize(viewSize); if (!stopped) resumePoll(); }) : Promise.resolve();
    if (!saved) resumePoll();
    if (shellFirst) statusTimer = setInterval(() => void pollStatus(), 400);
    return () => {
      clearActions(); click.dispose(); clickRef.current = null; selectionDrag.dispose(); clipboard.dispose(); clipboardRef.current = null; submitPaste.current = null; discardInput.current = null; searchAddonRef.current = null;
      links.dispose(); recordLinks.dispose(); searchEvents.dispose(); unwatchAppearance();
      stopped = true; connected.current = false; remember();
      clearTimeout(timer); clearTimeout(resizeTimer); clearTimeout(resizeRetryTimer); clearTimeout(deferredSizeTimer); clearTimeout(repaintTimer); endRepaintHold?.(); clearInterval(statusTimer); clearTimeout(statusRetryTimer); clearTimeout(exitHintTimer);
      coalescer?.clear();
      ime.reset();
      queue.length = 0;
      document.removeEventListener("visibilitychange", visibility);
      observer.disconnect(); input.dispose();
      node.removeEventListener("wheel", wheelEvent, true);
      node.removeEventListener("compositionstart", compositionStart as EventListener, true);
      node.removeEventListener("compositionupdate", compositionUpdate as EventListener, true);
      node.removeEventListener("compositionend", compositionEnd as EventListener, true);
      node.removeEventListener("input", committedText, true);
      node.removeEventListener("keydown", imeKeyDown, true);
      node.removeEventListener("paste", paste, true);
      node.removeEventListener("dragover", dragOver, true);
      node.removeEventListener("drop", drop, true);
      stopInsert();
      osc133.dispose();
      fitRef.current = null; resumeRef.current = null; pauseRef.current = null; wheelRef.current = null;
      xtermRef.current = null;
      const wasRestoring = restoring;
      const snapshot = Promise.all([restoreFlight, writeFlight]).then(async () => {
        if (wasRestoring) return saved ?? null;
        try {
          return { data: serialize.serialize({ scrollback: TERMINAL_SCROLLBACK }), rows: xterm.rows, columns: xterm.cols, sequence, mouse: { ...selectionOutput.mouse }, frames: frames.snapshot(), ended: endedLocally, gap: historyIncomplete, repaint: repaintAttempts > 0 || repaintWhenShown };
        } catch { return null; }
      }).finally(() => { try { xterm.dispose(); } catch { /* Old detached renderer only. */ } });
      if (recoveryLease?.valid()) terminalRecovery.rememberScreen(key, snapshot);
      recoveryLease?.release();
    };
  }, [terminal.terminal_id, terminal.host_generation, readRetry, platform]);
  useEffect(() => { if (searchOpen && active) find(false, true); }, [searchOpen, searchTerm, caseSensitive, wholeWord, regexSearch, active, readRetry]);
  return <div className="terminal-view" data-host-state={shellFirst ? hostState : undefined}>
    {searchOpen ? <div className="terminal-search" role="search" aria-label={t("搜索终端输出")} onKeyDown={event => {
      if (event.nativeEvent.isComposing) return;
      if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); closeSearch(); }
      else if (event.key === "Enter") { event.preventDefault(); event.stopPropagation(); find(event.shiftKey); }
    }}><input ref={searchInput} aria-label={t("查找终端输出")} placeholder={t("查找终端输出")} maxLength={512} value={searchTerm} onChange={event => setSearchTerm(event.target.value)} /><output className="terminal-search-status" aria-live="polite">{searchResults.resultIndex < 0 && searchResults.resultCount > 0 ? t("匹配过多，请缩小搜索范围") : `${searchResults.resultIndex + 1} / ${searchResults.resultCount}`}</output><label><input type="checkbox" checked={caseSensitive} onChange={event => setCaseSensitive(event.target.checked)} />{t("区分大小写")}</label><label><input type="checkbox" checked={wholeWord} onChange={event => setWholeWord(event.target.checked)} />{t("全字")}</label><label><input type="checkbox" checked={regexSearch} onChange={event => setRegexSearch(event.target.checked)} />{t("正则")}</label><button type="button" className="icon-button" aria-label={t("上一处匹配")} title={t("上一处匹配")} onClick={() => find(true)}>↑</button><button type="button" className="icon-button" aria-label={t("下一处匹配")} title={t("下一处匹配")} onClick={() => find()}>↓</button><button type="button" className="button subtle" aria-expanded={blocksOpen} onClick={() => { if (!blocksOpen) refreshBlocks(); setBlocksOpen(v => !v); }}>{t("命令块")}</button><button type="button" className="icon-button" aria-label={t("关闭终端搜索")} title={t("关闭终端搜索")} onClick={closeSearch}><Icon name="close" /></button></div> : null}
    {blocksOpen ? <div className="terminal-blocks-drawer" role="region" aria-label={t("终端命令块")}>
      <div className="terminal-blocks-header">
        <strong>{t("最近命令块（{count}）", { count: blocks.length })}</strong>
        <div className="terminal-blocks-actions">
          <button type="button" className="text-button" onClick={refreshBlocks}>{t("刷新")}</button>
          <button type="button" className="icon-button" aria-label={t("关闭命令块")} title={t("关闭命令块")} onClick={() => setBlocksOpen(false)}><Icon name="close" /></button>
        </div>
      </div>
      {!blocks.length ? <p className="field-hint">{t("暂未识别到命令块。")}</p> : <ul className="terminal-blocks-list">
        {blocks.map(block => {
          const open = expandedBlock === block.id;
          return <li key={block.id} className="terminal-block-item">
            <div className="terminal-block-row">
              <button type="button" className="terminal-block-toggle" aria-expanded={open} onClick={() => setExpandedBlock(open ? null : block.id)}>
                <code>{block.command}</code>
                <span className="terminal-block-meta">{t("{count} 行", { count: block.lineCount })}</span>
              </button>
              <button type="button" className="text-button" onClick={() => { xtermRef.current?.scrollToLine(block.startLine); }}>{t("定位")}</button>
              <button type="button" className="text-button" onClick={() => void copyText(block.output || block.command, msg => setClipboardFeedback({ text: msg, failed: false }))}>{t("复制输出")}</button>
              {onSendToAi ? <button type="button" className="text-button" onClick={() => { const text = formatTerminalContext(`$ ${block.command}\n${block.output}`.trim()); if (text) onSendToAi(text); }}>{t("发给 AI")}</button> : null}
            </div>
            {open && block.output ? <pre className="terminal-block-output">{block.output}</pre> : null}
          </li>;
        })}
      </ul>}
    </div> : null}
    {pastePreview !== null ? <Modal title={t("确认多行粘贴")} onClose={() => { pendingPaste.current = null; setPastePreview(null); }}><p>{t("多行内容可能执行多条命令，请确认目标终端和内容。")}</p><strong>{terminal.display_name}</strong><textarea className="terminal-paste-preview" aria-label={t("待粘贴内容")} readOnly value={pastePreview} rows={8} /><div className="modal-actions"><button type="button" className="button subtle" onClick={() => { pendingPaste.current = null; setPastePreview(null); }}>{t("取消")}</button><button type="button" className="button" onClick={event => { if (event.isTrusted) submitPaste.current?.(); }}>{t("确认粘贴")}</button></div></Modal> : null}
    <TerminalNotices connectionLost={connectionLost} hostError={hostError && shellFirst} error={error} inputRejection={inputRejection}
      historyGap={historyGap} toolExitNotice={toolExitNotice} toolExiting={toolExiting} ended={ended} unconfirmed={unconfirmed ?? ""} inputPending={inputPending}
      reconnect={() => setReadRetry(value => value + 1)} discard={() => discardInput.current?.()} />
    {clipboardFeedback ? <div className={`terminal-clipboard-feedback${clipboardFeedback.failed ? " warning" : ""}`} role="status">{clipboardFeedback.text}</div> : null}
    {clipboardMenu ? <TerminalClipboardMenu anchor={clipboardMenu} canPaste={connected.current && !inputBlocked.current && !pendingPaste.current} onAction={action => {
      if (action === "sendToAi") {
        const selected = formatTerminalContext(xtermRef.current?.getSelection() ?? "");
        clipboardRef.current?.closeMenu(false);
        if (selected) onSendToAi?.(selected);
        return;
      }
      clipboardRef.current?.action(action);
    }} onClose={restore => clipboardRef.current?.closeMenu(restore)} /> : null}
    {translating ? <TerminalTranslatePopover key={translating.id} anchor={translating} moved={translateMoved} hidden={!active} onMove={setTranslateMoved}
      onClose={() => { setTranslating(null); setTranslateMoved(null); if (activeRef.current && interactiveRef.current) xtermRef.current?.focus(); }} /> : null}
    {translateOffer ? <TranslateSelectionButton anchor={translateOffer} onDismiss={() => setTranslateOffer(null)} onOpen={() => { setTranslating(current => ({ ...translateOffer, id: (current?.id ?? 0) + 1 })); setTranslateOffer(null); }} /> : null}
    <div className="terminal-screen" ref={element} aria-label={t("内置终端")} />
  </div>;
}
