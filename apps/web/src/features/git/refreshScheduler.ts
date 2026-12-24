/**
 * ADR0453 §5: at most one `git status` per repository at a time. Triggers are debounced; a
 * trigger arriving while a refresh runs only marks it dirty, so exactly one more refresh follows.
 * While visible, a fallback refresh runs after `max(minimumMs, 10 × last duration)` so a slow
 * repository is polled proportionally less often.
 */
export type RefreshSchedulerOptions = {
  /** Performs one refresh. */
  run: () => Promise<void>;
  debounceMs?: number;
  /** Minimum fallback interval; `null` disables the fallback. */
  fallbackMs?: number | null;
  isVisible?: () => boolean;
  now?: () => number;
};

export const DEFAULT_DEBOUNCE_MS = 300;
/** M11-T33: 3 s so changes that bypass Git metadata still show within the 3 s budget; the
 *  10× rule keeps Git under 10% of the time in large trees. */
export const DEFAULT_FALLBACK_MS = 3_000;

export function fallbackDelay(lastDurationMs: number, minimumMs = DEFAULT_FALLBACK_MS) {
  return Math.max(minimumMs, Math.round(lastDurationMs * 10));
}

export function createRefreshScheduler(options: RefreshSchedulerOptions) {
  const debounceMs = options.debounceMs ?? DEFAULT_DEBOUNCE_MS;
  const fallbackMs = options.fallbackMs === undefined ? DEFAULT_FALLBACK_MS : options.fallbackMs;
  const visible = options.isVisible ?? (() => typeof document === "undefined" || !document.hidden);
  const now = options.now ?? (() => Date.now());
  let running = false;
  let dirty = false;
  let disposed = false;
  let debounce: ReturnType<typeof setTimeout> | undefined;
  let fallback: ReturnType<typeof setTimeout> | undefined;
  let lastDuration = 0;

  const armFallback = () => {
    clearTimeout(fallback);
    if (fallbackMs === null || disposed) return;
    fallback = setTimeout(() => { if (visible()) trigger(); else armFallback(); }, fallbackDelay(lastDuration, fallbackMs));
  };

  const execute = async () => {
    if (disposed) return;
    if (running) { dirty = true; return; }
    running = true;
    clearTimeout(fallback);
    try {
      do {
        dirty = false;
        const started = now();
        try { await options.run(); } catch { /* the next trigger retries */ }
        lastDuration = now() - started;
      } while (dirty && !disposed);
    } finally {
      running = false;
      armFallback();
    }
  };

  function trigger() {
    if (disposed) return;
    if (running) { dirty = true; return; }
    clearTimeout(debounce);
    debounce = setTimeout(() => void execute(), debounceMs);
  }

  return {
    trigger,
    /** Runs immediately (initial load, manual refresh), still never concurrently. */
    now: () => { clearTimeout(debounce); return execute(); },
    get running() { return running; },
    get lastDurationMs() { return lastDuration; },
    dispose() { disposed = true; clearTimeout(debounce); clearTimeout(fallback); },
  };
}
export type RefreshScheduler = ReturnType<typeof createRefreshScheduler>;
