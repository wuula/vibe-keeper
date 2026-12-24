import { createPortal } from "react-dom";
import { useEffect, useId, useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent, type ReactNode, type RefObject } from "react";
import { Icon } from "./ui";

/**
 * `variant="info"` (ADR0502) is the small ⓘ beside a settings row title. It is a focusable
 * `span[role=button]` rather than a `<button>`: rows are often `<label>`s, and a button would
 * become the label's control, so clicking the row text would open the hint instead of toggling.
 */
export function HelpTooltip({ label, children, className = "", align = "start", variant = "help" }: { label: string; children: ReactNode; className?: string; align?: "start" | "end"; variant?: "help" | "info" }) {
  const id = useId();
  const trigger = useRef<HTMLElement>(null);
  const tooltip = useRef<HTMLDivElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const openedByClick = useRef(false);
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState({ left: 0, top: 0 });
  const cancelHide = () => clearTimeout(timer.current);
  const close = () => { cancelHide(); openedByClick.current = false; setOpen(false); };
  const show = () => { cancelHide(); setOpen(true); };
  const hideSoon = () => {
    cancelHide();
    timer.current = setTimeout(() => {
      if (document.activeElement !== trigger.current && !openedByClick.current) setOpen(false);
    }, 150);
  };
  useEffect(() => () => clearTimeout(timer.current), []);
  useLayoutEffect(() => {
    if (!open || !trigger.current || !tooltip.current) return;
    const anchor = trigger.current.getBoundingClientRect();
    const box = tooltip.current.getBoundingClientRect();
    const left = Math.max(12, Math.min(align === "end" ? anchor.right - box.width : anchor.left, window.innerWidth - box.width - 12));
    const top = anchor.bottom + 6 + box.height <= window.innerHeight - 12
      ? anchor.bottom + 6 : Math.max(12, anchor.top - box.height - 6);
    setPosition({ left, top });
  }, [open, children, align]);
  useEffect(() => {
    if (!open) return;
    const dismiss = () => { openedByClick.current = false; setOpen(false); };
    const outside = (event: PointerEvent) => {
      if (event.target instanceof Node && !trigger.current?.contains(event.target) && !tooltip.current?.contains(event.target)) dismiss();
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") { event.stopPropagation(); dismiss(); }
    };
    const onScroll = (event: Event) => {
      if (event.target instanceof Node && tooltip.current?.contains(event.target)) return;
      dismiss();
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape, true);
    window.addEventListener("resize", dismiss);
    document.addEventListener("scroll", onScroll, true);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape, true);
      window.removeEventListener("resize", dismiss);
      document.removeEventListener("scroll", onScroll, true);
    };
  }, [open]);
  const events = {
    onPointerEnter: (event: ReactPointerEvent) => { if (event.pointerType !== "touch") show(); },
    onPointerLeave: hideSoon,
    onFocus: show,
    onBlur: close,
  };
  const toggleOnClick = () => {
    cancelHide();
    if (open && openedByClick.current) {
      openedByClick.current = false;
      setOpen(false);
    } else {
      openedByClick.current = true;
      setOpen(true);
    }
  };
  return <>
    {variant === "info"
      ? <span ref={trigger} role="button" tabIndex={0} className={`settings-hint-trigger ${className}`} aria-label={label} aria-describedby={open ? id : undefined} {...events}
          onClick={event => { event.preventDefault(); event.stopPropagation(); toggleOnClick(); }}
          onKeyDown={event => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); event.stopPropagation(); toggleOnClick(); } }}><Icon name="info" /></span>
      : <button ref={trigger as RefObject<HTMLButtonElement>} type="button" className={`help-tooltip-trigger ${className}`} aria-label={label} aria-describedby={open ? id : undefined} {...events}
          onClick={event => { event.stopPropagation(); toggleOnClick(); }}>?</button>}
    {open ? createPortal(<div ref={tooltip} id={id} role="tooltip" className="help-tooltip" style={position} onPointerEnter={cancelHide} onPointerLeave={hideSoon}>
      {children}
    </div>, trigger.current?.closest("dialog") ?? document.body) : null}
  </>;
}
