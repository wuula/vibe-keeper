import { useState, type KeyboardEvent, type MouseEvent, type PointerEvent } from "react";
import { PopupMenu, type PopupMenuItem } from "../workspace/PopupMenu";

/**
 * ADR0534 (M11-T115): a right-click on the empty part of a pane opens that pane's few everyday
 * actions. Anything that is not empty space keeps its own behaviour: rows, tabs and headings with
 * their own menus, controls, text fields, links, selected text (the text menu copies it) and touch
 * long-presses (the platform callout).
 */
export type BlankAnchor = { left: number; top: number; trigger: HTMLElement };

const NOT_BLANK = "button, a[href], input, textarea, select, [contenteditable]:not([contenteditable=false]), [role=treeitem], [role=tab], [role=menu], .xterm, .cm-editor";

/** True when `target` inside `area` is empty space rather than something with its own meaning. */
export function isBlankTarget(target: EventTarget | null, area: Element, skip = ""): boolean {
  if (!(target instanceof Element) || !area.contains(target)) return false;
  if (target.closest(skip ? `${NOT_BLANK}, ${skip}` : NOT_BLANK)) return false;
  const selection = typeof window === "undefined" ? null : window.getSelection();
  return !(selection && !selection.isCollapsed && selection.containsNode(target, true));
}

const menuKey = (event: KeyboardEvent) => event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey);

/**
 * Handlers for the pane element. They run as React handlers, so menus of rows and tabs inside the
 * pane (React or native listeners on descendants) have already claimed the event by then.
 * The keyboard opens the menu while the pane or a plain container in it has focus (a click on
 * empty space focuses the nearest such container).
 */
export function useBlankAreaMenu(skip = "") {
  const [anchor, setAnchor] = useState<BlankAnchor | null>(null);
  const [touch, setTouch] = useState(false);
  const handlers = {
    onPointerDown: (event: PointerEvent<HTMLElement>) => setTouch(event.pointerType === "touch"),
    onContextMenu: (event: MouseEvent<HTMLElement>) => {
      if (event.nativeEvent.defaultPrevented || touch || !isBlankTarget(event.target, event.currentTarget, skip)) return;
      // Development builds keep the inspector one modifier away, like the text menu.
      if (import.meta.env.DEV && event.shiftKey) return;
      event.preventDefault();
      setAnchor({ left: event.clientX, top: event.clientY, trigger: event.currentTarget });
    },
    onKeyDown: (event: KeyboardEvent<HTMLElement>) => {
      if (event.nativeEvent.defaultPrevented || !menuKey(event) || !isBlankTarget(event.target, event.currentTarget, skip)) return;
      event.preventDefault();
      const box = (event.target as HTMLElement).getBoundingClientRect();
      setAnchor({ left: box.left + 8, top: box.top + 8, trigger: event.currentTarget });
    },
  };
  const close = (restore = false) => {
    const trigger = anchor?.trigger;
    setAnchor(null);
    if (restore && trigger?.isConnected) trigger.focus({ preventScroll: true });
  };
  return { anchor, handlers, close };
}

/** The pane's menu; `items` is read only while it is open, so disabled states are current. */
export function BlankAreaPopup({ label, menu, items }: { label: string; menu: ReturnType<typeof useBlankAreaMenu>; items: () => PopupMenuItem[] }) {
  if (!menu.anchor) return null;
  return <PopupMenu pointerOnly label={label} anchor={menu.anchor}
    items={items().map(item => item === "separator" ? item : { ...item, onSelect: () => { menu.close(true); item.onSelect(); } })}
    onClose={restore => menu.close(restore)} />;
}
