/**
 * Focus ring modality (ADR0366). WebKit treats focus moved by script (dialog return focus,
 * drawers focusing their first control) as `:focus-visible`, so a pointer user saw green rings
 * after clicking buttons or closing pages. The document records the last input modality and the
 * stylesheet suppresses focus rings while it is `pointer`; keys that move focus switch back to
 * `keyboard`, so keyboard navigation keeps a visible ring.
 */
export const FOCUS_MODALITY_ATTRIBUTE = "data-input-modality";
export type FocusModality = "keyboard" | "pointer";

const NAVIGATION_KEYS = new Set(["Tab", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown", "F6"]);

const ACTIVATION_KEYS = new Set(["Enter", " "]);

function editable(target: EventTarget | null): boolean {
  return target instanceof Element && !!target.closest("input, textarea, select, [contenteditable=''], [contenteditable='true']");
}

/**
 * Keys that move focus switch to keyboard; Enter/Space do so only on controls (not while typing
 * in a field or the terminal). Escape and ordinary typing keep the pointer modality.
 */
export function modalityForKey(event: Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "altKey" | "target">): FocusModality | null {
  if (event.metaKey || event.ctrlKey || event.altKey) return null;
  if (NAVIGATION_KEYS.has(event.key)) return "keyboard";
  return ACTIVATION_KEYS.has(event.key) && !editable(event.target) ? "keyboard" : null;
}

export function startFocusModality(root: HTMLElement = document.documentElement): () => void {
  const set = (value: FocusModality) => { if (root.getAttribute(FOCUS_MODALITY_ATTRIBUTE) !== value) root.setAttribute(FOCUS_MODALITY_ATTRIBUTE, value); };
  const pointer = () => set("pointer");
  const key = (event: KeyboardEvent) => { const next = modalityForKey(event); if (next) set(next); };
  set("pointer");
  const target = root.ownerDocument;
  target.addEventListener("pointerdown", pointer, true);
  target.addEventListener("mousedown", pointer, true);
  target.addEventListener("touchstart", pointer, { capture: true, passive: true });
  target.addEventListener("keydown", key, true);
  return () => {
    target.removeEventListener("pointerdown", pointer, true);
    target.removeEventListener("mousedown", pointer, true);
    target.removeEventListener("touchstart", pointer, true);
    target.removeEventListener("keydown", key, true);
  };
}
