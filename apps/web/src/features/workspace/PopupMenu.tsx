import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { translate as t } from "../../i18n";

/** ADR0466: an entry with `submenu` opens a nested flyout instead of running an action. */
export type PopupMenuAction = { label: string; disabled?: boolean; title?: string; danger?: boolean; onSelect: () => void; submenu?: PopupMenuItem[] };
export type PopupMenuItem = PopupMenuAction | "separator";

/** Shared keyboard-navigable popup used by file rows and the workspace header menu. */
/**
 * `pointerOnly`: the trigger is a large area opened at the pointer (the editor), so clicking back
 * into it closes the menu instead of counting as inside.
 */
export function PopupMenu({ label, anchor, items, onClose, nested = false, tree, pointerOnly = false }: { label: string; anchor: { left: number; top: number; trigger: HTMLElement }; items: PopupMenuItem[]; onClose: (restoreFocus?: boolean) => void; nested?: boolean; tree?: string; pointerOnly?: boolean }) {
  const menu = useRef<HTMLDivElement>(null);
  const [position, setPosition] = useState({ left: anchor.left, top: anchor.top });
  // ADR0466: one open flyout at a time; the whole tree shares an id so clicks inside it stay "inside".
  const [sub, setSub] = useState<{ index: number; anchor: { left: number; top: number; trigger: HTMLElement } } | null>(null);
  const ownTree = useId();
  const treeId = tree ?? ownTree;
  const close = useRef(onClose);
  close.current = onClose;
  // Re-clamp when the items change too: the Git entry appears after the repository lookup resolves.
  const itemCount = items.length;
  useLayoutEffect(() => {
    const rect = menu.current!.getBoundingClientRect();
    setPosition({ left: Math.max(8, Math.min(anchor.left, window.innerWidth - rect.width - 8)), top: Math.max(8, Math.min(anchor.top, window.innerHeight - rect.height - 8)) });
  }, [anchor, itemCount]);
  useLayoutEffect(() => {
    menu.current!.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus({ preventScroll: true });
  }, [anchor]);
  useEffect(() => {
    const scrollPositions = new Map<Element, { left: number; top: number }>();
    for (let parent: HTMLElement | null = anchor.trigger; parent; parent = parent.parentElement) scrollPositions.set(parent, { left: parent.scrollLeft, top: parent.scrollTop });
    const inTree = (target: Node) => !nested && target instanceof Element && target.closest("[data-menu-tree]")?.getAttribute("data-menu-tree") === treeId;
    const outside = (event: Event) => {
      if (event.target instanceof Node && !menu.current?.contains(event.target) && (pointerOnly || !anchor.trigger.contains(event.target)) && !inTree(event.target)) close.current(false);
    };
    const scrolled = (event: Event) => {
      if (event.target instanceof Node && (menu.current?.contains(event.target) || inTree(event.target))) return;
      const element = event.target === document ? document.scrollingElement : event.target;
      const previous = element instanceof Element ? scrollPositions.get(element) : undefined;
      if (element instanceof Element && previous?.left === element.scrollLeft && previous.top === element.scrollTop) return;
      close.current(false);
    };
    const dismiss = () => close.current(false);
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("focusin", outside);
    document.addEventListener("scroll", scrolled, true);
    window.addEventListener("resize", dismiss);
    window.addEventListener("blur", dismiss);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("focusin", outside);
      document.removeEventListener("scroll", scrolled, true);
      window.removeEventListener("resize", dismiss);
      window.removeEventListener("blur", dismiss);
    };
  }, [anchor, treeId, nested, pointerOnly]);
  const openSub = (index: number, trigger: HTMLElement) => {
    if (sub?.index === index) return;
    const rect = trigger.getBoundingClientRect();
    setSub({ index, anchor: { left: rect.right + 2, top: rect.top - 6, trigger } });
  };
  const openEntry = sub ? items[sub.index] : undefined;
  return <>{createPortal(<div ref={menu} role="menu" aria-label={label} data-menu-tree={treeId} className={`project-file-menu${nested ? " is-submenu" : ""}`} style={position} onContextMenu={event => { event.preventDefault(); event.stopPropagation(); }} onKeyDown={event => {
    event.stopPropagation();
    if (event.key === "Escape" || event.key === "Tab" || (nested && event.key === "ArrowLeft")) { event.preventDefault(); onClose(true); }
    if (event.key === "ArrowRight" && document.activeElement instanceof HTMLButtonElement && document.activeElement.dataset.submenu !== undefined) {
      event.preventDefault(); openSub(Number(document.activeElement.dataset.submenu), document.activeElement);
    }
    if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      event.preventDefault(); event.stopPropagation();
      const buttons = [...menu.current!.querySelectorAll<HTMLButtonElement>(":scope > button:not(:disabled)")];
      const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
      buttons[event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length]?.focus();
    }
  }}>
    {items.map((entry, index) => entry === "separator" ? <div key={`separator-${index}`} role="separator" className="project-file-menu-separator" />
      : entry.submenu ? <button key={entry.label} role="menuitem" className="has-submenu" aria-haspopup="menu" aria-expanded={sub?.index === index} disabled={entry.disabled} title={entry.title} data-submenu={index}
        onClick={event => openSub(index, event.currentTarget)}
        onMouseEnter={event => openSub(index, event.currentTarget)}>{entry.label}</button>
      : <button key={entry.label} role="menuitem" className={entry.danger ? "danger" : undefined} disabled={entry.disabled} title={entry.title} onClick={entry.onSelect} onMouseEnter={event => { if (sub) { setSub(null); event.currentTarget.focus({ preventScroll: true }); } }}>{entry.label}</button>)}
    {nested ? null : <button role="menuitem" onClick={() => onClose()} onMouseEnter={() => { if (sub) setSub(null); }}>{pointerOnly ? t("关闭菜单") : t("关闭文件菜单")}</button>}
  </div>, anchor.trigger.closest("dialog[open]") ?? document.body)}
  {sub && openEntry && openEntry !== "separator" && openEntry.submenu ? <PopupMenu nested tree={treeId} label={openEntry.label} anchor={sub.anchor} items={openEntry.submenu}
    onClose={restore => { const trigger = sub.anchor.trigger; setSub(null); if (restore) trigger.focus(); }} /> : null}</>;
}
