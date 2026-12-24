import { useCallback, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { Icon, type IconName } from "../../components/ui";
import { translate as t } from "../../i18n";
import { shortcutLabel, shortcutPlatform, useShortcutOverrides } from "../shortcuts/shortcuts";
import { Splitter } from "./Splitter";
import { EditorGroupsView, EmptyEditorArea, type EditorGroupActions } from "./EditorGroupsView";
import type { EditorGroups } from "./editorGroups";
import { LEFT_BOUNDS, OVERLAY_BELOW, RIGHT_BOUNDS, clampSideWidth, clampTopRatio, fitSideWidths, loadWorkbenchLayout, paneRoom, saveWorkbenchLayout, type WorkbenchLayout } from "./workbenchLayout";

const storage = () => { try { return typeof window !== "undefined" ? window.localStorage : null; } catch { return null; } };

export function useWorkbenchLayout() {
  const [layout, setLayout] = useState<WorkbenchLayout>(() => loadWorkbenchLayout(storage(), typeof window !== "undefined" ? window.innerWidth : 1440));
  const latest = useRef(layout);
  latest.current = layout;
  /** Apply a change; `persist` false is used while dragging so only settled values are written. */
  const update = useCallback((change: (current: WorkbenchLayout) => WorkbenchLayout, persist = true) => {
    const next = change(latest.current);
    latest.current = next;
    setLayout(next);
    if (persist) saveWorkbenchLayout(storage(), next);
  }, []);
  const commit = useCallback(() => { saveWorkbenchLayout(storage(), latest.current); }, []);
  return { layout, update, commit };
}
export type WorkbenchLayoutState = ReturnType<typeof useWorkbenchLayout>;

export type WorkbenchTab = { key: string; title: string; icon?: IconName; content: ReactNode; tooltip?: string; dirty?: boolean; pinned?: boolean };

function PaneToggle({ icon, label, pressed, disabled, title, onClick, controls }: { icon: IconName; label: string; pressed: boolean; disabled?: boolean; title?: string; onClick: () => void; controls?: string }) {
  return <button type="button" className="icon-button workbench-toggle" aria-label={label} title={title ?? label} aria-pressed={pressed} aria-controls={pressed ? controls : undefined} disabled={disabled} onClick={onClick}><Icon name={icon} /></button>;
}

/**
 * ADR0427: one-layer workbench. Left workspace, centre tab area above the terminal area, right
 * session list. Panes show/hide independently, side widths and the centre split are draggable.
 * Hiding a pane only changes layout; terminal input and file/session authorization are unchanged.
 */
export function SessionWorkbench({ state, tabs, groups, groupActions, showTop, showBottom, left, right, bottom, bottomBar, status }: {
  /** ADR0433: the top area's tabs arranged in side-by-side editor groups. */
  state: WorkbenchLayoutState; tabs: WorkbenchTab[]; groups: EditorGroups; groupActions: EditorGroupActions;
  showTop: boolean; showBottom: boolean;
  /** `customHeader` lets the content render its own `.workbench-side-header`. */
  /** ADR0476: `tabs` (the view switch) sit in the titlebar's left segment after the pane toggle;
   *  each view's own title row with its actions is the pane's first row. */
  left: { title: string; actions?: ReactNode; content: ReactNode; customHeader?: boolean; tabs?: ReactNode };
  right: { title: string; actions?: ReactNode; content: ReactNode };
  bottom: ReactNode; status?: ReactNode;
  /** ADR0481: shown at the foot of the centre while the bottom area is folded away. */
  bottomBar?: ReactNode;
}) {
  const { layout, update, commit } = state;
  const root = useRef<HTMLElement>(null);
  const center = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: typeof window !== "undefined" ? window.innerWidth : 1440, height: 0 });
  useLayoutEffect(() => {
    const node = root.current;
    if (!node) return;
    const measure = () => setSize(current => {
      const width = node.clientWidth, height = center.current?.clientHeight ?? 0;
      return current.width === width && current.height === height ? current : { width, height };
    });
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(node);
    if (center.current) observer?.observe(center.current);
    window.addEventListener("resize", measure);
    return () => { observer?.disconnect(); window.removeEventListener("resize", measure); };
  }, []);
  // Narrow windows float the side panes over the centre; opening one there closes the other.
  const overlay = size.width > 0 && size.width < OVERLAY_BELOW;
  const bothDocked = layout.left.open && layout.right.open && !overlay && size.width > 0;
  // ADR0500: fit the panes inside the room left after the body padding and the gaps of docked panes.
  const room = paneRoom(size.width, overlay ? 0 : Number(layout.left.open) + Number(layout.right.open));
  const fitted = bothDocked ? fitSideWidths(layout.left.width, layout.right.width, room) : null;
  const rightWidth = fitted ? fitted.right : clampSideWidth(layout.right.width, RIGHT_BOUNDS, room, layout.left.open && !overlay ? LEFT_BOUNDS.min : 0);
  const leftWidth = fitted ? fitted.left : clampSideWidth(layout.left.width, LEFT_BOUNDS, room, layout.right.open && !overlay ? rightWidth : 0);
  const topRatio = clampTopRatio(layout.top.ratio, size.height);
  const dragOrigin = useRef(0);
  // The list keeps its scroll position while hidden, like the former catalog drawer.
  const rightPane = useRef<HTMLElement>(null);
  const rightScroll = useRef(0);
  useLayoutEffect(() => {
    if (!layout.right.open) return;
    const scroller = rightPane.current?.querySelector<HTMLElement>(".session-catalog");
    if (scroller) scroller.scrollTop = rightScroll.current;
  }, [layout.right.open]);
  useShortcutOverrides();
  const platform = shortcutPlatform();
  const leftKey = shortcutLabel("toggleLeftPane", platform);
  const rightKey = shortcutLabel("toggleRightPane", platform);
  // ADR0432: the titlebar follows the columns, so the centre toggles sit above the centre area.
  const style = { "--workbench-left": `${leftWidth}px`, "--workbench-right": `${rightWidth}px`, "--workbench-top": `${Math.round(topRatio * 1000) / 10}%`,
    "--workbench-title-left": layout.left.open && !overlay ? `${leftWidth}px` : "auto", "--workbench-title-right": layout.right.open && !overlay ? `${rightWidth}px` : "auto" } as CSSProperties;
  return <section ref={root} className={`session-workbench${overlay ? " workbench-overlay" : ""}${layout.left.open ? " left-open" : ""}${layout.right.open ? " right-open" : ""}`} style={style} aria-label={t("AI 会话工作台")}>
    <header className="workbench-titlebar">
      <div className="workbench-titlebar-left">
        <PaneToggle icon="panel-left" label={t("工作空间")} title={leftKey ? `${t("工作空间")}（${leftKey}）` : t("工作空间")} pressed={layout.left.open} controls="workbench-left" onClick={() => update(current => ({ ...current, left: { ...current.left, open: !current.left.open }, right: overlay && !current.left.open ? { ...current.right, open: false } : current.right }))} />
        {/* ADR0477: the view tabs belong to the pane; a closed pane shows only its toggle. */}
        {layout.left.open ? left.tabs : null}
        {/* ADR0476: the main navigation already names the page; the heading stays for screen readers. */}
        <h1 className={left.tabs ? "workbench-title workbench-title-hidden" : "workbench-title"}>{t("AI 会话")}</h1>
      </div>
      {/* ADR0478: no top/bottom toggles — open tabs stay above; the session list, the terminal bar's
          hide button and the shortcut show or hide the terminal area, as in VS Code. */}
      <div className="workbench-titlebar-center" />
      <div className="workbench-titlebar-right">
        {status}
        <PaneToggle icon="panel-right" label={t("会话列表")} title={rightKey ? `${t("会话列表")}（${rightKey}）` : t("会话列表")} pressed={layout.right.open} controls="workbench-right" onClick={() => update(current => ({ ...current, right: { ...current.right, open: !current.right.open }, left: overlay && !current.right.open ? { ...current.left, open: false } : current.left }))} />
      </div>
    </header>
    <div className="workbench-body">
      {layout.left.open ? <aside id="workbench-left" className="workbench-side workbench-left" aria-label={left.title}>
        {left.customHeader ? left.content : <><div className="workbench-side-header"><h2>{left.title}</h2>{left.actions}</div>
          <div className="workbench-side-content">{left.content}</div></>}
        <Splitter orientation="vertical" className="workbench-left-splitter" label={t("调整工作空间宽度")} value={leftWidth} min={LEFT_BOUNDS.min} max={LEFT_BOUNDS.max}
          onDragStart={() => { dragOrigin.current = leftWidth; }}
          onChange={delta => update(current => ({ ...current, left: { ...current.left, width: clampSideWidth(dragOrigin.current + delta, LEFT_BOUNDS, size.width, current.right.open && !overlay ? rightWidth : 0) } }), false)}
          onStep={direction => update(current => ({ ...current, left: { ...current.left, width: clampSideWidth(leftWidth + direction * 20, LEFT_BOUNDS, size.width, current.right.open && !overlay ? rightWidth : 0) } }), false)}
          onCommit={commit} />
      </aside> : null}
      <div ref={center} className={`workbench-center${showTop ? " top-open" : ""}${showBottom ? " bottom-open" : ""}`}>
        {/* ADR0540: an empty editor area keeps the top share above a shown terminal. */}
        {showTop ? <section id="workbench-tabs" className={`workbench-tabs${tabs.length ? "" : " workbench-tabs-empty"}`} aria-label={t("文件与记录区")}>
          {tabs.length ? <EditorGroupsView tabs={tabs} groups={groups} actions={groupActions} /> : <EmptyEditorArea groups={groups} actions={groupActions} />}
        </section> : null}
        {!showTop && !showBottom ? <div className="workbench-center-empty" aria-hidden="true" /> : null}
        {showTop && showBottom ? <Splitter orientation="horizontal" className="workbench-center-splitter" label={t("调整终端区高度")} value={topRatio * 100} min={0} max={100}
          onDragStart={() => { dragOrigin.current = topRatio * size.height; }}
          onChange={delta => update(current => ({ ...current, top: { ...current.top, ratio: clampTopRatio((dragOrigin.current + delta) / Math.max(1, size.height), size.height) } }), false)}
          onStep={direction => update(current => ({ ...current, top: { ...current.top, ratio: clampTopRatio(topRatio + direction * 0.05, size.height) } }), false)}
          onCommit={commit} /> : null}
        <div id="workbench-terminal" className="workbench-terminal" hidden={!showBottom}>{bottom}</div>
        {!showBottom && bottomBar ? bottomBar : null}
      </div>
      {layout.right.open ? <aside ref={rightPane} id="workbench-right" className="workbench-side workbench-right" aria-label={right.title}
        onScrollCapture={event => { if ((event.target as HTMLElement).classList.contains("session-catalog")) rightScroll.current = (event.target as HTMLElement).scrollTop; }}>
        <Splitter orientation="vertical" className="workbench-right-splitter" label={t("调整会话列表宽度")} value={rightWidth} min={RIGHT_BOUNDS.min} max={RIGHT_BOUNDS.max}
          onDragStart={() => { dragOrigin.current = rightWidth; }}
          onChange={delta => update(current => ({ ...current, right: { ...current.right, width: clampSideWidth(dragOrigin.current - delta, RIGHT_BOUNDS, size.width, current.left.open && !overlay ? leftWidth : 0) } }), false)}
          onStep={direction => update(current => ({ ...current, right: { ...current.right, width: clampSideWidth(rightWidth - direction * 20, RIGHT_BOUNDS, size.width, current.left.open && !overlay ? leftWidth : 0) } }), false)}
          onCommit={commit} />
        <div className="workbench-side-header"><h2>{right.title}</h2>{right.actions}</div>
        <div className="workbench-side-content">{right.content}</div>
      </aside> : null}
    </div>
  </section>;
}
