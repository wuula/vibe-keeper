/**
 * ADR0453 §5.11 / ADR0466: which file tabs show Blame. Kept outside the lazily loaded FileViewer so
 * the file tree's Git "注解" action can switch it on for a tab that is about to open (or already open).
 */
export const blameTabs = new Set<string>();
const listeners = new Set<(key: string) => void>();

export function requestBlame(key: string) {
  blameTabs.add(key);
  for (const listener of [...listeners]) listener(key);
}

export function onBlameRequest(listener: (key: string) => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
