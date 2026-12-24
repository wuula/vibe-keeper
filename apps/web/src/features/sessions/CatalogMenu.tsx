import { createPortal } from "react-dom";
import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { Icon } from "../../components/ui";

/** True for text fields, where the system menu's cut/copy/paste stays more useful than ours. */
const editable = (target: EventTarget | null) => target instanceof Element && Boolean(target.closest("input, textarea, select, [contenteditable]:not([contenteditable=false])"));

/**
 * A "⋯" button with its folded actions. ADR0486/ADR0489: with `contextScope` there is no button;
 * right-clicking anywhere in the closest matching ancestor opens the menu at the pointer, and
 * Shift+F10 / the menu key there opens it under the focused element.
 */
export function CatalogMenu({ label, children, className = "", contextScope }: { label: string; children: ReactNode; className?: string; contextScope?: string }) {
  const popupId = useId();
  const trigger = useRef<HTMLElement>(null);
  // ADR0489: the element focused when a contextual menu opened; Escape and item clicks return focus there.
  const returnFocus = useRef<HTMLElement | null>(null);
  const popup = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState({ left: 0, top: 0 });
  // Where a right-click asked for the menu; null places it under the "⋯" button.
  const [pointer, setPointer] = useState<{ left: number; top: number } | null>(null);
  const close = (focus = false) => {
    setOpen(false);
    if (!focus) return;
    const target = contextScope ? returnFocus.current : trigger.current;
    if (target?.isConnected) target.focus({ preventScroll: true });
  };
  useLayoutEffect(() => {
    if (!open || !trigger.current || !popup.current) return;
    const anchor = contextScope ? returnFocus.current?.closest(contextScope) ? returnFocus.current : trigger.current.closest(contextScope) : trigger.current;
    const box = (anchor ?? trigger.current).getBoundingClientRect();
    const menu = popup.current.getBoundingClientRect();
    const left = pointer ? pointer.left : contextScope ? box.left : box.right - menu.width;
    const top = pointer ? pointer.top : box.bottom + 4;
    setPosition({ left: Math.max(8, Math.min(left, window.innerWidth - menu.width - 8)), top: Math.max(8, Math.min(top, window.innerHeight - menu.height - 8)) });
    popup.current.querySelector<HTMLElement>("button:not(:disabled), select")?.focus({ preventScroll: true });
  }, [open, pointer]);
  useEffect(() => {
    const scope = contextScope ? trigger.current?.closest<HTMLElement>(contextScope) : null;
    if (!scope) return;
    const contextMenu = (event: MouseEvent) => {
      if (event.defaultPrevented || editable(event.target)) return;
      event.preventDefault();
      // WebKit selects the word under a right-click; inside the row that highlight is just noise.
      const selection = window.getSelection();
      if (selection?.anchorNode && scope.contains(selection.anchorNode)) selection.removeAllRanges();
      returnFocus.current = document.activeElement instanceof HTMLElement && scope.contains(document.activeElement) ? document.activeElement : scope.querySelector<HTMLElement>("button:not(:disabled), [tabindex]");
      setPointer({ left: event.clientX, top: event.clientY });
      setOpen(true);
    };
    const keyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || editable(event.target) || !(event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey))) return;
      event.preventDefault();
      returnFocus.current = event.target instanceof HTMLElement ? event.target : null;
      setPointer(null);
      setOpen(true);
    };
    scope.addEventListener("contextmenu", contextMenu);
    scope.addEventListener("keydown", keyDown);
    return () => { scope.removeEventListener("contextmenu", contextMenu); scope.removeEventListener("keydown", keyDown); };
  }, [contextScope]);
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => { if (!popup.current?.contains(event.target as Node) && !trigger.current?.contains(event.target as Node)) close(); };
    const reposition = (event: Event) => { if (!popup.current?.contains(event.target as Node)) close(); };
    // WebKit drops focus to the page when a menu item is pressed without activating it (e.g. a
    // right-click), so Escape is caught for the whole document while the menu is open.
    const escape = (event: KeyboardEvent) => { if (event.key !== "Escape" || popup.current?.contains(document.activeElement)) return; event.preventDefault(); event.stopPropagation(); close(true); };
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("keydown", escape, true);
    window.addEventListener("resize", reposition);
    document.addEventListener("scroll", reposition, true);
    return () => { document.removeEventListener("pointerdown", outside, true); document.removeEventListener("keydown", escape, true); window.removeEventListener("resize", reposition); document.removeEventListener("scroll", reposition, true); };
  }, [open]);
  return <>{contextScope ? <span ref={trigger} className="catalog-context-anchor" hidden />
    : <button ref={trigger as RefObject<HTMLButtonElement>} type="button" className="catalog-more icon-button" aria-label={label} title={label} aria-controls={open ? popupId : undefined} aria-expanded={open} onClick={() => { setPointer(null); setOpen(value => !value); }}><Icon name="more" /></button>}
    {open ? createPortal(<div id={popupId} ref={popup} className={`catalog-menu ${className}`} role="group" aria-label={label} style={position}
      onContextMenu={event => event.preventDefault()}
      onClick={event => { if ((event.target as HTMLElement).closest("button:not(:disabled)")) close(true); }}
      onBlur={event => { if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget as Node) && event.relatedTarget !== trigger.current && event.relatedTarget !== returnFocus.current) close(); }}
      onKeyDown={event => {
        event.stopPropagation();
        if (event.key === "Escape") { event.preventDefault(); close(true); }
        if ((event.key === "ArrowDown" || event.key === "ArrowUp") && !(event.target instanceof HTMLSelectElement)) {
          event.preventDefault();
          const controls = [...event.currentTarget.querySelectorAll<HTMLElement>("button:not(:disabled), select")];
          const index = controls.indexOf(document.activeElement as HTMLElement);
          controls[(index + (event.key === "ArrowDown" ? 1 : -1) + controls.length) % controls.length]?.focus();
        }
      }}>{children}</div>, document.body) : null}</>;
}
