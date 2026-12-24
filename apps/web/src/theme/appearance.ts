/**
 * Interface appearance (ADR0497, supersedes the dark/auto choice of ADR0362/ADR0363).
 * The interface has a single light appearance on every client. `<html>` carries
 * `data-theme="light"` and `color-scheme: light`; in Desktop the native window chrome is
 * pinned to light as well. The persisted `WorkspacePreferences.appearance` field is kept
 * for compatibility but no longer read.
 */
export const APPEARANCE = "light";

/** Leftover cache key of the removed appearance choice; cleared on start. */
const LEGACY_STORAGE_KEY = "vibe.appearance";

function pinNativeChrome() {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) return;
  // ADR0519: loaded only inside Desktop, so the phone page never downloads the Tauri API.
  // Best effort: a missing window handle or a refused call never blocks painting.
  void import("@tauri-apps/api/window")
    .then(({ getCurrentWindow }) => getCurrentWindow().setTheme(APPEARANCE))
    .catch(() => undefined);
}

/** Paint the light appearance for this document. */
export function startAppearance(): void {
  const root = document.documentElement;
  root.dataset.theme = APPEARANCE;
  root.style.colorScheme = APPEARANCE;
  try { localStorage.removeItem(LEGACY_STORAGE_KEY); } catch { /* storage unavailable */ }
  pinNativeChrome();
}
