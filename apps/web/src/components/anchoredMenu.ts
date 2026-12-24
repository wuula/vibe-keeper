import type { CSSProperties } from "react";

const VIEWPORT_MARGIN = 12;
const MENU_GAP = 6;
const MIN_MENU_HEIGHT = 100;

/**
 * Fixed position for a menu opened from `anchor`, kept inside the part of the screen that is actually
 * visible (a phone's on-screen keyboard shrinks it). Returns null once the anchor left the page view.
 */
export function anchoredMenuStyle(anchor: DOMRect, { minWidth = 0, maxHeight = 260 }: { minWidth?: number; maxHeight?: number } = {}): CSSProperties | null {
  const viewportWidth = window.innerWidth;
  // `position:fixed` is measured from the layout viewport, which the keyboard does not resize.
  const layoutHeight = document.documentElement.clientHeight || window.innerHeight;
  if (anchor.bottom < 0 || anchor.top > layoutHeight) return null;
  const visibleTop = window.visualViewport?.offsetTop ?? 0;
  const visibleBottom = Math.min(layoutHeight, visibleTop + (window.visualViewport?.height ?? layoutHeight));
  const width = Math.min(Math.max(0, viewportWidth - VIEWPORT_MARGIN * 2), Math.max(anchor.width, minWidth));
  const left = Math.max(VIEWPORT_MARGIN, Math.min(anchor.left, viewportWidth - width - VIEWPORT_MARGIN));
  const spaceBelow = Math.max(0, visibleBottom - anchor.bottom - MENU_GAP - VIEWPORT_MARGIN);
  const spaceAbove = Math.max(0, anchor.top - visibleTop - MENU_GAP - VIEWPORT_MARGIN);
  const cap = Math.min(maxHeight, Math.floor(layoutHeight * 0.46));
  if (spaceBelow >= Math.min(cap, 160) || spaceBelow >= spaceAbove) {
    return { left, top: anchor.bottom + MENU_GAP, width, maxHeight: Math.max(MIN_MENU_HEIGHT, Math.min(cap, spaceBelow)) };
  }
  return { left, bottom: Math.max(VIEWPORT_MARGIN, layoutHeight - anchor.top + MENU_GAP), width, maxHeight: Math.max(MIN_MENU_HEIGHT, Math.min(cap, spaceAbove)) };
}

/** Calls `update` whenever the page scrolls or its visible area changes; returns the cleanup. */
export function watchMenuAnchor(update: () => void, menu: () => HTMLElement | null) {
  const onScroll = (event: Event) => {
    if (event.target instanceof Node && menu()?.contains(event.target)) return;
    update();
  };
  const visible = window.visualViewport;
  document.addEventListener("scroll", onScroll, true);
  window.addEventListener("resize", update);
  visible?.addEventListener("resize", update);
  visible?.addEventListener("scroll", update);
  return () => {
    document.removeEventListener("scroll", onScroll, true);
    window.removeEventListener("resize", update);
    visible?.removeEventListener("resize", update);
    visible?.removeEventListener("scroll", update);
  };
}

/** Every space-separated word must appear in the text, ignoring case. */
export function matchesSearch(query: string, ...texts: (string | undefined)[]) {
  const text = texts.filter(Boolean).join("\n").normalize("NFC").toLowerCase();
  return query.normalize("NFC").toLowerCase().split(/\s+/u).every(word => text.includes(word));
}
