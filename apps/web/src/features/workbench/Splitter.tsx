import { useRef, type KeyboardEvent, type PointerEvent } from "react";

/**
 * ADR0427: pointer and keyboard resize handle. `onChange` receives the pointer delta from the drag
 * start (px, along the axis); `onCommit` fires once when a drag or key step finishes so callers
 * persist only settled values.
 */
export function Splitter({ orientation, label, value, min, max, onDragStart, onChange, onStep, onCommit, className = "" }: {
  orientation: "vertical" | "horizontal"; label: string; value: number; min: number; max: number;
  onDragStart: () => void; onChange: (delta: number) => void; onStep: (direction: 1 | -1) => void; onCommit: () => void; className?: string;
}) {
  const drag = useRef<{ pointer: number; origin: number } | null>(null);
  const axis = (event: PointerEvent) => orientation === "vertical" ? event.clientX : event.clientY;
  const finish = () => { if (!drag.current) return; drag.current = null; onCommit(); };
  const key = (event: KeyboardEvent) => {
    const back = orientation === "vertical" ? "ArrowLeft" : "ArrowUp";
    const forward = orientation === "vertical" ? "ArrowRight" : "ArrowDown";
    if (event.key !== back && event.key !== forward) return;
    event.preventDefault();
    onStep(event.key === forward ? 1 : -1);
    onCommit();
  };
  return <div role="separator" tabIndex={0} aria-label={label} aria-orientation={orientation} aria-valuemin={Math.round(min)} aria-valuemax={Math.round(max)} aria-valuenow={Math.round(value)}
    className={`workbench-splitter ${orientation}${className ? ` ${className}` : ""}`}
    onPointerDown={event => { if (event.button !== 0) return; event.preventDefault(); drag.current = { pointer: event.pointerId, origin: axis(event) }; event.currentTarget.setPointerCapture(event.pointerId); onDragStart(); }}
    onPointerMove={event => { const current = drag.current; if (current?.pointer === event.pointerId) onChange(axis(event) - current.origin); }}
    onPointerUp={event => { if (drag.current?.pointer !== event.pointerId) return; event.currentTarget.releasePointerCapture(event.pointerId); finish(); }}
    onLostPointerCapture={finish}
    onKeyDown={key} />;
}
